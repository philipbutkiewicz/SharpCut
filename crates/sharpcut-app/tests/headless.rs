#[path = "../../sharpcut-media/tests/support/mod.rs"]
mod samples;

use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use samples::{Sample, generate};
use sharpcut_app::app::{AppDirs, AppHandle};
use sharpcut_app::events::{Dispatch, forwarder};
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::player::{Event, PresentedFrame, VideoSink};
use sharpcut_engine::session::{SessionEvent, UiCommand};

#[derive(Default)]
struct RecordingSink {
    frames: Mutex<Vec<i64>>,
}

impl VideoSink for RecordingSink {
    fn present(&self, frame: PresentedFrame) {
        self.frames.lock().unwrap().push(frame.pts.pts);
    }
}

fn wait_for(what: &str, cond: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !cond() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn open_presents_a_frame_and_close_shuts_down_within_two_seconds() {
    let sample = generate(Sample::AvH264);
    let tmp = tempfile::tempdir().unwrap();
    let sink = Arc::new(RecordingSink::default());

    let (jobs_tx, jobs_rx) = mpsc::channel::<Dispatch>();
    let jobs_tx = Mutex::new(jobs_tx);
    let seen: Arc<Mutex<Vec<SessionEvent>>> = Arc::default();
    let seen_ui = seen.clone();
    let ui = std::thread::spawn(move || {
        while let Ok(job) = jobs_rx.recv() {
            job();
        }
    });
    let on_event = forwarder(
        move |job| {
            let _ = jobs_tx.lock().unwrap().send(job);
        },
        move |e| seen_ui.lock().unwrap().push(e),
    );

    let app = AppHandle::start(
        AppDirs {
            config: tmp.path().join("cfg"),
            data: tmp.path().join("data"),
        },
        sink.clone(),
        Box::new(NullBackend::new()),
        on_event,
    );
    app.send(UiCommand::OpenMedia(vec![sample.path.clone()]));
    wait_for("the first frame", || {
        !sink.frames.lock().unwrap().is_empty()
    });
    wait_for("the Opened event", || {
        seen.lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, SessionEvent::Player(Event::Opened(_))))
    });

    app.send(UiCommand::Play);
    let started = Instant::now();
    app.shutdown();
    assert!(started.elapsed() < Duration::from_secs(2));
    app.send(UiCommand::Pause);
    drop(app);
    ui.join().unwrap();
}
