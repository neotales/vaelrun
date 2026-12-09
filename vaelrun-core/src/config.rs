use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::error::Error;

/// Which host the config search path is built for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HostOs {
    Linux,
    Macos,
    Windows,
}

/// Loaded INI. `[bin]`, `[detach]`, and `[scripts]` append; the other sections replace by key.
#[derive(Clone, Debug, Default)]
pub(crate) struct Config {
    pub bin_dirs: Vec<String>,
    pub detach: Vec<String>,
    /// Lowercased suffix including the dot, mapped to the raw template.
    pub extensions: BTreeMap<String, String>,
    /// Suffixes vrun may sniff for a shebang. They are not executors.
    pub scripts: Vec<String>,
    /// Raw alias value. A simple value is split into argv at dispatch; a value with
    /// script syntax is run by `neotales-exec-script`.
    pub aliases: BTreeMap<String, String>,
    /// `None` when no file set `[trust]`.
    pub trust: Option<bool>,
    /// `None` when this file did not set `[secrets] injector`. Empty means off.
    pub injector: Option<Vec<String>>,
    /// `None` when no file set `[open] urls`. Default is on.
    pub open_urls: Option<bool>,
    /// `None` when no file set `[open] wsl-xdg-open`. Default is off.
    pub wsl_xdg_open: Option<bool>,
}

impl Config {
    pub(crate) fn merge(&mut self, other: Config) {
        for dir in other.bin_dirs {
            if !self.bin_dirs.iter().any(|have| have == &dir) {
                self.bin_dirs.push(dir);
            }
        }
        for name in other.detach {
            if !self
                .detach
                .iter()
                .any(|have| have.eq_ignore_ascii_case(&name))
            {
                self.detach.push(name);
            }
        }
        for (key, value) in other.extensions {
            self.extensions.insert(key, value);
        }
        for (key, value) in other.aliases {
            self.aliases.insert(key, value);
        }
        if other.trust.is_some() {
            self.trust = other.trust;
        }
        if other.injector.is_some() {
            self.injector = other.injector;
        }
        for suffix in other.scripts {
            if !self.scripts.iter().any(|have| have == &suffix) {
                self.scripts.push(suffix);
            }
        }
        if other.open_urls.is_some() {
            self.open_urls = other.open_urls;
        }
        if other.wsl_xdg_open.is_some() {
            self.wsl_xdg_open = other.wsl_xdg_open;
        }
    }

    /// `true` unless `[open] urls` is `off`.
    pub(crate) fn urls_enabled(&self) -> bool {
        self.open_urls.unwrap_or(true)
    }

    /// `true` only when `[open] wsl-xdg-open` is `on`.
    pub(crate) fn wsl_xdg_open_on(&self) -> bool {
        self.wsl_xdg_open.unwrap_or(false)
    }

    /// Quote-aware injector argv, if one is configured and non-empty.
    pub(crate) fn injector_argv(&self) -> Option<&[String]> {
        self.injector.as_deref().filter(|argv| !argv.is_empty())
    }

    pub(crate) fn trust_on(&self) -> bool {
        self.trust.unwrap_or(true)
    }
}

/// Search order. Later files override the same extension, alias, or trust key.
pub(crate) fn config_file_paths(
    host: HostOs,
    home: Option<&Path>,
    userprofile: Option<&Path>,
    vaelrun_config: Option<&Path>,
) -> Vec<PathBuf> {
    let mut paths = vec![PathBuf::from("/etc/vaelrun/config.ini")];
    if host == HostOs::Windows {
        paths.push(PathBuf::from(r"C:\ProgramData\vaelrun\etc\config.ini"));
    }
    let user_home = if let Some(home) = home {
        Some(home.to_path_buf())
    } else if host == HostOs::Windows {
        userprofile.map(Path::to_path_buf)
    } else {
        None
    };
    if let Some(home) = user_home {
        paths.push(home.join(".config").join("vaelrun").join("config.ini"));
    }
    if let Some(path) = vaelrun_config {
        paths.push(path.to_path_buf());
    }
    paths
}

pub(crate) fn load_config(paths: &[PathBuf]) -> Result<Config, Error> {
    let mut cfg = Config::default();
    for path in paths {
        match std::fs::read_to_string(path) {
            Ok(text) => cfg.merge(parse_config(&text, path)?),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(Error::io(path, &err)),
        }
    }
    Ok(cfg)
}

/// Folder overlays, in order. `.vrun.ini` wins over `vrun.ini`.
pub(crate) fn folder_config_paths(cwd: &Path) -> [PathBuf; 2] {
    [cwd.join("vrun.ini"), cwd.join(".vrun.ini")]
}

/// Load the folder INI files for `cwd` and merge them in order.
///
/// `[trust]` and `[open]` are ignored completely in a folder file, including a
/// value that would be invalid elsewhere. A missing file is ignored; any other
/// parse error is returned.
pub(crate) fn load_folder_config(cwd: &Path) -> Result<Config, Error> {
    let mut cfg = Config::default();
    for path in folder_config_paths(cwd) {
        match std::fs::read_to_string(&path) {
            Ok(text) => cfg.merge(parse_folder_config(&text, &path)?),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(Error::io(&path, &err)),
        }
    }
    Ok(cfg)
}

/// `true` when an alias value carries script syntax instead of argv.
///
/// A newline, `|`, `&&`, `||`, or a leading `if` means the value is exec-script
/// source. A plain argv such as `dotnet build` is not.
pub(crate) fn alias_is_script(value: &str) -> bool {
    value.contains('\n')
        || value.contains('|')
        || value.contains("&&")
        || value.contains("||")
        || value.trim_start().starts_with("if")
}

/// Suffixes vrun runs as the program itself, so an `[extensions]` mapping for one
/// of them is ignored. `.exe` is the program on every platform, and `.cmd`/`.bat`
/// always go to the command interpreter.
const DIRECT_SUFFIXES: [&str; 3] = [".exe", ".cmd", ".bat"];

pub(crate) fn parse_config(text: &str, path: &Path) -> Result<Config, Error> {
    parse_ini(text, path, false)
}

fn parse_folder_config(text: &str, path: &Path) -> Result<Config, Error> {
    parse_ini(text, path, true)
}

fn parse_ini(text: &str, path: &Path, folder: bool) -> Result<Config, Error> {
    let mut cfg = Config::default();
    let mut section = String::new();
    let mut last_alias: Option<String> = None;
    for (idx, raw) in text.lines().enumerate() {
        let line_no = idx + 1;
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            if !line.ends_with(']') || line.len() < 3 {
                return Err(Error::at(path, line_no, "invalid section"));
            }
            section = line[1..line.len() - 1].trim().to_ascii_lowercase();
            if section.is_empty() {
                return Err(Error::at(path, line_no, "invalid section"));
            }
            last_alias = None;
            continue;
        }
        if folder && matches!(section.as_str(), "trust" | "open") {
            continue;
        }
        match section.as_str() {
            "" => return Err(Error::at(path, line_no, "key outside section")),
            "bin" | "detach" | "scripts" => {
                if line.contains('=') {
                    return Err(Error::at(path, line_no, "expected a bare value"));
                }
                match section.as_str() {
                    "bin" => cfg.bin_dirs.push(line.to_string()),
                    "detach" => cfg.detach.push(line.to_string()),
                    _ => cfg.scripts.push(normalize_suffix(line)),
                }
            }
            "alias" => {
                // An indented line that is not `key = value` continues the previous alias.
                if is_indented(raw) && alias_key(line).is_none() {
                    let Some(key) = last_alias.as_ref() else {
                        return Err(Error::at(path, line_no, "expected key=value"));
                    };
                    let value = cfg.aliases.get_mut(key).expect("tracked alias");
                    value.push('\n');
                    value.push_str(line);
                    continue;
                }
                let Some((key, value)) = split_kv(line) else {
                    return Err(Error::at(path, line_no, "expected key=value"));
                };
                if key.is_empty() {
                    return Err(Error::at(path, line_no, "expected key=value"));
                }
                let raw_value = value.to_string();
                if raw_value.is_empty() {
                    return Err(Error::at(path, line_no, "invalid alias"));
                }
                if !alias_is_script(&raw_value) {
                    let argv = crate::template::split_quoted(&raw_value)
                        .map_err(|_| Error::at(path, line_no, "invalid alias"))?;
                    if argv.is_empty() {
                        return Err(Error::at(path, line_no, "invalid alias"));
                    }
                }
                cfg.aliases.insert(key.to_string(), raw_value);
                last_alias = Some(key.to_string());
            }
            "open" => {
                let Some((key, value)) = split_kv(line) else {
                    return Err(Error::at(path, line_no, "expected key=value"));
                };
                if key.is_empty() {
                    return Err(Error::at(path, line_no, "expected key=value"));
                }
                let enabled = parse_trust_mode(value)
                    .ok_or_else(|| Error::at(path, line_no, &format!("invalid value for {key}")))?;
                match key {
                    "urls" => cfg.open_urls = Some(enabled),
                    "wsl-xdg-open" => cfg.wsl_xdg_open = Some(enabled),
                    _ => {
                        return Err(Error::at(path, line_no, &format!("unknown open key {key}")));
                    }
                }
            }
            "extensions" | "trust" => {
                let Some((key, value)) = split_kv(line) else {
                    return Err(Error::at(path, line_no, "expected key=value"));
                };
                if key.is_empty() {
                    return Err(Error::at(path, line_no, "expected key=value"));
                }
                match section.as_str() {
                    "extensions" => {
                        let suffix = normalize_suffix(key);
                        if DIRECT_SUFFIXES.contains(&suffix.as_str()) {
                            eprintln!(
                                "{}: warning: [extensions] mapping for {suffix} ignored; \
                                 {suffix} files run directly",
                                path.display()
                            );
                            continue;
                        }
                        if value.is_empty() {
                            return Err(Error::at(path, line_no, "empty extension template"));
                        }
                        cfg.extensions.insert(suffix, value.to_string());
                    }
                    "trust" => {
                        if key != "mode" {
                            return Err(Error::at(path, line_no, "unknown trust key"));
                        }
                        cfg.trust = Some(parse_trust_mode(value).ok_or_else(|| {
                            Error::at(path, line_no, "trust mode must be on or off")
                        })?);
                    }
                    _ => unreachable!(),
                }
            }
            "secrets" => {
                let Some((key, value)) = split_kv(line) else {
                    return Err(Error::at(path, line_no, "expected key=value"));
                };
                if key != "injector" {
                    return Err(Error::at(path, line_no, "unknown secrets key"));
                }
                if value.is_empty() {
                    cfg.injector = Some(Vec::new());
                    continue;
                }
                let argv = crate::template::split_quoted(value)
                    .map_err(|_| Error::at(path, line_no, "invalid injector"))?;
                cfg.injector = Some(argv);
            }
            _ => return Err(Error::at(path, line_no, "unknown section")),
        }
    }
    Ok(cfg)
}

fn normalize_suffix(key: &str) -> String {
    let lower = key.to_ascii_lowercase();
    if lower.starts_with('.') {
        lower
    } else {
        format!(".{lower}")
    }
}

fn parse_trust_mode(value: &str) -> Option<bool> {
    match value.to_ascii_lowercase().as_str() {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    }
}

fn split_kv(line: &str) -> Option<(&str, &str)> {
    let (key, value) = line.split_once('=')?;
    Some((key.trim(), value.trim()))
}

/// A leading space or tab marks an alias continuation inside `[alias]`.
fn is_indented(raw: &str) -> bool {
    raw.starts_with(' ') || raw.starts_with('\t')
}

/// The key of a `key = value` line when the key has no whitespace.
///
/// An indented script line such as `if $ENV == "prod" {` has no valid key, so it
/// stays a continuation.
fn alias_key(line: &str) -> Option<&str> {
    let (key, _) = line.split_once('=')?;
    let key = key.trim();
    if key.is_empty() || key.chars().any(char::is_whitespace) {
        return None;
    }
    Some(key)
}

fn strip_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if c == b'"' || c == b'\'' {
            quote = Some(c);
            i += 1;
            continue;
        }
        if (c == b'#' || c == b';') && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
            return line[..i].trim_end();
        }
        i += 1;
    }
    line
}

pub(crate) fn expand_bin_dir(raw: &str, home: Option<&Path>, cwd: &Path) -> PathBuf {
    let expanded = if raw == "~" {
        home.map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from(raw))
    } else if let Some(rest) = raw.strip_prefix("~/") {
        if let Some(home) = home {
            home.join(rest)
        } else {
            PathBuf::from(raw)
        }
    } else {
        PathBuf::from(raw)
    };
    if expanded.is_absolute() {
        expanded
    } else {
        cwd.join(expanded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn search_paths_follow_host_and_home() {
        let home = Path::new("/home/me");
        let linux = config_file_paths(
            HostOs::Linux,
            Some(home),
            Some(Path::new("C:\\Users\\me")),
            None,
        );
        assert_eq!(
            linux,
            vec![
                PathBuf::from("/etc/vaelrun/config.ini"),
                PathBuf::from("/home/me/.config/vaelrun/config.ini"),
            ]
        );

        let windows = config_file_paths(
            HostOs::Windows,
            None,
            Some(Path::new(r"C:\Users\me")),
            Some(Path::new(r"D:\custom.ini")),
        );
        let user = Path::new(r"C:\Users\me")
            .join(".config")
            .join("vaelrun")
            .join("config.ini");
        assert_eq!(
            windows,
            vec![
                PathBuf::from("/etc/vaelrun/config.ini"),
                PathBuf::from(r"C:\ProgramData\vaelrun\etc\config.ini"),
                user,
                PathBuf::from(r"D:\custom.ini"),
            ]
        );

        let home_wins = config_file_paths(
            HostOs::Windows,
            Some(Path::new(r"D:\home")),
            Some(Path::new(r"C:\Users\me")),
            None,
        );
        assert!(home_wins.iter().any(|p| p.starts_with(r"D:\home")));
        assert!(!home_wins.iter().any(|p| p.starts_with(r"C:\Users")));
    }

    #[test]
    fn later_file_overrides_extension_and_appends_bin() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("a.ini");
        let second = dir.path().join("b.ini");
        fs::write(
            &first,
            "[extensions]\n.ts = bun $s\n[bin]\n/opt/a\n[trust]\nmode = off\n",
        )
        .unwrap();
        fs::write(
            &second,
            "[extensions]\n.ts = node $s\n[bin]\n/opt/a\n/opt/b\n[alias]\ncmd = true\n",
        )
        .unwrap();
        let missing = dir.path().join("missing.ini");
        let cfg = load_config(&[first, missing, second]).unwrap();
        assert_eq!(
            cfg.extensions.get(".ts").map(String::as_str),
            Some("node $s")
        );
        assert_eq!(
            cfg.bin_dirs,
            vec!["/opt/a".to_string(), "/opt/b".to_string()]
        );
        assert_eq!(cfg.trust, Some(false));
        assert!(cfg.aliases.contains_key("cmd"));
    }

    #[test]
    fn direct_suffix_extension_mappings_are_ignored() {
        let path = Path::new("/tmp/vaelrun-config.ini");
        let cfg = parse_config(
            "[extensions]\n.exe = dotnet $s\n.cmd = cmd $s\n.bat = cmd $s\n.text = cat $s\n",
            path,
        )
        .unwrap();
        for suffix in [".exe", ".cmd", ".bat"] {
            assert!(
                !cfg.extensions.contains_key(suffix),
                "{suffix} must not be stored: {:?}",
                cfg.extensions
            );
        }
        assert_eq!(
            cfg.extensions.get(".text").map(String::as_str),
            Some("cat $s")
        );
    }

    #[test]
    fn scripts_append_and_open_keys_override() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("a.ini");
        let second = dir.path().join("b.ini");
        fs::write(
            &first,
            "[scripts]\n.txt\n.custom\n[open]\nurls = on\nwsl-xdg-open = off\n",
        )
        .unwrap();
        fs::write(
            &second,
            "[scripts]\n.txt\n.R\n[open]\nurls = off\nwsl-xdg-open = on\n",
        )
        .unwrap();
        let cfg = load_config(&[first, second]).unwrap();
        assert_eq!(
            cfg.scripts,
            vec![".txt".to_string(), ".custom".to_string(), ".r".to_string()]
        );
        assert_eq!(cfg.open_urls, Some(false));
        assert_eq!(cfg.wsl_xdg_open, Some(true));

        let bad = dir.path().join("bad.ini");
        let err = parse_config("[open]\nurls = maybe\n", &bad).unwrap_err();
        let message = err.to_string();
        assert!(message.contains(&bad.display().to_string()), "{message}");
        assert!(message.contains("urls"), "{message}");
    }
}
