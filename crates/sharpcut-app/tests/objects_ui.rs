use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use i_slint_backend_testing::{ElementHandle, mock_elapsed_time};
use sharpcut_app::app::{AppDirs, AppHandle};
use sharpcut_app::bind::{bind_all, on_event};
use sharpcut_app::{AppState, JobsState, MainWindow, ModelsState, ObjectsState, ViewsState};
use sharpcut_engine::MessageKey;
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::detect::FrameBoxes;
use sharpcut_engine::ml::Detection;
use sharpcut_engine::ml::testmodel;
use sharpcut_engine::player::{Event, PresentedFrame, VideoSink};
use sharpcut_engine::project::MediaRef;
use sharpcut_engine::session::ClipDetections;
use sharpcut_engine::session::{ProjectInfo, SessionEvent};
use sharpcut_engine::{ClipId, TIMELINE_BASE};
use sharpcut_media::Timestamp;
use sharpcut_testmedia::ffmpeg_bin;
use slint::{ComponentHandle, Model, PhysicalSize};

struct NullSink;
impl VideoSink for NullSink {
    fn present(&self, _frame: PresentedFrame) {}
}

struct Bound {
    win: MainWindow,
    app: AppHandle,
    sent: Arc<Mutex<Vec<String>>>,
    events: Receiver<SessionEvent>,
    /// Markers counted by the engine's notices.
    found: std::cell::Cell<Option<usize>>,
    dir: tempfile::TempDir,
}

impl Drop for Bound {
    fn drop(&mut self) {
        self.app.shutdown();
    }
}

impl Bound {
    fn detect(&self) -> ObjectsState<'_> {
        self.win.global()
    }

    fn models(&self) -> ModelsState<'_> {
        self.win.global()
    }

    fn app_state(&self) -> AppState<'_> {
        self.win.global()
    }

    /// The last match: the dialog is above the window's own buttons.
    fn click(&self, label: &str) {
        ElementHandle::find_by_accessible_label(&self.win, label)
            .filter(|e| e.size().width > 0.0)
            .last()
            .unwrap_or_else(|| panic!("no element {label:?}"))
            .invoke_accessible_default_action();
    }

    fn until(&self, what: &str, done: impl Fn(&Bound) -> bool) {
        for _ in 0..2000 {
            mock_elapsed_time(Duration::from_millis(100));
            self.pump();
            if done(self) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("{what} did not happen");
    }

    fn pump(&self) {
        for event in self.events.try_iter() {
            if let SessionEvent::Player(Event::Notice(MessageKey::MarkersFound { count })) = event {
                self.found.set(Some(count));
            }
            on_event(&self.win, &event);
        }
    }

    fn jobs(&self) -> JobsState<'_> {
        self.win.global()
    }

    /// The states of the Jobs panel's rows.
    fn states(&self) -> Vec<i32> {
        self.jobs().get_rows().iter().map(|r| r.state).collect()
    }

    fn open_clip(&self, path: &Path) {
        let info = ProjectInfo {
            explicit_path: None,
            clips: vec![MediaRef {
                id: ClipId(1),
                path: path.into(),
                size: 0,
                mtime_unix_ms: 0,
                duration: None,
            }],
            needs_relink: false,
            audio_track: None,
            working_folder: None,
        };
        on_event(&self.win, &SessionEvent::ProjectState(info));
        self.app_state().set_media_open(true);
    }

    fn at(&self, ms: i64) {
        let position = Timestamp::new(ms * 1000, TIMELINE_BASE);
        let clock = Event::Clock {
            position,
            playing: false,
        };
        on_event(&self.win, &SessionEvent::Player(clock));
    }

    /// Imports the test model through the dialog.
    fn install(&self) {
        let source = self.dir.path().join("src");
        testmodel::write(&source).unwrap();
        self.models().invoke_open();
        self.models()
            .invoke_import_path(source.to_str().unwrap().into());
        self.until("import", |b| !b.models().get_busy());
        assert_eq!(self.models().get_error(), 0);
        self.models().invoke_close();
    }
}

fn bound() -> Bound {
    thread_local!(static INIT: std::sync::Once = const { std::sync::Once::new() });
    INIT.with(|o| o.call_once(i_slint_backend_testing::init_no_event_loop));
    let win = MainWindow::new().unwrap();
    win.window().set_size(PhysicalSize::new(1000, 700));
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
    app.set_tap(move |c| log.lock().unwrap().push(format!("{c:?}")));
    bind_all(&win, &app);
    Bound {
        win,
        app,
        sent,
        events,
        found: Default::default(),
        dir,
    }
}

/// One second black, one white, one black.
fn video(dir: &Path) -> PathBuf {
    let path = dir.join("v.mkv");
    let source = "color=black:s=64x64:r=10:d=1[a];color=white:s=64x64:r=10:d=1[b];\
                  color=black:s=64x64:r=10:d=1[c];[a][b][c]concat=n=3";
    let status = Command::new(ffmpeg_bin())
        .args([
            "-v", "error", "-y", "-f", "lavfi", "-i", source, "-c:v", "mpeg4",
        ])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    path
}

#[test]
fn without_a_model_start_is_off() {
    let b = bound();
    b.open_clip(&video(b.dir.path()));
    b.detect().invoke_open();
    assert!(b.detect().get_shown());
    assert!(b.app_state().get_tool_dialog_open());
    assert_eq!(b.detect().get_models().row_count(), 0);
    assert!(!b.detect().get_can_start());
    b.detect().invoke_close();
    assert!(!b.app_state().get_tool_dialog_open());
}

#[test]
fn import_verify_and_remove_a_model() {
    let b = bound();
    b.install();
    b.win.global::<ViewsState>().set_models(true);
    b.models().invoke_open();
    let rows = b.models().get_rows();
    assert_eq!(rows.row_count(), 1);
    let row = rows.row_data(0).unwrap();
    assert_eq!(
        (row.name.as_str(), row.readable, row.classes),
        ("Brightness", true, 2)
    );
    b.models().invoke_verify(row.id.clone());
    b.until("verify", |b| !b.models().get_busy());
    assert_eq!(b.models().get_rows().row_data(0).unwrap().check, 1);

    b.models()
        .invoke_import_path(b.dir.path().join("src").to_str().unwrap().into());
    b.until("import", |b| !b.models().get_busy());
    assert_eq!(b.models().get_error(), 5);

    b.click("Remove");
    assert_eq!(b.models().get_rows().row_count(), 1, "asks first");
    b.click("Confirm removal");
    assert_eq!(b.models().get_rows().row_count(), 0);
}

#[test]
fn detection_lists_markers_and_draws_boxes_at_the_playhead() {
    let b = bound();
    let video = video(b.dir.path());
    b.install();
    b.open_clip(&video);
    b.detect().invoke_open();
    assert!(b.detect().get_can_start());
    b.detect().set_every_index(0);
    b.detect().invoke_start();
    assert!(!b.detect().get_shown(), "the dialog makes way");
    assert!(b.jobs().get_shown());
    b.until("detection", |b| {
        b.detect().get_status() != 0 && b.found.get().is_some()
    });
    assert_eq!(b.detect().get_status(), 1);
    assert_eq!(b.detect().get_error(), 0);
    assert_eq!(b.found.get(), Some(1));
    assert_eq!(b.states(), [2]);

    b.detect().invoke_open();
    let results = b.detect().get_results();
    assert_eq!(results.row_count(), 1);
    let found = results.row_data(0).unwrap();
    assert_eq!(found.label.as_str(), "bright");
    assert!(found.time.starts_with("00:00:01"), "{}", found.time);

    b.detect().invoke_seek(0);
    assert!(!b.detect().get_shown());
    let sent = b.sent.lock().unwrap().clone();
    assert!(
        sent.iter()
            .any(|c| c.starts_with("Seek") && c.contains("pts: 1000000,")),
        "{sent:?}"
    );

    b.at(1700);
    let boxes = b.detect().get_boxes();
    assert_eq!(boxes.row_count(), 1);
    let row = boxes.row_data(0).unwrap();
    assert_eq!((row.label.as_str(), row.x, row.w), ("bright", 0.0, 0.5));
    b.at(200);
    assert_eq!(b.detect().get_boxes().row_count(), 0);
    b.at(1700);
    b.detect().set_show_boxes(false);
    b.detect().invoke_boxes_toggled();
    assert_eq!(b.detect().get_boxes().row_count(), 0);

    // What the project stores replaces and removes what is drawn.
    b.detect().set_show_boxes(true);
    b.detect().invoke_boxes_toggled();
    let mut stored = ClipDetections {
        source: video.clone(),
        every_ms: 500,
        classes: Vec::new(),
        frames: Vec::new(),
        markers: Vec::new(),
    };
    on_event(&b.win, &SessionEvent::Detections(vec![stored.clone()]));
    assert_eq!(b.detect().get_boxes().row_count(), 0);
    assert_eq!(b.detect().get_results().row_count(), 0);
    stored.classes = vec!["kept".into()];
    stored.frames = vec![FrameBoxes {
        time_ms: 1500,
        boxes: vec![Detection {
            class: 0,
            score: 0.9,
            x: 0.25,
            y: 0.0,
            w: 0.5,
            h: 1.0,
        }],
    }];
    on_event(&b.win, &SessionEvent::Detections(vec![stored]));
    let row = b.detect().get_boxes().row_data(0).unwrap();
    assert_eq!((row.label.as_str(), row.x), ("kept", 0.25));
}

#[test]
fn detections_queue_up_and_are_aborted_from_the_jobs_panel() {
    let b = bound();
    let video = video(b.dir.path());
    b.install();
    b.open_clip(&video);
    // A held queue keeps both from running.
    b.jobs().invoke_pause_all();
    for _ in 0..2 {
        b.detect().invoke_open();
        b.detect().invoke_start();
        assert!(!b.detect().get_shown());
    }
    b.until("queued", |b| b.states() == [5, 5]);
    b.jobs().invoke_abort_all();
    b.until("aborted", |b| b.states() == [4, 4]);
    assert_eq!(b.found.get(), None);
}

impl Bound {
    fn shown(&self, label: &str) -> bool {
        ElementHandle::find_by_accessible_label(&self.win, label).any(|e| e.size().width > 0.0)
    }

    fn views(&self) -> ViewsState<'_> {
        self.win.global()
    }

    /// A bare YOLOv8-shaped file: 2 classes, one box over the top left quarter.
    fn bare(&self, meta: &[(&str, &str)]) -> PathBuf {
        let mut values = vec![0.0f32; 6 * 21];
        for (attr, v) in [(0, 8.0), (1, 8.0), (2, 16.0), (3, 16.0), (4, 0.9)] {
            values[attr * 21] = v;
        }
        let path = self.dir.path().join("lamp.onnx");
        let data = testmodel::constant(&[1, 3, 32, 32], &[1, 6, 21], &values, meta);
        std::fs::write(&path, data).unwrap();
        path
    }

    fn edit(&self) {
        self.click("Edit");
        self.until("edit", |b| !b.models().get_busy());
    }

    /// The model's row in the dialog.
    fn class(&self, name: &str) -> (i32, bool) {
        let rows = self.detect().get_classes();
        let row = rows.iter().find(|r| r.name == name).unwrap();
        (row.index, row.on)
    }

    fn run_detection(&self) -> Option<usize> {
        self.found.set(None);
        self.detect().invoke_open();
        self.detect().set_every_index(0);
        self.detect().invoke_start();
        self.until("detection", |b| {
            b.detect().get_status() != 0 && b.found.get().is_some()
        });
        self.found.get()
    }

    fn inspect(&self, path: &Path) {
        self.models().invoke_open();
        self.models()
            .invoke_import_path(path.to_str().unwrap().into());
        self.until("inspect", |b| !b.models().get_busy());
    }
}

#[test]
fn a_bare_onnx_is_looked_into_installed_and_renamed() {
    let b = bound();
    let path = b.bare(&[]);
    b.inspect(&path);
    let m = b.models();
    assert_eq!((m.get_view(), m.get_error()), (2, 0));
    assert_eq!(m.get_form_name(), "lamp");
    assert!(m.get_need_classes() && !m.get_need_size());
    assert!(b.shown("Classes") && b.shown("Output layout"));
    m.set_form_classes("cat, dog".into());
    m.invoke_save();
    b.until("install", |b| !b.models().get_busy());
    assert_eq!((m.get_view(), m.get_error()), (0, 0));
    let row = m.get_rows().row_data(0).unwrap();
    assert_eq!((row.name.as_str(), row.version.as_str()), ("lamp", ""));
    assert_eq!(row.class_names, "cat, dog");
    assert!(row.details.starts_with("YOLOv8"), "{}", row.details);
    assert_eq!(b.detect().get_models().row_data(0).unwrap(), "lamp");

    b.edit();
    assert_eq!(m.get_view(), 2);
    m.set_form_name("Night lamp".into());
    m.invoke_save();
    b.until("rename", |b| !b.models().get_busy());
    assert_eq!(m.get_rows().row_data(0).unwrap().name, "Night lamp");
    assert_eq!(m.get_rows().row_data(0).unwrap().class_names, "cat, dog");
}

#[test]
fn a_form_that_does_not_fit_says_so_and_stays() {
    let b = bound();
    let path = b.bare(&[]);
    b.inspect(&path);
    let m = b.models();
    m.set_form_name(" ".into());
    m.invoke_save();
    assert_eq!((m.get_view(), m.get_error()), (2, 7));
    m.set_form_name("Lamp".into());
    m.set_form_classes("only".into());
    m.invoke_save();
    b.until("install", |b| !b.models().get_busy());
    assert_eq!((m.get_view(), m.get_error()), (2, 3));
    m.invoke_close();
    assert!(!m.get_shown());
}

#[test]
fn in_the_editor_cancel_returns_to_the_list_and_x_closes() {
    let b = bound();
    let path = b.bare(&[]);
    b.inspect(&path);
    let m = b.models();
    assert_eq!(m.get_view(), 2);
    assert!(!b.shown("Back"));
    b.click("Cancel");
    assert!(m.get_shown());
    assert_eq!(m.get_view(), 0);

    b.inspect(&path);
    b.click("Close");
    assert!(!m.get_shown() && !b.app_state().get_tool_dialog_open());
    m.invoke_open();
    assert_eq!(m.get_view(), 0);
}

#[test]
fn a_file_that_is_no_detector_is_refused() {
    let b = bound();
    let path = b.dir.path().join("junk.onnx");
    std::fs::write(&path, "junk").unwrap();
    b.inspect(&path);
    assert_eq!((b.models().get_view(), b.models().get_error()), (0, 8));
}

#[test]
fn the_manager_opens_from_beside_the_model_and_returns() {
    let b = bound();
    b.detect().invoke_open();
    b.click("Manage models…");
    assert!(b.models().get_shown() && !b.detect().get_shown());
    b.click("Download");
    assert_eq!(b.models().get_view(), 1);
    b.models().invoke_back();
    b.models().invoke_close();
    assert!(b.detect().get_shown() && !b.models().get_shown());
}

#[test]
fn advanced_numbers_are_checked_and_the_choice_is_remembered() {
    let b = bound();
    let video = video(b.dir.path());
    b.install();
    b.open_clip(&video);
    b.detect().invoke_open();
    assert!(!b.shown("NMS overlap (%)"));
    b.click("Advanced");
    assert!(b.views().get_objects());
    assert!(b.shown("NMS overlap (%)"));
    assert_eq!(b.shown("Run on"), sharpcut_engine::ml::HAS_ACCELERATOR);
    assert!(b.detect().get_model_info().contains("32×32"));
    let sent = b.sent.lock().unwrap().clone();
    assert!(
        sent.iter()
            .any(|c| c.starts_with("UpdateSettings") && c.contains("objects: true")),
        "{sent:?}"
    );

    b.detect().set_overlap("200".into());
    b.detect().invoke_start();
    assert!(b.detect().get_shown(), "stays to be corrected");
    assert!(b.detect().get_bad_overlap());
    b.detect().set_overlap("45".into());
    b.detect().set_every("0,5".into());
    b.detect().set_confidence("50".into());
    b.detect().set_device(1);
    b.detect().invoke_start();
    b.until("detection", |b| b.detect().get_status() != 0);
    assert_eq!(b.detect().get_status(), 1);
    assert_eq!(b.detect().get_provider(), "CPU");
    assert_eq!(b.detect().get_results().row_count(), 1);
}

#[test]
fn only_the_ticked_classes_are_looked_for_and_the_choice_is_kept() {
    let b = bound();
    let video = video(b.dir.path());
    b.install();
    b.open_clip(&video);
    b.detect().invoke_open();
    assert_eq!(b.detect().get_class_total(), 2);
    assert_eq!(b.detect().get_class_chosen(), 2);

    b.click("bright");
    assert_eq!(b.class("bright"), (0, false));
    assert!(b.detect().get_can_start());
    assert_eq!(b.run_detection(), Some(0));
    let sent = b.sent.lock().unwrap().clone();
    assert!(
        sent.iter().any(|c| c.contains("classes: Some([1])")),
        "{sent:?}"
    );

    b.detect().invoke_open();
    assert_eq!(b.class("bright"), (0, false), "remembered");
    b.click("Select none");
    assert_eq!(b.detect().get_class_chosen(), 0);
    assert!(!b.detect().get_can_start());
    b.click("Select all");
    assert_eq!(b.detect().get_class_chosen(), 2);
    assert_eq!(b.run_detection(), Some(1));
}

#[test]
fn the_search_narrows_the_list_and_select_none_follows_it() {
    let b = bound();
    b.install();
    b.detect().invoke_open();
    b.detect().set_class_filter("oth".into());
    b.detect().invoke_classes_filtered();
    assert_eq!(b.detect().get_classes().row_count(), 1);
    b.click("Select none");
    assert_eq!(b.detect().get_class_chosen(), 1);
}

#[test]
fn the_certainty_starts_at_the_models_own() {
    let b = bound();
    b.install();
    b.detect().invoke_open();
    assert_eq!(b.detect().get_confidence_index(), 0);
    assert_eq!(b.detect().get_confidence(), "40");
    assert_eq!(b.detect().get_overlap(), "45");
}

#[test]
fn the_spec_is_tried_on_the_current_frame_before_saving() {
    let b = bound();
    let video = video(b.dir.path());
    let path = b.bare(&[]);
    b.inspect(&path);
    let m = b.models();
    assert!(!m.get_can_test(), "no video");
    assert!(
        m.get_form_outputs().contains("1×6×21"),
        "{}",
        m.get_form_outputs()
    );
    m.invoke_back();
    b.open_clip(&video);
    b.inspect(&path);
    assert!(m.get_can_test());
    m.set_form_classes("cat, dog".into());
    b.at(1500);
    b.click("Test on current frame");
    b.until("test", |b| !b.models().get_busy());
    assert_eq!((m.get_test_status(), m.get_test_error()), (2, 0));
    let found = m.get_test_boxes().row_data(0).unwrap();
    assert_eq!((found.label.as_str(), found.score), ("cat", 90));
    assert_eq!(m.get_test_image().size().width, 64);
    assert_eq!(m.get_rows().row_count(), 0, "nothing installed yet");

    m.set_form_confidence("95".into());
    m.invoke_test();
    b.until("test", |b| !b.models().get_busy());
    assert_eq!(m.get_test_status(), 3);

    m.set_form_classes("one".into());
    m.invoke_test();
    b.until("test", |b| !b.models().get_busy());
    assert_eq!((m.get_test_status(), m.get_test_error()), (4, 1));

    m.set_form_width("x".into());
    m.invoke_test();
    assert_eq!(m.get_error(), 7);
}

#[test]
fn an_output_no_layout_takes_is_still_offered_for_setup() {
    let b = bound();
    let path = b.dir.path().join("odd.onnx");
    let data = testmodel::constants(
        &[1, 3, 32, 32],
        &[
            ("a", &[1, 2, 2, 2], &[0.0; 8]),
            ("b", &[1, 3, 2, 2], &[0.0; 12]),
        ],
        &[],
    );
    std::fs::write(&path, data).unwrap();
    b.inspect(&path);
    let m = b.models();
    assert_eq!((m.get_view(), m.get_error()), (2, 0));
    assert!(m.get_need_layout());
}

#[test]
fn a_spec_is_exported_and_brought_back() {
    let b = bound();
    let path = b.bare(&[]);
    b.inspect(&path);
    let m = b.models();
    m.set_form_classes("cat, dog".into());
    m.set_form_layout(5);
    m.invoke_layout_picked(5);
    assert_eq!((m.get_form_background(), m.get_form_boxes()), (1, 1));
    m.set_form_mean("1, 2, 3".into());
    m.set_form_confidence("70".into());
    let spec = b.dir.path().join("spec.toml");
    m.invoke_export_spec_path(spec.to_str().unwrap().into());
    let text = std::fs::read_to_string(&spec).unwrap();
    for part in [
        "layout = \"ssd\"",
        "confidence = 0.7",
        "\"cat\"",
        "background = \"first\"",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }

    m.set_form_layout(2);
    m.set_form_classes("x".into());
    m.invoke_import_spec_path(spec.to_str().unwrap().into());
    assert_eq!((m.get_view(), m.get_error()), (2, 0));
    assert_eq!(
        (m.get_form_layout(), m.get_form_mean()),
        (5, "1, 2, 3".into())
    );
    assert_eq!(m.get_form_classes(), "cat, dog");
    m.invoke_import_spec_path(b.dir.path().join("none").to_str().unwrap().into());
    assert_eq!(m.get_error(), 1);
}
