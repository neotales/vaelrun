//! Task window and the output window beside it.
//!
//! The list, filter, and reorder state live in the library so tests skip the window. Output
//! is a second Rune window: it lists runs and draws the selected terminal, including color.

#![deny(unsafe_code)]

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use rune::tok::{self, type_};
use rune::{
    App, AppSpec, Color, Cx, El, ScrollSpec, TextEdit, TextStyle, Waker, WindowSpec, col, el, row,
    text, text_input,
};
use vaelrun_core::{Move, RunStore, TaskStore, icons_dir, runs_db_path};
use vaelrun_ui::{Rgb, Screen, ScreenCell, WindowState};

struct Shared {
    window: RefCell<WindowState>,
    wakers: Arc<Mutex<Vec<Waker>>>,
}

struct Model {
    shared: Rc<Shared>,
    cwd: TextEdit,
    filter: TextEdit,
    icon: TextEdit,
    seen: u64,
}

struct OutputModel {
    shared: Rc<Shared>,
    seen: u64,
}

fn placeholder() -> Model {
    let window = WindowState::open(TaskStore::at("tasks.json"), PathBuf::from("icons"))
        .expect("placeholder store");
    Model::from_shared(Rc::new(Shared::new(window)))
}

fn output_placeholder() -> OutputModel {
    let window = WindowState::open(TaskStore::at("tasks.json"), PathBuf::from("icons"))
        .expect("placeholder store");
    OutputModel::from_shared(Rc::new(Shared::new(window)))
}

impl Shared {
    fn new(window: WindowState) -> Self {
        Self {
            window: RefCell::new(window),
            wakers: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn install_wake(&self) {
        let wakers = Arc::clone(&self.wakers);
        self.window.borrow_mut().set_wake(move || {
            let Ok(wakers) = wakers.lock() else {
                return;
            };
            for waker in wakers.iter() {
                waker();
            }
        });
    }

    fn push_waker(&self, waker: Waker) {
        self.wakers
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .push(waker);
    }
}

impl Model {
    fn from_shared(shared: Rc<Shared>) -> Self {
        shared.install_wake();
        let (cwd, filter) = {
            let window = shared.window.borrow();
            (window.cwd().to_string(), window.filter().to_string())
        };
        Self {
            cwd: TextEdit::new(cwd),
            filter: TextEdit::new(filter),
            icon: TextEdit::new(""),
            seen: 0,
            shared,
        }
    }

    fn note(&self, result: Result<(), vaelrun_core::Error>) {
        self.shared.window.borrow_mut().set_status(match result {
            Ok(()) => String::new(),
            Err(err) => err.to_string(),
        });
    }
}

impl OutputModel {
    fn from_shared(shared: Rc<Shared>) -> Self {
        shared.install_wake();
        Self { shared, seen: 0 }
    }
}

fn changed(seen: &mut u64, generation: u64) -> bool {
    let next = *seen != generation;
    *seen = generation;
    next
}

fn task_poll(model: &mut Model, _time: f64, _tx: &mut rune::Tx) -> bool {
    let _ = model.shared.window.borrow_mut().pump();
    let generation = model.shared.window.borrow().generation();
    changed(&mut model.seen, generation)
}

fn output_poll(model: &mut OutputModel, _time: f64, _tx: &mut rune::Tx) -> bool {
    let _ = model.shared.window.borrow_mut().pump();
    let generation = model.shared.window.borrow().generation();
    changed(&mut model.seen, generation)
}

fn task_setup(model: &mut Model, waker: Waker) {
    model.shared.push_waker(waker);
}

fn output_setup(model: &mut OutputModel, waker: Waker) {
    model.shared.push_waker(waker);
}

fn view(s: &Model, cx: &mut Cx<Model>) -> El {
    let dark = cx.system_dark();
    let theme = tok::theme(dark);
    let field = TextStyle::new(14.0, 400.0);
    let window = s.shared.window.borrow();
    col()
        .key("window")
        .w_full()
        .h_full()
        .fill(theme.bg)
        .padding(16.0)
        .gap(8.0)
        .child(text("vaelrun").font(type_::TITLE).color(theme.text))
        .child(labeled_field(
            "cwd",
            "Working directory",
            &s.cwd,
            field,
            theme.text_secondary,
            |model| &mut model.cwd,
            |model| {
                let next = model.cwd.text.clone();
                let result = model.shared.window.borrow_mut().set_cwd(next);
                model.note(result);
            },
        ))
        .child(labeled_field(
            "filter",
            "Filter",
            &s.filter,
            field,
            theme.text_secondary,
            |model| &mut model.filter,
            |model| {
                let next = model.filter.text.clone();
                model.shared.window.borrow_mut().set_filter(next);
            },
        ))
        .child(task_list(
            &window,
            theme.text,
            theme.text_secondary,
            theme.hover,
        ))
        .child(detail(&window, theme.text, theme.text_secondary))
        .child(actions(&s.icon, theme.text))
        .child(status_line(window.status(), theme.text_secondary))
}

fn labeled_field(
    key: &'static str,
    placeholder: &'static str,
    edit: &TextEdit,
    style: TextStyle,
    placeholder_color: Color,
    access: impl for<'a> Fn(&'a mut Model) -> &'a mut TextEdit + 'static,
    change: impl Fn(&mut Model) + 'static,
) -> El {
    text_input(edit, style)
        .key(key)
        .w_full()
        .single_line()
        .placeholder(placeholder, placeholder_color)
        .on_edit(access)
        .on_input_change(move |model, _| change(model))
}

fn task_list(window: &WindowState, text_color: Color, muted: Color, hover: Color) -> El {
    let mut list = col().key("tasks").gap(4.0).min_h(80.0);
    for task in window.visible() {
        let name = task.name.clone();
        let key_name = name.clone();
        let mut label = task.name.clone();
        if let Some(description) = &task.description {
            label.push_str(" — ");
            label.push_str(description);
        }
        if let Some(shortcut) = &task.shortcut {
            label.push(' ');
            label.push_str(shortcut);
        }
        let selected = window.selected().is_some_and(|item| item.name == task.name);
        list = list.child(
            el().key(format!("task-{key_name}"))
                .role("button")
                .label(label.clone())
                .w_full()
                .padding(6.0)
                .hover(hover)
                .on_press(move |model: &mut Model| {
                    model.shared.window.borrow_mut().select_name(&name);
                })
                .child(text(label).font(type_::BODY).color(if selected {
                    text_color
                } else {
                    muted
                })),
        );
    }
    list
}

fn detail(window: &WindowState, text_color: Color, muted: Color) -> El {
    let Some(task) = window.selected() else {
        return text("Select a task").font(type_::BODY).color(muted);
    };
    let mut body = col().key("detail").gap(4.0).child(
        text(task.command.clone())
            .key("command")
            .font(type_::BODY)
            .color(text_color),
    );
    body = body.child(text("Env files").font(type_::LABEL).color(muted));
    for (index, path) in task.env_files.iter().enumerate() {
        body = body.child(env_row(
            format!("file-{index}"),
            path.display().to_string(),
            text_color,
            move |model| {
                let result = model.shared.window.borrow_mut().move_file(index, Move::Up);
                model.note(result);
            },
            move |model| {
                let result = model
                    .shared
                    .window
                    .borrow_mut()
                    .move_file(index, Move::Down);
                model.note(result);
            },
        ));
    }
    body = body.child(text("Env variables").font(type_::LABEL).color(muted));
    for (index, (key, value)) in task.env.iter().enumerate() {
        body = body.child(env_row(
            format!("var-{index}"),
            format!("{key}={value}"),
            text_color,
            move |model| {
                let result = model.shared.window.borrow_mut().move_var(index, Move::Up);
                model.note(result);
            },
            move |model| {
                let result = model.shared.window.borrow_mut().move_var(index, Move::Down);
                model.note(result);
            },
        ));
    }
    body
}

fn env_row(
    key: String,
    label: String,
    text_color: Color,
    up: impl Fn(&mut Model) + 'static,
    down: impl Fn(&mut Model) + 'static,
) -> El {
    let up_key = format!("{key}-up");
    let down_key = format!("{key}-down");
    row()
        .key(key)
        .gap(8.0)
        .center_y()
        .child(text(label).font(type_::BODY).color(text_color))
        .child(button(up_key, "Up", text_color, up))
        .child(button(down_key, "Down", text_color, down))
}

fn actions(icon: &TextEdit, text_color: Color) -> El {
    row()
        .key("actions")
        .gap(8.0)
        .child(button("add-icon".into(), "Add icon", text_color, |model| {
            let path = model.icon.text.clone();
            let result = model
                .shared
                .window
                .borrow_mut()
                .add_icon_file(std::path::Path::new(&path))
                .map(|_| ());
            model.note(result);
        }))
        .child(button("run".into(), "Run", text_color, |model| {
            let result = model.shared.window.borrow_mut().run_selected().map(|_| ());
            model.note(result);
        }))
        .child(
            text_input(icon, TextStyle::new(14.0, 400.0))
                .key("icon-path")
                .w(220.0)
                .single_line()
                .placeholder("Icon file", text_color)
                .on_edit(|model: &mut Model| &mut model.icon),
        )
}

fn status_line(status: &str, muted: Color) -> El {
    text(status.to_string())
        .key("status")
        .font(type_::LABEL)
        .color(muted)
}

fn output_view(s: &OutputModel, cx: &mut Cx<OutputModel>) -> El {
    let dark = cx.system_dark();
    let theme = tok::theme(dark);
    let window = s.shared.window.borrow();
    let runs = window.run_list().unwrap_or_default();
    let selected = window.selected_run();
    let screen = window.selected_screen().ok().flatten();
    col()
        .key("output-window")
        .w_full()
        .h_full()
        .fill(theme.bg)
        .padding(16.0)
        .gap(8.0)
        .child(text("Output").font(type_::TITLE).color(theme.text))
        .child(run_list(
            &runs,
            selected,
            theme.text,
            theme.text_secondary,
            theme.hover,
        ))
        .child(terminal_grid(
            screen.as_ref(),
            theme.text,
            theme.text_secondary,
        ))
}

fn run_list(
    runs: &[vaelrun_core::RunSummary],
    selected: Option<i64>,
    text_color: Color,
    muted: Color,
    hover: Color,
) -> El {
    let mut list = col().key("runs").gap(4.0);
    if runs.is_empty() {
        list = list.child(text("No runs").font(type_::BODY).color(muted));
    }
    for run in runs {
        let id = run.id;
        let label = run_label(run);
        let on = selected == Some(id);
        list = list.child(
            el().key(format!("run-{id}"))
                .role("button")
                .label(label.clone())
                .w_full()
                .padding(6.0)
                .hover(hover)
                .on_press(move |model: &mut OutputModel| {
                    let _ = model.shared.window.borrow_mut().select_run(id);
                })
                .child(
                    text(label)
                        .font(type_::BODY)
                        .color(if on { text_color } else { muted }),
                ),
        );
    }
    list
}

fn run_label(run: &vaelrun_core::RunSummary) -> String {
    if run.finished.is_none() {
        format!("{} running", run.task)
    } else if let Some(code) = run.exit_code {
        format!("{} exit {code}", run.task)
    } else {
        format!("{} finished", run.task)
    }
}

fn terminal_grid(screen: Option<&Screen>, text_color: Color, muted: Color) -> El {
    let Some(screen) = screen else {
        return col()
            .key("grid")
            .grow(1.0)
            .min_h(0.0)
            .child(text("Select a run").font(type_::BODY).color(muted));
    };
    let mono = type_::BODY.mono();
    let mut rows = col().key("grid-rows").gap(0.0);
    let width = usize::from(screen.cols);
    for y in 0..usize::from(screen.rows) {
        let start = y * width;
        let end = start + width;
        rows = rows.child(terminal_row(
            y,
            &screen.cells[start..end],
            screen.default_fg,
            text_color,
            mono,
        ));
    }
    col()
        .key("grid")
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .child(rows)
}

fn terminal_row(
    y: usize,
    cells: &[ScreenCell],
    default_fg: Option<Rgb>,
    fallback: Color,
    mono: TextStyle,
) -> El {
    let mut line = row().key(format!("row-{y}")).gap(0.0);
    let mut span = String::new();
    let mut color = fallback;
    let mut span_at = 0usize;
    for (x, cell) in cells.iter().enumerate() {
        let next = cell_color(cell, default_fg, fallback);
        if span.is_empty() {
            color = next;
            span_at = x;
        } else if next != color {
            line = line.child(
                text(std::mem::take(&mut span))
                    .key(format!("span-{y}-{span_at}"))
                    .font(mono)
                    .color(color),
            );
            color = next;
            span_at = x;
        }
        span.push_str(&cell.text);
    }
    if !span.is_empty() {
        line = line.child(
            text(span)
                .key(format!("span-{y}-{span_at}"))
                .font(mono)
                .color(color),
        );
    }
    line
}

fn cell_color(cell: &ScreenCell, default_fg: Option<Rgb>, fallback: Color) -> Color {
    match cell.color.or(default_fg) {
        Some(rgb) => srgb_u8(rgb.r, rgb.g, rgb.b),
        None => fallback,
    }
}

fn srgb_u8(r: u8, g: u8, b: u8) -> Color {
    fn decode(channel: u8) -> f32 {
        let value = f32::from(channel) / 255.0;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    }
    Color {
        r: decode(r),
        g: decode(g),
        b: decode(b),
        a: 1.0,
    }
}

fn button(
    key: String,
    label: &'static str,
    text_color: Color,
    action: impl Fn(&mut Model) + 'static,
) -> El {
    el().key(key)
        .role("button")
        .label(label)
        .padding(6.0)
        .on_press(action)
        .child(text(label).font(type_::LABEL).color(text_color))
}

fn main() {
    let store = match TaskStore::global() {
        Ok(store) => store,
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(err.code);
        }
    };
    let icons = icons_dir().unwrap_or_else(|| PathBuf::from(".vaelrun-icons"));
    let runs = match runs_db_path() {
        Some(path) => match RunStore::at(path) {
            Ok(store) => store,
            Err(err) => {
                eprintln!("{err}");
                std::process::exit(err.code);
            }
        },
        None => match RunStore::memory() {
            Ok(store) => store,
            Err(err) => {
                eprintln!("{err}");
                std::process::exit(err.code);
            }
        },
    };
    let window = match WindowState::with_runs(store, icons, runs) {
        Ok(window) => window,
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(err.code);
        }
    };
    let shared = Rc::new(Shared::new(window));
    let task_shared = Rc::clone(&shared);
    let output_shared = Rc::clone(&shared);
    let task_spec = AppSpec {
        poll: Some(task_poll),
        setup: Some(task_setup),
        ..AppSpec::new("vaelrun", (720.0, 560.0), placeholder, view)
    };
    let output_spec = AppSpec {
        poll: Some(output_poll),
        setup: Some(output_setup),
        ..AppSpec::new("Output", (720.0, 480.0), output_placeholder, output_view)
    };
    let mut app = App::new(task_spec).init(move || Model::from_shared(task_shared));
    let output = App::new(output_spec).init(move || OutputModel::from_shared(output_shared));
    app.window(WindowSpec::from_app("output", output));
    app.run();
}
