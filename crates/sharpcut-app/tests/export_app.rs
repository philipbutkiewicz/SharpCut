//! Export through the real app: window, binders, Session and files on disk.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use i_slint_backend_testing::{ElementHandle, mock_elapsed_time};
use sharpcut_app::app::{AppDirs, AppHandle};
use sharpcut_app::bind::{self, bind_all};
use sharpcut_app::{AppState, MainWindow};
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::export::types::{ExportReport, PartResult};
use sharpcut_engine::player::{Event, PresentedFrame, VideoSink};
use sharpcut_engine::session::{SessionEvent, UiCommand};
use sharpcut_media::{Rational, Timestamp};
use sharpcut_testmedia::{Cont, Fixture, Kind, assert_clean, generate, inspect};
use slint::platform::{Key, WindowEvent};
use slint::{ComponentHandle, Model, PhysicalSize, SharedString};

struct NullSink;
impl VideoSink for NullSink {
    fn present(&self, _frame: PresentedFrame) {}
}

struct Rig {
    win: MainWindow,
    app: AppHandle,
    events: Receiver<SessionEvent>,
    dir: tempfile::TempDir,
}

impl Drop for Rig {
    fn drop(&mut self) {
        // Its last write must not come after the folder is gone.
        self.app.shutdown();
    }
}

fn copy_to(dir: &Path, fixture: &Fixture) -> PathBuf {
    let media = dir.join(fixture.path.file_name().unwrap());
    fs::copy(&fixture.path, &media).unwrap();
    media
}

fn ms(v: i64) -> Timestamp {
    Timestamp::new(v, Rational::new(1, 1000))
}

impl Rig {
    fn open(kind: Kind, cont: Cont) -> Rig {
        i_slint_backend_testing::init_no_event_loop();
        let win = MainWindow::new().unwrap();
        win.window().set_size(PhysicalSize::new(1200, 800));
        win.show().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let media = copy_to(dir.path(), &generate(kind, cont));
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
        let rig = Rig {
            win,
            app,
            events,
            dir,
        };
        rig.app.send(UiCommand::OpenMedia(vec![media]));
        rig.until(|e| matches!(e, SessionEvent::Player(Event::Opened(_))));
        rig.until(|e| matches!(e, SessionEvent::UndoState { .. }));
        rig
    }

    fn state(&self) -> AppState<'_> {
        self.win.global::<AppState>()
    }

    /// Hands events to the binders until one matches.
    fn until(&self, mut done: impl FnMut(&SessionEvent) -> bool) -> SessionEvent {
        loop {
            let e = self
                .events
                .recv_timeout(Duration::from_secs(30))
                .expect("event");
            bind::on_event(&self.win, &e);
            slint::platform::update_timers_and_animations();
            if done(&e) {
                return e;
            }
        }
    }

    fn edit(&self, at_ms: i64, command: UiCommand) {
        self.app.send(UiCommand::Seek {
            target: ms(at_ms),
            scrub: false,
        });
        self.app.send(command);
        self.until(|e| matches!(e, SessionEvent::UndoState { .. }));
    }

    /// 1..3 s and 5.5..7 s.
    fn mark_two_segments(&self) {
        self.edit(1000, UiCommand::InsertCut);
        self.edit(3000, UiCommand::SetEnd);
        self.edit(5500, UiCommand::InsertCut);
        self.edit(7000, UiCommand::SetEnd);
    }

    fn press(&self, text: impl Into<SharedString>) {
        let text = text.into();
        let w = self.win.window();
        w.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        w.dispatch_event(WindowEvent::KeyReleased { text });
        slint::platform::update_timers_and_animations();
    }

    fn mod_e(&self) {
        let w = self.win.window();
        let control: SharedString = Key::Control.into();
        w.dispatch_event(WindowEvent::KeyPressed {
            text: control.clone(),
        });
        self.press("e");
        w.dispatch_event(WindowEvent::KeyReleased { text: control });
        slint::platform::update_timers_and_animations();
    }

    fn click(&self, label: &str) {
        let shown = ElementHandle::find_by_accessible_label(&self.win, label)
            .find(|e| e.size().width > 0.0 && e.size().height > 0.0)
            .unwrap_or_else(|| panic!("no visible {label}"));
        shown.invoke_accessible_default_action();
        slint::platform::update_timers_and_animations();
    }

    /// Waits for the answer to the dialog's latest request.
    fn planned(&self) {
        self.until(|e| matches!(e, SessionEvent::ExportPlan(_)));
    }

    fn open_dialog(&self) {
        self.mod_e();
        assert!(self.state().get_export_open(), "Mod+E opens the dialog");
        self.planned();
    }

    fn change(&self, set: impl FnOnce(&AppState)) {
        set(&self.state());
        self.state().invoke_export_changed();
        mock_elapsed_time(Duration::from_millis(200));
        slint::platform::update_timers_and_animations();
        self.planned();
    }

    fn start(&self) {
        assert!(self.state().get_export_can_start(), "{:?}", self.blockers());
        self.press(Key::Return);
        assert!(!self.state().get_export_open());
        assert!(self.state().get_export_progress_open());
    }

    fn done(&self) -> ExportReport {
        let e = self.until(|e| matches!(e, SessionEvent::ExportDone(..)));
        match e {
            SessionEvent::ExportDone(_, r) => r,
            _ => unreachable!(),
        }
    }

    fn blockers(&self) -> Vec<String> {
        self.state()
            .get_export_blockers()
            .iter()
            .map(|b| b.text.into())
            .collect()
    }

    fn part_files(&self) -> usize {
        fs::read_dir(self.dir.path())
            .unwrap()
            .filter(|e| {
                let name = e.as_ref().unwrap().file_name();
                let name = name.to_string_lossy();
                name.ends_with(".part") && !name.starts_with("._")
            })
            .count()
    }
}

fn assert_outputs_clean(report: &ExportReport) {
    assert!(report.error.is_none() && !report.cancelled, "{report:?}");
    for output in &report.outputs {
        let found = inspect(&output.path);
        assert_clean(&found);
        assert!(!found.frame_counters.is_empty());
    }
}

#[test]
fn export_dialog_to_files_on_disk_keyframe_separate() {
    let rig = Rig::open(Kind::ClosedGop, Cont::Mp4);
    rig.mark_two_segments();
    rig.open_dialog();
    rig.change(|s| s.set_export_mode(0));
    rig.start();
    let report = rig.done();
    assert_eq!(report.outputs.len(), 2);
    assert_outputs_clean(&report);
    assert!(rig.state().get_export_done());
    let rows = rig.state().get_export_results();
    assert_eq!(rows.iter().filter(|r| !r.name.is_empty()).count(), 2);
    assert!(
        ElementHandle::find_by_accessible_label(&rig.win, "Show in folder")
            .next()
            .is_some()
    );
    assert_eq!(rig.part_files(), 0);

    // The keyboard is back with the main window once the result is closed.
    rig.press(Key::Escape);
    assert!(!rig.state().get_export_progress_open());
    rig.mod_e();
    assert!(rig.state().get_export_open());
    rig.press(Key::Escape);
    assert!(!rig.state().get_export_open());
    rig.mod_e();
    assert!(rig.state().get_export_open());
}

#[test]
fn consent_flow_exact_mkv_then_decodes_clean() {
    let rig = Rig::open(Kind::ClosedGop, Cont::Mkv);
    rig.mark_two_segments();
    rig.open_dialog();
    rig.change(|s| s.set_export_cut_mode(1));
    assert!(rig.state().get_export_consent().row_count() > 0);
    assert!(!rig.state().get_export_can_start());
    rig.click("Re-encode start");
    mock_elapsed_time(Duration::from_millis(200));
    slint::platform::update_timers_and_animations();
    rig.planned();
    rig.start();
    assert_outputs_clean(&rig.done());
    assert_eq!(rig.part_files(), 0);
}

#[test]
fn merge_with_chapters_has_chapters() {
    let rig = Rig::open(Kind::ClosedGop, Cont::Mp4);
    rig.mark_two_segments();
    rig.open_dialog();
    rig.change(|s| s.set_export_mode(1));
    assert!(rig.state().get_export_chapters());
    rig.start();
    let report = rig.done();
    assert_eq!(report.outputs.len(), 1);
    assert_outputs_clean(&report);
    assert_eq!(inspect(&report.outputs[0].path).chapters.len(), 2);
}

#[test]
fn open_ended_segment_blocks_and_is_named() {
    let rig = Rig::open(Kind::ClosedGop, Cont::Mp4);
    rig.edit(1000, UiCommand::SetStartAt(ms(1000)));
    rig.open_dialog();
    assert!(!rig.state().get_export_can_start());
    let blockers = rig.blockers();
    assert!(
        blockers.iter().any(|b| b == "Segment 1 has no end"),
        "{blockers:?}"
    );
    rig.press(Key::Return);
    assert!(rig.state().get_export_open() && !rig.state().get_export_progress_open());
}

#[test]
fn failed_export_shows_its_error_in_the_result() {
    let rig = Rig::open(Kind::ClosedGop, Cont::Mp4);
    rig.mark_two_segments();
    rig.open_dialog();
    let media = rig.dir.path().read_dir().unwrap();
    let media = media
        .map(|e| e.unwrap().path())
        .find(|p| {
            p.extension().is_some_and(|x| x == "mp4")
                && !p.file_name().unwrap().to_string_lossy().starts_with("._")
        })
        .unwrap();
    // Truncated, not removed: Windows cannot delete a file that is open.
    fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(media)
        .unwrap();
    rig.start();
    let report = rig.done();
    assert!(report.error.is_some(), "{report:?}");
    assert!(rig.state().get_export_done());
    assert!(rig.state().get_export_summary().lines().count() >= 2);
    rig.click("Close");
    assert!(!rig.state().get_export_progress_open());
}

#[test]
fn cancel_from_progress_dialog_leaves_no_part_files() {
    let rig = Rig::open(Kind::LongSparse, Cont::Mp4);
    // Many outputs, so that the job is still running when Cancel arrives.
    rig.edit(0, UiCommand::InsertCut);
    for i in 1..150 {
        rig.edit(i * 10_000, UiCommand::SplitCut);
    }
    let mut attempts = 0;
    let report = loop {
        rig.open_dialog();
        rig.start();
        // Straight from the channel: settling the UI takes longer than the rest of the export.
        while !matches!(
            rig.events
                .recv_timeout(Duration::from_secs(30))
                .expect("event"),
            SessionEvent::ExportProgress(..)
        ) {}
        // What the Cancel button calls.
        rig.state().invoke_export_cancel();
        assert!(rig.state().get_export_cancelling());
        let report = rig.done();
        if report.cancelled {
            break report;
        }
        // Done before the cancel arrived: again.
        attempts += 1;
        assert!(attempts < 20, "never cancelled in time");
        assert_eq!(rig.part_files(), 0);
        for output in &report.outputs {
            fs::remove_file(&output.path).unwrap();
        }
        rig.press(Key::Escape);
    };
    assert!(rig.state().get_export_done());
    assert!(report.outputs.iter().any(|o| {
        o.parts
            .iter()
            .any(|(_, r)| matches!(r, PartResult::Skipped))
    }));
    assert_eq!(rig.part_files(), 0);
}

#[test]
fn export_smoke_flag_parses_and_runs() {
    let dir = tempfile::tempdir().unwrap();
    let media = copy_to(dir.path(), &generate(Kind::ClosedGop, Cont::Mp4));
    let out = dir.path().join("out");
    let run = |args: &[&Path]| {
        let started = Instant::now();
        let output = Command::new(env!("CARGO_BIN_EXE_sharpcut-app"))
            .args(args)
            .env("SHARPCUT_CONFIG_DIR", dir.path().join("cfg"))
            .env("SHARPCUT_DATA_DIR", dir.path().join("data"))
            .output()
            .unwrap();
        assert!(started.elapsed() < Duration::from_secs(60));
        (
            output.status.code(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
        )
    };
    let (code, text) = run(&[Path::new("--export-smoke"), &out, &media]);
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains("EXPORT_RESULT ok=1 failed=0"), "{text}");
    let file = out
        .read_dir()
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| !p.file_name().unwrap().to_string_lossy().starts_with("._"))
        .unwrap();
    assert_clean(&inspect(&file));

    let (code, text) = run(&[Path::new("--export-smoke"), &out, &out.join("missing.mp4")]);
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains("EXPORT_RESULT ok=0 failed=0"), "{text}");
}
