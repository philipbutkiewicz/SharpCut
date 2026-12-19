use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use i_slint_backend_testing::ElementHandle;
use sharpcut_app::app::{AppDirs, AppHandle};
use sharpcut_app::bind::bind_all;
use sharpcut_app::{AppState, MainWindow, PromptChoiceRow};
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::player::{PresentedFrame, VideoSink};
use sharpcut_engine::session::UiCommand;
use slint::platform::{Key, WindowEvent};
use slint::{ComponentHandle, ModelRc, PhysicalSize, SharedString, VecModel};

struct NullSink;
impl VideoSink for NullSink {
    fn present(&self, _frame: PresentedFrame) {}
}

fn press(win: &MainWindow, text: impl Into<SharedString>) {
    let text = text.into();
    win.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    win.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
}

fn settle() {
    slint::platform::update_timers_and_animations();
}

fn plain_window() -> MainWindow {
    thread_local!(static INIT: std::sync::Once = const { std::sync::Once::new() });
    INIT.with(|o| o.call_once(i_slint_backend_testing::init_no_event_loop));
    let win = MainWindow::new().unwrap();
    win.window().set_size(PhysicalSize::new(1000, 700));
    win.show().unwrap();
    win
}

struct Bound {
    win: MainWindow,
    app: AppHandle,
    sent: Arc<Mutex<Vec<String>>>,
    _dir: tempfile::TempDir,
}

fn bound_window() -> Bound {
    let win = plain_window();
    let dir = tempfile::tempdir().unwrap();
    let app = AppHandle::start(
        AppDirs {
            config: dir.path().join("cfg"),
            data: dir.path().join("data"),
        },
        Arc::new(NullSink),
        Box::new(NullBackend::new()),
        Box::new(|_| {}),
    );
    let sent: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = sent.clone();
    app.set_tap(move |c| log.lock().unwrap().push(format!("{c:?}")));
    bind_all(&win, &app);
    Bound {
        win,
        app,
        sent,
        _dir: dir,
    }
}

fn labelled(win: &MainWindow, label: &str) -> Vec<ElementHandle> {
    ElementHandle::find_by_accessible_label(win, label).collect()
}

/// The settings dialog is always instantiated, so its buttons share labels with visible ones.
fn click_visible(win: &MainWindow, label: &str) {
    let hits = labelled(win, label);
    let shown: Vec<_> = hits
        .iter()
        .filter(|e| e.size().width > 0.0 && e.accessible_enabled().unwrap_or(true))
        .collect();
    assert!(!shown.is_empty(), "no element labelled {label:?}");
    shown.last().unwrap().invoke_accessible_default_action();
}

#[derive(Clone, Copy, Debug)]
enum Dialog {
    Rename,
    SetStart,
    SetEnd,
    GoTo,
    Shortcuts,
    About,
    Prompt,
    Notices,
    Settings,
}

const ALL: [Dialog; 9] = [
    Dialog::Rename,
    Dialog::SetStart,
    Dialog::SetEnd,
    Dialog::GoTo,
    Dialog::Shortcuts,
    Dialog::About,
    Dialog::Prompt,
    Dialog::Notices,
    Dialog::Settings,
];

/// Stands in for the Rust side of the dialogs that are driven by Session events.
fn emulate_rust(win: &MainWindow) {
    let s = win.global::<AppState>();
    s.on_submit_segment_dialog(|_| true);
    let w = win.as_weak();
    s.on_prompt_cancel(move || w.unwrap().global::<AppState>().set_prompt_visible(false));
    let w = win.as_weak();
    s.on_prompt_choose(move |_| w.unwrap().global::<AppState>().set_prompt_visible(false));
    let w = win.as_weak();
    s.on_notices_close(move || w.unwrap().global::<AppState>().set_notices_visible(false));
}

fn open(win: &MainWindow, d: Dialog) {
    let s = win.global::<AppState>();
    s.set_segment_dialog_text("00:00:01.000".into());
    match d {
        Dialog::Rename => s.set_segment_dialog(1),
        Dialog::SetStart => s.set_segment_dialog(2),
        Dialog::SetEnd => s.set_segment_dialog(3),
        Dialog::GoTo => s.set_segment_dialog(4),
        Dialog::Shortcuts => s.set_info_dialog(1),
        Dialog::About => s.set_info_dialog(2),
        Dialog::Prompt => {
            s.set_prompt_choices(ModelRc::new(VecModel::from(vec![PromptChoiceRow {
                kind: 0,
                enabled: true,
            }])));
            s.set_prompt_visible(true);
        }
        Dialog::Notices => s.set_notices_visible(true),
        Dialog::Settings => s.invoke_show_settings(),
    }
    settle();
}

fn confirm_label(d: Dialog) -> &'static str {
    match d {
        Dialog::Rename | Dialog::SetStart | Dialog::SetEnd | Dialog::GoTo => "OK",
        Dialog::Shortcuts | Dialog::About => "Close",
        Dialog::Prompt => "Replace the current file",
        Dialog::Notices => "Close",
        Dialog::Settings => "OK",
    }
}

fn insert_counter(win: &MainWindow) -> Rc<Cell<u32>> {
    let hits = Rc::new(Cell::new(0));
    let h = hits.clone();
    win.global::<AppState>()
        .on_insert_cut(move || h.set(h.get() + 1));
    hits
}

#[test]
fn every_dialog_blocks_plain_keys_and_gives_them_back_after_escape_and_after_confirm() {
    for d in ALL {
        for by_escape in [true, false] {
            let b = bound_window();
            emulate_rust(&b.win);
            let s = b.win.global::<AppState>();
            let hits = insert_counter(&b.win);

            press(&b.win, "i");
            assert_eq!(hits.get(), 1, "{d:?}: baseline");

            open(&b.win, d);
            assert!(s.get_modal_open(), "{d:?}: modal-open while open");
            press(&b.win, "i");
            assert_eq!(hits.get(), 1, "{d:?}: plain key must not fire while open");

            if by_escape {
                press(&b.win, Key::Escape);
            } else {
                click_visible(&b.win, confirm_label(d));
            }
            settle();
            assert!(
                !s.get_modal_open(),
                "{d:?} (escape: {by_escape}): modal-open after close"
            );
            press(&b.win, "i");
            assert_eq!(
                hits.get(),
                2,
                "{d:?} (escape: {by_escape}): plain key works after close"
            );
            b.app.shutdown();
        }
    }
}

#[test]
fn queued_project_modals_keep_modal_open_true_between_them() {
    let win = plain_window();
    let s = win.global::<AppState>();
    s.set_prompt_visible(true);
    settle();
    assert!(s.get_modal_open());
    s.set_prompt_visible(false);
    s.set_notices_visible(true);
    settle();
    assert!(s.get_modal_open());
    s.set_notices_visible(false);
    settle();
    assert!(!s.get_modal_open());
}

#[test]
fn dialog_layer_covers_the_window_and_nothing_overlaps() {
    let win = plain_window();
    settle();
    let w = 1000.0;
    let h = 700.0;
    let rect = |name: &str| {
        let e = ElementHandle::find_by_element_type_name(&win, name)
            .next()
            .unwrap_or_else(|| panic!("no {name}"));
        let p = e.absolute_position();
        let z = e.size();
        (p.x, p.y, z.width, z.height)
    };
    let (x, y, dw, dh) = rect("DialogLayer");
    // A menu bar drawn by Slint (not the native one) takes room above the content.
    assert_eq!((x, dw, y + dh), (0.0, w, h));
    assert!(y <= 40.0);

    win.global::<AppState>().set_jobs_collapsed(false);
    settle();
    let parts = [
        "TransportBar",
        "CutToolbar",
        "Timeline",
        "SegmentsPanel",
        "JobsPanel",
    ];
    let rects: Vec<_> = parts.iter().map(|n| (*n, rect(n))).collect();
    for (n, (x, y, rw, rh)) in &rects {
        assert!(*rw > 0.0 && *rh > 0.0, "{n} has no size");
        assert!(
            *x >= 0.0 && *y >= 0.0 && x + rw <= w + 0.5 && y + rh <= h + 0.5,
            "{n} outside the window"
        );
    }
    for (i, (an, a)) in rects.iter().enumerate() {
        for (bn, b) in &rects[i + 1..] {
            let apart = a.0 + a.2 <= b.0 + 0.5
                || b.0 + b.2 <= a.0 + 0.5
                || a.1 + a.3 <= b.1 + 0.5
                || b.1 + b.3 <= a.1 + 0.5;
            assert!(apart, "{an} overlaps {bn}");
        }
    }
    let video_h = rects[3].1.3;
    assert!(video_h > 150.0, "the video row keeps its space: {video_h}");
}

type Case<'a> = (&'a str, Box<dyn Fn() + 'a>, &'a str);

/// Every callback that must reach the Session, with the command it produces.
/// UI-local on purpose: quit (event loop), scrub and scrub-end and timeline-resized (need an open
/// clip), select-at, request-rename, the typed-time openers (they open dialogs), prompt-*,
/// notices-close, banner-* and settings-* (covered by their modules' tests).
/// Native dialogs, not invoked here: open-media, add-media, open-project, save-as, relink.
#[test]
fn state_callbacks_reach_the_session() {
    let b = bound_window();
    let s = b.win.global::<AppState>();
    let cases: Vec<Case> = vec![
        (
            "play-pause",
            Box::new(|| s.invoke_play_pause()),
            "TogglePause",
        ),
        (
            "step",
            Box::new(|| s.invoke_step(true)),
            "Step { forward: true }",
        ),
        ("prev-cut", Box::new(|| s.invoke_prev_cut()), "PrevCut"),
        ("next-cut", Box::new(|| s.invoke_next_cut()), "NextCut"),
        (
            "go-to-start",
            Box::new(|| s.invoke_go_to_start()),
            "GoToStart",
        ),
        ("go-to-end", Box::new(|| s.invoke_go_to_end()), "GoToEnd"),
        (
            "insert-cut",
            Box::new(|| s.invoke_insert_cut()),
            "InsertCut",
        ),
        ("split-cut", Box::new(|| s.invoke_split_cut()), "SplitCut"),
        (
            "remove-cut",
            Box::new(|| s.invoke_remove_cut()),
            "RemoveCut",
        ),
        ("set-start", Box::new(|| s.invoke_set_start()), "SetStart"),
        ("set-end", Box::new(|| s.invoke_set_end()), "SetEnd"),
        ("undo", Box::new(|| s.invoke_undo()), "Undo"),
        ("redo", Box::new(|| s.invoke_redo()), "Redo"),
        (
            "set-speed",
            Box::new(|| s.invoke_set_speed(2.0)),
            "SetSpeed(2.0)",
        ),
        (
            "set-volume",
            Box::new(|| s.invoke_set_volume(0.5)),
            "SetVolume(0.5)",
        ),
        (
            "toggle-mute",
            Box::new(|| s.invoke_toggle_mute()),
            "SetMuted(true)",
        ),
        (
            "set-audio-track",
            Box::new(|| s.invoke_set_audio_track(1)),
            "SetAudioTrack(1)",
        ),
        (
            "go-to-time",
            Box::new(|| {
                assert!(s.invoke_go_to_time("1".into()));
            }),
            "GoTo(",
        ),
        (
            "set-custom-speed",
            Box::new(|| {
                assert!(s.invoke_set_custom_speed("1.5".into()));
            }),
            "SetSpeed(1.5)",
        ),
    ];
    for (name, call, expect) in cases {
        b.sent.lock().unwrap().clear();
        call();
        let sent = b.sent.lock().unwrap().clone();
        assert!(
            sent.iter().any(|c| c.contains(expect)),
            "{name}: expected a command containing {expect:?}, got {sent:?}"
        );
    }
    let _ = UiCommand::Undo;
    b.app.shutdown();
}

#[test]
fn typed_time_callbacks_open_their_dialogs_locally() {
    let b = bound_window();
    let s = b.win.global::<AppState>();
    s.invoke_set_start_at_time();
    assert_eq!(s.get_segment_dialog(), 2);
    s.set_segment_dialog(0);
    s.invoke_set_end_at_time();
    assert_eq!(s.get_segment_dialog(), 3);
    s.set_segment_dialog(0);
    s.invoke_go_to_typed_time();
    assert_eq!(s.get_segment_dialog(), 4);
    assert!(b.sent.lock().unwrap().is_empty());
    b.app.shutdown();
}
