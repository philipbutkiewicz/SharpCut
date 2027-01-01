use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use i_slint_backend_testing::ElementHandle;
use sharpcut_app::app::{AppDirs, AppHandle};
use sharpcut_app::bind::{bind_all, drop_files, on_event};
use sharpcut_app::{BatchRow, BatchState, JobsState, MainWindow};
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::batch::{BatchOptions, check};
use sharpcut_engine::player::{PresentedFrame, VideoSink};
use sharpcut_engine::project::{
    EndSpec, FORMAT_VERSION, MediaRef, Project, SegmentData, ViewState,
};
use sharpcut_engine::session::{BatchCommand, BatchEvent, SessionEvent, UiCommand};
use sharpcut_engine::settings::{AfterMode, ExportSettings, Settings, settings_path};
use sharpcut_engine::store::MediaIdentity;
use sharpcut_engine::{ClipId, MessageKey};
use sharpcut_media::{Rational, Timestamp};
use slint::{ComponentHandle, Model, PhysicalSize};

struct NullSink;
impl VideoSink for NullSink {
    fn present(&self, _frame: PresentedFrame) {}
}

struct Bound {
    win: MainWindow,
    app: AppHandle,
    sent: Arc<Mutex<Vec<BatchCommand>>>,
    dir: tempfile::TempDir,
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
    win.window().set_size(PhysicalSize::new(1180, 700));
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
    let sent = Arc::new(Mutex::new(Vec::new()));
    let log = sent.clone();
    app.set_tap(move |c| {
        if let UiCommand::Batch(c) = c {
            log.lock().unwrap().push(c.clone());
        }
    });
    bind_all(&win, &app);
    Bound {
        win,
        app,
        sent,
        dir,
    }
}

fn project_in(dir: &Path, stem: &str) -> PathBuf {
    let video = dir.join(format!("{stem}.mp4"));
    fs::write(&video, "video").unwrap();
    let id = MediaIdentity::of(&video).unwrap();
    let second = Rational::new(1, 1);
    let project = Project {
        format_version: FORMAT_VERSION,
        clips: vec![MediaRef {
            id: ClipId(0),
            path: id.path,
            size: id.size,
            mtime_unix_ms: id.mtime_unix_ms,
            duration: None,
        }],
        segments: vec![SegmentData {
            clip: ClipId(0),
            start: Timestamp::new(1, second),
            end: EndSpec::At(Timestamp::new(2, second)),
            name: String::new(),
            color: (0, 0, 0),
        }],
        audio_track: None,
        view: ViewState::default(),
        markers: Vec::new(),
        detections: Vec::new(),
        working_folder: None,
    };
    let path = dir.join(format!("{stem}.sharpcut"));
    project.write(&path).unwrap();
    path
}

impl Bound {
    fn state(&self) -> BatchState<'_> {
        self.win.global::<BatchState>()
    }

    fn project(&self, stem: &str) -> PathBuf {
        project_in(self.dir.path(), stem)
    }

    fn take(&self) -> Vec<BatchCommand> {
        std::mem::take(&mut self.sent.lock().unwrap())
    }

    fn answer(&self) {
        self.answer_with(false);
    }

    fn answer_with(&self, reading: bool) -> u64 {
        let Some(BatchCommand::Check {
            request_id,
            projects,
            options,
        }) = self.take().pop()
        else {
            panic!("no check");
        };
        let plan = Box::new(check(&projects, &options, &ExportSettings::default()));
        on_event(
            &self.win,
            &SessionEvent::Batch(BatchEvent::Checked {
                request_id,
                plan,
                reading,
            }),
        );
        request_id
    }

    fn rows(&self) -> Vec<BatchRow> {
        self.state().get_rows().iter().collect()
    }

    fn open_with(&self, stems: &[&str]) {
        let paths: Vec<PathBuf> = stems.iter().map(|s| self.project(s)).collect();
        self.state().invoke_open();
        drop_files(paths);
        self.answer();
    }

    fn start_enabled(&self) -> Option<bool> {
        // The cut toolbar has a "Start" too; the dialog's comes after it.
        ElementHandle::find_by_accessible_label(&self.win, "Start")
            .filter(|e| e.size().width > 0.0)
            .last()
            .expect("no Start button")
            .accessible_enabled()
    }
}

#[test]
fn dropped_projects_are_listed_and_started() {
    let b = bound();
    b.state().invoke_open();
    assert_eq!(b.start_enabled(), Some(false));
    b.open_with(&["b", "a"]);
    let rows = b.rows();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].name, "a.sharpcut");
    assert_eq!(rows[0].output, "a-cut-merged.mp4");
    assert_eq!(b.state().get_ready(), 2);
    assert_eq!(b.start_enabled(), Some(true));

    b.state().invoke_start();
    let sent = b.take();
    let Some(BatchCommand::Start(plan)) = sent.last() else {
        panic!("{sent:?}");
    };
    assert_eq!(plan.ready(), 2);
    assert!(!b.state().get_shown());
    assert!(b.win.global::<JobsState>().get_shown());
}

#[test]
fn start_waits_while_the_videos_are_read_and_what_is_lost_is_said() {
    let b = bound();
    b.open_with(&["a"]);
    b.state().invoke_changed();
    let request_id = b.answer_with(true);
    assert_eq!(b.rows().len(), 1);
    assert!(b.state().get_busy());
    assert_eq!(b.start_enabled(), Some(false));
    let read = |request_id| {
        let warnings = vec![
            MessageKey::ExportCropShows {
                container: "MPEG-TS".into(),
            },
            MessageKey::ExportRotationLost {
                container: "FLV".into(),
            },
        ];
        let event = SessionEvent::Batch(BatchEvent::LossesRead {
            request_id,
            warnings,
        });
        on_event(&b.win, &event);
        b.state().get_copy_warning()
    };
    assert_eq!(read(request_id - 1), "");
    assert_eq!(b.start_enabled(), Some(false));
    let text = "Cropped edges will show in MPEG-TS\nFLV cannot keep the rotation";
    assert_eq!(read(request_id), text);
    assert!(!b.state().get_busy());
    assert_eq!(b.start_enabled(), Some(true));
    let shown = ElementHandle::find_by_accessible_label(&b.win, text)
        .filter(|e| e.size().width > 0.0)
        .count();
    assert_eq!(shown, 1);
    b.state().invoke_changed();
    assert_eq!(b.state().get_copy_warning(), "");
}

#[test]
fn a_change_and_a_close_stop_a_check_or_reading_under_way() {
    let cancelled = |b: &Bound| {
        let sent = b.take();
        sent.iter().any(|c| matches!(c, BatchCommand::CancelCheck))
    };
    let b = bound();
    b.open_with(&["a"]);
    b.state().invoke_changed();
    assert!(!cancelled(&b));
    b.state().invoke_clear();
    assert!(cancelled(&b), "clear");
    for close in [false, true] {
        b.open_with(&["a"]);
        b.state().invoke_changed();
        b.answer_with(true);
        if close {
            b.state().invoke_close();
        } else {
            b.state().invoke_template_edited();
        }
        assert!(cancelled(&b), "close: {close}");
    }
}

#[test]
fn after_finishing_is_remembered_with_the_jobs_panel_closed_or_open() {
    thread_local!(static INIT: std::sync::Once = const { std::sync::Once::new() });
    INIT.with(|o| o.call_once(i_slint_backend_testing::init_no_event_loop));
    let mut wrong = Vec::new();
    for (stored, chosen, collapsed) in [
        (AfterMode::Keep, AfterMode::SaveList, true),
        (AfterMode::Delete, AfterMode::Keep, true),
        (AfterMode::Keep, AfterMode::SaveList, false),
        (AfterMode::Delete, AfterMode::Keep, false),
    ] {
        let case = format!("stored {stored:?}, chosen {chosen:?}, collapsed {collapsed}");
        let dir = tempfile::tempdir().unwrap();
        let file = settings_path(&dir.path().join("cfg"));
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let mut settings = Settings {
            jobs_collapsed: collapsed,
            check_for_updates: false,
            ..Settings::default()
        };
        settings.after.batch = stored;
        settings.save(&file).unwrap();

        let win = MainWindow::new().unwrap();
        win.window().set_size(PhysicalSize::new(1180, 700));
        win.show().unwrap();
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
        let deliver = || {
            let e = events.recv_timeout(Duration::from_secs(60)).expect(&case);
            on_event(&win, &e);
            e
        };
        while !matches!(deliver(), SessionEvent::SettingsChanged(_)) {}

        let state = win.global::<BatchState>();
        state.invoke_open();
        drop_files(vec![project_in(dir.path(), "a")]);
        while !state.get_can_start() {
            deliver();
        }
        // The dialog's choices, in their order.
        state.set_after(if chosen == AfterMode::Keep { 0 } else { 1 });
        state.invoke_start();
        app.shutdown();

        let saved = Settings::load(&file);
        if saved.after.batch != chosen || saved.jobs_collapsed {
            wrong.push(format!("{case}: stored {:?}", saved.after.batch));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn exact_mode_needs_one_consent() {
    let b = bound();
    b.open_with(&["a"]);
    b.state().set_cut_mode(1);
    b.state().invoke_changed();
    b.answer();
    assert!(!b.state().get_can_start());
    b.state().set_consent(true);
    b.state().invoke_changed();
    b.answer();
    assert!(b.state().get_can_start());
}

#[test]
fn an_answer_to_an_older_check_is_ignored() {
    let b = bound();
    b.open_with(&["a"]);
    b.state().invoke_changed();
    let stale = check(
        &[],
        &BatchOptions::from_settings(&ExportSettings::default()),
        &ExportSettings::default(),
    );
    on_event(
        &b.win,
        &SessionEvent::Batch(BatchEvent::Checked {
            request_id: 0,
            plan: Box::new(stale),
            reading: false,
        }),
    );
    assert_eq!(b.rows().len(), 1);
    assert!(!b.state().get_can_start());
}

#[test]
fn rows_are_removed_and_cleared() {
    let b = bound();
    b.open_with(&["a", "b"]);
    b.state().invoke_remove(0);
    assert_eq!(b.rows()[0].name, "b.sharpcut");
    b.answer();
    assert_eq!(b.rows().len(), 1);
    b.state().invoke_clear();
    assert!(b.rows().is_empty());
    assert!(!b.state().get_can_start());
    assert!(b.take().is_empty());
}

#[test]
fn a_blocked_row_says_why() {
    let b = bound();
    b.open_with(&["a"]);
    b.state().set_location(1);
    b.state().set_folder("".into());
    b.state().invoke_changed();
    b.answer();
    let row = &b.rows()[0];
    assert_eq!(row.status, 7);
    assert_eq!(
        row.problem,
        sharpcut_app::message_text::message_text(&MessageKey::ExportWorkingFolderUnset)
    );
}

#[test]
fn a_folder_that_could_not_be_read_is_said_until_the_list_is_cleared() {
    let b = bound();
    b.state().invoke_open();
    let project = b.project("a");
    drop_files(vec![b.dir.path().to_path_buf()]);
    let Some(BatchCommand::ListFolder { token, .. }) = b.take().pop() else {
        panic!("no listing");
    };
    on_event(
        &b.win,
        &SessionEvent::Batch(BatchEvent::Listed {
            token,
            projects: vec![project],
            incomplete: true,
        }),
    );
    b.answer();
    assert!(b.state().get_unread());
    assert!(!b.state().get_none_found());
    b.state().invoke_clear();
    assert!(!b.state().get_unread());
}

#[test]
fn after_finishing_travels_with_the_start_without_a_new_check() {
    use sharpcut_engine::settings::AfterMode;
    let b = bound();
    b.open_with(&["a"]);
    assert_eq!(b.state().get_after(), 0);
    b.state().set_after(2);
    assert!(b.take().is_empty(), "no recheck for this option");
    b.state().invoke_start();
    let sent = b.take();
    let Some(BatchCommand::Start(plan)) = sent.last() else {
        panic!("{sent:?}");
    };
    assert_eq!(plan.options.after, AfterMode::Delete);
}
