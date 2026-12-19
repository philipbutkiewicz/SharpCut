use std::sync::Arc;

use i_slint_backend_testing::ElementHandle;
use sharpcut_app::bind::on_event;
use sharpcut_app::{AppState, MainWindow};
use sharpcut_engine::player::{ClipSpan, Event, PresentedFrame, VideoSink};
use sharpcut_engine::project::MediaRef;
use sharpcut_engine::session::{ProjectInfo, SessionEvent};
use sharpcut_engine::{ClipId, Rgb, Segment, SegmentId, TIMELINE_BASE};
use sharpcut_media::Timestamp;
use sharpcut_testmedia::{Cont, Kind, generate};
use slint::{ComponentHandle, Model, PhysicalSize};

struct NoVideo;

impl VideoSink for NoVideo {
    fn present(&self, _frame: PresentedFrame) {}
}

fn us(us: i64) -> Timestamp {
    Timestamp::new(us, TIMELINE_BASE)
}

fn details(s: &AppState) -> Vec<(String, String)> {
    s.get_segment_details()
        .iter()
        .map(|d| (d.duration_text.into(), d.size_text.into()))
        .collect()
}

fn pair(a: &str, b: &str) -> (String, String) {
    (a.into(), b.into())
}

#[test]
fn the_list_is_sized_from_the_project_and_follows_edits_and_drags() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = generate(Kind::ClosedGop, Cont::Mp4);
    let info = sharpcut_media::probe(&fixture.path).unwrap();
    let win = MainWindow::new().unwrap();
    win.window().set_size(PhysicalSize::new(1440, 900));
    win.show().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let handle = sharpcut_app::app::AppHandle::start(
        sharpcut_app::app::AppDirs {
            config: dir.path().join("cfg"),
            data: dir.path().join("data"),
        },
        Arc::new(NoVideo),
        Box::new(sharpcut_engine::audio::NullBackend::new()),
        Box::new(|_| {}),
    );
    sharpcut_app::bind::bind_all(&win, &handle);
    let s = win.global::<AppState>();
    s.set_media_open(true);

    on_event(
        &win,
        &SessionEvent::ProjectState(ProjectInfo {
            explicit_path: None,
            clips: vec![MediaRef {
                id: ClipId(0),
                path: fixture.path.clone(),
                size: 100_000_000,
                mtime_unix_ms: 0,
                duration: None,
            }],
            needs_relink: false,
            audio_track: None,
            working_folder: None,
        }),
    );
    on_event(&win, &SessionEvent::Player(Event::OpenStarted));
    on_event(
        &win,
        &SessionEvent::Player(Event::Opened(vec![ClipSpan {
            index: 0,
            info,
            offset: us(0),
            duration: us(10_000_000),
        }])),
    );
    let seg = |id, start, end: Option<i64>| Segment {
        id: SegmentId(id),
        clip: ClipId(0),
        start: us(start),
        end: end.map(us),
        name: String::new(),
        color: Rgb(1, 2, 3),
    };
    let changed = |segments| SessionEvent::SegmentsChanged(segments, None);
    on_event(
        &win,
        &changed(vec![seg(1, 0, Some(2_000_000)), seg(2, 9_000_000, None)]),
    );
    assert_eq!(
        details(&s),
        [
            pair("00:00:02.000", "~20 MB"),
            pair("00:00:01.000", "~10 MB")
        ]
    );
    assert_eq!(s.get_segments_total_duration(), "00:00:03.000");
    assert_eq!(s.get_segments_total_size(), "~30 MB");
    let footer =
        || ElementHandle::find_by_accessible_label(&win, "Total 00:00:03.000 ~30 MB").next();
    let f = footer().unwrap();
    assert!(f.absolute_position().y + f.size().height <= 900.0);

    s.invoke_segment_drag_start(0, 1, 0.2);
    s.invoke_segment_drag_move(0.5);
    assert_eq!(details(&s)[0], pair("00:00:05.000", "~50 MB"));
    assert_eq!(s.get_segments_total_size(), "~60 MB");
    s.invoke_segment_drag_cancel();
    assert_eq!(s.get_segments_total_size(), "~30 MB");

    on_event(&win, &changed(Vec::new()));
    assert!(footer().is_none());
    assert_eq!(s.get_segments_total_size(), "");
    handle.shutdown();
}
