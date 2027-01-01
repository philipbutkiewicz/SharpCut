use std::cell::Cell;
use std::rc::Rc;

use sharpcut_app::{
    AppState, ChaptersState, DetectState, DisposalState, JobsState, MainWindow, MergeState,
    RemuxState, SplitState, TranscodeState, TransformState, WorkingFolderState,
};
use slint::platform::{Key, WindowEvent};
use slint::{ComponentHandle, PhysicalSize, SharedString};

const STOPS: usize = 40;

#[derive(Clone, Default)]
struct Count(Rc<Cell<u32>>);

impl Count {
    fn hit(&self) {
        self.0.set(self.0.get() + 1);
    }
    fn take(&self) -> u32 {
        self.0.replace(0)
    }
}

struct Dialog {
    name: &'static str,
    open: fn(&MainWindow),
    is_open: fn(&MainWindow) -> bool,
    reset: fn(&MainWindow),
}

fn tools(win: &MainWindow, on: bool) {
    win.global::<AppState>().set_tool_dialog_open(on);
}

macro_rules! app_dialog {
    ($name:literal, $set:ident, $get:ident) => {
        Dialog {
            name: $name,
            open: |w| w.global::<AppState>().$set(true),
            is_open: |w| w.global::<AppState>().$get(),
            reset: |w| w.global::<AppState>().$set(false),
        }
    };
}

macro_rules! tool_dialog {
    ($name:literal, $state:ty) => {
        Dialog {
            name: $name,
            open: |w| {
                w.global::<$state>().set_shown(true);
                tools(w, true);
            },
            is_open: |w| w.global::<$state>().get_shown(),
            reset: |w| {
                w.global::<$state>().set_shown(false);
                tools(w, false);
            },
        }
    };
}

macro_rules! segment_dialog {
    ($name:literal, $set:ident, $get:ident, $v:literal) => {
        Dialog {
            name: $name,
            open: |w| w.global::<AppState>().$set($v),
            is_open: |w| w.global::<AppState>().$get() != 0,
            reset: |w| w.global::<AppState>().$set(0),
        }
    };
}

fn dialogs() -> Vec<Dialog> {
    let mut all = vec![
        app_dialog!("url", set_url_dialog_open, get_url_dialog_open),
        app_dialog!("prompt", set_prompt_visible, get_prompt_visible),
        app_dialog!("notices", set_notices_visible, get_notices_visible),
        app_dialog!("export", set_export_open, get_export_open),
        app_dialog!(
            "progress",
            set_export_progress_open,
            get_export_progress_open
        ),
        segment_dialog!("rename", set_segment_dialog, get_segment_dialog, 1),
        segment_dialog!("typed time", set_segment_dialog, get_segment_dialog, 4),
        segment_dialog!("shortcuts", set_info_dialog, get_info_dialog, 1),
        segment_dialog!("about", set_info_dialog, get_info_dialog, 2),
        tool_dialog!("chapters", ChaptersState),
        tool_dialog!("detect", DetectState),
        tool_dialog!("remux", RemuxState),
        tool_dialog!("merge", MergeState),
        tool_dialog!("split", SplitState),
        tool_dialog!("transcode", TranscodeState),
        tool_dialog!("rotate", TransformState),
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
        },
        app_dialog!("unsaved", set_save_question, get_save_question),
        app_dialog!("discard", set_discard_question, get_discard_question),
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
        },
        Dialog {
            name: "relink",
            open: |w| w.global::<AppState>().set_relink_question(2),
            is_open: |w| w.global::<AppState>().get_relink_question() > 0,
            reset: |w| w.global::<AppState>().set_relink_question(0),
        },
        Dialog {
            name: "unsaved over settings",
            open: |w| {
                w.global::<AppState>().set_settings_open(true);
                slint::platform::update_timers_and_animations();
                w.global::<AppState>().set_save_question(true);
            },
            is_open: |w| w.global::<AppState>().get_save_question(),
            reset: |w| {
                w.global::<AppState>().set_save_question(false);
                w.global::<AppState>().set_settings_open(false);
            },
        },
        Dialog {
            name: "quit over settings",
            open: |w| {
                w.global::<AppState>().set_settings_open(true);
                slint::platform::update_timers_and_animations();
                w.global::<JobsState>().set_quit_confirm(true);
                tools(w, true);
            },
            is_open: |w| w.global::<JobsState>().get_quit_confirm(),
            reset: |w| {
                w.global::<JobsState>().set_quit_confirm(false);
                w.global::<AppState>().set_settings_open(false);
                tools(w, false);
            },
        },
    ];
    for (name, open) in [
        ("settings general", (|w| settings(w, 0)) as fn(&MainWindow)),
        ("settings video", |w| settings(w, 1)),
        ("settings audio", |w| settings(w, 2)),
        ("settings shortcuts", |w| settings(w, 3)),
        ("settings export", |w| settings(w, 4)),
    ] {
        all.push(Dialog {
            name,
            open,
            is_open: |w| w.global::<AppState>().get_settings_open(),
            reset: |w| w.global::<AppState>().set_settings_open(false),
        });
    }
    all
}

fn settings(win: &MainWindow, tab: i32) {
    let s = win.global::<AppState>();
    s.set_settings_tab(tab);
    s.set_settings_open(true);
}

fn press(win: &MainWindow, text: impl Into<SharedString>) {
    let text = text.into();
    win.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    win.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
}

fn watch_background(win: &MainWindow, hit: &Count) {
    let s = win.global::<AppState>();
    macro_rules! watch {
        ($($on:ident ( $($arg:tt),* ))*) => {$({
            let h = hit.clone();
            s.$on(move |$($arg),*| h.hit());
        })*};
    }
    watch!(
        on_open_media() on_open_folder() on_add_media() on_open_url() on_show_settings()
        on_export() on_play_pause() on_step(_) on_insert_cut() on_split_cut() on_remove_cut()
        on_set_start() on_set_end() on_undo() on_redo() on_toggle_segments() on_toggle_timeline() on_toggle_jobs() on_toggle_markers()
        on_toggle_mute() on_set_volume(_) on_set_speed(_) on_set_audio_track(_)
        on_go_to_start() on_go_to_end() on_go_to_segment_start() on_go_to_segment_end()
        on_prev_cut() on_next_cut() on_banner_relink(_) on_banner_continue(_)
        on_delete_segment(_) on_select_segment(_) on_dismiss_toast(_)
        on_timeline_zoom_in() on_timeline_zoom_out() on_timeline_zoom_fit()
    );
    let h = hit.clone();
    s.on_move_segment(move |_, _| h.hit());
}

fn window() -> MainWindow {
    i_slint_backend_testing::init_no_event_loop();
    let win = MainWindow::new().unwrap();
    win.window().set_size(PhysicalSize::new(960, 640));
    win.show().unwrap();
    let s = win.global::<AppState>();
    s.set_media_open(true);
    s.set_can_undo(true);
    s.set_can_redo(true);
    s.set_export_can_start(true);
    let jobs = win.global::<JobsState>();
    jobs.set_active(1);
    win
}

fn tick() {
    slint::platform::update_timers_and_animations();
}

#[test]
fn no_dialog_lets_the_keyboard_reach_what_is_behind_it() {
    let win = window();
    let hit = Count::default();
    watch_background(&win, &hit);
    let mut failures = Vec::new();

    for d in dialogs() {
        for key in [Key::Tab, Key::Backtab] {
            for activate in [" ", "\n"] {
                (d.open)(&win);
                tick();
                for stop in 0..STOPS {
                    press(&win, key);
                    press(&win, activate);
                    tick();
                    if hit.take() > 0 {
                        failures.push(format!(
                            "{}: {key:?} x{} then {activate:?}",
                            d.name,
                            stop + 1
                        ));
                        break;
                    }
                    if !(d.is_open)(&win) {
                        (d.reset)(&win);
                        tick();
                        (d.open)(&win);
                        tick();
                    }
                }
                (d.reset)(&win);
                tick();
                hit.take();
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn escape_closes_every_dialog_from_every_stop() {
    let win = window();
    let closed = Count::default();
    macro_rules! close {
        ($global:ty, $on:ident, $body:expr) => {{
            let c = closed.clone();
            let weak = win.as_weak();
            win.global::<$global>().$on(move || {
                c.hit();
                let f: fn(&MainWindow) = $body;
                f(&weak.unwrap());
            });
        }};
    }
    close!(AppState, on_url_cancel, |w| w
        .global::<AppState>()
        .set_url_dialog_open(false));
    close!(AppState, on_prompt_cancel, |w| w
        .global::<AppState>()
        .set_prompt_visible(false));
    close!(AppState, on_notices_close, |w| w
        .global::<AppState>()
        .set_notices_visible(false));
    close!(AppState, on_settings_cancel, |w| w
        .global::<AppState>()
        .set_settings_open(false));
    close!(AppState, on_export_close, |w| w
        .global::<AppState>()
        .set_export_open(false));
    close!(AppState, on_export_progress_close, |w| w
        .global::<AppState>()
        .set_export_progress_open(false));
    close!(ChaptersState, on_close, |w| {
        w.global::<ChaptersState>().set_shown(false);
        tools(w, false);
    });
    close!(DetectState, on_close, |w| {
        w.global::<DetectState>().set_shown(false);
        tools(w, false);
    });
    close!(RemuxState, on_close, |w| {
        w.global::<RemuxState>().set_shown(false);
        tools(w, false);
    });
    close!(MergeState, on_close, |w| {
        w.global::<MergeState>().set_shown(false);
        tools(w, false);
    });
    close!(SplitState, on_close, |w| {
        w.global::<SplitState>().set_shown(false);
        tools(w, false);
    });
    close!(TranscodeState, on_close, |w| {
        w.global::<TranscodeState>().set_shown(false);
        tools(w, false);
    });
    close!(TransformState, on_close, |w| {
        w.global::<TransformState>().set_shown(false);
        tools(w, false);
    });
    close!(WorkingFolderState, on_close, |w| w
        .global::<WorkingFolderState>()
        .set_shown(false));
    let (c, weak) = (closed.clone(), win.as_weak());
    win.global::<DisposalState>().on_answered(move |_| {
        c.hit();
        weak.unwrap().global::<DisposalState>().set_asking(false);
    });
    close!(DisposalState, on_result_closed, |w| w
        .global::<DisposalState>()
        .set_reporting(false));
    let c = closed.clone();
    let weak = win.as_weak();
    win.global::<AppState>().on_save_answer(move |_| {
        c.hit();
        weak.unwrap().global::<AppState>().set_save_question(false);
    });
    let c = closed.clone();
    let weak = win.as_weak();
    win.global::<AppState>().on_relink_answer(move |_| {
        c.hit();
        weak.unwrap().global::<AppState>().set_relink_question(0);
    });
    close!(JobsState, on_quit_dismissed, |w| {
        w.global::<JobsState>().set_quit_confirm(false);
        tools(w, false);
    });

    let mut failures = Vec::new();
    for d in dialogs() {
        for key in [Key::Tab, Key::Backtab] {
            for stops in 0..STOPS / 2 {
                (d.open)(&win);
                tick();
                for _ in 0..stops {
                    press(&win, key);
                }
                press(&win, Key::Escape);
                tick();
                let open = (d.is_open)(&win);
                (d.reset)(&win);
                tick();
                if open {
                    failures.push(format!("{}: {key:?} x{stops}", d.name));
                    break;
                }
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn every_button_of_the_unsaved_question_is_reachable_by_keyboard() {
    let win = window();
    let answers = Rc::new(std::cell::RefCell::new(Vec::new()));
    let (got, weak) = (answers.clone(), win.as_weak());
    win.global::<AppState>().on_save_answer(move |a| {
        got.borrow_mut().push(a);
        weak.unwrap().global::<AppState>().set_save_question(false);
    });
    let answer = |key: Key, stops: usize, then: SharedString| {
        win.global::<AppState>().set_save_question(true);
        tick();
        for _ in 0..stops {
            press(&win, key);
            tick();
        }
        press(&win, then);
        tick();
        win.global::<AppState>().set_save_question(false);
        tick();
        answers.borrow_mut().pop()
    };
    for key in [Key::Tab, Key::Backtab] {
        let mut reached = std::collections::BTreeSet::new();
        for stops in 1..8 {
            reached.extend(answer(key, stops, "\n".into()));
            assert_eq!(answer(key, stops, Key::Escape.into()), Some(0));
        }
        assert_eq!(Vec::from_iter(reached), [0, 1, 2], "{key:?}");
    }
    assert_eq!(answer(Key::Tab, 0, "\n".into()), Some(1));
}
