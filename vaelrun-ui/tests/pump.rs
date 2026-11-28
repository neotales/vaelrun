//! `pump` applies a chunk while the child is still running.
//!
//! The child is this test binary. `VAELRUN_HOLD_OUTPUT` makes it write and wait, so the
//! parent can pump before that process exits. `--nocapture` keeps the write on the pipe
//! instead of inside the test harness buffer.

use std::io::{self, Write};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use vaelrun_ui::RunSession;

#[test]
fn pump_appends_a_chunk_before_the_child_exits() {
    if std::env::var_os("VAELRUN_HOLD_OUTPUT").is_some() {
        let mut out = io::stdout().lock();
        let _ = out.write_all(b"OUT");
        let _ = out.flush();
        let mut err = io::stderr().lock();
        let _ = err.write_all(b"\x1b[31mERR\x1b[0m");
        let _ = err.flush();
        thread::sleep(Duration::from_secs(60));
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut session = RunSession::at(dir.path().join("runs.db")).unwrap();
    let exe = std::env::current_exe().unwrap();
    let mut command = Command::new(exe);
    command.env("VAELRUN_HOLD_OUTPUT", "1").args([
        "--exact",
        "pump_appends_a_chunk_before_the_child_exits",
        "--nocapture",
    ]);
    let id = session.spawn("hold", "/proj", command).unwrap();
    let start = Instant::now();
    loop {
        session.pump().unwrap();
        let log = session.log(id).unwrap_or_default();
        if log.windows(3).any(|chunk| chunk == b"OUT")
            && log.windows(12).any(|chunk| chunk == b"\x1b[31mERR\x1b[0m")
        {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "timed out waiting for output"
        );
        thread::sleep(Duration::from_millis(10));
    }
    assert!(session.exit_code(id).is_none());
    let log = session.log(id).unwrap_or_default();
    let mut rows = Vec::new();
    for y in 0..24 {
        let row: String = (0..80)
            .filter_map(|x| session.cell_text(id, x, y))
            .collect();
        if row.chars().any(|ch| ch != ' ') {
            rows.push((y, row.trim_end().to_string()));
        }
    }
    assert!(
        !rows.is_empty(),
        "terminal grid empty before exit; log={log:?} rows={rows:?}"
    );
    let screen = rows
        .iter()
        .map(|(_, row)| row.clone())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        screen.contains("OUT"),
        "stdout was not in the terminal before exit: log={log:?} rows={rows:?}"
    );
    assert!(
        screen.contains("ERR"),
        "stderr was not in the terminal before exit: log={log:?} rows={rows:?}"
    );
    let (y, row) = rows.iter().find(|(_, row)| row.contains("ERR")).unwrap();
    let x = u16::try_from(row.find("ERR").unwrap()).unwrap();
    assert!(
        session.cell_is_red(id, x, *y),
        "stderr color missing at {x},{y}: {row:?}"
    );
}
