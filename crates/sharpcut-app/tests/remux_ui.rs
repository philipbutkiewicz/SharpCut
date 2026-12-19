use std::sync::{Arc, Mutex};
use std::time::Duration;

use i_slint_backend_testing::{ElementHandle, mock_elapsed_time};
use sharpcut_app::app::{AppDirs, AppHandle};
use sharpcut_app::bind::{bind_all, tools};
use sharpcut_app::{AppState, InputsState, JobsState, MainWindow, RemuxRow, RemuxState};
use sharpcut_engine::MessageKey;
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::export::planner::{StreamParams, VideoParams};
use sharpcut_engine::jobs::JobId;
use sharpcut_engine::player::{PresentedFrame, VideoSink};
use sharpcut_engine::session::UiCommand;
use sharpcut_engine::tools::{
    Destination, DroppedStream, InputInfo, ToolCommand, ToolEvent, ToolIssue, ToolPreview,
    ToolRequest, ToolSpec,
};
use sharpcut_media::export::{Container, StreamType};
use sharpcut_media::{MediaInfo, Rational, Timestamp};
use slint::{ComponentHandle, Model, PhysicalSize};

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
    fn state(&self) -> RemuxState<'_> {
        self.win.global::<RemuxState>()
    }

    fn inputs(&self) -> InputsState<'_> {
        self.win.global::<InputsState>()
    }

    fn event(&self, event: ToolEvent) {
        tools::on_event(&self.win, &event);
    }

    fn take(&self) -> Vec<ToolCommand> {
        std::mem::take(&mut self.sent.lock().unwrap())
    }

    /// The preview requests sent since the last call.
    fn previews(&self) -> Vec<ToolRequest> {
        mock_elapsed_time(Duration::from_millis(500));
        self.take()
            .into_iter()
            .filter_map(|c| match c {
                ToolCommand::Preview(r) => Some(r),
                _ => None,
            })
            .collect()
    }

    fn preview(&self) -> ToolRequest {
        self.previews().pop().expect("no preview request")
    }

    fn add(&self, path: &str) {
        self.inputs()
            .invoke_add_paths(slint::ModelRc::new(slint::VecModel::from(vec![
                path.into(),
            ])));
    }

    fn inspected(&self) {
        let rows: Vec<_> = self.inputs().get_rows().iter().collect();
        for row in rows.iter().filter(|r| r.state == 0) {
            let info = info(row.id as u64, (640, 360), false);
            self.event(ToolEvent::Inspected(row.id as u64, Ok(Box::new(info))));
        }
    }

    /// One ready local input; returns the request it caused.
    fn with_input(&self) -> ToolRequest {
        self.state().invoke_open();
        self.add("/v/a.mp4");
        self.inspected();
        self.preview()
    }

    fn answer(&self, request: &ToolRequest, mut preview: ToolPreview) {
        preview.request_id = request.request_id;
        self.event(ToolEvent::Preview(preview));
    }

    fn start_button(&self) -> Option<bool> {
        // The cut toolbar has a "Start" too; the dialog's comes after it.
        ElementHandle::find_by_accessible_label(&self.win, "Start")
            .filter(|e| e.size().width > 0.0)
            .last()
            .expect("no Start button")
            .accessible_enabled()
    }

    fn streams(&self) -> Vec<RemuxRow> {
        self.state().get_streams().iter().collect()
    }

    fn outputs(&self) -> Vec<String> {
        self.state().get_outputs().iter().map(Into::into).collect()
    }
}

fn ready() -> ToolPreview {
    ToolPreview {
        outputs: vec!["/v/a-remuxed.mp4".into()],
        ..Default::default()
    }
}

fn unsupported(input: u64, chosen: bool) -> ToolPreview {
    let message = if chosen {
        MessageKey::ToolStreamDropped {
            name: "a.mp4".into(),
            stream: "#1 pcm_s16le".into(),
        }
    } else {
        MessageKey::ToolStreamUnsupported {
            name: "a.mp4".into(),
            stream: "#1 pcm_s16le".into(),
            container: "MP4".into(),
        }
    };
    ToolPreview {
        outputs: vec!["/v/a-remuxed.mp4".into()],
        issues: vec![ToolIssue {
            input: Some(input),
            message,
            blocks: !chosen,
        }],
        dropped: vec![DroppedStream {
            input,
            stream: 1,
            kind: StreamType::Audio,
            codec: "pcm_s16le".into(),
        }],
        ..Default::default()
    }
}

fn remux(r: &ToolRequest) -> (Container, Vec<(u64, usize)>, Vec<u64>) {
    match &r.spec {
        ToolSpec::Remux {
            container,
            drop,
            skip,
        } => (
            *container,
            drop.iter().filter(|(_, d)| **d).map(|(k, _)| *k).collect(),
            skip.iter().copied().collect(),
        ),
        other => panic!("{other:?}"),
    }
}

fn info(id: u64, (width, height): (u32, u32), hdr: bool) -> InputInfo {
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
            video: Some(VideoParams {
                stream: 0,
                codec: "h264".into(),
                width,
                height,
                pix_fmt: "yuv420p".into(),
                frame_rate: (30000, 1001),
                extradata: Vec::new(),
                hdr,
                display: Default::default(),
                encoder: Ok("libx264".into()),
                unsupported_in: Vec::new(),
            }),
            audio: Vec::new(),
            other: Vec::new(),
        },
    }
}

fn bound() -> Bound {
    thread_local!(static INIT: std::sync::Once = const { std::sync::Once::new() });
    INIT.with(|o| o.call_once(i_slint_backend_testing::init_no_event_loop));
    let win = MainWindow::new().unwrap();
    win.window().set_size(PhysicalSize::new(1000, 700));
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
fn start_disabled_while_an_issue_blocks() {
    let b = bound();
    b.state().invoke_open();
    assert!(b.win.global::<AppState>().get_tool_dialog_open());
    assert_eq!(b.start_button(), Some(false));
    b.add("/v/a.mp4");
    b.inspected();
    let r = b.preview();
    assert_eq!(b.start_button(), Some(false), "no answer yet");
    let id = r.inputs[0];
    b.answer(&r, unsupported(id, false));
    assert_eq!(b.start_button(), Some(false));
    b.answer(&r, ready());
    assert_eq!(b.start_button(), Some(true));

    let mut global = ready();
    global.issues.push(ToolIssue {
        input: None,
        message: MessageKey::ToolEstimateTooLarge,
        blocks: true,
    });
    b.answer(&r, global);
    assert_eq!(b.start_button(), Some(false));
    assert_eq!(b.state().get_issues().row_count(), 1);
    b.answer(&r, ready());

    // An input that is still being read.
    b.add("/v/b.mp4");
    assert_eq!(b.start_button(), Some(false));
    let r = b.preview();
    b.answer(&r, ready());
    assert_eq!(b.start_button(), Some(false));
}

#[test]
fn drop_choice_resends_preview() {
    let b = bound();
    let r = b.with_input();
    let id = r.inputs[0];
    assert_eq!(remux(&r), (Container::Mp4, vec![], vec![]));
    assert_eq!(r.template, "${FILENAME}-remuxed${EXT}");
    b.answer(&r, unsupported(id, false));
    let rows = b.streams();
    assert_eq!(rows.len(), 2);
    assert_eq!((rows[0].stream, rows[0].on), (-1, false));
    assert_eq!((rows[1].stream, rows[1].on), (1, false));

    b.state().invoke_toggle(id as i32, 1, true);
    assert_eq!(b.start_button(), Some(false));
    let r = b.preview();
    assert_eq!(remux(&r).1, [(id, 1)]);
    b.answer(&r, unsupported(id, true));
    assert!(b.streams()[1].on);
    assert_eq!(b.start_button(), Some(true));

    b.state().invoke_toggle(id as i32, -1, true);
    let r = b.preview();
    assert_eq!(remux(&r).2, [id]);
    let mut skipped = unsupported(id, true);
    skipped.outputs.clear();
    skipped.issues.clear();
    b.answer(&r, skipped);
    assert!(b.streams()[0].on);
    assert_eq!(b.start_button(), Some(false), "nothing left to write");

    // Choices belong to the container they were made for.
    b.state().set_container(2);
    b.state().invoke_changed();
    assert_eq!(remux(&b.preview()), (Container::Mkv, vec![], vec![]));
    assert!(b.streams().is_empty());
}

#[test]
fn url_input_forces_folder_choice() {
    let b = bound();
    b.state().invoke_open();
    b.add("/v/a.mp4");
    b.inspected();
    assert!(!b.state().get_remote());
    b.inputs()
        .invoke_add_url("https://host.example/c.mp4".into());
    b.inspected();
    assert!(b.state().get_remote());
    let r = b.preview();
    b.answer(&r, ready());
    assert_eq!(b.start_button(), Some(false));

    b.state().invoke_set_folder("/out".into());
    let r = b.preview();
    assert_eq!(r.dest, Destination::Folder("/out".into()));
    b.answer(&r, ready());
    assert_eq!(b.start_button(), Some(true));

    let url = b.inputs().get_rows().row_data(1).unwrap().id;
    b.inputs().invoke_remove(url);
    assert!(!b.state().get_remote());
    assert_eq!(b.preview().dest, Destination::NextToSource);
}

#[test]
fn stale_preview_is_ignored() {
    let b = bound();
    let old = b.with_input();
    b.state().set_container(2);
    b.state().invoke_changed();
    let new = b.preview();
    assert_ne!(old.request_id, new.request_id);
    b.answer(&old, ready());
    assert!(b.outputs().is_empty());
    assert_eq!(b.start_button(), Some(false));
    b.answer(&new, ready());
    assert_eq!(b.outputs(), ["a-remuxed.mp4"]);
    b.answer(&old, ToolPreview::default());
    assert_eq!(b.outputs(), ["a-remuxed.mp4"]);
    assert_eq!(b.start_button(), Some(true));
}

#[test]
fn template_problems_show_as_typed_and_block() {
    let b = bound();
    let r = b.with_input();
    b.answer(&r, ready());
    b.state().set_template("${NOPE}".into());
    b.state().invoke_template_edited();
    assert_eq!(b.state().get_template_issues().row_count(), 1);
    assert_eq!(b.start_button(), Some(false));
    let r = b.preview();
    assert_eq!(r.template, "${NOPE}");
    b.answer(&r, ready());
    assert_eq!(b.start_button(), Some(false));
    b.state().invoke_revert_template();
    assert_eq!(b.state().get_template(), "${FILENAME}-remuxed${EXT}");
    assert_eq!(b.state().get_template_issues().row_count(), 0);
}

#[test]
fn start_enqueues_then_closes_and_opens_jobs() {
    let b = bound();
    let r = b.with_input();
    b.answer(&r, ready());
    b.state().invoke_start();
    let sent = b.take();
    let [ToolCommand::Enqueue(queued)] = &sent[..] else {
        panic!("{sent:?}");
    };
    assert_eq!(queued.inputs, r.inputs);
    assert_eq!(b.start_button(), Some(false));
    b.state().invoke_start();
    assert!(b.take().is_empty());

    // Refused: the dialog stays and says why.
    let mut refused = ready();
    refused.issues.push(ToolIssue {
        input: None,
        message: MessageKey::ToolEstimateTooLarge,
        blocks: true,
    });
    b.answer(queued, refused);
    assert!(b.state().get_shown());
    assert_eq!(b.state().get_issues().row_count(), 1);

    b.state().invoke_changed();
    let r = b.preview();
    b.answer(&r, ready());
    b.state().invoke_start();
    b.take();
    b.event(ToolEvent::Enqueued(vec![JobId(1)]));
    assert!(!b.state().get_shown());
    assert!(b.inputs().get_rows().row_count() == 0);
    assert!(b.take().iter().any(|c| matches!(c, ToolCommand::Forget(_))));
    assert!(b.win.global::<JobsState>().get_shown());
    assert!(!b.win.global::<AppState>().get_tool_dialog_open());
}

#[test]
fn tab_walks_the_dialog_once_a_file_is_added() {
    use slint::platform::{Key, WindowEvent};
    for stops in 1..=40 {
        let b = bound();
        let r = b.with_input();
        b.answer(&r, ready());
        let press = |text: slint::SharedString| {
            b.win
                .window()
                .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            b.win
                .window()
                .dispatch_event(WindowEvent::KeyReleased { text });
            slint::platform::update_timers_and_animations();
        };
        for _ in 0..stops {
            press(Key::Tab.into());
        }
        press(" ".into());
        if b.state().get_write_log() {
            return;
        }
    }
    panic!("Tab never reaches Write log");
}

#[test]
fn after_finishing_starts_from_the_remembered_choice_and_is_enqueued() {
    use sharpcut_engine::settings::AfterMode;
    let b = bound();
    let r = b.with_input();
    b.answer(&r, ready());
    b.state().set_after(1);
    b.state().invoke_start();
    let sent = b.take();
    let [ToolCommand::Enqueue(queued)] = &sent[..] else {
        panic!("{sent:?}");
    };
    assert_eq!(queued.after, AfterMode::SaveList);
}
