use sharpcut_app::{AppState, MainWindow, MergeState, RemuxState, TranscodeState};
use slint::platform::{Key, WindowEvent};
use slint::{ComponentHandle, PhysicalSize, SharedString};

const STOPS: usize = 40;

fn press(win: &MainWindow, text: impl Into<SharedString>) {
    let text = text.into();
    win.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    win.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
}

fn window() -> MainWindow {
    i_slint_backend_testing::init_no_event_loop();
    let win = MainWindow::new().unwrap();
    win.window().set_size(PhysicalSize::new(1100, 800));
    win.show().unwrap();
    win.global::<AppState>().set_media_open(true);
    win
}

fn tick() {
    slint::platform::update_timers_and_animations();
}

/// Tab stops needed to reach the "Write log" checkbox, found by pressing Space after each.
fn reaches_write_log(
    win: &MainWindow,
    open: impl Fn(&MainWindow),
    reset: impl Fn(&MainWindow),
    toggled: impl Fn(&MainWindow) -> bool,
) -> Option<usize> {
    for stops in 1..=STOPS {
        open(win);
        tick();
        for _ in 0..stops {
            press(win, Key::Tab);
            tick();
        }
        press(win, " ");
        tick();
        let hit = toggled(win);
        reset(win);
        tick();
        if hit {
            return Some(stops);
        }
    }
    None
}

#[test]
fn tab_reaches_write_log_in_remux() {
    let win = window();
    let found = reaches_write_log(
        &win,
        |w| {
            w.global::<RemuxState>().set_write_log(false);
            w.global::<RemuxState>().set_shown(true);
            w.global::<AppState>().set_tool_dialog_open(true);
        },
        |w| {
            w.global::<RemuxState>().set_shown(false);
            w.global::<AppState>().set_tool_dialog_open(false);
        },
        |w| w.global::<RemuxState>().get_write_log(),
    );
    assert!(found.is_some(), "Tab never reaches Write log in Remux");
}

#[test]
fn tab_reaches_write_log_in_export() {
    let win = window();
    let found = reaches_write_log(
        &win,
        |w| {
            w.global::<AppState>().set_export_write_log(false);
            w.global::<AppState>().set_export_open(true);
        },
        |w| w.global::<AppState>().set_export_open(false),
        |w| w.global::<AppState>().get_export_write_log(),
    );
    assert!(found.is_some(), "Tab never reaches Write log in Export");
}

#[test]
fn tab_reaches_write_log_in_merge_and_transcode() {
    let win = window();
    let merge = reaches_write_log(
        &win,
        |w| {
            w.global::<MergeState>().set_write_log(false);
            w.global::<MergeState>().set_shown(true);
            w.global::<AppState>().set_tool_dialog_open(true);
        },
        |w| {
            w.global::<MergeState>().set_shown(false);
            w.global::<AppState>().set_tool_dialog_open(false);
        },
        |w| w.global::<MergeState>().get_write_log(),
    );
    assert!(merge.is_some(), "Merge");
    let transcode = reaches_write_log(
        &win,
        |w| {
            w.global::<TranscodeState>().set_write_log(false);
            w.global::<TranscodeState>().set_shown(true);
            w.global::<AppState>().set_tool_dialog_open(true);
        },
        |w| {
            w.global::<TranscodeState>().set_shown(false);
            w.global::<AppState>().set_tool_dialog_open(false);
        },
        |w| w.global::<TranscodeState>().get_write_log(),
    );
    assert!(transcode.is_some(), "Transcode");
}

fn counted(
    win: &MainWindow,
) -> (
    std::rc::Rc<std::cell::Cell<u32>>,
    std::rc::Rc<std::cell::Cell<u32>>,
) {
    use std::cell::Cell;
    use std::rc::Rc;
    let closed = Rc::new(Cell::new(0));
    let started = Rc::new(Cell::new(0));
    let (c, w) = (closed.clone(), win.as_weak());
    win.global::<RemuxState>().on_close(move || {
        c.set(c.get() + 1);
        let win = w.unwrap();
        win.global::<RemuxState>().set_shown(false);
        win.global::<AppState>().set_tool_dialog_open(false);
    });
    let s = started.clone();
    win.global::<RemuxState>()
        .on_start(move || s.set(s.get() + 1));
    let (c, w) = (closed.clone(), win.as_weak());
    win.global::<TranscodeState>().on_close(move || {
        c.set(c.get() + 1);
        let win = w.unwrap();
        win.global::<TranscodeState>().set_shown(false);
        win.global::<AppState>().set_tool_dialog_open(false);
    });
    let s = started.clone();
    win.global::<TranscodeState>()
        .on_start(move || s.set(s.get() + 1));
    (closed, started)
}

fn keep_running(win: &MainWindow) {
    use sharpcut_app::JobsState;
    win.global::<JobsState>().set_quit_confirm(true);
    tick();
    win.global::<JobsState>().set_quit_confirm(false);
    tick();
}

#[test]
fn escape_and_enter_work_in_the_dialog_after_keep_running() {
    let win = window();
    let (closed, started) = counted(&win);
    win.global::<RemuxState>().set_can_start(true);
    win.global::<TranscodeState>().set_ready(true);
    for (name, open) in [
        (
            "remux",
            (|w: &MainWindow| w.global::<RemuxState>().set_shown(true)) as fn(&MainWindow),
        ),
        ("transcode", |w| {
            w.global::<TranscodeState>().set_shown(true)
        }),
    ] {
        for key in [Key::Escape, Key::Return] {
            open(&win);
            win.global::<AppState>().set_tool_dialog_open(true);
            tick();
            keep_running(&win);
            press(&win, key);
            tick();
            let (c, s) = (closed.replace(0), started.replace(0));
            assert!(c + s > 0, "{name}: {key:?} did nothing after Keep running");
            win.global::<RemuxState>().set_shown(false);
            win.global::<TranscodeState>().set_shown(false);
            win.global::<AppState>().set_tool_dialog_open(false);
            tick();
        }
    }
}
