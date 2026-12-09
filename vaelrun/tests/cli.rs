#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

fn vrun() -> &'static str {
    env!("CARGO_BIN_EXE_vrun")
}

fn tool(name: &str) -> String {
    let path = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return candidate.to_string_lossy().into_owned();
        }
    }
    for dir in ["/usr/bin", "/bin"] {
        let candidate = Path::new(dir).join(name);
        if candidate.is_file() {
            return candidate.to_string_lossy().into_owned();
        }
    }
    panic!("{name} is not on PATH");
}

fn write_exe(path: &Path, body: &str) {
    let body = body.replacen("#!/bin/sh\n", &format!("#!{}\n", tool("sh")), 1);
    fs::write(path, body).unwrap();
    let mut perms = fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).unwrap();
}

/// A fake runtime that writes `$0` and its arguments to `log`.
fn write_recorder(path: &Path, log: &Path) {
    write_exe(
        path,
        &format!(
            "#!/bin/sh\nprintf '%s' \"$0\" > '{log}'\nfor arg in \"$@\"; do printf ' %s' \"$arg\" >> '{log}'; done\nprintf '\\n' >> '{log}'\nexit 0\n",
            log = log.display()
        ),
    );
}

#[test]
fn complete_bash_mentions_vrun() {
    let out = Command::new(vrun())
        .args(["complete", "bash"])
        .env_remove("VAELRUN_CONFIG")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("vrun"), "{text}");
}

#[test]
fn unknown_shell_is_usage() {
    let out = Command::new(vrun())
        .args(["complete", "powershell"])
        .env_remove("VAELRUN_CONFIG")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn child_exit_code_is_propagated() {
    let out = Command::new(vrun())
        .args([tool("sh"), "-c".into(), "exit 42".into()])
        .env_remove("VAELRUN_CONFIG")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(42),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn trust_refuses_path_only_and_allows_absolute() {
    let refused = Command::new(vrun())
        .args(["true", "-c", "echo hi"])
        .env_remove("VAELRUN_CONFIG")
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(126));
    let err = String::from_utf8(refused.stderr).unwrap();
    assert!(err.contains("true"), "{err}");
    assert!(err.to_ascii_lowercase().contains("trust"), "{err}");

    let allowed = Command::new(vrun())
        .args([tool("true")])
        .env_remove("VAELRUN_CONFIG")
        .output()
        .unwrap();
    assert_eq!(
        allowed.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&allowed.stderr)
    );
}

#[test]
fn inline_overrides_dotenv_and_parent_reaches_child() {
    let dir = tempfile::tempdir().unwrap();
    let envfile = dir.path().join(".env");
    fs::write(&envfile, "MY_VAR=from-file\nOTHER=from-file\n").unwrap();
    let out = Command::new(vrun())
        .arg("--no-trust")
        .arg("MY_VAR=from-inline")
        .arg(&envfile)
        .args([
            tool("sh"),
            "-c".into(),
            "printf '%s\\n%s\\n%s' \"$MY_VAR\" \"$OTHER\" \"$PARENT_VAR\"".into(),
        ])
        .env("PARENT_VAR", "from-parent")
        .env_remove("VAELRUN_CONFIG")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "from-inline\nfrom-file\nfrom-parent"
    );
}

#[test]
fn dotenv_path_is_not_a_command_argument() {
    let dir = tempfile::tempdir().unwrap();
    let envfile = dir.path().join("prod.env");
    fs::write(&envfile, "OTHER=1\n").unwrap();
    let out = Command::new(vrun())
        .arg("--no-trust")
        .arg(&envfile)
        .args([tool("sh"), "-c".into(), "printf '%s' \"$0\"".into()])
        .env_remove("VAELRUN_CONFIG")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8(out.stdout).unwrap(), tool("sh"));
}

#[test]
fn edit_is_not_an_assignment() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let editor = dir.path().join("editor.sh");
    write_exe(
        &editor,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$#\" > {}\nprintf '%s\\n' \"$1\" >> {}\n",
            log.display(),
            log.display()
        ),
    );
    let target = dir.path().join("my file.cs");
    fs::write(&target, "").unwrap();
    let out = Command::new(vrun())
        .arg("-e")
        .arg(&target)
        .env("EDITOR", &editor)
        .env_remove("VISUAL")
        .env_remove("VAELRUN_CONFIG")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let logged = fs::read_to_string(&log).unwrap();
    assert_eq!(logged, format!("1\n{}\n", target.display()));
}

#[test]
fn directory_open_uses_the_opener_seam() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("folder");
    fs::create_dir(&target).unwrap();
    let log = dir.path().join("opened");
    let opener = dir.path().join("opener.sh");
    write_exe(
        &opener,
        &format!("#!/bin/sh\nprintf '%s' \"$1\" > {}\n", log.display()),
    );
    let code = vaelrun_core::run_with(vaelrun_core::RunOptions {
        opener: Some(opener.as_os_str().to_os_string()),
        args: Some(vec!["vrun".into(), target.as_os_str().to_os_string()]),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(code, 0);
    assert_eq!(
        fs::read_to_string(&log).unwrap(),
        target.display().to_string()
    );
}

#[test]
fn vrun_script_and_or_and_pipe() {
    let dir = tempfile::tempdir().unwrap();
    let ok = dir.path().join("ok.vrun");
    let true_bin = tool("true");
    let false_bin = tool("false");
    fs::write(&ok, format!("{true_bin} && {false_bin} || {true_bin}\n")).unwrap();
    let out = Command::new(vrun())
        .arg(&ok)
        .env_remove("VAELRUN_CONFIG")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let fail = dir.path().join("fail.vrun");
    fs::write(&fail, format!("{false_bin} && {true_bin}\n")).unwrap();
    let out = Command::new(vrun())
        .arg(&fail)
        .env_remove("VAELRUN_CONFIG")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let piped = dir.path().join("pipe.vrun");
    let printf_bin = tool("printf");
    let cat_bin = tool("cat");
    fs::write(&piped, format!("{printf_bin} hello | {cat_bin}\n")).unwrap();
    let out = Command::new(vrun())
        .arg(&piped)
        .env_remove("VAELRUN_CONFIG")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "hello");
}

#[test]
fn which_miss_names_the_program() {
    // `which` is the script runner's own builtin, so an empty PATH exercises
    // the miss without needing a system `which` binary to be absent.
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("which.vrun");
    fs::write(&script, "which missing-which-name\n").unwrap();
    let out = Command::new(vrun())
        .arg(&script)
        .env_remove("VAELRUN_CONFIG")
        .env("PATH", "")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(err.contains("which: no missing-which-name in ("), "{err}");
}

#[test]
fn vrun_script_if_else_runs_without_templates() {
    let dir = tempfile::tempdir().unwrap();
    let true_bin = tool("true");
    let false_bin = tool("false");

    let ok = dir.path().join("ok.vrun");
    fs::write(
        &ok,
        format!("if -n \"hi\" {{\n    {true_bin}\n}} else {{\n    {false_bin}\n}}\n"),
    )
    .unwrap();
    let out = Command::new(vrun())
        .arg(&ok)
        .env_remove("VAELRUN_CONFIG")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let fail = dir.path().join("fail.vrun");
    fs::write(
        &fail,
        format!("if -n \"\" {{\n    {true_bin}\n}} else {{\n    {false_bin}\n}}\n"),
    )
    .unwrap();
    let out = Command::new(vrun())
        .arg(&fail)
        .env_remove("VAELRUN_CONFIG")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn vrun_script_os_branch_uses_the_host_family() {
    let expected = if cfg!(target_os = "macos") {
        "darwin\n"
    } else {
        "linux\n"
    };
    let dir = tempfile::tempdir().unwrap();
    let echo = tool("echo");
    let script = dir.path().join("os.vrun");
    fs::write(
        &script,
        format!(
            "if \"$VAELRUN_OS\" == \"windows\" {{\n    {echo} windows\n}} else if \"$VAELRUN_OS\" == \"darwin\" {{\n    {echo} darwin\n}} else {{\n    {echo} linux\n}}\n"
        ),
    )
    .unwrap();
    let out = Command::new(vrun())
        .arg(&script)
        .env_remove("VAELRUN_CONFIG")
        .env_remove("VAELRUN_OS")
        .env_remove("OS")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8(out.stdout).unwrap(), expected);
}

#[test]
fn vrun_script_os_branch_keeps_the_parent_value() {
    let dir = tempfile::tempdir().unwrap();
    let echo = tool("echo");
    let script = dir.path().join("os.vrun");
    fs::write(
        &script,
        format!(
            "if \"$VAELRUN_OS\" == \"windows\" {{\n    {echo} windows\n}} else if \"$VAELRUN_OS\" == \"darwin\" {{\n    {echo} darwin\n}} else {{\n    {echo} linux\n}}\n"
        ),
    )
    .unwrap();
    let out = Command::new(vrun())
        .arg(&script)
        .env_remove("VAELRUN_CONFIG")
        .env("VAELRUN_OS", "windows")
        .env("OS", "Darwin")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "windows\n");
}

#[test]
fn vrun_script_os_normalizes_windows_nt_without_rewriting_os() {
    let dir = tempfile::tempdir().unwrap();
    let echo = tool("echo");
    let script = dir.path().join("os.vrun");
    fs::write(&script, format!("{echo} \"$VAELRUN_OS\"\n{echo} \"$OS\"\n")).unwrap();
    let out = Command::new(vrun())
        .arg(&script)
        .env_remove("VAELRUN_CONFIG")
        .env_remove("VAELRUN_OS")
        .env("OS", "Windows_NT")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "windows\nWindows_NT\n"
    );
}

#[test]
fn vrun_script_os_normalizes_darwin_without_rewriting_os() {
    let dir = tempfile::tempdir().unwrap();
    let echo = tool("echo");
    let script = dir.path().join("os.vrun");
    fs::write(&script, format!("{echo} \"$VAELRUN_OS\"\n")).unwrap();
    let out = Command::new(vrun())
        .arg(&script)
        .env_remove("VAELRUN_CONFIG")
        .env_remove("VAELRUN_OS")
        .env("OS", "Darwin")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "darwin\n");
}

#[test]
fn vrun_script_os_sets_both_from_the_host_when_absent() {
    let host = if std::env::consts::OS == "macos" {
        "darwin"
    } else {
        std::env::consts::OS
    };
    let dir = tempfile::tempdir().unwrap();
    let echo = tool("echo");
    let script = dir.path().join("os.vrun");
    fs::write(&script, format!("{echo} \"$OS\"\n{echo} \"$VAELRUN_OS\"\n")).unwrap();
    let out = Command::new(vrun())
        .arg(&script)
        .env_remove("VAELRUN_CONFIG")
        .env_remove("VAELRUN_OS")
        .env_remove("OS")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!("{host}\n{host}\n")
    );
}

#[test]
fn vrun_script_arch_normalizes_aarch64_for_both() {
    let dir = tempfile::tempdir().unwrap();
    let echo = tool("echo");
    let script = dir.path().join("arch.vrun");
    fs::write(
        &script,
        format!("{echo} \"$VAELRUN_ARCH\"\n{echo} \"$ARCH\"\n"),
    )
    .unwrap();
    let out = Command::new(vrun())
        .arg(&script)
        .env_remove("VAELRUN_CONFIG")
        .env("VAELRUN_ARCH", "aarch64")
        .env_remove("ARCH")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "arm64\narm64\n");
}

#[test]
fn vrun_script_arch_fills_vaelrun_arch_without_rewriting_arch() {
    let dir = tempfile::tempdir().unwrap();
    let echo = tool("echo");
    let script = dir.path().join("arch.vrun");
    fs::write(
        &script,
        format!("{echo} \"$VAELRUN_ARCH\"\n{echo} \"$ARCH\"\n"),
    )
    .unwrap();
    let out = Command::new(vrun())
        .arg(&script)
        .env_remove("VAELRUN_CONFIG")
        .env_remove("VAELRUN_ARCH")
        .env("ARCH", "x86_64")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "amd64\nx86_64\n");
}

#[test]
fn vrun_script_arch_sets_both_from_the_host_when_absent() {
    let host = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "x86" => "amd32",
        "aarch64" => "arm64",
        "arm" => "arm32",
        other => other,
    };
    let dir = tempfile::tempdir().unwrap();
    let echo = tool("echo");
    let script = dir.path().join("arch.vrun");
    fs::write(
        &script,
        format!("{echo} \"$ARCH\"\n{echo} \"$VAELRUN_ARCH\"\n"),
    )
    .unwrap();
    let out = Command::new(vrun())
        .arg(&script)
        .env_remove("VAELRUN_CONFIG")
        .env_remove("ARCH")
        .env_remove("VAELRUN_ARCH")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!("{host}\n{host}\n")
    );
}

#[test]
fn vrun_script_arch_lowercases_the_value() {
    let dir = tempfile::tempdir().unwrap();
    let echo = tool("echo");
    let script = dir.path().join("arch.vrun");
    fs::write(&script, format!("{echo} \"$VAELRUN_ARCH\"\n")).unwrap();
    let out = Command::new(vrun())
        .arg(&script)
        .env_remove("VAELRUN_CONFIG")
        .env("VAELRUN_ARCH", "ARM64")
        .env_remove("ARCH")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "arm64\n");
}

fn install_sh() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../install.sh")
}

#[test]
fn install_sh_check_uses_arch_with_aarch64() {
    let out = Command::new(tool("bash"))
        .arg(install_sh())
        .arg("--check")
        .env("VAELRUN_VERSION", "0.0.0-alpha.4")
        .env("ARCH", "arm64")
        .env_remove("VAELRUN_ARCH")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("aarch64"), "{text}");
}

#[test]
fn install_sh_check_rejects_arch_amd32() {
    let out = Command::new(tool("bash"))
        .arg(install_sh())
        .arg("--check")
        .env("VAELRUN_VERSION", "0.0.0-alpha.4")
        .env("ARCH", "amd32")
        .env_remove("VAELRUN_ARCH")
        .output()
        .unwrap();
    assert_ne!(out.status.code(), Some(0));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("amd32"), "{err}");
}

#[cfg(target_os = "linux")]
#[test]
fn vrun_script_xdg_defaults_config_home_under_home() {
    let dir = tempfile::tempdir().unwrap();
    let echo = tool("echo");
    let script = dir.path().join("xdg.vrun");
    fs::write(&script, format!("{echo} \"$XDG_CONFIG_HOME\"\n")).unwrap();
    let home = dir.path().join("home");
    let out = Command::new(vrun())
        .arg(&script)
        .env_remove("VAELRUN_CONFIG")
        .env("HOME", &home)
        .env_remove("USERPROFILE")
        .env_remove("XDG_CONFIG_HOME")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!("{}/.config\n", home.display())
    );
}

#[cfg(target_os = "linux")]
#[test]
fn vrun_script_xdg_keeps_an_existing_value() {
    let dir = tempfile::tempdir().unwrap();
    let echo = tool("echo");
    let script = dir.path().join("xdg.vrun");
    fs::write(&script, format!("{echo} \"$XDG_CONFIG_HOME\"\n")).unwrap();
    let out = Command::new(vrun())
        .arg(&script)
        .env_remove("VAELRUN_CONFIG")
        .env("XDG_CONFIG_HOME", "/keep")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "/keep\n");
}

#[cfg(target_os = "linux")]
#[test]
fn vrun_script_xdg_sets_data_dirs() {
    let dir = tempfile::tempdir().unwrap();
    let echo = tool("echo");
    let script = dir.path().join("xdg.vrun");
    fs::write(&script, format!("{echo} \"$XDG_DATA_DIRS\"\n")).unwrap();
    let out = Command::new(vrun())
        .arg(&script)
        .env_remove("VAELRUN_CONFIG")
        .env_remove("XDG_DATA_DIRS")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "/usr/local/share:/usr/share\n"
    );
}

#[test]
fn sudo_on_a_script_is_resolved_without_prefixing_stages() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    fs::create_dir(&bin).unwrap();
    let log = dir.path().join("argv");
    let sudo = bin.join("sudo");
    let log_disp = log.display().to_string();
    write_exe(
        &sudo,
        &format!(
            "#!/bin/sh\nout='{log_disp}.'$$\nprintf '%s' \"$0\" > \"$out\"\nfor arg in \"$@\"; do printf ' %s' \"$arg\" >> \"$out\"; done\nprintf '\\n' >> \"$out\"\nexit 0\n"
        ),
    );
    let cfg = dir.path().join("config.ini");
    fs::write(&cfg, format!("[bin]\n{}\n", bin.display())).unwrap();
    let out_file = dir.path().join("out.txt");
    let script = dir.path().join("pipe.vrun");
    fs::write(
        &script,
        format!(
            "{} hello | {}\n{} > {}\n",
            tool("printf"),
            tool("cat"),
            tool("true"),
            out_file.display()
        ),
    )
    .unwrap();
    let out = Command::new(vrun())
        .arg("--sudo")
        .arg(&script)
        .env("VAELRUN_CONFIG", &cfg)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "hello");
    assert!(out_file.is_file(), "redirection did not run");
    let mut prefixed = Vec::new();
    for entry in fs::read_dir(dir.path()).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy();
        if name.starts_with("argv.") {
            prefixed.push(fs::read_to_string(&path).unwrap());
        }
    }
    assert!(
        prefixed.is_empty(),
        "sudo was injected into script stages: {prefixed:?}"
    );
}

#[test]
fn sudo_trust_refusal_on_a_pipeline_is_126() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("pipe.vrun");
    let true_bin = tool("true");
    fs::write(&script, format!("{true_bin} | {true_bin}\n")).unwrap();
    let out = Command::new(vrun())
        .arg("--sudo")
        .arg(&script)
        .env_remove("VAELRUN_CONFIG")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(126),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(err.contains("sudo"), "{err}");
    assert!(err.to_ascii_lowercase().contains("trust"), "{err}");
}

#[test]
fn pass_through_injector_keeps_dotenv_literal() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.ini");
    fs::write(&cfg, format!("[secrets]\ninjector = {}\n", tool("cat"))).unwrap();
    let envfile = dir.path().join("file.env");
    fs::write(&envfile, "HOME=/from/file\nLIT='${HOME}'\nVAR=${HOME}\n").unwrap();
    let out = Command::new(vrun())
        .arg(&envfile)
        .args([
            tool("sh"),
            "-c".into(),
            "printf '%s|%s' \"$LIT\" \"$VAR\"".into(),
        ])
        .env("VAELRUN_CONFIG", &cfg)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "${HOME}|${HOME}");
}

#[test]
fn dotenv_braced_refs_stay_literal() {
    let dir = tempfile::tempdir().unwrap();
    let envfile = dir.path().join(".env");
    fs::write(&envfile, "BAR=there\nFOO=${BAR}\n").unwrap();
    let out = Command::new(vrun())
        .arg(&envfile)
        .args([tool("sh"), "-c".into(), "printf '%s' \"$FOO\"".into()])
        .env_remove("VAELRUN_CONFIG")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "${BAR}");
}

#[test]
fn single_quoted_dotenv_value_stays_literal() {
    let dir = tempfile::tempdir().unwrap();
    let envfile = dir.path().join(".env");
    fs::write(&envfile, "BAR=there\nFOO='${BAR}'\n").unwrap();
    let out = Command::new(vrun())
        .arg(&envfile)
        .args([tool("sh"), "-c".into(), "printf '%s' \"$FOO\"".into()])
        .env_remove("VAELRUN_CONFIG")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "${BAR}");
}

#[test]
fn inline_assignment_expands_but_dotenv_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let envfile = dir.path().join("file.env");
    fs::write(&envfile, "MY_VAR=${HOME}\n").unwrap();
    let from_file = Command::new(vrun())
        .arg(&envfile)
        .args([tool("sh"), "-c".into(), "printf '%s' \"$MY_VAR\"".into()])
        .env("HOME", "/from/shell")
        .env_remove("VAELRUN_CONFIG")
        .output()
        .unwrap();
    assert_eq!(
        from_file.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&from_file.stderr)
    );
    assert_eq!(String::from_utf8(from_file.stdout).unwrap(), "${HOME}");

    let from_argv = Command::new(vrun())
        .arg("MY_VAR=${HOME}")
        .args([tool("sh"), "-c".into(), "printf '%s' \"$MY_VAR\"".into()])
        .env("HOME", "/from/shell")
        .env_remove("VAELRUN_CONFIG")
        .output()
        .unwrap();
    assert_eq!(
        from_argv.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&from_argv.stderr)
    );
    assert_eq!(String::from_utf8(from_argv.stdout).unwrap(), "/from/shell");
}

#[test]
fn inline_unquoted_dollar_expands() {
    let out = Command::new(vrun())
        .arg("MY_VAR=$HOME")
        .args([tool("sh"), "-c".into(), "printf '%s' \"$MY_VAR\"".into()])
        .env("HOME", "/from/shell")
        .env_remove("VAELRUN_CONFIG")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "/from/shell");
}

#[test]
fn injector_replaces_env_and_still_expands() {
    let dir = tempfile::tempdir().unwrap();
    let stdin_log = dir.path().join("stdin.log");
    let injector = dir.path().join("injector.sh");
    write_exe(
        &injector,
        &format!(
            "#!/bin/sh\ncat > '{log}'\ncat <<'END'\nHOME=/from-injector\nEXPANDED=${{HOME}}\nLITERAL='${{HOME}}'\nEND\n",
            log = stdin_log.display()
        ),
    );
    let cfg = dir.path().join("config.ini");
    fs::write(
        &cfg,
        format!("[secrets]\ninjector = {}\n", injector.display()),
    )
    .unwrap();
    let envfile = dir.path().join("file.env");
    fs::write(&envfile, "FILE_VAR=from-file\n").unwrap();
    let out = Command::new(vrun())
        .arg("INLINE_VAR=from-inline")
        .arg(&envfile)
        .args([
            tool("sh").as_str(),
            "-c",
            "printf '%s|%s|%s' \"$EXPANDED\" \"$LITERAL\" \"$FILE_VAR\"",
        ])
        .env("PARENT_VAR", "from-parent")
        .env("VAELRUN_CONFIG", &cfg)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "${HOME}|${HOME}|");
    let seen = fs::read_to_string(&stdin_log).unwrap();
    let parent = seen.find("PARENT_VAR=from-parent").expect(&seen);
    let file = seen.find("FILE_VAR=from-file").expect(&seen);
    let inline = seen.find("INLINE_VAR=from-inline").expect(&seen);
    assert!(parent < file && file < inline, "{seen}");
}

#[test]
fn injector_failure_does_not_run_the_child() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("ran");
    let injector = dir.path().join("injector.sh");
    write_exe(&injector, "#!/bin/sh\nprintf 'SECRET-CANARY'\nexit 2\n");
    let cfg = dir.path().join("config.ini");
    fs::write(
        &cfg,
        format!("[secrets]\ninjector = {}\n", injector.display()),
    )
    .unwrap();
    let out = Command::new(vrun())
        .args([
            tool("sh").as_str(),
            "-c",
            &format!("printf x > '{}'", marker.display()),
        ])
        .env("VAELRUN_CONFIG", &cfg)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!marker.exists());
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(err.contains(&injector.display().to_string()), "{err}");
    assert!(err.contains("2"), "{err}");
    assert!(!err.contains("SECRET-CANARY"), "{err}");
}

#[test]
fn trust_refuses_path_only_injector() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    fs::create_dir(&bin).unwrap();
    let marker = dir.path().join("ran");
    write_exe(&bin.join("fakeinject"), "#!/bin/sh\nexit 0\n");
    let cfg = dir.path().join("config.ini");
    fs::write(&cfg, "[secrets]\ninjector = fakeinject\n").unwrap();
    let path = std::env::var("PATH").unwrap_or_default();
    let out = Command::new(vrun())
        .args([
            tool("sh").as_str(),
            "-c",
            &format!("printf x > '{}'", marker.display()),
        ])
        .env("PATH", format!("{}:{path}", bin.display()))
        .env("VAELRUN_CONFIG", &cfg)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(126),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(err.contains("fakeinject"), "{err}");
    assert!(err.to_ascii_lowercase().contains("trust"), "{err}");
    assert!(!marker.exists());
}

fn opener_seam(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let log = dir.join("opened");
    let opener = dir.join("opener.sh");
    write_exe(
        &opener,
        &format!("#!/bin/sh\nprintf '%s' \"$1\" > {}\n", log.display()),
    );
    (log, opener)
}

#[test]
fn env_shebang_uses_the_named_interpreter_from_bin() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    fs::create_dir(&bin).unwrap();
    let log = dir.path().join("argv");
    let fake = bin.join("fakeinterp");
    write_recorder(&fake, &log);
    let cfg = dir.path().join("config.ini");
    fs::write(&cfg, format!("[bin]\n{}\n", bin.display())).unwrap();
    let script = dir.path().join("app");
    fs::write(&script, "#!/usr/bin/env fakeinterp\nsay hi\n").unwrap();
    let out = Command::new(vrun())
        .arg(&script)
        .env("VAELRUN_CONFIG", &cfg)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let recorded = fs::read_to_string(&log).unwrap();
    let recorded = recorded.trim_end();
    assert!(!recorded.contains("/usr/bin/env"), "{recorded}");
    let mut parts = recorded.split(' ');
    assert_eq!(parts.next(), Some(fake.display().to_string().as_str()));
    assert_eq!(parts.next(), Some(script.display().to_string().as_str()));
}

#[test]
fn ps1_shebang_runs_the_interpreter_not_pwsh() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("ran");
    let interp = dir.path().join("interp.sh");
    write_exe(
        &interp,
        &format!("#!/bin/sh\nprintf '%s\\n' \"$1\" > {}\n", log.display()),
    );
    let script = dir.path().join("app.ps1");
    fs::write(&script, format!("#!{}\nWrite-Host hi\n", interp.display())).unwrap();
    let out = Command::new(vrun())
        .arg(&script)
        .env_remove("VAELRUN_CONFIG")
        .env_remove("RUN_PWSH_EXE")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        fs::read_to_string(&log).unwrap().trim(),
        script.display().to_string()
    );
}

#[test]
fn extensionless_text_is_opened_not_executed() {
    let dir = tempfile::tempdir().unwrap();
    let notes = dir.path().join("notes");
    fs::write(&notes, "hello\n").unwrap();
    let mut perms = fs::metadata(&notes).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&notes, perms).unwrap();
    let (log, opener) = opener_seam(dir.path());
    let code = vaelrun_core::run_with(vaelrun_core::RunOptions {
        opener: Some(opener.into()),
        args: Some(vec!["vrun".into(), notes.as_os_str().to_os_string()]),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(code, 0);
    assert_eq!(
        fs::read_to_string(&log).unwrap(),
        notes.display().to_string()
    );
}

#[test]
fn extensionless_nul_executable_is_not_opened() {
    let dir = tempfile::tempdir().unwrap();
    let blob = dir.path().join("blob");
    fs::write(&blob, [0u8, 1, 2, 3]).unwrap();
    let mut perms = fs::metadata(&blob).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&blob, perms).unwrap();
    let (log, opener) = opener_seam(dir.path());
    let result = vaelrun_core::run_with(vaelrun_core::RunOptions {
        opener: Some(opener.into()),
        args: Some(vec!["vrun".into(), blob.as_os_str().to_os_string()]),
        ..Default::default()
    });
    assert!(result.is_err(), "a binary should be executed, not opened");
    assert!(!log.exists());
}

#[test]
fn pdf_with_shebang_is_opened_not_interpreted() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("interp");
    let interp = dir.path().join("interp.sh");
    write_exe(
        &interp,
        &format!("#!/bin/sh\nprintf ran > {}\n", log.display()),
    );
    let pdf = dir.path().join("doc.pdf");
    fs::write(&pdf, format!("#!{}\n", interp.display())).unwrap();
    let (opened, opener) = opener_seam(dir.path());
    let code = vaelrun_core::run_with(vaelrun_core::RunOptions {
        opener: Some(opener.into()),
        args: Some(vec!["vrun".into(), pdf.as_os_str().to_os_string()]),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(code, 0);
    assert_eq!(
        fs::read_to_string(&opened).unwrap(),
        pdf.display().to_string()
    );
    assert!(!log.exists());
}

#[test]
fn start_hands_a_pdf_to_the_opener() {
    let dir = tempfile::tempdir().unwrap();
    let pdf = dir.path().join("doc.pdf");
    fs::write(&pdf, "#!/bin/sh\necho no\n").unwrap();
    let (opened, opener) = opener_seam(dir.path());
    let code = vaelrun_core::run_with(vaelrun_core::RunOptions {
        opener: Some(opener.into()),
        args: Some(vec![
            "vrun".into(),
            "start".into(),
            pdf.as_os_str().to_os_string(),
        ]),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(code, 0);
    let logged = wait_file(&opened);
    assert_eq!(logged, pdf.display().to_string());
}

#[test]
fn scripts_suffix_runs_a_shebang_and_opens_without_one() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.ini");
    fs::write(&cfg, "[scripts]\n.txt\n").unwrap();
    let log = dir.path().join("ran");
    let interp = dir.path().join("interp.sh");
    write_exe(
        &interp,
        &format!("#!/bin/sh\nprintf '%s\\n' \"$1\" > {}\n", log.display()),
    );
    let scripted = dir.path().join("note.txt");
    fs::write(&scripted, format!("#!{}\n", interp.display())).unwrap();
    let out = Command::new(vrun())
        .arg(&scripted)
        .env("VAELRUN_CONFIG", &cfg)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        fs::read_to_string(&log).unwrap().trim(),
        scripted.display().to_string()
    );

    let plain = dir.path().join("plain.txt");
    fs::write(&plain, "just text\n").unwrap();
    let (opened, opener) = opener_seam(dir.path());
    let code = vaelrun_core::run_with(vaelrun_core::RunOptions {
        opener: Some(opener.into()),
        args: Some(vec!["vrun".into(), plain.as_os_str().to_os_string()]),
        config: Some(cfg),
    })
    .unwrap();
    assert_eq!(code, 0);
    assert_eq!(
        fs::read_to_string(&opened).unwrap(),
        plain.display().to_string()
    );
}

#[test]
fn urls_off_does_not_open_and_urls_on_does() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.ini");
    fs::write(&cfg, "[open]\nurls = off\n").unwrap();
    let (log, opener) = opener_seam(dir.path());
    let err = vaelrun_core::run_with(vaelrun_core::RunOptions {
        opener: Some(opener.as_os_str().to_os_string()),
        args: Some(vec![
            "vrun".into(),
            "open".into(),
            "https://example.com".into(),
        ]),
        config: Some(cfg.clone()),
    })
    .unwrap_err();
    assert_eq!(err.code, 1);
    assert!(
        err.message.contains("URL opening is disabled"),
        "{}",
        err.message
    );
    assert!(!log.exists());

    let err = vaelrun_core::run_with(vaelrun_core::RunOptions {
        opener: Some(opener.as_os_str().to_os_string()),
        args: Some(vec![
            "vrun".into(),
            "start".into(),
            "https://example.com".into(),
        ]),
        config: Some(cfg.clone()),
    })
    .unwrap_err();
    assert_eq!(err.code, 1);
    assert!(!log.exists());

    fs::write(&cfg, "[open]\nurls = on\n").unwrap();
    let code = vaelrun_core::run_with(vaelrun_core::RunOptions {
        opener: Some(opener.into()),
        args: Some(vec![
            "vrun".into(),
            "open".into(),
            "https://example.com".into(),
        ]),
        config: Some(cfg),
    })
    .unwrap();
    assert_eq!(code, 0);
    assert_eq!(fs::read_to_string(&log).unwrap(), "https://example.com");
}

#[test]
fn alias_to_ps1_uses_the_builder_and_appends_args() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    fs::create_dir(&bin).unwrap();
    let log = dir.path().join("argv");
    let pwsh = bin.join("pwsh");
    write_exe(
        &pwsh,
        &format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > {}\n", log.display()),
    );
    let scripts = dir.path().join("scripts");
    fs::create_dir(&scripts).unwrap();
    let script = scripts.join("build.ps1");
    fs::write(&script, "Write-Host hi\n").unwrap();
    let cfg = dir.path().join("config.ini");
    fs::write(&cfg, "[alias]\nbuild = ./scripts/build.ps1 -c Release\n").unwrap();
    let out = Command::new(vrun())
        .args(["build", "extra"])
        .current_dir(dir.path())
        .env("VAELRUN_CONFIG", &cfg)
        .env("RUN_PWSH_EXE", &pwsh)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let argv = fs::read_to_string(&log).unwrap();
    assert!(argv.contains("-NoLogo"), "{argv}");
    assert!(argv.contains("-File"), "{argv}");
    assert!(argv.contains("build.ps1"), "{argv}");
    assert!(argv.contains("-c"), "{argv}");
    assert!(argv.contains("Release"), "{argv}");
    assert!(argv.contains("extra"), "{argv}");
    assert!(!argv.contains("ExecutionPolicy"), "{argv}");
}

#[test]
fn alias_to_vrun_file_runs_the_line() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("cmd.vrun");
    fs::write(&script, format!("{} aliased\n", tool("echo"))).unwrap();
    let cfg = dir.path().join("config.ini");
    fs::write(&cfg, "[alias]\nship = ./cmd.vrun\n").unwrap();
    let out = Command::new(vrun())
        .arg("ship")
        .current_dir(dir.path())
        .env("VAELRUN_CONFIG", &cfg)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "aliased\n");
}

#[test]
fn help_uses_the_invoked_name() {
    let (code, text) = capture_stdout(|| {
        vaelrun_core::run_with(vaelrun_core::RunOptions {
            args: Some(vec!["vr".into(), "-h".into()]),
            ..Default::default()
        })
    });
    assert_eq!(code.unwrap(), 0);
    assert!(text.contains("vaelrun"), "{text}");
    assert!(text.contains(env!("CARGO_PKG_VERSION")), "{text}");
    assert!(
        text.lines()
            .any(|line| line.trim_start().starts_with("vr ")),
        "{text}"
    );
    assert!(!text.contains("vrun "), "{text}");

    let (code, text) = capture_stdout(|| {
        vaelrun_core::run_with(vaelrun_core::RunOptions {
            args: Some(vec!["vr.exe".into(), "--help".into()]),
            ..Default::default()
        })
    });
    assert_eq!(code.unwrap(), 0);
    assert!(
        text.lines()
            .any(|line| line.trim_start().starts_with("vr ")),
        "{text}"
    );
    assert!(!text.contains("vr.exe"), "{text}");
}

#[test]
fn help_before_the_command_prints_usage() {
    let out = Command::new(vrun())
        .arg("-h")
        .env_remove("VAELRUN_CONFIG")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("Usage"), "{text}");
}

#[test]
fn help_after_the_command_is_an_argument() {
    let out = Command::new(vrun())
        .args([tool("echo"), "-h".into()])
        .env_remove("VAELRUN_CONFIG")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("-h"), "{text}");
    assert!(!text.contains("Usage:"), "{text}");
}

fn capture_stdout<T>(f: impl FnOnce() -> T) -> (T, String) {
    use std::io::{Read, Write};
    use std::os::unix::io::FromRawFd;
    use std::sync::Mutex;

    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap();

    unsafe extern "C" {
        fn pipe(fds: *mut i32) -> i32;
        fn dup(fd: i32) -> i32;
        fn dup2(oldfd: i32, newfd: i32) -> i32;
        fn close(fd: i32) -> i32;
    }

    let mut fds = [0i32; 2];
    assert_eq!(unsafe { pipe(fds.as_mut_ptr()) }, 0);
    let saved = unsafe { dup(1) };
    assert!(saved >= 0);
    assert_eq!(unsafe { dup2(fds[1], 1) }, 1);
    let result = f();
    let _ = std::io::stdout().flush();
    assert_eq!(unsafe { dup2(saved, 1) }, 1);
    unsafe {
        close(saved);
        close(fds[1]);
    }
    let mut file = unsafe { std::fs::File::from_raw_fd(fds[0]) };
    let mut text = String::new();
    file.read_to_string(&mut text).unwrap();
    (result, text)
}

fn wait_file(path: &Path) -> String {
    for _ in 0..50 {
        if let Ok(text) = fs::read_to_string(path)
            && !text.is_empty()
        {
            return text;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    panic!("timed out waiting for {}", path.display());
}

#[test]
fn vjs_suffix_uses_the_vjs_binary() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("argv");
    let fake = dir.path().join("vjs");
    write_recorder(&fake, &log);
    let script = dir.path().join("app.vjs");
    fs::write(&script, "print(1)\n").unwrap();
    let out = Command::new(vrun())
        .arg(&script)
        .env("RUN_VJS_EXE", &fake)
        .env_remove("RUN_VJS_LITE_EXE")
        .env_remove("VAELRUN_CONFIG")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let recorded = fs::read_to_string(&log).unwrap();
    let mut parts = recorded.trim_end().split(' ');
    assert_eq!(parts.next(), Some(fake.display().to_string().as_str()));
    assert_eq!(parts.next(), Some(script.display().to_string().as_str()));
}

#[test]
fn vts_suffix_uses_the_vjs_binary() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("argv");
    let fake = dir.path().join("vjs");
    write_recorder(&fake, &log);
    let script = dir.path().join("app.vts");
    fs::write(&script, "let x = 1\n").unwrap();
    let out = Command::new(vrun())
        .arg(&script)
        .env("RUN_VJS_EXE", &fake)
        .env_remove("RUN_VJS_LITE_EXE")
        .env_remove("VAELRUN_CONFIG")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let recorded = fs::read_to_string(&log).unwrap();
    let mut parts = recorded.trim_end().split(' ');
    assert_eq!(parts.next(), Some(fake.display().to_string().as_str()));
    assert_eq!(parts.next(), Some(script.display().to_string().as_str()));
}

#[test]
fn vjs_suffix_falls_back_to_vjs_lite() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("argv");
    let lite = dir.path().join("vjs-lite");
    write_recorder(&lite, &log);
    let script = dir.path().join("app.vjs");
    fs::write(&script, "print(1)\n").unwrap();
    let out = Command::new(vrun())
        .arg(&script)
        .env_remove("RUN_VJS_EXE")
        .env("RUN_VJS_LITE_EXE", &lite)
        .env_remove("VAELRUN_CONFIG")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let recorded = fs::read_to_string(&log).unwrap();
    let mut parts = recorded.trim_end().split(' ');
    assert_eq!(parts.next(), Some(lite.display().to_string().as_str()));
    assert_eq!(parts.next(), Some(script.display().to_string().as_str()));
}

#[test]
fn ts_suffix_is_not_vjs_by_default() {
    let dir = tempfile::tempdir().unwrap();
    let vjs_log = dir.path().join("vjs-argv");
    let fake = dir.path().join("vjs");
    write_recorder(&fake, &vjs_log);
    let script = dir.path().join("app.ts");
    fs::write(&script, "const x = 1;\n").unwrap();
    let _ = Command::new(vrun())
        .arg(&script)
        .env("RUN_VJS_EXE", &fake)
        .env_remove("RUN_VJS_LITE_EXE")
        .env_remove("VAELRUN_CONFIG")
        .output()
        .unwrap();
    assert!(!vjs_log.exists(), ".ts must stay on bun or node, not vjs");
}

#[test]
fn ts_extension_template_wins_over_the_builtin_runner() {
    let dir = tempfile::tempdir().unwrap();
    let fake_log = dir.path().join("runner-argv");
    let runner = dir.path().join("ts-runner");
    write_recorder(&runner, &fake_log);
    let vjs_log = dir.path().join("vjs-argv");
    let fake_vjs = dir.path().join("vjs");
    write_recorder(&fake_vjs, &vjs_log);
    let cfg = dir.path().join("config.ini");
    fs::write(
        &cfg,
        format!("[extensions]\n.ts = {} $s\n", runner.display()),
    )
    .unwrap();
    let script = dir.path().join("app.ts");
    fs::write(&script, "const x = 1;\n").unwrap();
    let out = Command::new(vrun())
        .arg(&script)
        .env("VAELRUN_CONFIG", &cfg)
        .env("RUN_VJS_EXE", &fake_vjs)
        .env_remove("RUN_VJS_LITE_EXE")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let recorded = fs::read_to_string(&fake_log).unwrap();
    let mut parts = recorded.trim_end().split(' ');
    assert_eq!(parts.next(), Some(runner.display().to_string().as_str()));
    assert_eq!(parts.next(), Some(script.display().to_string().as_str()));
    assert!(!vjs_log.exists(), "[extensions] must win over vjs");
}

#[test]
fn extensionless_path_runs_the_vrun_sibling() {
    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("dir");
    fs::create_dir(&nested).unwrap();
    fs::write(
        nested.join("cmd.vrun"),
        format!("{} from-sibling\n", tool("echo")),
    )
    .unwrap();
    let out = Command::new(vrun())
        .arg("./dir/cmd")
        .current_dir(dir.path())
        .env_remove("VAELRUN_CONFIG")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "from-sibling\n");
}

#[test]
fn folder_alias_overrides_global_config() {
    let dir = tempfile::tempdir().unwrap();
    let global = dir.path().join("global.ini");
    fs::write(
        &global,
        format!("[alias]\ngreet = {} global\n", tool("echo")),
    )
    .unwrap();
    fs::write(
        dir.path().join("vrun.ini"),
        format!("[alias]\ngreet = {} folder\n", tool("echo")),
    )
    .unwrap();
    let out = Command::new(vrun())
        .arg("greet")
        .current_dir(dir.path())
        .env("VAELRUN_CONFIG", &global)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "folder\n");
}

#[test]
fn folder_trust_off_is_ignored() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("vrun.ini"), "[trust]\nmode = off\n").unwrap();
    let out = Command::new(vrun())
        .args(["true", "-c", "echo hi"])
        .current_dir(dir.path())
        .env_remove("VAELRUN_CONFIG")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(126),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn folder_open_bad_value_is_not_a_parse_error() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("vrun.ini"), "[open]\nurls = maybe\n").unwrap();
    let out = Command::new(vrun())
        .arg(tool("true"))
        .current_dir(dir.path())
        .env_remove("VAELRUN_CONFIG")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn folder_alias_to_vrun_path_runs_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("path").join("to");
    fs::create_dir_all(&nested).unwrap();
    fs::write(
        nested.join("cmd.vrun"),
        format!("{} from-alias-file\n", tool("echo")),
    )
    .unwrap();
    fs::write(
        dir.path().join("vrun.ini"),
        "[alias]\ncmd = ./path/to/cmd.vrun\n",
    )
    .unwrap();
    let out = Command::new(vrun())
        .arg("cmd")
        .current_dir(dir.path())
        .env_remove("VAELRUN_CONFIG")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "from-alias-file\n");
}

#[test]
fn exe_suffix_runs_the_program_not_dotnet() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("args");
    let exe = dir.path().join("tool.exe");
    fs::copy(env!("CARGO_BIN_EXE_fixture"), &exe).unwrap();
    let mut perms = fs::metadata(&exe).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&exe, perms).unwrap();
    // A mapping for a suffix vrun runs directly is ignored, so this must not
    // switch the file to `dotnet`.
    let cfg = dir.path().join("config.ini");
    fs::write(
        &cfg,
        "[extensions]\n.exe = dotnet $s\n.cmd = cmd $s\n.bat = cmd $s\n",
    )
    .unwrap();
    let out = Command::new(vrun())
        .arg(&exe)
        .args(["one", "two"])
        .env("FIXTURE_LOG", &log)
        .env("VAELRUN_CONFIG", &cfg)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(fs::read_to_string(&log).unwrap(), "one\ntwo");
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(err.contains("ignored"), "{err}");
    assert!(err.contains(".exe"), "{err}");
}

#[test]
fn start_on_a_non_executable_image_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("image");
    // A PE-like sample with NUL bytes reads as a binary, but the mode is not
    // executable. `start` asked for the program, so it must not open instead.
    fs::write(&image, b"MZ\x90\x00\x03\x00\x00\x00\x04\x00\x00\x00").unwrap();
    let (log, opener) = opener_seam(dir.path());
    let result = vaelrun_core::run_with(vaelrun_core::RunOptions {
        opener: Some(opener.into()),
        args: Some(vec![
            "vrun".into(),
            "start".into(),
            image.as_os_str().to_os_string(),
        ]),
        ..Default::default()
    });
    let err = result.expect_err("a failed spawn must not report success");
    assert_ne!(err.code, 0);
    assert!(err.message.contains("cannot execute"), "{}", err.message);
    assert!(
        !log.exists(),
        "a failed spawn must not fall through to the opener"
    );
}

#[test]
fn absolute_shebang_runs_that_interpreter_without_bin() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("argv");
    let interp = dir.path().join("node.exe");
    write_recorder(&interp, &log);
    let script = dir.path().join("app");
    fs::write(&script, format!("#!{}\nprint(1)\n", interp.display())).unwrap();
    let out = Command::new(vrun())
        .arg(&script)
        .env_remove("VAELRUN_CONFIG")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let recorded = fs::read_to_string(&log).unwrap();
    let mut parts = recorded.trim_end().split(' ');
    assert_eq!(parts.next(), Some(interp.display().to_string().as_str()));
    assert_eq!(parts.next(), Some(script.display().to_string().as_str()));
}

#[test]
fn folder_alias_runs_indented_if_else_source() {
    let dir = tempfile::tempdir().unwrap();
    let true_bin = tool("true");
    let false_bin = tool("false");

    let hit = format!(
        "[alias]\npick = if -n \"hi\" {{\n        {true_bin}\n    }} else {{\n        {false_bin}\n    }}\n"
    );
    fs::write(dir.path().join("vrun.ini"), hit).unwrap();
    let out = Command::new(vrun())
        .arg("pick")
        .current_dir(dir.path())
        .env_remove("VAELRUN_CONFIG")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let miss = format!(
        "[alias]\npick = if -z \"hi\" {{\n        {true_bin}\n    }} else {{\n        {false_bin}\n    }}\n"
    );
    fs::write(dir.path().join("vrun.ini"), miss).unwrap();
    let out = Command::new(vrun())
        .arg("pick")
        .current_dir(dir.path())
        .env_remove("VAELRUN_CONFIG")
        .output()
        .unwrap();
    assert_ne!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn vrun_script_catch_127_echoes_caught_and_build() {
    let dir = tempfile::tempdir().unwrap();
    let echo = tool("echo");
    let script = dir.path().join("catch.vrun");
    fs::write(
        &script,
        format!(
            "try {{\n    missing-cmd-xyz\n}} catch 127 {{\n    {echo} caught\n}}\nswitch (\"build\") {{\ncase \"build\":\n    {echo} build\n    break\ndefault:\n    {echo} no\n}}\n"
        ),
    )
    .unwrap();
    let out = Command::new(vrun())
        .arg(&script)
        .env_remove("VAELRUN_CONFIG")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "caught\nbuild\n");
}

/// Run vrun with `stdin` bytes and capture the child's output.
fn vrun_with_stdin(args: &[&str], stdin: &[u8]) -> std::process::Output {
    use std::io::Write;
    use std::process::Stdio;

    let mut child = Command::new(vrun())
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_remove("VAELRUN_CONFIG")
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn stdin_with_no_command_runs_the_pipe() {
    let out = vrun_with_stdin(&[], b"echo from-stdin\n");
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("from-stdin"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[test]
fn stdin_dash_passes_the_script_arguments() {
    let out = vrun_with_stdin(&["-", "zz"], b"echo arg-$1\n");
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("arg-zz"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[test]
fn stdin_shebang_runs_the_named_interpreter() {
    let script = format!("#!{}\necho shebang-ok\n", tool("sh"));
    let out = vrun_with_stdin(&[], script.as_bytes());
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("shebang-ok"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[test]
fn stdin_vrun_shebang_runs_in_process_without_recursing() {
    let out = vrun_with_stdin(&[], b"#!/usr/bin/env vrun\necho vrun-stdin\n");
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("vrun-stdin"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[test]
fn stdin_binary_is_not_a_script() {
    let out = vrun_with_stdin(&[], &[0, 1, 2, 3]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("stdin is not a script"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
