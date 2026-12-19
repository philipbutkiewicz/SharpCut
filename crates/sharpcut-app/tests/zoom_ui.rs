use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use i_slint_backend_testing::{ElementHandle, ElementQuery};
use sharpcut_app::app::{AppDirs, AppHandle};
use sharpcut_app::bind::{bind_all, on_event};
use sharpcut_app::{AppState, MainWindow, SegmentRect};
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::player::{ClipSpan, Event, PresentedFrame, VideoSink};
use sharpcut_engine::project::ViewState;
use sharpcut_engine::session::SessionEvent;
use sharpcut_engine::{ClipId, Rgb, Segment, SegmentId};
use sharpcut_media::{MediaInfo, Rational, Timestamp};
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{Color, ComponentHandle, LogicalPosition, ModelRc, PhysicalSize, VecModel};

#[derive(Debug, PartialEq)]
enum Call {
    Zoom(f32, f32),
    Pan(f32),
    PanTo(f32),
    Drag(bool),
    Select(f32),
    Segment(i32),
    Rename(i32),
}

type Calls = Rc<RefCell<Vec<Call>>>;

fn window() -> (MainWindow, Calls) {
    i_slint_backend_testing::init_no_event_loop();
    let win = MainWindow::new().unwrap();
    win.window().set_size(PhysicalSize::new(1000, 600));
    let calls: Calls = Rc::default();
    let s = win.global::<AppState>();
    macro_rules! log {
        ($on:ident, |$($a:ident),*| $call:expr) => {
            let c = calls.clone();
            s.$on(move |$($a),*| c.borrow_mut().push($call));
        };
    }
    log!(on_timeline_zoom_at, |a, f| Call::Zoom(a, f));
    log!(on_timeline_pan, |d| Call::Pan(d));
    log!(on_timeline_pan_to, |p| Call::PanTo(p));
    log!(on_timeline_drag, |d| Call::Drag(d));
    log!(on_select_at, |f| Call::Select(f));
    log!(on_select_segment, |i| Call::Segment(i));
    log!(on_request_rename, |i| Call::Rename(i));
    win.show().unwrap();
    (win, calls)
}

fn find(win: &MainWindow, label: &str) -> ElementHandle {
    ElementHandle::find_by_accessible_label(win, label)
        .next()
        .unwrap_or_else(|| panic!("{label}"))
}

fn lane_point(win: &MainWindow, x: f32) -> LogicalPosition {
    LogicalPosition::new(x, find(win, "Seek").absolute_position().y + 44.0)
}

fn wheel(win: &MainWindow, at: LogicalPosition, delta_x: f32, delta_y: f32, held: Option<Key>) {
    let w = win.window();
    w.dispatch_event(WindowEvent::PointerMoved { position: at });
    if let Some(k) = held {
        w.dispatch_event(WindowEvent::KeyPressed { text: k.into() });
    }
    w.dispatch_event(WindowEvent::PointerScrolled {
        position: at,
        delta_x,
        delta_y,
    });
    if let Some(k) = held {
        w.dispatch_event(WindowEvent::KeyReleased { text: k.into() });
    }
}

fn press(win: &MainWindow, at: LogicalPosition) {
    let w = win.window();
    w.dispatch_event(WindowEvent::PointerMoved { position: at });
    w.dispatch_event(WindowEvent::PointerPressed {
        position: at,
        button: PointerEventButton::Left,
    });
}

fn release(win: &MainWindow, at: LogicalPosition) {
    win.window().dispatch_event(WindowEvent::PointerReleased {
        position: at,
        button: PointerEventButton::Left,
    });
}

fn block(start: f32, end: f32) -> SegmentRect {
    SegmentRect {
        start,
        end,
        open: false,
        name: "".into(),
        number: 1,
        index: 0,
        lane: 0,
        color: Color::from_rgb_u8(80, 140, 240),
        start_text: "a".into(),
        end_text: "b".into(),
        duration_text: "c".into(),
        selected: false,
    }
}

fn show(win: &MainWindow, rect: SegmentRect) {
    win.global::<AppState>()
        .set_segment_rects(ModelRc::new(VecModel::from(vec![rect])));
}

#[test]
fn control_wheel_zooms_around_the_pointer_over_a_block_or_the_ruler() {
    let (win, calls) = window();
    show(&win, block(0.0, 1.0));
    wheel(&win, lane_point(&win, 250.0), 0.0, 60.0, Some(Key::Control));
    let ruler = LogicalPosition::new(750.0, find(&win, "Seek").absolute_position().y - 8.0);
    wheel(&win, ruler, 0.0, -60.0, Some(Key::Control));
    assert_eq!(
        *calls.borrow(),
        vec![Call::Zoom(0.25, 1.25), Call::Zoom(0.75, 0.8)]
    );
}

#[test]
fn sideways_and_shift_wheel_pan_and_a_plain_wheel_does_not() {
    let (win, calls) = window();
    let at = lane_point(&win, 500.0);
    wheel(&win, at, -100.0, 0.0, None);
    wheel(&win, at, 0.0, 100.0, Some(Key::Shift));
    wheel(&win, at, 0.0, 100.0, None);
    assert_eq!(*calls.borrow(), vec![Call::Pan(0.1), Call::Pan(-0.1)]);
}

#[test]
fn a_block_reaching_past_both_edges_keeps_its_name_in_view_and_clickable() {
    let (win, calls) = window();
    show(&win, block(-3.0, 4.0));
    let tab = find(&win, "Rename segment: Segment 1");
    assert_eq!(tab.absolute_position().x, 0.0);
    let p = tab.absolute_position();
    let at = LogicalPosition::new(p.x + 10.0, p.y + 8.0);
    press(&win, at);
    release(&win, at);
    let lane = lane_point(&win, 900.0);
    let at = LogicalPosition::new(900.0, lane.y + 30.0);
    press(&win, at);
    release(&win, at);
    assert_eq!(*calls.borrow(), vec![Call::Rename(0), Call::Segment(0)]);
}

#[test]
fn a_block_scrolled_away_takes_no_clicks() {
    let (win, calls) = window();
    show(&win, block(-2.0, -1.0));
    let at = lane_point(&win, 1.0);
    press(&win, at);
    release(&win, at);
    assert_eq!(*calls.borrow(), vec![Call::Select(0.001)]);
}

#[test]
fn dragging_the_overview_thumb_pans() {
    let (win, calls) = window();
    let s = win.global::<AppState>();
    s.set_timeline_view_span(0.25);
    s.set_timeline_view_start(0.0);
    let bar = find(&win, "Scroll timeline");
    let y = bar.absolute_position().y + 3.0;
    // The thumb is 250 px of 1000, so it travels 750.
    let at = |x: f32| LogicalPosition::new(x, y);
    press(&win, at(100.0));
    win.window().dispatch_event(WindowEvent::PointerMoved {
        position: at(475.0),
    });
    release(&win, at(475.0));
    assert_eq!(
        *calls.borrow(),
        vec![
            Call::Drag(true),
            Call::PanTo(0.0),
            Call::PanTo(0.5),
            Call::Drag(false)
        ]
    );
}

#[test]
fn the_overview_is_hidden_at_fit() {
    let (win, _) = window();
    let shown = || ElementHandle::find_by_accessible_label(&win, "Scroll timeline").count();
    assert_eq!(shown(), 0);
    win.global::<AppState>().set_timeline_view_span(0.5);
    assert_eq!(shown(), 1);
}

#[test]
fn zooming_publishes_and_stores_the_view_and_a_new_open_keeps_a_restored_one() {
    i_slint_backend_testing::init_no_event_loop();
    let win = MainWindow::new().unwrap();
    win.window().set_size(PhysicalSize::new(1000, 600));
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
    win.show().unwrap();
    let s = win.global::<AppState>();

    on_event(
        &win,
        &SessionEvent::View(ViewState {
            zoom: 4.0,
            scroll: 0.5,
        }),
    );
    on_event(&win, &SessionEvent::Player(Event::OpenStarted));
    on_event(&win, &opened(100));
    s.invoke_timeline_resized(1000.0);
    assert_eq!(s.get_timeline_view_span(), 0.25);
    assert_eq!(s.get_position_fraction(), -2.0);
    assert!(sent.lock().unwrap().is_empty());

    s.invoke_timeline_zoom_fit();
    s.invoke_timeline_zoom_at(0.5, 2.0);
    assert_eq!(s.get_timeline_view_span(), 0.5);
    assert_eq!(
        *sent.lock().unwrap(),
        [
            "SetView(ViewState { zoom: 1.0, scroll: 0.0 })",
            "SetView(ViewState { zoom: 2.0, scroll: 0.25 })",
        ]
    );
    app.shutdown();
}

/// femtovg draws a rounded clip into a layer as large as the element, and wgpu panics
/// past its texture limit.
#[test]
fn nothing_drawn_outgrows_a_texture_at_max_zoom() {
    i_slint_backend_testing::init_no_event_loop();
    let win = MainWindow::new().unwrap();
    win.window()
        .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 2.0 });
    win.window().set_size(PhysicalSize::new(2880, 1800));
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
    win.show().unwrap();
    let s = win.global::<AppState>();
    let tb = Rational::new(1, 1_000_000);
    let cut = |id, start: i64, end: Option<i64>| Segment {
        id: SegmentId(id),
        clip: ClipId(0),
        start: Timestamp::new(start * 1_000_000, tb),
        end: end.map(|e| Timestamp::new(e * 1_000_000, tb)),
        name: String::new(),
        color: Rgb(80, 140, 240),
    };
    on_event(&win, &opened(4 * 3600));
    s.set_media_open(true);
    s.set_thumbnails_on(true);
    s.set_waveform_on(true);
    s.set_film_tile_width(0.05);
    s.set_film_tiles(ModelRc::new(VecModel::from(vec![sharpcut_app::FilmTile {
        x: 0.0,
        picture: Default::default(),
    }])));
    s.invoke_timeline_resized(1440.0);
    on_event(
        &win,
        &SessionEvent::SegmentsChanged(
            vec![cut(1, 0, Some(4 * 3600)), cut(2, 10, None)],
            Some(SegmentId(1)),
        ),
    );
    for scroll in [0.0, 0.5, 1.0] {
        on_event(&win, &SessionEvent::View(ViewState { zoom: 1e9, scroll }));
        assert!(s.get_timeline_view_span() < 0.001);
        let all = ElementQuery::from_root(&win).match_descendants().find_all();
        assert!(all.len() > 20);
        for e in all {
            let size = e.size();
            assert!(
                size.width * 2.0 <= 16384.0 && size.height * 2.0 <= 16384.0,
                "{:?} {:?} is {size:?} at scroll {scroll}",
                e.type_name(),
                e.id()
            );
        }
    }
    app.shutdown();
}

#[test]
fn only_a_left_drag_moves_the_overview() {
    let (win, calls) = window();
    let s = win.global::<AppState>();
    s.set_timeline_view_span(0.25);
    let y = find(&win, "Scroll timeline").absolute_position().y + 3.0;
    let w = win.window();
    let at = |x: f32| LogicalPosition::new(x, y);
    w.dispatch_event(WindowEvent::PointerMoved {
        position: at(100.0),
    });
    w.dispatch_event(WindowEvent::PointerPressed {
        position: at(100.0),
        button: PointerEventButton::Right,
    });
    w.dispatch_event(WindowEvent::PointerMoved {
        position: at(475.0),
    });
    w.dispatch_event(WindowEvent::PointerReleased {
        position: at(475.0),
        button: PointerEventButton::Right,
    });
    assert!(calls.borrow().is_empty(), "{:?}", calls.borrow());
}

#[test]
fn a_clock_of_the_previous_file_is_ignored_until_the_new_one_opens() {
    let (win, _) = window();
    let s = win.global::<AppState>();
    let clock = SessionEvent::Player(Event::Clock {
        position: Timestamp::new(50_000_000, Rational::new(1, 1_000_000)),
        playing: false,
    });
    on_event(&win, &opened(100));
    on_event(&win, &SessionEvent::View(ViewState::default()));
    on_event(&win, &clock);
    assert_eq!(s.get_position_fraction(), 0.0);
    on_event(&win, &opened(100));
    on_event(&win, &clock);
    assert_eq!(s.get_position_fraction(), 0.5);
}

fn opened(secs: i64) -> SessionEvent {
    let tb = Rational::new(1, 1_000_000);
    SessionEvent::Player(Event::Opened(vec![ClipSpan {
        index: 0,
        info: MediaInfo {
            container: "mp4".into(),
            duration: None,
            start: Timestamp::new(0, tb),
            video: None,
            audio_streams: 0,
            audio_tracks: Vec::new(),
            subtitle_streams: 0,
            chapters: 0,
        },
        offset: Timestamp::new(0, tb),
        duration: Timestamp::new(secs * 1_000_000, tb),
    }]))
}

struct NullSink;
impl VideoSink for NullSink {
    fn present(&self, _frame: PresentedFrame) {}
}
