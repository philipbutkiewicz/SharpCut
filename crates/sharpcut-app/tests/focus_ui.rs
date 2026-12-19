//! Shortcuts keep working after any control has been used.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use i_slint_backend_testing::ElementHandle;
use sharpcut_app::app::{AppDirs, AppHandle};
use sharpcut_app::bind::{bind_keys, bind_transport, on_event};
use sharpcut_app::{AppState, MainWindow};
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::player::{ClipSpan, Event, PresentedFrame, VideoSink};
use sharpcut_engine::session::{ProjectInfo, SessionEvent};
use sharpcut_media::{AudioTrackInfo, MediaInfo, Rational, Timestamp};
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, SharedString};

struct NullSink;
impl VideoSink for NullSink {
    fn present(&self, _: PresentedFrame) {}
}

fn find(win: &MainWindow, label: &str) -> ElementHandle {
    ElementHandle::find_by_accessible_label(win, label)
        .next()
        .unwrap_or_else(|| panic!("no element labelled {label:?}"))
}

fn press(win: &MainWindow, key: Key) {
    let text = SharedString::from(key);
    win.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    win.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
}

fn click_at(win: &MainWindow, label: &str) {
    slint::platform::update_timers_and_animations();
    let e = find(win, label);
    let (p, s) = (e.absolute_position(), e.size());
    let position = LogicalPosition::new(p.x + s.width / 2.0, p.y + s.height / 2.0);
    let button = PointerEventButton::Left;
    let w = win.window();
    w.dispatch_event(WindowEvent::PointerMoved { position });
    w.dispatch_event(WindowEvent::PointerPressed { position, button });
    w.dispatch_event(WindowEvent::PointerReleased { position, button });
}

/// A window with media shown, and a count of step-back shortcuts.
fn window(dir: &std::path::Path) -> (MainWindow, AppHandle, Rc<Cell<u32>>) {
    i_slint_backend_testing::init_no_event_loop();
    let win = MainWindow::new().unwrap();
    let app = AppHandle::start(
        AppDirs {
            config: dir.join("cfg"),
            data: dir.join("data"),
        },
        Arc::new(NullSink),
        Box::new(NullBackend::new()),
        Box::new(|_| {}),
    );
    bind_keys(&win);
    bind_transport(&win, &app);
    win.show().unwrap();
    win.global::<AppState>().set_media_open(true);
    let steps = Rc::new(Cell::new(0));
    let n = steps.clone();
    win.global::<AppState>()
        .on_step(move |_| n.set(n.get() + 1));
    (win, app, steps)
}

fn assert_left_steps(win: &MainWindow, steps: &Cell<u32>, after: &str) {
    let before = steps.get();
    press(win, Key::LeftArrow);
    assert_eq!(steps.get(), before + 1, "Left does nothing after {after}");
}

#[test]
fn shortcuts_work_after_the_speed_and_volume_controls_and_the_timeline() {
    let dir = tempfile::tempdir().unwrap();
    let (win, app, steps) = window(dir.path());
    let act = |label: &str| find(&win, label).invoke_accessible_default_action();
    let custom = |text: &str| {
        act("Playback speed");
        act("Custom");
        find(&win, "Custom speed").set_accessible_value(text);
    };
    assert_left_steps(&win, &steps, "nothing");

    custom("3");
    press(&win, Key::Return);
    assert_left_steps(&win, &steps, "a typed custom speed");

    click_at(&win, "Playback speed");
    act("2x");
    assert_left_steps(&win, &steps, "a picked speed");

    click_at(&win, "Volume");
    assert_left_steps(&win, &steps, "the volume slider");

    custom("3");
    click_at(&win, "Seek");
    assert_left_steps(&win, &steps, "a click on the timeline");
    app.shutdown();
}

#[test]
fn the_dropdown_shows_the_track_the_project_remembers() {
    let dir = tempfile::tempdir().unwrap();
    let (win, app, _) = window(dir.path());
    let us = Rational::new(1, 1_000_000);
    let track = |default| AudioTrackInfo {
        index: 1,
        codec: "aac".into(),
        channels: 2,
        sample_rate: 48000,
        language: None,
        default,
    };
    let project = |audio_track| {
        SessionEvent::ProjectState(ProjectInfo {
            explicit_path: None,
            clips: vec![sharpcut_engine::project::MediaRef {
                id: sharpcut_engine::ClipId(0),
                path: "/v/a.mp4".into(),
                size: 1,
                mtime_unix_ms: 0,
                duration: None,
            }],
            needs_relink: false,
            audio_track,
            working_folder: None,
        })
    };
    let opened = SessionEvent::Player(Event::Opened(vec![ClipSpan {
        index: 0,
        info: MediaInfo {
            container: "mp4".into(),
            duration: None,
            start: Timestamp::new(0, us),
            video: None,
            audio_streams: 2,
            audio_tracks: vec![track(true), track(false)],
            subtitle_streams: 0,
            chapters: 0,
        },
        offset: Timestamp::new(0, us),
        duration: Timestamp::new(8_000_000, us),
    }]));
    for (remembered, shown) in [(Some(1), 1), (None, 0), (Some(7), 0)] {
        on_event(&win, &project(remembered));
        on_event(&win, &opened);
        assert_eq!(win.global::<AppState>().get_selected_audio_track(), shown);
    }
    app.shutdown();
}
