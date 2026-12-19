use std::sync::{Arc, Mutex};

use i_slint_backend_testing::ElementHandle;
use sharpcut_app::app::{AppDirs, AppHandle};
use sharpcut_app::bind::{bind_all, tools};
use sharpcut_app::{AppState, InputsState, JobsState, MainWindow, OptionsState, TranscodeState};
use sharpcut_engine::MessageKey;
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::export::planner::StreamParams;
use sharpcut_engine::export::types::OnExists;
use sharpcut_engine::jobs::{JobId, JobKind, JobState, JobView};
use sharpcut_engine::player::{PresentedFrame, VideoSink};
use sharpcut_engine::session::UiCommand;
use sharpcut_engine::tools::{
    Destination, DroppedStream, InputInfo, ToolCommand, ToolEvent, ToolIssue, ToolPreview,
    ToolRequest, ToolSpec,
};
use sharpcut_media::export::StreamType;
use sharpcut_media::transcode::{EncoderInfo, VideoCodec};
use sharpcut_media::{MediaInfo, Rational, Timestamp};
use slint::{ComponentHandle, Model, ModelRc, PhysicalSize, SharedString, VecModel};

struct NullSink;
impl VideoSink for NullSink {
    fn present(&self, _frame: PresentedFrame) {}
}

struct Bound {
    win: MainWindow,
    app: AppHandle,
    sent: Arc<Mutex<Vec<ToolCommand>>>,
    _dir: tempfile::TempDir,
}

impl Drop for Bound {
    fn drop(&mut self) {
        self.app.shutdown();
    }
}

impl Bound {
    fn state(&self) -> TranscodeState<'_> {
        self.win.global::<TranscodeState>()
    }

    fn event(&self, event: ToolEvent) {
        tools::on_event(&self.win, &event);
    }

    fn take(&self) -> Vec<ToolCommand> {
        std::mem::take(&mut self.sent.lock().unwrap())
    }

    /// The last match: the dialog is above the main window, which has a "Start" too.
    fn one(&self, label: &str) -> ElementHandle {
        ElementHandle::find_by_accessible_label(&self.win, label)
            .filter(|e| e.size().width > 0.0)
            .last()
            .unwrap_or_else(|| panic!("no element {label:?}"))
    }

    fn start_enabled(&self) -> bool {
        self.one("Start").accessible_enabled() == Some(true)
    }

    fn add(&self, path: &str) -> u64 {
        let paths: Vec<SharedString> = vec![path.into()];
        self.win
            .global::<InputsState>()
            .invoke_add_paths(ModelRc::new(VecModel::from(paths)));
        let id = self
            .win
            .global::<InputsState>()
            .get_rows()
            .iter()
            .last()
            .unwrap()
            .id as u64;
        self.event(ToolEvent::Inspected(id, Ok(Box::new(info(id)))));
        id
    }

    fn encoders(&self, hardware: bool) {
        let encoder = |name: &str, hardware| EncoderInfo {
            name: name.into(),
            codec: VideoCodec::H264,
            hardware,
            ten_bit: false,
            two_pass: !hardware,
        };
        let mut list = vec![encoder("libx264", false)];
        if hardware {
            list.push(encoder("h264_videotoolbox", true));
        }
        self.event(ToolEvent::Encoders {
            list,
            tone_map: false,
        });
    }

    fn last_request(&self) -> ToolRequest {
        self.take()
            .into_iter()
            .rev()
            .find_map(|c| match c {
                ToolCommand::Preview(r) => Some(r),
                _ => None,
            })
            .expect("no preview request")
    }

    fn preview(&self, p: ToolPreview) {
        self.event(ToolEvent::Preview(p));
    }
}

fn info(id: u64) -> InputInfo {
    InputInfo {
        id,
        path: "/v/a.mp4".into(),
        name: "a.mp4".into(),
        size: 1000,
        mtime_ms: 0,
        stamp: None,
        media: MediaInfo {
            container: "mov".into(),
            duration: Some(Timestamp::new(65_000_000, Rational::new(1, 1_000_000))),
            start: Timestamp::new(0, Rational::new(1, 1_000_000)),
            video: None,
            audio_streams: 0,
            audio_tracks: Vec::new(),
            subtitle_streams: 0,
            chapters: 0,
        },
        streams: Vec::new(),
        params: StreamParams {
            video: None,
            audio: Vec::new(),
            other: Vec::new(),
        },
    }
}

fn ok_preview(r: &ToolRequest) -> ToolPreview {
    ToolPreview {
        request_id: r.request_id,
        outputs: vec!["/v/a-transcoded.mp4".into()],
        est_bytes: 25_000_000,
        ..Default::default()
    }
}

fn bound() -> Bound {
    thread_local!(static INIT: std::sync::Once = const { std::sync::Once::new() });
    INIT.with(|o| o.call_once(i_slint_backend_testing::init_no_event_loop));
    let win = MainWindow::new().unwrap();
    win.window().set_size(PhysicalSize::new(1200, 800));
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
    let sent: Arc<Mutex<Vec<ToolCommand>>> = Arc::default();
    let log = sent.clone();
    app.set_tap(move |c| {
        if let UiCommand::Tools(c) = c {
            log.lock().unwrap().push(c.clone());
        }
    });
    bind_all(&win, &app);
    Bound {
        win,
        app,
        sent,
        _dir: dir,
    }
}

#[test]
fn dialog_opens_before_encoders_arrive() {
    let b = bound();
    b.state().invoke_open();
    assert!(b.state().get_shown());
    assert!(b.win.global::<AppState>().get_tool_dialog_open());
    assert!(
        b.take()
            .iter()
            .any(|c| matches!(c, ToolCommand::DetectEncoders))
    );
    assert!(!b.start_enabled());
    b.one("Add or drop files");
}

#[test]
fn start_disabled_until_encoder_known() {
    let b = bound();
    b.state().invoke_open();
    let id = b.add("/v/a.mp4");
    assert!(!b.start_enabled());
    b.encoders(false);
    let r = b.last_request();
    assert_eq!(r.inputs, [id]);
    assert!(matches!(r.spec, ToolSpec::Transcode { .. }));
    assert_eq!(r.template, "${FILENAME}-transcoded${EXT}");
    assert_eq!(r.dest, Destination::NextToSource);
    assert_eq!(r.on_exists, OnExists::AutoNumber);
    assert!(!r.write_log);
    assert!(!b.start_enabled(), "no preview yet");
    b.preview(ok_preview(&r));
    assert!(b.start_enabled());

    b.one("Start").invoke_accessible_default_action();
    assert!(
        b.take()
            .iter()
            .any(|c| matches!(c, ToolCommand::Enqueue(_)))
    );
    assert!(!b.start_enabled(), "one click, one job");
    b.event(ToolEvent::Enqueued(vec![JobId(1)]));
    assert!(!b.state().get_shown());
    assert!(!b.win.global::<AppState>().get_tool_dialog_open());
    assert!(b.win.global::<JobsState>().get_shown());
    assert!(
        b.take()
            .iter()
            .any(|c| matches!(c, ToolCommand::Forget(i) if *i == id))
    );
}

#[test]
fn issues_block_start_and_dropped_streams_are_listed() {
    let b = bound();
    b.state().invoke_open();
    let id = b.add("/v/a.mp4");
    b.encoders(false);
    let r = b.last_request();
    let dropped = DroppedStream {
        input: id,
        stream: 2,
        kind: StreamType::Data,
        codec: "bin_data".into(),
    };
    b.preview(ToolPreview {
        issues: vec![ToolIssue {
            input: None,
            message: MessageKey::ToolNeedsFolder,
            blocks: true,
        }],
        dropped: vec![dropped],
        ..ok_preview(&r)
    });
    assert!(!b.start_enabled());
    b.one("Choose an output folder for addresses");
    b.one("a.mp4: #2 bin_data will be dropped");
}

#[test]
fn folder_destination_needs_a_folder() {
    let b = bound();
    b.state().invoke_open();
    b.add("/v/a.mp4");
    b.encoders(false);
    b.take();
    b.state().set_destination(1);
    b.state().invoke_changed();
    assert!(!b.start_enabled());
    b.one("Choose an output folder");
    b.state().invoke_folder_picked("/out".into());
    assert!(
        ElementHandle::find_by_accessible_label(&b.win, "Choose an output folder")
            .all(|e| e.size().width == 0.0)
    );
    let r = b.last_request();
    assert_eq!(r.dest, Destination::Folder("/out".into()));
    b.preview(ok_preview(&r));
    assert!(b.start_enabled());
}

#[test]
fn stale_preview_does_not_enable_start() {
    let b = bound();
    b.state().invoke_open();
    b.add("/v/a.mp4");
    b.encoders(false);
    let old = b.last_request();
    b.state().set_template("x${EXT}".into());
    b.state().invoke_changed();
    b.preview(ok_preview(&old));
    assert!(!b.start_enabled());
    let new = b.last_request();
    assert_eq!(new.template, "x${EXT}");
    b.preview(ok_preview(&new));
    assert!(b.start_enabled());
}

#[test]
fn hardware_off_hides_hardware_encoders() {
    let b = bound();
    let listed = |b: &Bound| -> Vec<String> {
        b.win
            .global::<OptionsState>()
            .get_encoders()
            .iter()
            .map(Into::into)
            .collect()
    };
    b.state().invoke_open();
    b.encoders(true);
    assert!(listed(&b).contains(&"h264_videotoolbox (Hardware)".to_string()));
    b.encoders(false);
    assert_eq!(listed(&b), ["Automatic", "libx264 (Software)"]);
}

#[test]
fn estimate_marks_rough_with_tilde() {
    let b = bound();
    b.state().invoke_open();
    b.add("/v/a.mp4");
    b.encoders(false);
    let r = b.last_request();
    let estimate = || b.win.global::<OptionsState>().get_estimate();
    b.preview(ToolPreview {
        rough: true,
        ..ok_preview(&r)
    });
    assert_eq!(estimate(), "~25 MB");
    b.preview(ok_preview(&r));
    assert_eq!(estimate(), "25 MB");
    let id = b
        .win
        .global::<InputsState>()
        .get_rows()
        .row_data(0)
        .unwrap()
        .id;
    b.win.global::<InputsState>().invoke_remove(id);
    assert_eq!(estimate(), "");
    b.state().invoke_close();
    b.state().invoke_open();
    assert_eq!(estimate(), "");
}

fn started(b: &Bound) -> ToolRequest {
    b.state().invoke_open();
    b.add("/v/a.mp4");
    b.encoders(false);
    let r = b.last_request();
    b.preview(ok_preview(&r));
    b.state().invoke_start();
    b.take()
        .into_iter()
        .find_map(|c| match c {
            ToolCommand::Enqueue(r) => Some(r),
            _ => None,
        })
        .expect("no enqueue")
}

#[test]
fn start_opens_the_jobs_panel() {
    let b = bound();
    started(&b);
    b.event(ToolEvent::Enqueued(vec![JobId(1)]));
    assert!(b.win.global::<JobsState>().get_shown());
}

#[test]
fn a_change_while_enqueueing_does_not_start_twice() {
    let b = bound();
    started(&b);
    b.state().set_write_log(true);
    b.state().invoke_changed();
    let r = b.last_request();
    b.preview(ok_preview(&r));
    assert!(!b.start_enabled());
}

#[test]
fn a_refused_start_can_be_repeated() {
    let b = bound();
    let sent = started(&b);
    b.preview(ok_preview(&sent));
    assert!(b.start_enabled());
}

#[test]
fn a_refused_start_after_a_change_asks_again() {
    let b = bound();
    let sent = started(&b);
    b.state().invoke_changed();
    b.take();
    b.preview(ok_preview(&sent));
    let r = b.last_request();
    b.preview(ok_preview(&r));
    assert!(b.start_enabled());
}

#[test]
fn removing_the_inputs_removes_the_estimate() {
    let b = bound();
    b.state().invoke_open();
    let id = b.add("/v/a.mp4");
    b.encoders(false);
    let r = b.last_request();
    b.preview(ok_preview(&r));
    let estimate = || b.win.global::<OptionsState>().get_estimate();
    assert!(!estimate().is_empty());
    b.win.global::<InputsState>().invoke_remove(id as i32);
    assert!(estimate().is_empty());
}

#[test]
fn keep_running_does_not_restore_a_closed_dialog() {
    let b = bound();
    started(&b);
    b.event(ToolEvent::Jobs(vec![JobView {
        id: JobId(9),
        kind: JobKind::Remux,
        title: "x".into(),
        state: JobState::Running,
        progress: None,
        outputs: Vec::new(),
        error: None,
        warnings: Vec::new(),
        can_retry_software: false,
    }]));
    assert!(!tools::may_quit(&b.win));
    b.event(ToolEvent::Enqueued(vec![JobId(1)]));
    b.win.global::<JobsState>().invoke_quit_dismissed();
    assert!(!b.win.global::<AppState>().get_tool_dialog_open());
}

#[test]
fn after_finishing_is_part_of_the_request() {
    use sharpcut_engine::settings::AfterMode;
    let b = bound();
    b.state().invoke_open();
    b.add("/v/a.mp4");
    b.encoders(false);
    let r = b.last_request();
    b.preview(ok_preview(&r));
    b.state().set_after(2);
    b.state().invoke_start();
    let queued = b
        .take()
        .into_iter()
        .find_map(|c| match c {
            ToolCommand::Enqueue(r) => Some(r),
            _ => None,
        })
        .expect("no enqueue");
    assert_eq!(queued.after, AfterMode::Delete);
}
