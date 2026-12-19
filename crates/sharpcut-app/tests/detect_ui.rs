#[path = "../../sharpcut-media/tests/support/mod.rs"]
mod samples;

use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use i_slint_backend_testing::ElementHandle;
use samples::{Sample, generate};
use sharpcut_app::app::{AppDirs, AppHandle};
use sharpcut_app::bind::{bind_all, on_event};
use sharpcut_app::{AppState, DetectState, InputsState, MainWindow, MarkersState, ViewsState};
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::detection::MarkerSpan;
use sharpcut_engine::markers::{Marker, MarkerKind};
use sharpcut_engine::player::{Event, PresentedFrame, VideoSink};
use sharpcut_engine::project::MediaRef;
use sharpcut_engine::session::{ProjectInfo, SessionEvent, UiCommand};
use sharpcut_engine::{ClipId, MessageKey, TIMELINE_BASE};
use sharpcut_media::{Rational, Timestamp};
use slint::platform::{Key, WindowEvent};
use slint::{ComponentHandle, Model, ModelRc, PhysicalSize, SharedString, VecModel};

struct NullSink;
impl VideoSink for NullSink {
    fn present(&self, _frame: PresentedFrame) {}
}

struct Bound {
    win: MainWindow,
    app: AppHandle,
    sent: Arc<Mutex<Vec<String>>>,
    events: Receiver<SessionEvent>,
    _dir: tempfile::TempDir,
}

impl Drop for Bound {
    fn drop(&mut self) {
        self.app.shutdown();
    }
}

fn bound() -> Bound {
    thread_local!(static INIT: std::sync::Once = const { std::sync::Once::new() });
    INIT.with(|o| o.call_once(i_slint_backend_testing::init_no_event_loop));
    let win = MainWindow::new().unwrap();
    win.window().set_size(PhysicalSize::new(1100, 700));
    win.show().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (tx, events) = channel();
    let tx = Mutex::new(tx);
    let app = AppHandle::start(
        AppDirs {
            config: dir.path().join("cfg"),
            data: dir.path().join("data"),
        },
        Arc::new(NullSink),
        Box::new(NullBackend::new()),
        Box::new(move |e| {
            let _ = tx.lock().unwrap().send(e);
        }),
    );
    let sent: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = sent.clone();
    app.set_tap(move |c: &UiCommand| log.lock().unwrap().push(format!("{c:?}")));
    bind_all(&win, &app);
    Bound {
        win,
        app,
        sent,
        events,
        _dir: dir,
    }
}

impl Bound {
    fn detect(&self) -> DetectState<'_> {
        self.win.global::<DetectState>()
    }

    fn markers(&self) -> MarkersState<'_> {
        self.win.global::<MarkersState>()
    }

    fn all(&self, label: &str) -> Vec<ElementHandle> {
        ElementHandle::find_by_accessible_label(&self.win, label)
            .filter(|e| e.size().width > 0.0)
            .collect()
    }

    fn click(&self, label: &str) {
        self.all(label)
            .first()
            .unwrap_or_else(|| panic!("no element {label:?}"))
            .invoke_accessible_default_action();
    }

    fn sent(&self, prefix: &str) -> Vec<String> {
        let mut sent = self.sent.lock().unwrap().clone();
        sent.retain(|c| c.starts_with(prefix));
        sent
    }

    fn open_media(&self) {
        let media = generate(Sample::H264Gop25);
        let path = self._dir.path().join("a.mp4");
        std::fs::copy(&media.path, &path).unwrap();
        self.app.send(UiCommand::OpenMedia(vec![path]));
        loop {
            let e = self.events.recv_timeout(Duration::from_secs(20)).unwrap();
            on_event(&self.win, &e);
            if matches!(e, SessionEvent::SegmentsChanged(..)) {
                return;
            }
        }
    }

    fn found(&self, spans: &[(MarkerKind, i64, i64, &str)]) {
        let spans = spans
            .iter()
            .enumerate()
            .map(|(index, &(kind, a, b, label))| MarkerSpan {
                index,
                clip: ClipId(0),
                start: Timestamp::new(a * 1_000_000, TIMELINE_BASE),
                end: Timestamp::new(b * 1_000_000, TIMELINE_BASE),
                marker: Marker {
                    kind,
                    start: Rational::new(a as i32, 1),
                    end: Rational::new(b as i32, 1),
                    label: label.into(),
                    confidence: 0.8,
                },
            })
            .collect();
        on_event(&self.win, &SessionEvent::MarkersChanged(spans));
    }
}

#[test]
fn the_tools_menu_opens_the_dialog() {
    let menu = include_str!("../ui/main.slint");
    let item = &menu[menu.find("@tr(\"Detect…\")").unwrap()..];
    let item = &item[..item.find("MenuSeparator").unwrap()];
    assert!(item.contains("root.choose(DialogId.detect)"), "{item}");
}

#[test]
fn detecting_the_current_file_sends_the_ticked_rules() {
    let b = bound();
    b.win.global::<ViewsState>().set_detect(true);
    b.win.global::<AppState>().set_media_open(true);
    b.detect().invoke_open();
    assert!(b.win.global::<AppState>().get_tool_dialog_open());
    b.click("Quiet");
    b.click("Start detection");
    let sent = b.sent("Detect");
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].contains("files: None"), "{sent:?}");
    for part in [
        "coverage: 0.98, min_secs: 0.2",
        "threshold_db: -50.0, min_secs: 1.0",
        "frozen: None, low_motion: None",
    ] {
        assert!(sent[0].contains(part), "{part}: {sent:?}");
    }
    assert!(!b.detect().get_shown());
    assert!(!b.win.global::<AppState>().get_tool_dialog_open());
}

#[test]
fn the_simple_view_runs_with_the_defaults() {
    let b = bound();
    b.open_media();
    b.detect().invoke_open();
    let rules = b.detect().get_rules();
    let mut row = rules.row_data(0).unwrap();
    row.threshold = "x".into();
    rules.set_row_data(0, row);
    b.detect().invoke_changed();
    assert!(b.detect().get_can_start(), "a hidden value");
    assert!(b.all("Minimum seconds").is_empty());
    b.detect().invoke_start();
    let sent = b.sent("Detect");
    assert!(sent[0].contains("coverage: 0.98"), "{sent:?}");
}

#[test]
fn a_bad_value_or_no_rule_blocks_the_start() {
    let b = bound();
    b.win.global::<ViewsState>().set_detect(true);
    b.win.global::<AppState>().set_media_open(true);
    b.detect().invoke_open();
    assert!(b.detect().get_can_start());
    for (threshold, minimum) in [("x", "1"), ("101", "1"), ("98", "0")] {
        let rules = b.detect().get_rules();
        let mut row = rules.row_data(0).unwrap();
        row.threshold = threshold.into();
        row.minimum = minimum.into();
        rules.set_row_data(0, row);
        b.detect().invoke_changed();
        assert!(!b.detect().get_can_start(), "{threshold} {minimum}");
    }
    b.click("Blank");
    assert!(!b.detect().get_can_start(), "nothing ticked");
}

#[test]
fn escape_closes_the_dialog() {
    let b = bound();
    b.detect().invoke_open();
    assert!(b.detect().get_shown());
    let text: SharedString = Key::Escape.into();
    b.win
        .window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    assert!(!b.detect().get_shown());
}

#[test]
fn new_markers_open_the_list_and_its_buttons_send_commands() {
    let b = bound();
    assert!(!b.markers().get_shown());
    assert!(!b.all("Hide segments").is_empty());
    b.found(&[
        (MarkerKind::Blank, 1, 2, ""),
        (MarkerKind::Quiet, 3, 4, "hum"),
    ]);
    assert!(b.markers().get_shown());
    assert_eq!(b.markers().get_lanes(), 2);
    assert!(!b.all("Hide segments").is_empty(), "beside the segments");
    assert_eq!(b.all("Blank, 00:00:01.000 - 00:00:02.000").len(), 1);

    b.click("hum, 00:00:03.000 - 00:00:04.000");
    assert!(b.sent("GoTo")[0].contains("3000000"));
    b.all("Remove marker")[1].invoke_accessible_default_action();
    assert_eq!(b.sent("RemoveMarker"), ["RemoveMarker(1)"]);
    b.click("Skip markers");
    b.click("Keep markers");
    assert_eq!(
        b.sent("CreateSegments"),
        [
            "CreateSegments { keep_markers: false }",
            "CreateSegments { keep_markers: true }"
        ]
    );
    b.click("Clear markers");
    assert_eq!(b.sent("ClearMarkers").len(), 1);

    b.click("Hide markers");
    b.found(&[(MarkerKind::Blank, 1, 2, "")]);
    assert!(!b.markers().get_shown(), "an edit leaves the list closed");
}

#[test]
fn the_lane_shows_each_marker_where_it_is() {
    let b = bound();
    b.open_media();
    b.found(&[(MarkerKind::Blank, 1, 2, "")]);
    let rects = b.markers().get_rects();
    assert_eq!(rects.row_count(), 1);
    let r = rects.row_data(0).unwrap();
    assert!(r.start > 0.0 && r.end > r.start && r.end < 1.0);
    assert_eq!(r.confidence, "80%");
    assert_eq!(b.all("Marker Blank").len(), 1);
    b.click("Marker Blank");
    assert_eq!(b.sent("GoTo").len(), 1);
}

#[test]
fn changing_a_rule_keeps_the_batch_list() {
    let b = bound();
    b.detect().invoke_open();
    assert_eq!(b.detect().get_scope(), 1);
    let inputs = b.win.global::<InputsState>();
    let file = SharedString::from("/nowhere/x.mp4");
    inputs.invoke_add_paths(ModelRc::new(VecModel::from(vec![file])));
    assert_eq!(inputs.get_rows().row_count(), 1);
    b.detect().invoke_changed();
    assert_eq!(inputs.get_rows().row_count(), 1);
}

#[test]
fn another_project_starts_without_the_list() {
    let b = bound();
    let project = |path: &str| {
        let info = ProjectInfo {
            explicit_path: None,
            clips: vec![MediaRef {
                id: ClipId(0),
                path: path.into(),
                size: 0,
                mtime_unix_ms: 0,
                duration: None,
            }],
            needs_relink: false,
            audio_track: None,
            working_folder: None,
        };
        on_event(&b.win, &SessionEvent::ProjectState(info));
    };
    project("/a.mp4");
    b.found(&[(MarkerKind::Blank, 1, 2, "")]);
    project("/a.mp4");
    assert!(b.markers().get_shown(), "saving keeps the list");
    project("/b.mp4");
    assert!(!b.markers().get_shown());
    assert_eq!(b.markers().get_rows().row_count(), 0);
}

#[test]
fn a_new_result_brings_the_list_back() {
    let b = bound();
    b.found(&[(MarkerKind::Blank, 1, 2, "")]);
    b.click("Hide markers");
    let found = MessageKey::MarkersFound { count: 1 };
    on_event(&b.win, &SessionEvent::Player(Event::Notice(found)));
    assert!(b.markers().get_shown());
}
