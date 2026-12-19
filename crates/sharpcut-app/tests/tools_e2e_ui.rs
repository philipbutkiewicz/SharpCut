//! The tool dialogs against the real engine: open, plan, start, job done, output read back.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use i_slint_backend_testing::ElementHandle;
use sharpcut_app::app::{AppDirs, AppHandle};
use sharpcut_app::bind::{bind_all, on_event};
use sharpcut_app::{
    ChaptersState, InputsState, JobsState, MainWindow, MergeState, OptionsState, RemuxState,
    TranscodeState,
};
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::player::{PresentedFrame, VideoSink};
use sharpcut_engine::session::{SessionEvent, UiCommand};
use sharpcut_media::{Rational, Timestamp};
use sharpcut_testmedia::{Cont, Kind, generate, inspect, x264_or_skip};
use slint::{ComponentHandle, Model, ModelRc, PhysicalSize, SharedString, VecModel};

struct NullSink;
impl VideoSink for NullSink {
    fn present(&self, _frame: PresentedFrame) {}
}

struct Real {
    win: MainWindow,
    app: AppHandle,
    events: Receiver<SessionEvent>,
    dir: tempfile::TempDir,
}

impl Drop for Real {
    fn drop(&mut self) {
        self.app.shutdown();
    }
}

fn real() -> Real {
    thread_local!(static INIT: std::sync::Once = const { std::sync::Once::new() });
    INIT.with(|o| o.call_once(i_slint_backend_testing::init_no_event_loop));
    let win = MainWindow::new().unwrap();
    win.window().set_size(PhysicalSize::new(1180, 760));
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
    bind_all(&win, &app);
    Real {
        win,
        app,
        events,
        dir,
    }
}

impl Real {
    /// Hands session events to the window until `done`.
    fn until(&self, what: &str, done: impl Fn(&MainWindow) -> bool) {
        let end = Instant::now() + Duration::from_secs(90);
        while !done(&self.win) {
            assert!(Instant::now() < end, "timed out: {what}");
            if let Ok(e) = self.events.recv_timeout(Duration::from_millis(20)) {
                on_event(&self.win, &e);
            }
        }
    }

    /// Pumps events until the opened clip takes segment edits.
    fn editable(&self) {
        loop {
            let e = self
                .events
                .recv_timeout(Duration::from_secs(90))
                .expect("no editor");
            on_event(&self.win, &e);
            if matches!(e, SessionEvent::SegmentsChanged(..)) {
                return;
            }
        }
    }

    /// A 12 s clip of its own.
    fn clip(&self, name: &str) -> PathBuf {
        let out = self.dir.path().join(name);
        std::fs::create_dir_all(out.parent().unwrap()).unwrap();
        std::fs::copy(&generate(Kind::ClosedGop, Cont::Mp4).path, &out).unwrap();
        out
    }

    fn add(&self, paths: &[&Path]) {
        let paths: Vec<SharedString> = paths.iter().map(|p| p.to_str().unwrap().into()).collect();
        self.win
            .global::<InputsState>()
            .invoke_add_paths(ModelRc::new(VecModel::from(paths)));
    }

    fn rows(&self) -> Vec<String> {
        let rows = self.win.global::<InputsState>().get_rows();
        rows.iter().map(|r| r.name.to_string()).collect()
    }

    /// Every queued job ends done; returns their number.
    fn finished(&self) -> usize {
        self.until("jobs done", |w| {
            let rows = w.global::<JobsState>().get_rows();
            rows.row_count() > 0 && rows.iter().all(|r| r.state >= 2)
        });
        let rows = self.win.global::<JobsState>().get_rows();
        for r in rows.iter() {
            assert_eq!(r.state, 2, "{}: {}", r.title, r.error);
        }
        rows.row_count()
    }
}

fn texts(model: ModelRc<SharedString>) -> String {
    model.iter().collect::<Vec<_>>().join("\n")
}

fn check_video(path: &Path, seconds: i64) {
    let f = inspect(path);
    assert_eq!(f.decode_errors, 0, "{}", path.display());
    let video = f.video_pts_us.len() as i64;
    assert!((video - seconds * 30).abs() <= 2, "{video} frames");
}

#[test]
fn remux_dialog_runs_and_lists_what_overwrite_replaces() {
    if !x264_or_skip() {
        return;
    }
    let r = real();
    let src = r.clip("a.mp4");
    let out = r.dir.path().join("a-remuxed.mp4");
    std::fs::write(&out, b"old").unwrap();
    r.win.global::<RemuxState>().invoke_open();
    r.add(&[&src]);
    let s = r.win.global::<RemuxState>();
    s.set_on_exists(1);
    s.invoke_changed();
    r.until("plan", |w| {
        let s = w.global::<RemuxState>();
        s.get_can_start()
            && s.get_issues()
                .iter()
                .any(|i| i.text.contains("a-remuxed.mp4"))
    });
    s.invoke_start();
    assert_eq!(r.finished(), 1);
    assert!(!s.get_shown());
    check_video(&out, 12);
}

#[test]
fn merge_dialog_takes_a_folder_and_joins_it() {
    if !x264_or_skip() {
        return;
    }
    let r = real();
    r.clip("in/a.mp4");
    r.clip("in/b.mp4");
    r.win.global::<MergeState>().invoke_open();
    r.add(&[&r.dir.path().join("in")]);
    assert_eq!(r.rows(), ["a.mp4", "b.mp4"]);
    r.until("plan", |w| w.global::<MergeState>().get_can_start());
    let s = r.win.global::<MergeState>();
    s.invoke_start();
    assert_eq!(r.finished(), 1);
    // The name carries the time of the start.
    let out = std::fs::read_dir(r.dir.path().join("in"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.to_string_lossy().contains("merged"))
        .expect("output");
    check_video(&out, 24);
}

#[test]
fn transcode_dialog_prefills_open_clips_and_encodes() {
    if !x264_or_skip() {
        return;
    }
    let r = real();
    let src = r.clip("a.mp4");
    r.app.send(UiCommand::OpenMedia(vec![src]));
    r.until("project", |w| {
        !w.global::<sharpcut_app::AppState>()
            .get_project_title()
            .is_empty()
    });
    let s = r.win.global::<TranscodeState>();
    s.invoke_open();
    assert_eq!(r.rows(), ["a.mp4"]);
    r.until("plan", |w| w.global::<TranscodeState>().get_can_start());
    assert!(!r.win.global::<OptionsState>().get_estimate().is_empty());

    r.win.window().set_size(PhysicalSize::new(1000, 520));
    let label = format!(
        "Estimated size: {}",
        r.win.global::<OptionsState>().get_estimate()
    );
    let note = ElementHandle::find_by_accessible_label(&r.win, &label)
        .next()
        .expect("estimate");
    assert!(note.absolute_position().y + note.size().height <= 520.0);

    let out = r.dir.path().join(s.get_first_output().as_str());
    s.invoke_start();
    assert_eq!(r.finished(), 1);
    check_video(&out, 12);
    assert_eq!(texts(s.get_errors()), "");
}

#[test]
fn remux_dialog_prefills_open_clips() {
    if !x264_or_skip() {
        return;
    }
    let r = real();
    r.app
        .send(UiCommand::OpenMedia(vec![r.clip("a.mp4"), r.clip("b.mp4")]));
    r.until("project", |w| {
        !w.global::<sharpcut_app::AppState>()
            .get_project_title()
            .is_empty()
    });
    r.win.global::<RemuxState>().invoke_open();
    assert_eq!(r.rows(), ["a.mp4", "b.mp4"]);
}

#[test]
fn chapters_dialog_saves_the_segments() {
    if !x264_or_skip() {
        return;
    }
    let r = real();
    r.app.send(UiCommand::OpenMedia(vec![r.clip("a.mp4")]));
    // Segments can be set once the clip is read.
    r.editable();
    let at = |s: i64| Timestamp::new(s, Rational::new(1, 1));
    for (from, to) in [(0, 4), (6, 10)] {
        r.app.send(UiCommand::SetStartAt(at(from)));
        r.app.send(UiCommand::SetEndAt(at(to)));
    }
    r.until("segments", |w| {
        w.global::<sharpcut_app::AppState>()
            .get_segments()
            .row_count()
            == 2
    });
    let s = r.win.global::<ChaptersState>();
    s.invoke_open(1);
    r.until("chapters", |w| {
        let s = w.global::<ChaptersState>();
        s.get_ready() && s.get_preview().lines().count() >= 2
    });
    let out = r.dir.path().join("chapters.csv");
    s.invoke_save_to(out.to_str().unwrap().into());
    r.until("saved", |w| {
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
        w.global::<ChaptersState>().get_status() >= 2
    });
    assert_eq!(s.get_status(), 2, "{}", s.get_error());
    let text = std::fs::read_to_string(&out).unwrap();
    assert!(text.contains("00:00:06"), "{text}");
}
