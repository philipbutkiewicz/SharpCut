use std::cell::{Cell, RefCell};
use std::rc::Rc;

use sharpcut_app::{
    AppState, ChaptersState, DetectState, DisposalState, JobsState, MainWindow, MergeState,
    SplitState, TranscodeState, TransformState, WorkingFolderState,
};
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, PhysicalSize, SharedString};

#[derive(Clone, Default)]
struct Hooks {
    cancel: Rc<Cell<u32>>,
    accept: Rc<Cell<u32>>,
    text: Rc<RefCell<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Enter {
    Accept,
    Cancel,
    Nothing,
}

struct Dialog {
    name: &'static str,
    open: fn(&MainWindow),
    is_open: fn(&MainWindow) -> bool,
    reset: fn(&MainWindow),
    watch: fn(&MainWindow, &Hooks),
    enter: Enter,
    esc: bool,
    typed: Option<fn(&MainWindow, &Hooks) -> String>,
}

fn press(win: &MainWindow, text: impl Into<SharedString>) {
    let text = text.into();
    win.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    win.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
}

fn click(win: &MainWindow, x: f32, y: f32) {
    let position = LogicalPosition::new(x, y);
    let button = PointerEventButton::Left;
    win.window()
        .dispatch_event(WindowEvent::PointerMoved { position });
    win.window()
        .dispatch_event(WindowEvent::PointerPressed { position, button });
    win.window()
        .dispatch_event(WindowEvent::PointerReleased { position, button });
}

fn tick() {
    slint::platform::update_timers_and_animations();
}

fn window() -> MainWindow {
    i_slint_backend_testing::init_no_event_loop();
    let win = MainWindow::new().unwrap();
    win.window().set_size(PhysicalSize::new(1100, 800));
    win.show().unwrap();
    let s = win.global::<AppState>();
    s.set_media_open(true);
    s.set_export_can_start(true);
    win.global::<DetectState>().set_can_start(true);
    win.global::<MergeState>().set_can_start(true);
    win.global::<TranscodeState>().set_ready(true);
    win.global::<TransformState>().set_can_start(true);
    win.global::<ChaptersState>().set_ready(true);
    win.global::<WorkingFolderState>().set_can_apply(true);
    win
}

fn tools(win: &MainWindow, on: bool) {
    win.global::<AppState>().set_tool_dialog_open(on);
}

macro_rules! hook {
    ($win:expr, $global:ty, $on:ident, $field:ident, $h:expr) => {{
        let c = $h.$field.clone();
        $win.global::<$global>().$on(move || c.set(c.get() + 1));
    }};
}

fn watch_app(
    win: &MainWindow,
    h: &Hooks,
    cancel: impl Fn(&AppState, Box<dyn Fn() + 'static>),
    accept: impl Fn(&AppState, Box<dyn Fn() + 'static>),
) {
    let s = win.global::<AppState>();
    let c = h.cancel.clone();
    cancel(&s, Box::new(move || c.set(c.get() + 1)));
    let a = h.accept.clone();
    accept(&s, Box::new(move || a.set(a.get() + 1)));
}

fn dialogs() -> Vec<Dialog> {
    let mut all = vec![
        Dialog {
            name: "url",
            open: |w| w.global::<AppState>().set_url_dialog_open(true),
            is_open: |w| w.global::<AppState>().get_url_dialog_open(),
            reset: |w| w.global::<AppState>().set_url_dialog_open(false),
            watch: |w, h| {
                watch_app(
                    w,
                    h,
                    |s, f| s.on_url_cancel(f),
                    |s, f| s.on_url_submit(move |_| f()),
                )
            },
            enter: Enter::Accept,
            esc: true,
            typed: Some(|w, _| w.global::<AppState>().get_url_text().to_string()),
        },
        Dialog {
            name: "prompt",
            open: |w| w.global::<AppState>().set_prompt_visible(true),
            is_open: |w| w.global::<AppState>().get_prompt_visible(),
            reset: |w| w.global::<AppState>().set_prompt_visible(false),
            watch: |w, h| {
                watch_app(
                    w,
                    h,
                    |s, f| s.on_prompt_cancel(f),
                    |s, f| s.on_prompt_choose(move |_| f()),
                )
            },
            enter: Enter::Accept,
            esc: true,
            typed: None,
        },
        Dialog {
            name: "notices",
            open: |w| w.global::<AppState>().set_notices_visible(true),
            is_open: |w| w.global::<AppState>().get_notices_visible(),
            reset: |w| w.global::<AppState>().set_notices_visible(false),
            watch: |w, h| hook!(w, AppState, on_notices_close, cancel, h),
            enter: Enter::Cancel,
            esc: true,
            typed: None,
        },
        Dialog {
            name: "discard",
            open: |w| w.global::<AppState>().set_discard_question(true),
            is_open: |w| w.global::<AppState>().get_discard_question(),
            reset: |w| w.global::<AppState>().set_discard_question(false),
            watch: |_, _| {},
            enter: Enter::Nothing,
            esc: true,
            typed: None,
        },
        Dialog {
            name: "unsaved",
            open: |w| w.global::<AppState>().set_save_question(true),
            is_open: |w| w.global::<AppState>().get_save_question(),
            reset: |w| w.global::<AppState>().set_save_question(false),
            watch: |w, h| {
                let (c, a) = (h.cancel.clone(), h.accept.clone());
                w.global::<AppState>().on_save_answer(move |v| match v {
                    0 => c.set(c.get() + 1),
                    1 => a.set(a.get() + 1),
                    _ => {}
                });
            },
            enter: Enter::Accept,
            esc: true,
            typed: None,
        },
        Dialog {
            name: "relink",
            open: |w| w.global::<AppState>().set_relink_question(2),
            is_open: |w| w.global::<AppState>().get_relink_question() > 0,
            reset: |w| w.global::<AppState>().set_relink_question(0),
            watch: |w, h| {
                let (c, a) = (h.cancel.clone(), h.accept.clone());
                w.global::<AppState>().on_relink_answer(move |yes| {
                    let n = if yes { &a } else { &c };
                    n.set(n.get() + 1);
                });
            },
            enter: Enter::Accept,
            esc: true,
            typed: None,
        },
        Dialog {
            name: "quit",
            open: |w| {
                w.global::<JobsState>().set_quit_confirm(true);
                tools(w, true);
            },
            is_open: |w| w.global::<JobsState>().get_quit_confirm(),
            reset: |w| {
                w.global::<JobsState>().set_quit_confirm(false);
                tools(w, false);
            },
            watch: |w, h| {
                hook!(w, JobsState, on_quit_dismissed, cancel, h);
                hook!(w, JobsState, on_quit_confirmed, accept, h);
            },
            enter: Enter::Accept,
            esc: true,
            typed: None,
        },
        Dialog {
            name: "delete sources",
            open: |w| {
                w.global::<DisposalState>().set_asking(true);
                w.global::<AppState>().set_disposal_open(true);
            },
            is_open: |w| w.global::<DisposalState>().get_asking(),
            reset: |w| {
                w.global::<DisposalState>().set_asking(false);
                w.global::<AppState>().set_disposal_open(false);
            },
            watch: |w, h| {
                let (c, a) = (h.cancel.clone(), h.accept.clone());
                w.global::<DisposalState>().on_answered(move |yes| {
                    let n = if yes { &a } else { &c };
                    n.set(n.get() + 1);
                });
            },
            enter: Enter::Nothing,
            esc: true,
            typed: None,
        },
        Dialog {
            name: "source report",
            open: |w| {
                w.global::<DisposalState>().set_reporting(true);
                w.global::<AppState>().set_disposal_open(true);
            },
            is_open: |w| w.global::<DisposalState>().get_reporting(),
            reset: |w| {
                w.global::<DisposalState>().set_reporting(false);
                w.global::<AppState>().set_disposal_open(false);
            },
            watch: |w, h| hook!(w, DisposalState, on_result_closed, cancel, h),
            enter: Enter::Cancel,
            esc: true,
            typed: None,
        },
        Dialog {
            name: "working folder",
            open: |w| {
                w.global::<WorkingFolderState>().set_shown(true);
                tools(w, true);
            },
            is_open: |w| w.global::<WorkingFolderState>().get_shown(),
            reset: |w| {
                w.global::<WorkingFolderState>().set_shown(false);
                tools(w, false);
            },
            watch: |w, h| {
                hook!(w, WorkingFolderState, on_close, cancel, h);
                hook!(w, WorkingFolderState, on_apply, accept, h);
            },
            enter: Enter::Accept,
            esc: true,
            typed: None,
        },
        Dialog {
            name: "detect",
            open: |w| {
                w.global::<DetectState>().set_shown(true);
                tools(w, true);
            },
            is_open: |w| w.global::<DetectState>().get_shown(),
            reset: |w| {
                w.global::<DetectState>().set_shown(false);
                tools(w, false);
            },
            watch: |w, h| {
                hook!(w, DetectState, on_close, cancel, h);
                hook!(w, DetectState, on_start, accept, h);
            },
            enter: Enter::Accept,
            esc: true,
            typed: None,
        },
        Dialog {
            name: "chapters",
            open: |w| {
                w.global::<ChaptersState>().set_shown(true);
                tools(w, true);
            },
            is_open: |w| w.global::<ChaptersState>().get_shown(),
            reset: |w| {
                w.global::<ChaptersState>().set_shown(false);
                tools(w, false);
            },
            watch: |w, h| {
                hook!(w, ChaptersState, on_close, cancel, h);
                hook!(w, ChaptersState, on_save, accept, h);
            },
            enter: Enter::Accept,
            esc: true,
            typed: None,
        },
        Dialog {
            name: "merge",
            open: |w| {
                w.global::<MergeState>().set_shown(true);
                tools(w, true);
            },
            is_open: |w| w.global::<MergeState>().get_shown(),
            reset: |w| {
                w.global::<MergeState>().set_shown(false);
                tools(w, false);
            },
            watch: |w, h| {
                hook!(w, MergeState, on_close, cancel, h);
                hook!(w, MergeState, on_start, accept, h);
            },
            enter: Enter::Accept,
            esc: true,
            typed: None,
        },
        Dialog {
            name: "split",
            open: |w| {
                w.global::<SplitState>().set_can_start(true);
                w.global::<SplitState>().set_shown(true);
                tools(w, true);
            },
            is_open: |w| w.global::<SplitState>().get_shown(),
            reset: |w| {
                w.global::<SplitState>().set_shown(false);
                tools(w, false);
            },
            watch: |w, h| {
                hook!(w, SplitState, on_close, cancel, h);
                hook!(w, SplitState, on_start, accept, h);
            },
            enter: Enter::Accept,
            esc: true,
            typed: None,
        },
        Dialog {
            name: "transcode",
            open: |w| {
                w.global::<TranscodeState>().set_shown(true);
                tools(w, true);
            },
            is_open: |w| w.global::<TranscodeState>().get_shown(),
            reset: |w| {
                w.global::<TranscodeState>().set_shown(false);
                tools(w, false);
            },
            watch: |w, h| {
                hook!(w, TranscodeState, on_close, cancel, h);
                hook!(w, TranscodeState, on_start, accept, h);
            },
            enter: Enter::Accept,
            esc: true,
            typed: None,
        },
        Dialog {
            name: "rotate",
            open: |w| {
                w.global::<TransformState>().set_shown(true);
                tools(w, true);
            },
            is_open: |w| w.global::<TransformState>().get_shown(),
            reset: |w| {
                w.global::<TransformState>().set_shown(false);
                tools(w, false);
            },
            watch: |w, h| {
                hook!(w, TransformState, on_close, cancel, h);
                hook!(w, TransformState, on_start, accept, h);
            },
            enter: Enter::Accept,
            esc: true,
            typed: None,
        },
        Dialog {
            name: "settings",
            open: |w| w.global::<AppState>().set_settings_open(true),
            is_open: |w| w.global::<AppState>().get_settings_open(),
            reset: |w| w.global::<AppState>().set_settings_open(false),
            watch: |w, h| {
                hook!(w, AppState, on_settings_cancel, cancel, h);
                hook!(w, AppState, on_settings_ok, accept, h);
            },
            enter: Enter::Accept,
            esc: true,
            typed: None,
        },
        Dialog {
            name: "export progress running",
            open: |w| w.global::<AppState>().set_export_progress_open(true),
            is_open: |w| w.global::<AppState>().get_export_progress_open(),
            reset: |w| w.global::<AppState>().set_export_progress_open(false),
            watch: |w, h| hook!(w, AppState, on_export_progress_close, cancel, h),
            enter: Enter::Nothing,
            esc: true,
            typed: None,
        },
        Dialog {
            name: "export progress cancelling",
            open: |w| {
                w.global::<AppState>().set_export_cancelling(true);
                w.global::<AppState>().set_export_progress_open(true);
            },
            is_open: |w| w.global::<AppState>().get_export_progress_open(),
            reset: |w| {
                w.global::<AppState>().set_export_progress_open(false);
                w.global::<AppState>().set_export_cancelling(false);
            },
            watch: |w, h| hook!(w, AppState, on_export_progress_close, cancel, h),
            enter: Enter::Nothing,
            esc: false,
            typed: None,
        },
        Dialog {
            name: "export progress done",
            open: |w| {
                w.global::<AppState>().set_export_done(true);
                w.global::<AppState>().set_export_progress_open(true);
            },
            is_open: |w| w.global::<AppState>().get_export_progress_open(),
            reset: |w| {
                w.global::<AppState>().set_export_progress_open(false);
                w.global::<AppState>().set_export_done(false);
            },
            watch: |w, h| hook!(w, AppState, on_export_progress_close, cancel, h),
            enter: Enter::Cancel,
            esc: true,
            typed: None,
        },
    ];
    all.push(segment("rename", 1, Enter::Accept));
    all.push(segment("typed time", 4, Enter::Accept));
    all.push(info("shortcuts", 1, Enter::Cancel));
    all.push(info("about", 2, Enter::Cancel));
    all.push(info("update", 3, Enter::Accept));
    all.push(info("licenses", 4, Enter::Cancel));
    all
}

fn segment(name: &'static str, v: i32, enter: Enter) -> Dialog {
    macro_rules! seg {
        ($v:literal) => {
            Dialog {
                name,
                open: |w| w.global::<AppState>().set_segment_dialog($v),
                is_open: |w| w.global::<AppState>().get_segment_dialog() != 0,
                reset: |w| w.global::<AppState>().set_segment_dialog(0),
                watch: |w, h| {
                    let (a, t) = (h.accept.clone(), h.text.clone());
                    w.global::<AppState>().on_submit_segment_dialog(move |s| {
                        a.set(a.get() + 1);
                        *t.borrow_mut() = s.to_string();
                        false
                    });
                },
                enter,
                esc: true,
                typed: Some(|_, h| h.text.borrow().clone()),
            }
        };
    }
    if v == 1 { seg!(1) } else { seg!(4) }
}

fn info(name: &'static str, v: i32, enter: Enter) -> Dialog {
    macro_rules! inf {
        ($v:literal) => {
            Dialog {
                name,
                open: |w| w.global::<AppState>().set_info_dialog($v),
                is_open: |w| w.global::<AppState>().get_info_dialog() != 0,
                reset: |w| w.global::<AppState>().set_info_dialog(0),
                watch: |w, h| hook!(w, AppState, on_open_download_page, accept, h),
                enter,
                esc: true,
                typed: None,
            }
        };
    }
    match v {
        1 => inf!(1),
        2 => inf!(2),
        3 => inf!(3),
        _ => inf!(4),
    }
}

fn fired(d: &Dialog, win: &MainWindow, h: &Hooks, kind: Enter) -> bool {
    match kind {
        Enter::Accept => h.accept.get() > 0,
        Enter::Cancel => h.cancel.get() > 0 || !(d.is_open)(win),
        Enter::Nothing => false,
    }
}

fn reopen(d: &Dialog, win: &MainWindow) {
    (d.reset)(win);
    settle();
    (d.open)(win);
    settle();
}

// The focus a closing dialog hands back lands one tick late.
fn settle() {
    for _ in 0..6 {
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));
        tick();
    }
}

#[test]
fn escape_enter_and_backdrop_behave_the_same_everywhere() {
    let win = window();
    let mut failures = Vec::new();
    for d in dialogs() {
        let h = Hooks::default();
        (d.watch)(&win, &h);

        reopen(&d, &win);
        press(&win, Key::Escape);
        tick();
        let esc = fired(&d, &win, &h, Enter::Cancel);
        if esc != d.esc {
            failures.push(format!("{}: Esc closes {esc}, expected {}", d.name, d.esc));
        }
        (d.reset)(&win);
        settle();

        let h = Hooks::default();
        (d.watch)(&win, &h);
        reopen(&d, &win);
        press(&win, Key::Return);
        tick();
        let got = if h.accept.get() > 0 {
            Enter::Accept
        } else if h.cancel.get() > 0 || !(d.is_open)(&win) {
            Enter::Cancel
        } else {
            Enter::Nothing
        };
        if got != d.enter {
            failures.push(format!(
                "{}: Enter did {got:?}, expected {:?}",
                d.name, d.enter
            ));
        }
        (d.reset)(&win);
        settle();

        let h = Hooks::default();
        (d.watch)(&win, &h);
        reopen(&d, &win);
        for (x, y) in [(3.0, 3.0), (1097.0, 797.0), (3.0, 797.0)] {
            click(&win, x, y);
            tick();
        }
        if !(d.is_open)(&win) || h.cancel.get() > 0 || h.accept.get() > 0 {
            failures.push(format!(
                "{}: a click on the backdrop reached something",
                d.name
            ));
        }
        (d.reset)(&win);
        settle();

        if let Some(read) = d.typed {
            let h = Hooks::default();
            (d.watch)(&win, &h);
            reopen(&d, &win);
            press(&win, "x");
            press(&win, Key::Return);
            tick();
            let text = read(&win, &h);
            if text != "x" {
                failures.push(format!("{}: first keys went to {text:?}", d.name));
            }
            (d.reset)(&win);
            tick();
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn control_tab_steps_the_settings_tabs() {
    let win = window();
    let s = win.global::<AppState>();
    s.set_settings_open(true);
    settle();
    let down = |text: SharedString| {
        win.window()
            .dispatch_event(WindowEvent::KeyPressed { text });
    };
    let up = |text: SharedString| {
        win.window()
            .dispatch_event(WindowEvent::KeyReleased { text });
    };
    down(Key::Control.into());
    press(&win, Key::Tab);
    press(&win, Key::Tab);
    up(Key::Control.into());
    settle();
    assert_eq!(s.get_settings_tab(), 2);
    down(Key::Control.into());
    down(Key::Shift.into());
    press(&win, Key::Backtab);
    up(Key::Shift.into());
    up(Key::Control.into());
    settle();
    assert_eq!(s.get_settings_tab(), 1);
}
