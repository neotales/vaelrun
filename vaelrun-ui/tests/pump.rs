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
        let _ = out.write_all(b"hello");
        let _ = out.flush();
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
        if session
            .log(id)
            .unwrap()
            .windows(5)
            .any(|chunk| chunk == b"hello")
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
}
