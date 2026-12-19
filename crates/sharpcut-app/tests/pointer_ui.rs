//! Wheel, hover area and segment dragging through the real window.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use i_slint_backend_testing::{ElementHandle, mock_elapsed_time};
use sharpcut_app::app::{AppDirs, AppHandle};
use sharpcut_app::bind::{bind_all, on_event};
use sharpcut_app::{AppState, MainWindow};
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::player::{ClipSpan, Event, PresentedFrame, VideoSink};
use sharpcut_engine::session::SessionEvent;
use sharpcut_engine::settings::Settings;
use sharpcut_engine::{ClipId, Rgb, Segment, SegmentId};
use sharpcut_media::{MediaInfo, Rational, Timestamp};
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, Model, PhysicalSize};

struct NullSink;
impl VideoSink for NullSink {
    fn present(&self, _frame: PresentedFrame) {}
}

struct Rig {
    win: MainWindow,
    app: AppHandle,
    sent: Arc<Mutex<Vec<String>>>,
    _dir: tempfile::TempDir,
}

fn us(secs: f64) -> Timestamp {
    Timestamp::new((secs * 1e6) as i64, Rational::new(1, 1_000_000))
}

fn segment(id: u64, start: f64, end: Option<f64>) -> Segment {
    Segment {
        id: SegmentId(id),
        clip: ClipId(0),
        start: us(start),
        end: end.map(us),
        name: String::new(),
        color: Rgb(80, 140, 240),
    }
}

/// A 1000 px window over 100 s of media, so 10 px are a second.
fn rig(segments: Vec<Segment>) -> Rig {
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
    let zero = us(0.0);
    on_event(
        &win,
        &SessionEvent::Player(Event::Opened(vec![ClipSpan {
            index: 0,
            info: MediaInfo {
                container: "mp4".into(),
                duration: None,
                start: zero,
                video: None,
                audio_streams: 0,
                audio_tracks: Vec::new(),
                subtitle_streams: 0,
                chapters: 0,
            },
            offset: zero,
            duration: us(100.0),
        }])),
    );
    on_event(&win, &SessionEvent::SegmentsChanged(segments, None));
    win.global::<AppState>().set_media_open(true);
    win.global::<AppState>().invoke_timeline_resized(1000.0);
    sent.lock().unwrap().clear();
    Rig {
        win,
        app,
        sent,
        _dir: dir,
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.app.shutdown();
    }
}

impl Rig {
    fn ruler_y(&self) -> f32 {
        ElementHandle::find_by_accessible_label(&self.win, "Seek")
            .next()
            .unwrap()
            .absolute_position()
            .y
            + 8.0
    }

    /// Below the tab of the first row.
    fn lane_y(&self) -> f32 {
        self.ruler_y() + 70.0
    }

    fn event(&self, e: WindowEvent) {
        self.win.window().dispatch_event(e);
    }

    fn moved(&self, x: f32, y: f32) {
        self.event(WindowEvent::PointerMoved {
            position: LogicalPosition::new(x, y),
        });
    }

    fn press(&self, x: f32, y: f32) {
        self.moved(x, y);
        self.event(WindowEvent::PointerPressed {
            position: LogicalPosition::new(x, y),
            button: PointerEventButton::Left,
        });
    }

    fn release(&self, x: f32, y: f32) {
        self.event(WindowEvent::PointerReleased {
            position: LogicalPosition::new(x, y),
            button: PointerEventButton::Left,
        });
    }

    fn scroll(&self, y: f32, delta_x: f32, delta_y: f32, held: Option<Key>) {
        // Past the scrub throttle.
        std::thread::sleep(Duration::from_millis(20));
        self.moved(300.0, y);
        if let Some(k) = held {
            self.event(WindowEvent::KeyPressed { text: k.into() });
        }
        self.event(WindowEvent::PointerScrolled {
            position: LogicalPosition::new(300.0, y),
            delta_x,
            delta_y,
        });
        if let Some(k) = held {
            self.event(WindowEvent::KeyReleased { text: k.into() });
        }
    }

    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.sent.lock().unwrap())
    }

    fn settle(&self) {
        mock_elapsed_time(Duration::from_millis(250));
    }
}

fn seek(secs: f64, scrub: bool) -> String {
    format!("Seek {{ target: {:?}, scrub: {scrub} }}", us(secs))
}

fn bounds(id: u64, start: f64, end: Option<f64>) -> String {
    format!(
        "SetBounds {{ id: SegmentId({id}), start: {:?}, end: {:?} }}",
        us(start),
        end.map(us)
    )
}

#[test]
fn the_wheel_moves_the_playhead_over_the_picture_and_the_timeline() {
    let r = rig(Vec::new());
    r.scroll(r.lane_y(), 0.0, 60.0, None);
    r.scroll(200.0, 0.0, 60.0, None);
    r.scroll(200.0, 0.0, 60.0, Some(Key::Alt));
    assert_eq!(
        r.take(),
        [seek(1.0, true), seek(2.0, true), seek(2.2, true)]
    );
    r.settle();
    assert_eq!(r.take(), [seek(2.2, false)]);

    // Zoom and panning gestures do not move it.
    r.scroll(200.0, 0.0, 60.0, Some(Key::Control));
    r.scroll(r.lane_y(), -60.0, 5.0, None);
    r.scroll(r.lane_y(), 0.0, 60.0, Some(Key::Shift));
    assert!(r.take().iter().all(|c| !c.starts_with("Seek")));

    on_event(
        &r.win,
        &SessionEvent::SettingsChanged(Settings {
            wheel_step_ms: 5000,
            ..Settings::default()
        }),
    );
    r.scroll(r.lane_y(), 0.0, 30.0, None);
    assert!(r.take().is_empty(), "half a notch");
    r.scroll(r.lane_y(), 0.0, 30.0, None);
    assert_eq!(r.take(), [seek(5.0, true)]);

    on_event(
        &r.win,
        &SessionEvent::SettingsChanged(Settings {
            wheel_step_ms: 1000,
            wheel_reverse: true,
            ..Settings::default()
        }),
    );
    r.scroll(r.lane_y(), 0.0, 60.0, None);
    assert_eq!(r.take(), [seek(4.0, true)]);
}

#[test]
fn the_preview_follows_the_pointer_over_the_ruler_only() {
    let r = rig(vec![segment(1, 10.0, Some(30.0))]);
    let over: Rc<RefCell<Vec<bool>>> = Rc::default();
    let log = over.clone();
    r.win
        .global::<AppState>()
        .on_timeline_hover(move |_, over| log.borrow_mut().push(over));
    r.moved(150.0, r.ruler_y());
    assert_eq!(over.borrow().last(), Some(&true));
    r.moved(150.0, r.lane_y());
    assert_eq!(over.borrow().last(), Some(&false));
    r.moved(600.0, r.lane_y());
    assert_eq!(over.borrow().last(), Some(&false));
    r.moved(600.0, r.ruler_y());
    assert_eq!(over.borrow().last(), Some(&true));
}

#[test]
fn a_click_on_a_block_selects_and_a_small_shake_is_still_a_click() {
    let r = rig(vec![segment(1, 10.0, Some(30.0))]);
    let y = r.lane_y();
    r.press(200.0, y);
    r.moved(203.0, y);
    r.release(203.0, y);
    let selected: Rc<RefCell<Vec<i32>>> = Rc::default();
    assert_eq!(r.take(), ["SelectSegment(SegmentId(1))"]);
    let log = selected.clone();
    r.win
        .global::<AppState>()
        .on_request_rename(move |i| log.borrow_mut().push(i));
    r.press(110.0, y - 30.0);
    r.release(110.0, y - 30.0);
    assert_eq!(*selected.borrow(), [0]);
    assert!(r.take().is_empty());
}

#[test]
fn dragging_a_block_moves_it_live_and_edits_once_on_release() {
    let r = rig(vec![
        segment(1, 10.0, Some(30.0)),
        segment(2, 50.0, Some(70.0)),
    ]);
    let y = r.lane_y();
    let row = |i| {
        r.win
            .global::<AppState>()
            .get_segment_rects()
            .row_data(i)
            .unwrap()
    };
    r.press(200.0, y);
    r.moved(300.0, y);
    assert_eq!((row(0).start, row(0).end), (0.2, 0.4));
    r.moved(600.0, y);
    // Over the other block, in its own row still.
    assert_eq!((row(0).start, row(0).lane), (0.5, 0));
    assert!(r.take().iter().all(|c| c.starts_with("Seek")));
    r.release(600.0, y);
    let sent = r.take();
    assert_eq!(sent, [bounds(1, 50.0, Some(70.0)), seek(50.0, false)]);
}

#[test]
fn dragging_an_edge_changes_one_time() {
    let r = rig(vec![segment(1, 10.0, Some(30.0))]);
    let y = r.lane_y();
    r.press(102.0, y);
    r.moved(152.0, y);
    r.release(152.0, y);
    assert_eq!(
        r.take()[1..],
        [bounds(1, 15.0, Some(30.0)), seek(15.0, false)]
    );
    on_event(
        &r.win,
        &SessionEvent::SegmentsChanged(vec![segment(1, 15.0, Some(30.0))], None),
    );
    r.press(298.0, y);
    r.moved(398.0, y);
    r.release(398.0, y);
    assert_eq!(
        r.take()[1..],
        [bounds(1, 15.0, Some(40.0)), seek(40.0, false)]
    );
}

#[test]
fn an_open_segment_gets_an_end_by_dragging_it() {
    let r = rig(vec![segment(1, 10.0, None)]);
    let y = r.lane_y();
    r.press(998.0, y);
    r.moved(498.0, y);
    r.release(498.0, y);
    assert_eq!(
        r.take()[1..],
        [bounds(1, 10.0, Some(50.0)), seek(50.0, false)]
    );
}

#[test]
fn escape_gives_up_a_drag() {
    let r = rig(vec![segment(1, 10.0, Some(30.0))]);
    let y = r.lane_y();
    let row = || {
        r.win
            .global::<AppState>()
            .get_segment_rects()
            .row_data(0)
            .unwrap()
    };
    r.press(200.0, y);
    r.moved(300.0, y);
    r.take();
    r.event(WindowEvent::KeyPressed {
        text: Key::Escape.into(),
    });
    assert_eq!(r.take(), [seek(0.0, false)]);
    assert_eq!(row().start, 0.1);
    r.moved(400.0, y);
    r.release(400.0, y);
    assert!(r.take().is_empty());
    assert_eq!(row().start, 0.1);
}

#[test]
fn empty_lane_space_scrubs() {
    let r = rig(vec![segment(1, 10.0, Some(30.0))]);
    let y = r.lane_y();
    r.press(500.0, y);
    std::thread::sleep(Duration::from_millis(20));
    r.moved(600.0, y);
    r.release(600.0, y);
    let sent = r.take();
    assert_eq!(sent[0], seek(50.0, true));
    // The second is a few microseconds off 60 s, from the pointer fraction.
    assert!(sent[1].starts_with("Seek { target: Timestamp { pts: 6000000"));
    assert!(sent.iter().any(|c| c.ends_with("scrub: false }")));
}

#[test]
fn a_segment_added_or_removed_ends_the_drag() {
    let r = rig(vec![segment(1, 10.0, Some(30.0))]);
    let y = r.lane_y();
    r.press(200.0, y);
    r.moved(300.0, y);
    on_event(&r.win, &SessionEvent::SegmentsChanged(Vec::new(), None));
    r.release(300.0, y);
    assert!(!r.win.global::<AppState>().get_segment_dragging());
    assert!(r.take().iter().all(|c| !c.starts_with("SetBounds")));
}

#[test]
fn collapsing_the_timeline_ends_a_drag() {
    let r = rig(vec![segment(1, 10.0, Some(30.0))]);
    let y = r.lane_y();
    let a = r.win.global::<AppState>();
    r.press(200.0, y);
    r.moved(300.0, y);
    r.take();
    a.set_timeline_collapsed(true);
    slint::platform::update_timers_and_animations();
    assert!(!a.get_segment_dragging());
    assert_eq!(r.take(), [seek(0.0, false)]);
    r.release(300.0, y);
    assert!(r.take().is_empty());
}

#[test]
fn a_click_on_a_short_row_selects_instead_of_renaming() {
    let overlapping = (1..=4).map(|i| segment(i, 10.0, Some(30.0))).collect();
    let r = rig(overlapping);
    let renames: Rc<RefCell<Vec<i32>>> = Rc::default();
    let log = renames.clone();
    r.win
        .global::<AppState>()
        .on_request_rename(move |i| log.borrow_mut().push(i));
    // The first row's block, near its top.
    let y = r.ruler_y() + 26.0;
    r.press(150.0, y);
    r.release(150.0, y);
    assert!(renames.borrow().is_empty());
    assert_eq!(r.take(), ["SelectSegment(SegmentId(1))"]);
}

/// The centre of the last element with this label.
fn centre(win: &MainWindow, label: &str) -> Option<(f32, f32)> {
    ElementHandle::find_by_accessible_label(win, label)
        .last()
        .map(|e| {
            let (p, s) = (e.absolute_position(), e.size());
            (p.x + s.width / 2.0, p.y + s.height / 2.0)
        })
}

#[test]
fn the_row_buttons_stay_under_the_pointer_and_take_the_click() {
    let r = rig(vec![
        segment(1, 10.0, Some(30.0)),
        segment(2, 50.0, Some(70.0)),
    ]);
    // The timeline block has the same label; the list row is the higher one.
    let row =
        ElementHandle::find_by_accessible_label(&r.win, "Segment 2, 00:00:50.000 - 00:01:10.000")
            .min_by(|a, b| a.absolute_position().y.total_cmp(&b.absolute_position().y))
            .unwrap();
    let x = row.absolute_position().x + 40.0;
    let y = row.absolute_position().y + row.size().height - 8.0;
    for (label, sends) in [
        ("Move up", "Reorder { id: SegmentId(2), index: 0 }"),
        ("Delete", "RemoveSegment(SegmentId(2))"),
    ] {
        r.moved(x, y);
        let (bx, by) = centre(&r.win, label).unwrap();
        // Several events, as a real pointer gives; the buttons must not come and go.
        for step in 0..4 {
            r.moved(bx - 3.0 + step as f32, by);
            assert_eq!(centre(&r.win, label), Some((bx, by)), "{label} {step}");
        }
        r.press(bx, by);
        r.release(bx, by);
        assert_eq!(r.take(), [sends], "{label}");
    }
}

#[test]
fn a_hairline_block_can_still_be_clicked() {
    let r = rig(vec![segment(1, 10.0, Some(10.1))]);
    let y = r.lane_y();
    r.press(104.0, y);
    r.release(104.0, y);
    assert_eq!(r.take(), ["SelectSegment(SegmentId(1))"]);
}

#[test]
fn a_block_too_narrow_for_its_name_selects_from_the_top_too() {
    let r = rig(vec![segment(1, 10.0, Some(12.0))]);
    let renames: Rc<RefCell<Vec<i32>>> = Rc::default();
    let log = renames.clone();
    r.win
        .global::<AppState>()
        .on_request_rename(move |i| log.borrow_mut().push(i));
    let y = r.lane_y() - 30.0;
    r.press(110.0, y);
    r.release(110.0, y);
    assert!(renames.borrow().is_empty());
    assert_eq!(r.take(), ["SelectSegment(SegmentId(1))"]);
}

#[test]
fn clear_all_segments_is_one_command() {
    let r = rig(vec![segment(1, 10.0, Some(30.0))]);
    r.win.global::<AppState>().invoke_clear_segments();
    assert_eq!(r.take(), ["ClearSegments"]);
}
