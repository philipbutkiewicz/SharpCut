//! Clip names on the timeline, with events in the order the real engine sends them.

use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sharpcut_app::app::{AppDirs, AppHandle};
use sharpcut_app::bind::{bind_all, on_event};
use sharpcut_app::{AppState, MainWindow};
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::player::{Event, PresentedFrame, VideoSink};
use sharpcut_engine::session::{SessionEvent, UiCommand};
use sharpcut_testmedia::{Cont, Kind, generate};
use slint::{ComponentHandle, Model, PhysicalSize};

struct NullSink;
impl VideoSink for NullSink {
    fn present(&self, _frame: PresentedFrame) {}
}

#[test]
fn opened_clips_are_named_on_the_timeline() {
    i_slint_backend_testing::init_no_event_loop();
    let win = MainWindow::new().unwrap();
    win.window().set_size(PhysicalSize::new(1440, 900));
    win.show().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let fixture = generate(Kind::ClosedGop, Cont::Mp4);
    let paths = ["first.mp4", "second.mp4"].map(|n| {
        let p = dir.path().join(n);
        std::fs::copy(&fixture.path, &p).unwrap();
        p
    });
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
    bind_all(&win, &app);
    app.send(UiCommand::OpenMedia(paths.to_vec()));

    let end = Instant::now() + Duration::from_secs(90);
    loop {
        assert!(Instant::now() < end, "not opened");
        if let Ok(e) = events.recv_timeout(Duration::from_millis(20)) {
            on_event(&win, &e);
            if matches!(e, SessionEvent::Player(Event::Opened(_))) {
                break;
            }
        }
    }
    let marks = win.global::<AppState>().get_clip_marks();
    let names: Vec<String> = marks.iter().map(|m| m.name.to_string()).collect();
    assert_eq!(names, ["first.mp4", "second.mp4"]);
    app.shutdown();
}
