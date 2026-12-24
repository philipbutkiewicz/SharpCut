use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use ffmpeg_next::codec::Parameters;
use i_slint_backend_testing::ElementHandle;
use sharpcut_app::app::{AppDirs, AppHandle};
use sharpcut_app::bind::{bind_all, on_event};
use sharpcut_app::{AppState, InputsState, JobsState, MainWindow, MergeState, MergeTrack};
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::export::planner::StreamParams;
use sharpcut_engine::job::JobId;
use sharpcut_engine::player::{PresentedFrame, VideoSink};
use sharpcut_engine::project::MediaRef;
use sharpcut_engine::session::{ProjectInfo, SessionEvent, UiCommand};
use sharpcut_engine::settings::Settings;
use sharpcut_engine::tools::{
    DroppedStream, InputInfo, OutputTrack, PlannedTrack, ToolCommand, ToolEvent, ToolIssue,
    ToolPreview, ToolRequest, ToolSpec, TrackCell, TrackLayout, TranscodeOptions,
};
use sharpcut_engine::{ClipId, MessageKey};
use sharpcut_media::export::streams::SourceStream;
use sharpcut_media::export::{Container, StreamType};
use sharpcut_media::transcode::{AudioCodec, AudioTarget};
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

fn bound() -> Bound {
    thread_local!(static INIT: std::sync::Once = const { std::sync::Once::new() });
    INIT.with(|o| o.call_once(i_slint_backend_testing::init_no_event_loop));
    let win = MainWindow::new().unwrap();
    win.window().set_size(PhysicalSize::new(1180, 760));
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

fn stream(index: usize, kind: StreamType, codec: &str, language: &str) -> SourceStream {
    SourceStream {
        index,
        kind,
        codec: codec.into(),
        params: Parameters::new(),
        time_base: Rational::new(1, 1000),
        frame_rate: Rational::new(0, 1),
        metadata: vec![("language".into(), language.into())],
        disposition: 0,
        attached_pic: None,
        width: 0,
        height: 0,
        pix_fmt: String::new(),
        sample_rate: 48000,
        channels: if kind == StreamType::Audio { 2 } else { 0 },
        extradata: Vec::new(),
        hdr: false,
        display: Default::default(),
        beside: Default::default(),
    }
}

fn info(id: u64, name: &str, streams: Vec<SourceStream>) -> InputInfo {
    InputInfo {
        id,
        path: format!("/v/{name}").into(),
        name: name.into(),
        size: 1000,
        mtime_ms: 0,
        stamp: None,
        media: MediaInfo {
            container: "mov".into(),
            duration: Some(Timestamp::new(1_000_000, Rational::new(1, 1_000_000))),
            start: Timestamp::new(0, Rational::new(1, 1_000_000)),
            video: None,
            audio_streams: 0,
            audio_tracks: Vec::new(),
            subtitle_streams: 0,
            chapters: 0,
        },
        streams,
        params: StreamParams {
            video: None,
            audio: Vec::new(),
            other: Vec::new(),
        },
    }
}

impl Bound {
    fn merge(&self) -> MergeState<'_> {
        self.win.global::<MergeState>()
    }

    fn event(&self, event: ToolEvent) {
        on_event(&self.win, &SessionEvent::Tools(event));
    }

    fn take(&self) -> Vec<ToolCommand> {
        std::mem::take(&mut self.sent.lock().unwrap())
    }

    fn paths(&self) -> Vec<(u64, String)> {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .filter_map(|c| match c {
                ToolCommand::Inspect { id, path, .. } => {
                    Some((*id, path.to_string_lossy().into_owned()))
                }
                _ => None,
            })
            .collect()
    }

    fn last_preview(&self) -> ToolRequest {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find_map(|c| match c {
                ToolCommand::Preview(r) => Some(r.clone()),
                _ => None,
            })
            .expect("no preview request")
    }

    fn layout(&self) -> TrackLayout {
        match self.last_preview().spec {
            ToolSpec::Merge { layout, .. } => layout,
            other => panic!("{other:?}"),
        }
    }

    /// Opens the dialog with these files, already read.
    fn open(&self, files: &[(&str, Vec<SourceStream>)]) -> Vec<u64> {
        self.merge().invoke_open();
        let paths: Vec<SharedString> = files
            .iter()
            .map(|(n, _)| format!("/v/{n}").into())
            .collect();
        self.win
            .global::<InputsState>()
            .invoke_add_paths(ModelRc::new(VecModel::from(paths)));
        let added = self.paths();
        for ((id, _), (name, streams)) in added.iter().zip(files) {
            let info = info(*id, name, streams.clone());
            self.event(ToolEvent::Inspected(*id, Ok(Box::new(info))));
        }
        added.iter().map(|(id, _)| *id).collect()
    }

    fn answer(&self, mut preview: ToolPreview) {
        preview.request_id = self.last_preview().request_id;
        self.event(ToolEvent::Preview(preview));
    }

    fn tracks(&self) -> Vec<MergeTrack> {
        self.merge().get_tracks().iter().collect()
    }

    fn cells(&self, track: usize) -> Vec<String> {
        self.tracks()[track]
            .cells
            .iter()
            .map(|c| c.text.to_string())
            .collect()
    }

    fn dropped(&self) -> Vec<String> {
        self.merge().get_dropped().iter().map(Into::into).collect()
    }

    fn visible(&self, label: &str) -> bool {
        ElementHandle::find_by_accessible_label(&self.win, label).any(|e| e.size().width > 0.0)
    }
}

fn two_files() -> [(&'static str, Vec<SourceStream>); 2] {
    [
        ("a.mp4", vec![stream(1, StreamType::Audio, "aac", "eng")]),
        (
            "b.mp4",
            vec![
                stream(1, StreamType::Audio, "aac", "eng"),
                stream(2, StreamType::Audio, "ac3", "pol"),
            ],
        ),
    ]
}

fn differing() -> ToolPreview {
    ToolPreview {
        outputs: vec!["/v/a-merged.mp4".into()],
        tracks: vec![PlannedTrack {
            kind: StreamType::Audio,
            codec: "aac".into(),
            language: Some("eng".into()),
            channels: 2,
            cells: vec![TrackCell::Stream(1), TrackCell::Stream(1)],
        }],
        tracks_differ: true,
        ..Default::default()
    }
}

#[test]
fn layout_choice_only_when_tracks_differ() {
    let b = bound();
    b.open(&two_files());
    let mut same = differing();
    same.tracks_differ = false;
    b.answer(same);
    assert!(!b.visible("Track layout"));
    assert!(b.merge().get_can_start());
    b.answer(differing());
    assert!(b.visible("Track layout"));
}

#[test]
fn layout_follow_keep_all_and_followed_file() {
    let b = bound();
    let ids = b.open(&two_files());
    assert_eq!(b.layout(), TrackLayout::Follow(ids[0]));
    b.answer(differing());
    b.merge().set_follow(1);
    b.merge().invoke_changed();
    assert_eq!(b.layout(), TrackLayout::Follow(ids[1]));
    assert!(!b.merge().get_can_start());
    b.merge().invoke_set_layout(1);
    assert_eq!(b.layout(), TrackLayout::KeepAll);
}

#[test]
fn custom_edit_resends_preview_with_mapping() {
    let b = bound();
    let ids = b.open(&two_files());
    b.answer(differing());
    b.merge().invoke_set_layout(2);
    let track = |a: Option<usize>, b_: Option<usize>| OutputTrack {
        kind: StreamType::Audio,
        sources: [(ids[0], a), (ids[1], b_)]
            .into_iter()
            .filter_map(|(id, s)| Some((id, s?)))
            .collect::<BTreeMap<_, _>>(),
    };
    assert_eq!(
        b.layout(),
        TrackLayout::Custom(vec![track(Some(1), Some(1))])
    );
    let choices: Vec<String> = b.tracks()[0]
        .cells
        .row_data(1)
        .unwrap()
        .choices
        .iter()
        .map(Into::into)
        .collect();
    assert_eq!(choices, ["Silence", "#1 aac eng 2ch", "#2 ac3 pol 2ch"]);

    b.take();
    b.merge().invoke_set_cell(0, 1, 2);
    assert_eq!(
        b.layout(),
        TrackLayout::Custom(vec![track(Some(1), Some(2))])
    );
    assert_eq!(b.cells(0), ["#1 aac eng 2ch", "#2 ac3 pol 2ch"]);
    b.merge().invoke_set_cell(0, 0, 0);
    assert_eq!(b.layout(), TrackLayout::Custom(vec![track(None, Some(2))]));
    assert_eq!(b.cells(0)[0], "Silence");

    b.merge().invoke_add_track(1);
    let TrackLayout::Custom(tracks) = b.layout() else {
        panic!()
    };
    assert_eq!(tracks.len(), 2);
    assert_eq!(tracks[1].kind, StreamType::Subtitle);
    assert_eq!(b.cells(1), ["Nothing", "Nothing"]);
    b.merge().invoke_remove_track(1);
    assert_eq!(b.layout(), TrackLayout::Custom(vec![track(None, Some(2))]));
}

#[test]
fn removing_a_file_drops_its_mappings() {
    let b = bound();
    let ids = b.open(&two_files());
    b.answer(differing());
    b.merge().invoke_set_layout(2);
    b.win.global::<InputsState>().invoke_remove(ids[0] as i32);
    assert_eq!(
        b.layout(),
        TrackLayout::Custom(vec![OutputTrack {
            kind: StreamType::Audio,
            sources: BTreeMap::from([(ids[1], 1)]),
        }])
    );
    assert_eq!(b.last_preview().inputs, [ids[1]]);
}

#[test]
fn filled_and_dropped_tracks_are_shown() {
    let b = bound();
    let ids = b.open(&two_files());
    let mut preview = differing();
    preview.tracks[0].cells[0] = TrackCell::Silence;
    preview.dropped = vec![DroppedStream {
        input: ids[1],
        stream: 2,
        kind: StreamType::Audio,
        codec: "ac3".into(),
    }];
    b.answer(preview);
    assert_eq!(b.cells(0), ["Silence", "#1 aac eng 2ch"]);
    assert!(b.tracks()[0].cells.row_data(0).unwrap().filled);
    assert_eq!(b.dropped(), ["b.mp4 · #2 Audio ac3"]);
    assert!(b.visible("Silence"));
    assert!(b.visible("b.mp4 · #2 Audio ac3"));
}

#[test]
fn stale_preview_is_ignored() {
    let b = bound();
    b.open(&two_files());
    let old = b.last_preview().request_id;
    b.merge().invoke_set_layout(1);
    let mut preview = differing();
    preview.request_id = old;
    b.event(ToolEvent::Preview(preview));
    assert!(b.tracks().is_empty());
    assert!(!b.merge().get_can_start());
}

fn clips(b: &Bound, paths: &[&str]) {
    let clips = paths
        .iter()
        .enumerate()
        .map(|(n, p)| MediaRef {
            id: ClipId(n as u64 + 1),
            path: p.into(),
            size: 0,
            mtime_unix_ms: 0,
            duration: None,
        })
        .collect();
    on_event(
        &b.win,
        &SessionEvent::ProjectState(ProjectInfo {
            explicit_path: None,
            clips,
            needs_relink: false,
            audio_track: None,
            working_folder: None,
        }),
    );
}

#[test]
fn menu_prefills_open_clips() {
    let b = bound();
    clips(&b, &["/v/z.mkv", "/v/a.mp4"]);
    b.merge().invoke_open();
    assert!(b.merge().get_shown());
    assert!(b.win.global::<AppState>().get_tool_dialog_open());
    let paths: Vec<String> = b.paths().into_iter().map(|p| p.1).collect();
    assert_eq!(paths, ["/v/z.mkv", "/v/a.mp4"]);
    let (id, _) = b.paths()[0];
    let first = info(id, "z.mkv", Vec::new());
    b.event(ToolEvent::Inspected(id, Ok(Box::new(first))));
    assert_eq!(b.merge().get_container(), 0);
    assert!(matches!(
        b.last_preview().spec,
        ToolSpec::Merge {
            container: Container::Mkv,
            ..
        }
    ));
    b.merge().invoke_close();
    assert!(!b.merge().get_shown());
    assert!(!b.win.global::<AppState>().get_tool_dialog_open());
    assert!(b.take().iter().any(|c| matches!(c, ToolCommand::Forget(_))));
}

#[test]
fn open_with_files_prefills_them_in_order() {
    let b = bound();
    clips(&b, &["/v/old.mp4"]);
    let files: Vec<SharedString> = vec!["/v/2.mp4".into(), "/v/1.mp4".into()];
    b.merge()
        .invoke_open_with(ModelRc::new(VecModel::from(files)));
    assert!(b.merge().get_shown());
    let paths: Vec<String> = b.paths().into_iter().map(|p| p.1).collect();
    assert_eq!(paths, ["/v/2.mp4", "/v/1.mp4"]);
}

#[test]
fn request_follows_settings_and_dialog_choices() {
    let b = bound();
    let mut settings = Settings::default();
    settings.export.write_log = true;
    on_event(&b.win, &SessionEvent::SettingsChanged(settings));
    let ids = b.open(&two_files());
    let request = b.last_preview();
    assert_eq!(request.inputs, ids);
    assert!(request.template.starts_with("${FILENAME}-merged-"));
    assert!(request.write_log);
    assert!(matches!(
        request.spec,
        ToolSpec::Merge {
            container: Container::Mp4,
            reencode: None,
            chapters: true,
            ..
        }
    ));
    b.merge().set_container(5);
    b.merge().set_chapters(false);
    b.merge().invoke_changed();
    assert!(matches!(
        b.last_preview().spec,
        ToolSpec::Merge {
            container: Container::MpegTs,
            chapters: false,
            ..
        }
    ));
}

#[test]
fn mismatch_shows_reencode_offer_and_no_start() {
    let b = bound();
    let ids = b.open(&two_files());
    let mut preview = differing();
    preview.can_reencode = true;
    preview.issues = vec![
        ToolIssue {
            input: Some(ids[1]),
            message: MessageKey::ToolHdrMix,
            blocks: true,
        },
        ToolIssue {
            input: None,
            message: MessageKey::ToolMergeNeedsTwo,
            blocks: true,
        },
    ];
    b.answer(preview);
    assert!(!b.merge().get_can_start());
    assert!(b.visible("Re-encode to Match"));
    assert!(b.visible("Add at least two files"));
    assert!(
        b.win
            .global::<InputsState>()
            .get_rows()
            .row_data(1)
            .unwrap()
            .blocks
    );
    b.take();
    b.merge().invoke_start();
    assert!(b.take().is_empty());
}

#[test]
fn start_enqueues_then_closes_and_opens_jobs() {
    let b = bound();
    b.open(&two_files());
    b.answer(differing());
    assert!(b.merge().get_can_start());
    b.take();
    b.merge().invoke_start();
    assert!(matches!(b.take()[..], [ToolCommand::Enqueue(_)]));
    assert!(b.merge().get_shown());
    assert!(!b.merge().get_can_start());
    b.event(ToolEvent::Enqueued(vec![JobId(1)]));
    assert!(!b.merge().get_shown());
    assert!(b.win.global::<JobsState>().get_shown());
}

#[test]
fn edits_while_enqueueing_neither_start_twice_nor_keep_the_dialog() {
    let b = bound();
    b.open(&two_files());
    b.answer(differing());
    b.merge().invoke_start();
    b.merge().invoke_changed();
    b.answer(differing());
    assert!(!b.merge().get_can_start());
    b.event(ToolEvent::Enqueued(vec![JobId(1)]));
    assert!(!b.merge().get_shown());
}

#[test]
fn blocked_enqueue_shows_why_and_allows_another_start() {
    let b = bound();
    b.open(&two_files());
    b.answer(differing());
    b.take();
    b.merge().invoke_start();
    let id = match &b.take()[..] {
        [ToolCommand::Enqueue(r)] => r.request_id,
        other => panic!("{other:?}"),
    };
    let mut blocked = differing();
    blocked.request_id = id;
    blocked.issues = vec![ToolIssue {
        input: None,
        message: MessageKey::ToolMergeNeedsTwo,
        blocks: true,
    }];
    b.event(ToolEvent::Preview(blocked));
    assert!(b.merge().get_shown());
    assert!(b.visible("Add at least two files"));
}

fn offered(b: &Bound) -> Vec<u64> {
    let ids = b.open(&two_files());
    let mut preview = differing();
    preview.can_reencode = true;
    b.answer(preview);
    ids
}

fn reencode_of(r: &ToolRequest) -> Option<TranscodeOptions> {
    match &r.spec {
        ToolSpec::Merge { reencode, .. } => reencode.clone(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn reencodes_only_after_the_click() {
    let b = bound();
    offered(&b);
    b.merge().invoke_changed();
    b.merge().invoke_set_layout(1);
    let sent = b.take();
    assert!(sent.iter().all(|c| !matches!(
        c,
        ToolCommand::Preview(r) | ToolCommand::Enqueue(r) if reencode_of(r).is_some()
    )));
    assert!(!b.visible("Video codec"));

    b.merge().invoke_reencode();
    let options = reencode_of(&b.last_preview()).expect("asked to re-encode");
    assert!(matches!(
        options.audio,
        AudioTarget::Encode {
            codec: AudioCodec::Aac,
            ..
        }
    ));
    assert!(options.size.is_none() && options.fps.is_none());
    assert!(b.merge().get_reencoding());
    assert!(b.visible("Video codec"));
    assert!(matches!(b.layout(), TrackLayout::KeepAll));
    b.answer(differing());
    b.take();
    b.merge().invoke_start();
    match &b.take()[..] {
        [ToolCommand::Enqueue(r)] => assert!(reencode_of(r).is_some()),
        other => panic!("{other:?}"),
    }
}

#[test]
fn adding_a_file_resets_reencode() {
    let b = bound();
    offered(&b);
    b.merge().invoke_reencode();
    b.win
        .global::<InputsState>()
        .invoke_add_paths(ModelRc::new(VecModel::from(vec![SharedString::from(
            "/v/c.mp4",
        )])));
    assert!(!b.merge().get_reencoding());
    assert!(reencode_of(&b.last_preview()).is_none());
}

#[test]
fn lossless_button_and_reopening_leave_reencode() {
    let b = bound();
    offered(&b);
    b.merge().invoke_reencode();
    b.merge().invoke_lossless();
    assert!(!b.merge().get_reencoding());
    assert!(reencode_of(&b.last_preview()).is_none());
    b.merge().invoke_reencode();
    b.merge().invoke_close();
    offered(&b);
    assert!(!b.merge().get_reencoding());
    assert!(reencode_of(&b.last_preview()).is_none());
}

#[test]
fn previewed_epoch_name_is_the_one_enqueued() {
    let b = bound();
    b.open(&two_files());
    let shown = b.last_preview().template;
    assert!(!shown.contains("EPOCH"), "{shown}");
    b.answer(differing());
    std::thread::sleep(std::time::Duration::from_millis(5));
    b.take();
    b.merge().invoke_start();
    match &b.take()[..] {
        [ToolCommand::Enqueue(r)] => assert_eq!(r.template, shown),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_followed_files_language_titles_the_track() {
    let b = bound();
    let mut files = two_files();
    files[1].1[0] = stream(1, StreamType::Audio, "aac", "ger");
    b.open(&files);
    b.merge().set_follow(1);
    b.merge().invoke_changed();
    b.answer(differing());
    let title = b.tracks()[0].title.to_string();
    assert!(title.contains("ger"), "{title}");
}

#[test]
fn after_finishing_is_part_of_the_request() {
    use sharpcut_engine::settings::AfterMode;
    let b = bound();
    b.open(&two_files());
    b.answer(differing());
    b.take();
    b.merge().set_after(2);
    b.merge().invoke_start();
    let [ToolCommand::Enqueue(r)] = &b.take()[..] else {
        panic!("no enqueue");
    };
    assert_eq!(r.after, AfterMode::Delete);
}

#[test]
fn same_as_source_falls_back_and_says_so() {
    use sharpcut_engine::export::planner::AudioParams;
    let b = bound();
    b.merge().invoke_open();
    let paths: Vec<SharedString> = vec!["/v/a.avi".into()];
    b.win
        .global::<InputsState>()
        .invoke_add_paths(ModelRc::new(VecModel::from(paths)));
    let (id, _) = b.paths()[0];
    let mut first = info(id, "a.avi", Vec::new());
    first.params.audio.push(AudioParams {
        stream: 1,
        codec: "opus".into(),
        sample_rate: 48000,
        channels: 2,
        unsupported_in: vec![Container::Avi],
    });
    b.event(ToolEvent::Inspected(id, Ok(Box::new(first))));
    assert_eq!(b.merge().get_container(), 0);
    assert!(matches!(
        b.last_preview().spec,
        ToolSpec::Merge {
            container: Container::Mkv,
            ..
        }
    ));
    assert_eq!(
        b.merge().get_container_note(),
        "AVI cannot hold these streams, using MKV"
    );
    b.merge().set_container(1);
    b.merge().invoke_changed();
    assert_eq!(b.merge().get_container_note(), "");
}
