//! One libghostty terminal per run.
//!
//! Reader threads only send [`Vec<u8>`]. [`RunSession::pump`] is the owner: it calls
//! `vt_write` and appends those same bytes to the log. A finished run is replayed into a
//! new terminal. That replay does not reuse a live run's terminal.

use std::io::{ErrorKind, Read};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;

use libghostty_vt::style::{Palette, PaletteIndex, RgbColor, StyleColor};
use libghostty_vt::terminal::{Point, PointCoordinate};
use libghostty_vt::{Terminal, TerminalOptions};
use vaelrun_core::{Error, RunStore, RunSummary};

/// An sRGB color libghostty stored on a cell, or the terminal default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb {
    /// Red, 0–255.
    pub r: u8,
    /// Green, 0–255.
    pub g: u8,
    /// Blue, 0–255.
    pub b: u8,
}

/// One visible cell. `color` is absent when the cell has no explicit foreground.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreenCell {
    /// Grapheme cluster, or a space when the cell is empty.
    pub text: String,
    /// Explicit foreground. Absent means the terminal default.
    pub color: Option<Rgb>,
}

/// The visible screen of one run, read with `grid_ref`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Screen {
    /// Width in cells.
    pub cols: u16,
    /// Height in cells.
    pub rows: u16,
    /// Terminal default foreground, when one is set.
    pub default_fg: Option<Rgb>,
    /// Row-major cells, `cols * rows` long.
    pub cells: Vec<ScreenCell>,
}

type Vt = Terminal<'static, 'static>;
type Wake = Arc<dyn Fn() + Send + Sync>;

struct WakeSlot {
    inner: Mutex<Wake>,
}

impl WakeSlot {
    fn new() -> Self {
        Self {
            inner: Mutex::new(Arc::new(|| {})),
        }
    }

    fn set(&self, wake: Wake) {
        *self.inner.lock().unwrap_or_else(|err| err.into_inner()) = wake;
    }

    fn call(&self) {
        let wake = self
            .inner
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone();
        wake();
    }
}

struct Replay {
    id: i64,
    terminal: Vt,
}

struct LiveRun {
    id: i64,
    terminal: Vt,
    log: Vec<u8>,
    incoming: Option<Receiver<Vec<u8>>>,
    child: Option<Child>,
    exit_code: Option<i32>,
    readers_done: bool,
    persisted: bool,
}

impl Drop for LiveRun {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Live terminals and the SQLite history they write.
///
/// Two run ids are two [`Terminal`] values. Writing to one does not change the other.
pub struct RunSession {
    store: RunStore,
    live: Vec<LiveRun>,
    replay: Option<Replay>,
    selected: Option<i64>,
    generation: u64,
    wake: Arc<WakeSlot>,
}

impl RunSession {
    /// A session that writes history through `store`.
    #[must_use]
    pub fn new(store: RunStore) -> Self {
        Self {
            store,
            live: Vec::new(),
            replay: None,
            selected: None,
            generation: 0,
            wake: Arc::new(WakeSlot::new()),
        }
    }

    /// Opens the history file at `path` and an empty session.
    ///
    /// # Errors
    ///
    /// Returns an error when the database cannot be opened.
    pub fn at(path: impl AsRef<std::path::Path>) -> Result<Self, Error> {
        Ok(Self::new(RunStore::at(path)?))
    }

    /// Replaces the callback reader threads invoke after a chunk is queued.
    ///
    /// The callback must be safe to run on a reader thread. It must not touch a terminal.
    pub fn set_wake(&self, wake: impl Fn() + Send + Sync + 'static) {
        self.wake.set(Arc::new(wake));
    }

    /// Bumps when a chunk is applied, a run finishes, or the selection changes.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The selected run, if one is selected.
    #[must_use]
    pub fn selected_run(&self) -> Option<i64> {
        self.selected
    }

    /// Starts a run with its own terminal and no child. [`RunSession::write`] feeds it.
    ///
    /// # Errors
    ///
    /// Returns an error when the history row or the terminal cannot be created.
    pub fn begin(&mut self, task: &str, folder: &str) -> Result<i64, Error> {
        let id = self.store.begin(task, folder)?;
        self.live.push(LiveRun {
            id,
            terminal: new_terminal()?,
            log: Vec::new(),
            incoming: None,
            child: None,
            exit_code: None,
            readers_done: false,
            persisted: false,
        });
        self.selected = Some(id);
        self.replay = None;
        self.generation += 1;
        Ok(id)
    }

    /// Spawns `command` with piped stdout and stderr.
    ///
    /// Each pipe has a reader thread. Those threads only send bytes. [`RunSession::pump`]
    /// owns the terminal and writes the chunks in arrival order.
    ///
    /// # Errors
    ///
    /// Returns an error when the command cannot start, or the history row cannot be written.
    pub fn spawn(&mut self, task: &str, folder: &str, mut command: Command) -> Result<i64, Error> {
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command
            .spawn()
            .map_err(|_| failure("cannot start command"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| failure("cannot read command output"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| failure("cannot read command output"))?;
        let id = match self.store.begin(task, folder) {
            Ok(id) => id,
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(err);
            }
        };
        let (tx, rx) = mpsc::channel();
        spawn_reader(stdout, tx.clone(), Arc::clone(&self.wake));
        spawn_reader(stderr, tx, Arc::clone(&self.wake));
        self.live.push(LiveRun {
            id,
            terminal: new_terminal()?,
            log: Vec::new(),
            incoming: Some(rx),
            child: Some(child),
            exit_code: None,
            readers_done: false,
            persisted: false,
        });
        self.selected = Some(id);
        self.replay = None;
        self.generation += 1;
        Ok(id)
    }

    /// Writes `bytes` to that run's terminal and log. Other runs are left alone.
    ///
    /// The bytes are not decoded and ANSI is not stripped.
    ///
    /// # Errors
    ///
    /// Returns an error when the run is not live, or the log cannot be stored.
    pub fn write(&mut self, id: i64, bytes: &[u8]) -> Result<(), Error> {
        let run = self
            .live
            .iter_mut()
            .find(|run| run.id == id)
            .ok_or_else(|| failure("run is missing"))?;
        apply_to(run, &self.store, bytes)?;
        self.generation += 1;
        Ok(())
    }

    /// Drains queued chunks, in arrival order, into each live terminal and its log.
    ///
    /// A chunk is applied before the child is required to have exited. When the child has
    /// exited and both readers have finished, the exit code is stored and older finished
    /// rows are pruned. The selected finished run is then replayed into a new terminal.
    ///
    /// # Errors
    ///
    /// Returns an error when the log or the exit code cannot be stored.
    pub fn pump(&mut self) -> Result<bool, Error> {
        let changed = self.drain()?;
        if changed {
            self.generation += 1;
        }
        Ok(changed)
    }

    /// In-memory log for a live run. Absent after the run has been settled.
    #[must_use]
    pub fn log(&self, id: i64) -> Option<&[u8]> {
        self.live
            .iter()
            .find(|run| run.id == id)
            .map(|run| run.log.as_slice())
    }

    /// Wait status once the child has been reaped. Absent while it is still running.
    #[must_use]
    pub fn exit_code(&self, id: i64) -> Option<i32> {
        self.live
            .iter()
            .find(|run| run.id == id)
            .and_then(|run| run.exit_code)
    }

    /// Text in one visible cell of a live or replayed run.
    #[must_use]
    pub fn cell_text(&self, id: i64, x: u16, y: u32) -> Option<String> {
        read_cell(self.terminal(id)?, x, y).map(|cell| cell.text)
    }

    /// True when that cell's explicit foreground is green.
    ///
    /// A cell with no explicit color is not green, even when the terminal default is.
    #[must_use]
    pub fn cell_is_green(&self, id: i64, x: u16, y: u32) -> bool {
        self.terminal(id)
            .is_some_and(|terminal| is_palette(terminal, x, y, PaletteIndex::GREEN))
    }

    /// True when that cell's explicit foreground is red.
    #[must_use]
    pub fn cell_is_red(&self, id: i64, x: u16, y: u32) -> bool {
        self.terminal(id)
            .is_some_and(|terminal| is_palette(terminal, x, y, PaletteIndex::RED))
    }

    /// Running and retained finished runs, newest first.
    ///
    /// # Errors
    ///
    /// Returns an error when the history cannot be read.
    pub fn run_list(&self) -> Result<Vec<RunSummary>, Error> {
        self.store.list()
    }

    /// Selects a live run, or replays a finished one into a new terminal.
    ///
    /// The replay is fed the stored log. It does not reuse a live run's terminal.
    ///
    /// # Errors
    ///
    /// Returns an error when the run is missing, or a replay terminal cannot be created.
    pub fn select(&mut self, id: i64) -> Result<(), Error> {
        if self.live.iter().any(|run| run.id == id && !run.persisted) {
            self.selected = Some(id);
            self.replay = None;
            self.generation += 1;
            return Ok(());
        }
        let log = if let Some(run) = self.live.iter().find(|run| run.id == id) {
            run.log.clone()
        } else {
            self.store
                .get(id)?
                .ok_or_else(|| failure("run is missing"))?
                .log
        };
        self.replay_log(id, &log)?;
        self.selected = Some(id);
        self.generation += 1;
        Ok(())
    }

    /// Visible grid of the selected run. A finished selection is the replay terminal.
    ///
    /// # Errors
    ///
    /// Returns an error when the terminal grid cannot be read.
    pub fn selected_screen(&self) -> Result<Option<Screen>, Error> {
        let Some(terminal) = self.selected.and_then(|id| self.terminal(id)) else {
            return Ok(None);
        };
        Ok(Some(snapshot(terminal)?))
    }

    fn drain(&mut self) -> Result<bool, Error> {
        let mut changed = false;
        let mut settled = Vec::new();
        for run in &mut self.live {
            if drain_one(run, &self.store, &mut settled)? {
                changed = true;
            }
        }
        for (id, log) in &settled {
            if self.selected == Some(*id) {
                self.replay_log(*id, log)?;
            }
        }
        if !settled.is_empty() {
            self.live.retain(|run| !run.persisted);
        }
        Ok(changed)
    }

    fn replay_log(&mut self, id: i64, log: &[u8]) -> Result<(), Error> {
        let mut terminal = new_terminal()?;
        terminal.vt_write(log);
        self.replay = Some(Replay { id, terminal });
        Ok(())
    }

    fn terminal(&self, id: i64) -> Option<&Vt> {
        if let Some(replay) = self.replay.as_ref().filter(|replay| replay.id == id) {
            return Some(&replay.terminal);
        }
        self.live
            .iter()
            .find(|run| run.id == id && !run.persisted)
            .map(|run| &run.terminal)
    }
}

fn drain_one(
    run: &mut LiveRun,
    store: &RunStore,
    settled: &mut Vec<(i64, Vec<u8>)>,
) -> Result<bool, Error> {
    if run.persisted {
        return Ok(false);
    }
    let mut changed = false;
    let (chunks, disconnected) = {
        let mut chunks = Vec::new();
        let mut disconnected = false;
        if let Some(incoming) = run.incoming.as_ref() {
            loop {
                match incoming.try_recv() {
                    Ok(chunk) => chunks.push(chunk),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        (chunks, disconnected)
    };
    if disconnected {
        run.readers_done = true;
    }
    for chunk in chunks {
        apply_to(run, store, &chunk)?;
        changed = true;
    }
    if run.exit_code.is_none()
        && let Some(child) = run.child.as_mut()
    {
        match child.try_wait() {
            Ok(Some(status)) => {
                run.exit_code = Some(wait_status(status));
                changed = true;
            }
            Ok(None) => {}
            Err(_) => return Err(failure("cannot wait for command")),
        }
    }
    if run.child.is_some() && run.readers_done && run.exit_code.is_some() {
        store.finish(run.id, run.exit_code)?;
        run.persisted = true;
        settled.push((run.id, run.log.clone()));
        changed = true;
    }
    Ok(changed)
}

fn apply_to(run: &mut LiveRun, store: &RunStore, bytes: &[u8]) -> Result<(), Error> {
    run.terminal.vt_write(bytes);
    run.log.extend_from_slice(bytes);
    store.append(run.id, bytes)
}

fn spawn_reader(pipe: impl Read + Send + 'static, tx: Sender<Vec<u8>>, wake: Arc<WakeSlot>) {
    let mut pipe = pipe;
    thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match pipe.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                    wake.call();
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    });
}

fn new_terminal() -> Result<Vt, Error> {
    Terminal::new(TerminalOptions {
        cols: 80,
        rows: 24,
        max_scrollback: 1000,
    })
    .map_err(|_| failure("cannot open a terminal"))
}

fn snapshot(terminal: &Vt) -> Result<Screen, Error> {
    let cols = terminal
        .cols()
        .map_err(|_| failure("cannot read the terminal"))?;
    let rows = terminal
        .rows()
        .map_err(|_| failure("cannot read the terminal"))?;
    let default_fg = terminal.default_fg_color().ok().flatten().map(rgb_from);
    let palette = terminal.color_palette().ok();
    let mut cells = Vec::with_capacity(usize::from(cols) * usize::from(rows));
    for y in 0..rows {
        for x in 0..cols {
            cells.push(read_cell_with(terminal, palette.as_ref(), x, u32::from(y)));
        }
    }
    Ok(Screen {
        cols,
        rows,
        default_fg,
        cells,
    })
}

fn read_cell(terminal: &Vt, x: u16, y: u32) -> Option<ScreenCell> {
    let palette = terminal.color_palette().ok();
    Some(read_cell_with(terminal, palette.as_ref(), x, y))
}

fn read_cell_with(terminal: &Vt, palette: Option<&Palette>, x: u16, y: u32) -> ScreenCell {
    let Ok(grid) = terminal.grid_ref(Point::Viewport(PointCoordinate { x, y })) else {
        return ScreenCell {
            text: " ".to_string(),
            color: None,
        };
    };
    let mut buf = ['\0'; 16];
    let n = grid.graphemes(&mut buf).unwrap_or(0);
    let text = if n == 0 {
        " ".to_string()
    } else {
        buf[..n].iter().collect()
    };
    let color = grid.style().ok().and_then(|style| match style.fg_color {
        StyleColor::None => None,
        StyleColor::Rgb(rgb) => Some(rgb_from(rgb)),
        StyleColor::Palette(index) => palette.map(|palette| rgb_from(palette.get(index))),
    });
    ScreenCell { text, color }
}

fn is_palette(terminal: &Vt, x: u16, y: u32, expected: PaletteIndex) -> bool {
    let Ok(grid) = terminal.grid_ref(Point::Viewport(PointCoordinate { x, y })) else {
        return false;
    };
    let Ok(style) = grid.style() else {
        return false;
    };
    match style.fg_color {
        StyleColor::Palette(index) => index == expected,
        StyleColor::Rgb(rgb) => terminal
            .color_palette()
            .ok()
            .is_some_and(|palette| palette.get(expected) == rgb),
        StyleColor::None => false,
    }
}

fn rgb_from(color: RgbColor) -> Rgb {
    Rgb {
        r: color.r,
        g: color.g,
        b: color.b,
    }
}

fn wait_status(status: ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return 128 + signal;
        }
    }
    1
}

fn failure(message: &str) -> Error {
    Error {
        code: 1,
        message: message.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> (tempfile::TempDir, RunSession) {
        let dir = tempfile::tempdir().unwrap();
        let session = RunSession::at(dir.path().join("runs.db")).unwrap();
        (dir, session)
    }

    #[test]
    fn feeding_an_escape_sequence_keeps_the_log_and_a_green_cell() {
        let (_dir, mut session) = session();
        let id = session.begin("paint", "/proj").unwrap();
        let bytes = b"\x1b[32mhi\x1b[0m";
        session.write(id, bytes).unwrap();
        assert_eq!(session.log(id), Some(bytes.as_slice()));
        assert_eq!(session.cell_text(id, 0, 0).as_deref(), Some("h"));
        assert!(session.cell_is_green(id, 0, 0));
        assert_eq!(session.cell_text(id, 1, 0).as_deref(), Some("i"));
        assert!(session.cell_is_green(id, 1, 0));
    }

    #[test]
    fn a_second_run_has_its_own_terminal() {
        let (_dir, mut session) = session();
        let first = session.begin("one", "/a").unwrap();
        let second = session.begin("two", "/b").unwrap();
        assert_ne!(first, second);
        session.write(second, b"Z").unwrap();
        session.write(first, b"\x1b[32mhi\x1b[0m").unwrap();
        assert_eq!(session.cell_text(second, 0, 0).as_deref(), Some("Z"));
        assert!(!session.cell_is_green(second, 0, 0));
        assert_eq!(session.log(second), Some(b"Z".as_slice()));
        assert!(session.cell_is_green(first, 0, 0));
        assert_eq!(session.log(first), Some(b"\x1b[32mhi\x1b[0m".as_slice()));
    }
}
