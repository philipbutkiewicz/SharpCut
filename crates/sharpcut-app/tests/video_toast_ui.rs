use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use i_slint_backend_testing::{ElementHandle, mock_elapsed_time};
use sharpcut_app::app::{AppDirs, AppHandle};
use sharpcut_app::bind::{bind_all, on_event};
use sharpcut_app::{AppState, MainWindow};
use sharpcut_engine::MessageKey;
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::player::{Event, PresentedFrame, VideoSink};
use sharpcut_engine::session::SessionEvent;
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, Model, PhysicalSize, SharedString};

struct NullSink;
impl VideoSink for NullSink {
    fn present(&self, _frame: PresentedFrame) {}
}

struct Rig {
    win: MainWindow,
    app: AppHandle,
    plays: Rc<Cell<u32>>,
    _dir: tempfile::TempDir,
}

fn rig() -> Rig {
    i_slint_backend_testing::init_no_event_loop();
    let win = MainWindow::new().unwrap();
    win.window().set_size(PhysicalSize::new(1000, 700));
    win.show().unwrap();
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
    bind_all(&win, &app);
    win.global::<AppState>().set_media_open(true);
    let plays = Rc::new(Cell::new(0));
    let p = plays.clone();
    win.global::<AppState>()
        .on_play_pause(move || p.set(p.get() + 1));
    Rig {
        win,
        app,
        plays,
        _dir: dir,
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.app.shutdown();
    }
}

fn wait(ms: u64) {
    mock_elapsed_time(Duration::from_millis(ms));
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
    wait(20);
    win.window()
        .dispatch_event(WindowEvent::PointerReleased { position, button });
}

#[test]
fn a_click_on_the_video_toggles_playback() {
    let r = rig();
    click(&r.win, 200.0, 200.0);
    assert_eq!(r.plays.get(), 1);
    assert!(!r.win.global::<AppState>().get_fullscreen());
}

#[test]
fn a_double_click_toggles_full_screen_and_leaves_playback_as_it_was() {
    let r = rig();
    let s = r.win.global::<AppState>();
    for full in [true, false] {
        wait(1000);
        let before = r.plays.get();
        click(&r.win, 200.0, 200.0);
        wait(60);
        click(&r.win, 200.0, 200.0);
        assert_eq!(s.get_fullscreen(), full);
        assert_eq!(r.win.window().is_fullscreen(), full);
        assert_eq!(r.plays.get() - before, 2, "two toggles cancel out");
    }
}

#[test]
fn full_screen_keeps_transport_keys_and_escape_leaves() {
    let r = rig();
    let s = r.win.global::<AppState>();
    s.invoke_toggle_fullscreen();
    press(&r.win, " ");
    assert_eq!(r.plays.get(), 1);
    // Over the hidden side panel the click still lands on the video.
    click(&r.win, 900.0, 600.0);
    assert_eq!(r.plays.get(), 2);
    press(&r.win, Key::Escape);
    assert!(!s.get_fullscreen());
    assert!(!r.win.window().is_fullscreen());
}

#[test]
fn without_media_there_is_no_full_screen() {
    let r = rig();
    let s = r.win.global::<AppState>();
    s.set_media_open(false);
    s.invoke_toggle_fullscreen();
    assert!(!s.get_fullscreen());
}

fn reject(r: &Rig, key: MessageKey) {
    on_event(&r.win, &SessionEvent::Rejected(key));
}

fn texts(r: &Rig) -> usize {
    r.win.global::<AppState>().get_toasts().row_count()
}

fn find(win: &MainWindow, label: &str) -> Option<ElementHandle> {
    ElementHandle::find_by_accessible_label(win, label).next()
}

#[test]
fn toasts_stack_to_three_without_moving_the_layout() {
    let r = rig();
    let at = || find(&r.win, "Undo").map(|e| e.absolute_position());
    let before = at();
    assert!(before.is_some());
    for key in [
        MessageKey::EditNoVideo,
        MessageKey::EditNothingSelected,
        MessageKey::SessionSaveFailed,
        MessageKey::SessionAutosaveFailed,
    ] {
        reject(&r, key);
    }
    assert_eq!(texts(&r), 3);
    reject(&r, MessageKey::SessionAutosaveFailed);
    assert_eq!(texts(&r), 3, "a repeat does not stack");
    assert_eq!(at(), before);
}

#[test]
fn notices_go_sooner_than_errors() {
    let r = rig();
    on_event(
        &r.win,
        &SessionEvent::Player(Event::Notice(MessageKey::PlayerHwFallback)),
    );
    reject(&r, MessageKey::EditNoVideo);
    wait(3900);
    assert_eq!(texts(&r), 2);
    wait(200);
    assert_eq!(texts(&r), 1);
    wait(6000);
    assert_eq!(texts(&r), 0);
}

#[test]
fn an_error_toast_closes_without_taking_focus_or_blocking_the_video() {
    let r = rig();
    reject(&r, MessageKey::EditNoVideo);
    slint::platform::update_timers_and_animations();
    click(&r.win, 40.0, 200.0);
    assert_eq!(r.plays.get(), 1, "beside the toast the video is clickable");
    let close = find(&r.win, "Dismiss").expect("close button");
    let (p, size) = (close.absolute_position(), close.size());
    wait(1000);
    click(&r.win, p.x + size.width / 2.0, p.y + size.height / 2.0);
    assert_eq!(texts(&r), 0);
    assert_eq!(r.plays.get(), 1, "the click stayed on the toast");
    press(&r.win, " ");
    assert_eq!(r.plays.get(), 2);
}

#[test]
fn leaving_full_screen_through_the_system_drops_the_overlay() {
    let r = rig();
    let s = r.win.global::<AppState>();
    s.invoke_toggle_fullscreen();
    wait(100);
    r.win.window().set_fullscreen(false);
    r.win.window().set_size(PhysicalSize::new(900, 650));
    wait(100);
    assert!(!s.get_fullscreen());
}

#[test]
fn a_click_on_the_opening_card_does_not_reach_the_video() {
    let r = rig();
    let s = r.win.global::<AppState>();
    s.invoke_toggle_fullscreen();
    click(&r.win, 350.0, 260.0);
    assert_eq!(r.plays.get(), 1, "the video is under this point");
    wait(1000);
    s.set_opening(true);
    s.set_opening_shown(true);
    wait(100);
    click(&r.win, 350.0, 260.0);
    assert_eq!(r.plays.get(), 1);
}
