use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use i_slint_backend_testing::ElementHandle;
use sharpcut_app::app::{AppDirs, AppHandle};
use sharpcut_app::bind::{bind_transport, on_event};
use sharpcut_app::{AppState, MainWindow};
use sharpcut_engine::MessageKey;
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::player::{ClipSpan, Event, PresentedFrame, VideoSink};
use sharpcut_engine::session::SessionEvent;
use sharpcut_media::{AudioTrackInfo, MediaInfo, Rational, Timestamp};
use slint::ComponentHandle;

fn new_window() -> MainWindow {
    i_slint_backend_testing::init_no_event_loop();
    MainWindow::new().unwrap()
}

fn find(win: &MainWindow, label: &str) -> ElementHandle {
    ElementHandle::find_by_accessible_label(win, label)
        .next()
        .unwrap_or_else(|| panic!("no element labelled {label:?}"))
}

fn exists(win: &MainWindow, label: &str) -> bool {
    ElementHandle::find_by_accessible_label(win, label)
        .next()
        .is_some()
}

fn click(win: &MainWindow, label: &str) {
    find(win, label).invoke_accessible_default_action();
}

fn type_into(win: &MainWindow, label: &str, text: &str) {
    find(win, label).set_accessible_value(text);
}

struct NullSink;
impl VideoSink for NullSink {
    fn present(&self, _frame: PresentedFrame) {}
}

fn bound_window(dir: &std::path::Path) -> (MainWindow, AppHandle) {
    let win = new_window();
    let app = AppHandle::start(
        AppDirs {
            config: dir.join("cfg"),
            data: dir.join("data"),
        },
        Arc::new(NullSink),
        Box::new(NullBackend::new()),
        Box::new(|_| {}),
    );
    bind_transport(&win, &app);
    (win, app)
}

fn track(channels: u16, rate: u32, lang: &str, default: bool) -> AudioTrackInfo {
    AudioTrackInfo {
        index: 1,
        codec: "aac".into(),
        channels,
        sample_rate: rate,
        language: Some(lang.into()),
        default,
    }
}

fn opened(tracks: Vec<AudioTrackInfo>) -> SessionEvent {
    let us = Rational::new(1, 1_000_000);
    SessionEvent::Player(Event::Opened(vec![ClipSpan {
        index: 0,
        info: MediaInfo {
            container: "mp4".into(),
            duration: None,
            start: Timestamp::new(0, us),
            video: None,
            audio_streams: tracks.len(),
            audio_tracks: tracks,
            subtitle_streams: 0,
            chapters: 0,
        },
        offset: Timestamp::new(0, us),
        duration: Timestamp::new(8_000_000, us),
    }]))
}

fn submit_typed_time(win: &MainWindow) {
    win.window()
        .dispatch_event(slint::platform::WindowEvent::KeyPressed {
            text: slint::platform::Key::Return.into(),
        });
    win.window()
        .dispatch_event(slint::platform::WindowEvent::KeyReleased {
            text: slint::platform::Key::Return.into(),
        });
}

fn value(win: &MainWindow, label: &str) -> String {
    slint::platform::update_timers_and_animations();
    find(win, label)
        .accessible_value()
        .unwrap_or_default()
        .to_string()
}

#[test]
fn play_and_step_buttons_fire_their_callbacks() {
    let win = new_window();
    let plays = Rc::new(Cell::new(0));
    let steps = Rc::new(RefCell::new(Vec::new()));
    let s = win.global::<AppState>();
    s.on_play_pause({
        let plays = plays.clone();
        move || plays.set(plays.get() + 1)
    });
    s.on_step({
        let steps = steps.clone();
        move |f| steps.borrow_mut().push(f)
    });
    s.set_media_open(true);
    let segs = Rc::new(Cell::new(0));
    s.on_go_to_segment_start({
        let segs = segs.clone();
        move || segs.set(segs.get() + 1)
    });
    s.on_go_to_segment_end({
        let segs = segs.clone();
        move || segs.set(segs.get() + 10)
    });
    click(&win, "Go to segment start");
    click(&win, "Go to segment end");
    assert_eq!(segs.get(), 11);
    click(&win, "Play");
    click(&win, "Step one frame forward");
    click(&win, "Step one frame back");
    assert_eq!(plays.get(), 1);
    assert_eq!(*steps.borrow(), vec![true, false]);
}

#[test]
fn typed_time_sends_the_string_and_invalid_input_shows_the_error() {
    let win = new_window();
    win.show().unwrap();
    let got = Rc::new(RefCell::new(Vec::new()));
    win.global::<AppState>().on_go_to_time({
        let got = got.clone();
        move |t| {
            got.borrow_mut().push(t.to_string());
            t.as_str() == "1:02.04"
        }
    });
    assert!(!exists(&win, "Use HH:MM:SS.mmm or seconds"));
    win.global::<AppState>().set_media_open(true);
    click(&win, "Position and duration");
    type_into(&win, "Go to time", "abc");
    submit_typed_time(&win);
    assert!(exists(&win, "Use HH:MM:SS.mmm or seconds"));
    type_into(&win, "Go to time", "1:02.04");
    submit_typed_time(&win);
    assert!(!exists(&win, "Use HH:MM:SS.mmm or seconds"));
    assert_eq!(*got.borrow(), vec!["abc", "1:02.04"]);
}

#[test]
fn custom_speed_entry_sends_the_string_and_shows_the_error_when_refused() {
    let win = new_window();
    let got = Rc::new(RefCell::new(Vec::new()));
    win.global::<AppState>().on_set_custom_speed({
        let got = got.clone();
        move |t| {
            got.borrow_mut().push(t.to_string());
            t.as_str() == "1.25"
        }
    });
    click(&win, "Playback speed");
    click(&win, "Custom");
    type_into(&win, "Custom speed", "9");
    submit_typed_time(&win);
    assert!(exists(&win, "Speed must be 0.25 to 4"));
    type_into(&win, "Custom speed", "1.25");
    submit_typed_time(&win);
    assert!(!exists(&win, "Speed must be 0.25 to 4"));
    assert_eq!(*got.borrow(), vec!["9", "1.25"]);
}

#[test]
fn audio_track_buttons_appear_with_two_tracks_and_select_by_position() {
    let win = new_window();
    let picked = Rc::new(RefCell::new(Vec::new()));
    win.global::<AppState>().on_set_audio_track({
        let picked = picked.clone();
        move |i| picked.borrow_mut().push(i)
    });
    on_event(&win, &opened(vec![track(2, 48000, "eng", true)]));
    assert!(!exists(&win, "Track 1 (stereo, 48 kHz, eng, default)"));
    assert!(!exists(&win, "Audio track"));
    on_event(
        &win,
        &opened(vec![
            track(2, 48000, "eng", true),
            track(6, 44100, "pol", false),
        ]),
    );
    assert_eq!(
        value(&win, "Audio track"),
        "Track 1 (stereo, 48 kHz, eng, default)"
    );
    click(&win, "Audio track");
    click(&win, "Track 2 (5.1, 44.1 kHz, pol)");
    assert_eq!(*picked.borrow(), vec![1]);
}

#[test]
fn mute_and_volume_callbacks_fire() {
    let win = new_window();
    let mutes = Rc::new(Cell::new(0));
    let s = win.global::<AppState>();
    s.on_toggle_mute({
        let mutes = mutes.clone();
        move || mutes.set(mutes.get() + 1)
    });
    s.on_set_volume(|_| {});
    click(&win, "Mute");
    assert_eq!(mutes.get(), 1);

    let volumes = Rc::new(RefCell::new(Vec::new()));
    s.on_set_volume({
        let volumes = volumes.clone();
        move |v| volumes.borrow_mut().push(v)
    });
    find(&win, "Volume").invoke_accessible_decrement_action();
    slint::platform::update_timers_and_animations();
    let seen = volumes.borrow();
    assert_eq!(seen.len(), 1);
    assert!(seen[0] < 1.0 && seen[0] >= 0.0);
}

#[test]
fn picked_speed_resets_to_1x_on_open_and_custom_speed_shows_as_custom() {
    let dir = tempfile::tempdir().unwrap();
    let (win, app) = bound_window(dir.path());
    let s = win.global::<AppState>();

    s.invoke_set_speed(2.0);
    assert_eq!(s.get_speed(), 2.0);
    assert_eq!(value(&win, "Playback speed"), "2x");

    on_event(&win, &opened(vec![]));
    assert_eq!(s.get_speed(), 1.0);
    assert_eq!(value(&win, "Playback speed"), "1x");

    assert!(s.invoke_set_custom_speed("1.25".into()));
    assert_eq!(value(&win, "Playback speed"), "Custom");
    assert_eq!(value(&win, "Custom speed"), "1.25");
    assert!(!s.invoke_set_custom_speed("9".into()));
    assert_eq!(s.get_speed(), 1.25);

    on_event(&win, &opened(vec![]));
    assert_eq!(value(&win, "Playback speed"), "1x");
    assert!(!exists(&win, "Custom speed"));
    app.shutdown();
}

#[test]
fn a_rejected_speed_restores_the_previous_one() {
    let dir = tempfile::tempdir().unwrap();
    let (win, app) = bound_window(dir.path());
    let s = win.global::<AppState>();

    s.invoke_set_speed(1.5);
    s.invoke_set_speed(2.0);
    on_event(&win, &SessionEvent::Rejected(MessageKey::MediaBadSpeed));
    assert_eq!(s.get_speed(), 1.5);
    assert_eq!(value(&win, "Playback speed"), "1.5x");

    s.invoke_set_speed(4.0);
    on_event(
        &win,
        &SessionEvent::Player(Event::Error(MessageKey::MediaBadSpeed)),
    );
    assert_eq!(s.get_speed(), 1.5);
    app.shutdown();
}

#[test]
fn adding_a_clip_updates_the_total_duration() {
    let win = new_window();
    on_event(&win, &opened(vec![]));
    let s = win.global::<AppState>();
    assert_eq!(s.get_duration_text(), "00:00:08.000");

    let us = Rational::new(1, 1_000_000);
    let Event::Opened(mut spans) = (match opened(vec![]) {
        SessionEvent::Player(e) => e,
        _ => unreachable!(),
    }) else {
        unreachable!()
    };
    let mut second = spans[0].clone();
    second.index = 1;
    second.offset = Timestamp::new(8_000_000, us);
    spans.push(second);
    on_event(&win, &SessionEvent::Player(Event::PlaylistChanged(spans)));
    assert_eq!(s.get_duration_text(), "00:00:16.000");
}

#[test]
fn a_preset_picked_or_typed_leaves_custom_mode() {
    let dir = tempfile::tempdir().unwrap();
    let (win, app) = bound_window(dir.path());
    let s = win.global::<AppState>();
    let pick = |item: &str| {
        click(&win, "Playback speed");
        click(&win, item);
    };
    let enter = |text: &str| {
        type_into(&win, "Custom speed", text);
        submit_typed_time(&win);
    };
    let shows = |speed: f32, row: &str| {
        assert_eq!(value(&win, "Playback speed"), row);
        assert_eq!(s.get_speed(), speed);
        assert_eq!(exists(&win, "Custom speed"), row == "Custom");
    };

    // A typed preset is that preset, also when the rate does not change.
    for (text, speed, row) in [("1", 1.0, "1x"), ("2", 2.0, "2x"), ("2x", 2.0, "2x")] {
        pick("Custom");
        enter(text);
        shows(speed, row);
    }
    pick("1x");
    shows(1.0, "1x");
    // Picking a preset while the field is open, at the rate already playing.
    pick("Custom");
    pick("1x");
    shows(1.0, "1x");
    pick("Custom");
    enter("1.25");
    shows(1.25, "Custom");
    pick("1x");
    shows(1.0, "1x");
    app.shutdown();
}
