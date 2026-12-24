mod support;

use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use sharpcut_engine::ClipId;
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::export::types::{
    ExportMode, ExportRequest, OnExists, OutputLocation, StreamKey,
};
use sharpcut_engine::messages::MessageKey;
use sharpcut_engine::naming::{DEFAULT_CUT_MERGED_TEMPLATE, DEFAULT_CUT_TEMPLATE};
use sharpcut_engine::session::{Session, SessionDeps, SessionEvent, UiCommand};
use sharpcut_engine::settings::Settings;
use sharpcut_media::export::{Container, CutMode, SnapMode};
use sharpcut_media::{MediaError, Rational};

fn request() -> ExportRequest {
    ExportRequest {
        request_id: 7,
        mode: ExportMode::Separate,
        cut_mode: CutMode::Keyframe,
        snap: SnapMode::Before,
        container: Container::Mkv,
        same_as_source: false,
        chapters: false,
        template: DEFAULT_CUT_TEMPLATE.to_string(),
        location: OutputLocation::NextToSource,
        working_folder: None,
        on_exists: OnExists::AutoNumber,
        consent: BTreeMap::new(),
        streams: BTreeMap::<StreamKey, _>::new(),
        segments: None,
        write_log: false,
        after: sharpcut_engine::settings::AfterMode::Keep,
        reencode: None,
    }
}

#[test]
fn export_settings_default_matches_naming_defaults() {
    let s = Settings::default();
    assert_eq!(s.export.template_cut, DEFAULT_CUT_TEMPLATE);
    assert_eq!(s.export.template_cut_merged, DEFAULT_CUT_MERGED_TEMPLATE);
    assert_eq!(s.export.snap, SnapMode::Before);
    assert_eq!(s.export.cut_mode, CutMode::Keyframe);
    assert_eq!(s.export.mode, ExportMode::Merge);
    assert_eq!(s.export.container, None);
    assert!(s.export.chapters_merge && !s.export.chapters_separate);
    assert_eq!(s.export.location, OutputLocation::NextToSource);
    assert_eq!(s.export.on_exists, OnExists::AutoNumber);
}

#[test]
fn settings_file_without_export_key_loads_with_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.ron");
    std::fs::write(&path, "(hardware_decode: false, volume: 0.5)").unwrap();
    let s = Settings::load(&path);
    assert!(!s.hardware_decode);
    assert_eq!(s.export, Settings::default().export);
    assert!(!dir.path().join("settings.ron.bad").exists());
}

#[test]
fn export_settings_survive_a_save_and_load() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.ron");
    let mut s = Settings::default();
    s.export.container = Some(Container::MpegTs);
    s.export.mode = ExportMode::Merge;
    s.export.cut_mode = CutMode::Exact;
    s.export.snap = SnapMode::After;
    s.export.on_exists = OnExists::Overwrite;
    s.export.location = OutputLocation::WorkingFolder;
    s.export.working_folder = Some("/tmp/out".into());
    s.save(&path).unwrap();
    assert_eq!(Settings::load(&path).export, s.export);
}

#[test]
fn export_settings_with_unknown_values_read_as_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.ron");
    std::fs::write(
        &path,
        r#"(export: (container: Some("avi"), snap: "sideways"))"#,
    )
    .unwrap();
    let s = Settings::load(&path);
    assert_eq!(s.export.container, None);
    assert_eq!(s.export.snap, SnapMode::Before);
}

#[derive(Clone, Default)]
struct Log(Arc<(Mutex<Vec<SessionEvent>>, Condvar)>);

#[test]
fn export_commands_without_media_are_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let log = Log::default();
    let sink_log = log.clone();
    let session = Session::new(SessionDeps {
        sink: support::RecordingSink::new(),
        audio: Box::new(NullBackend::new()),
        config_dir: tmp.path().join("cfg"),
        data_dir: tmp.path().join("data"),
        on_event: Box::new(move |e| {
            sink_log.0.0.lock().unwrap().push(e);
            sink_log.0.1.notify_all();
        }),
    });
    session.send(UiCommand::ExportPrepare(request()));
    session.send(UiCommand::ExportStart(request()));
    session.send(UiCommand::ExportCancel);
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut g = log.0.0.lock().unwrap();
    loop {
        let refused = g
            .iter()
            .filter(|e| matches!(e, SessionEvent::Rejected(MessageKey::EditNoVideo)))
            .count();
        let done = g
            .iter()
            .filter(|e| matches!(e, SessionEvent::ExportDone(..)))
            .count();
        if refused >= 2 && done == 1 {
            break;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "expected two refusals and one ExportDone");
        g = log.0.1.wait_timeout(g, left).unwrap().0;
    }
}

fn export_keys() -> Vec<MessageKey> {
    use MessageKey::*;
    let s = |t: &str| t.to_string();
    vec![
        ExportUnavailable,
        ExportNoSegments,
        ExportOpenSegments {
            names: s("a"),
            count: 1,
        },
        ExportEmptySegment { name: s("a") },
        ExportMergeVideo {
            clip: s("a"),
            detail: s("b"),
        },
        ExportMergeAudio {
            clip: s("a"),
            detail: s("b"),
        },
        ExportMergeStreams { clip: s("a") },
        ExportMergeRotation { clip: s("a") },
        ExportMergeAspect { clip: s("a") },
        ExportMergeColor { clip: s("a") },
        ExportMergeOpenGop { clip: s("a") },
        ExportExactOpenGop { name: s("a") },
        ExportExactNoEncoder { name: s("a") },
        ExportExactFormat { name: s("a") },
        ExportExactDynamicHdr { name: s("a") },
        ExportExactMultiview { name: s("a") },
        ExportExactNoCleanStart { name: s("a") },
        ExportStreamUnsupported {
            stream: s("a"),
            codec: s("b"),
            container: s("c"),
        },
        ExportConsentRequired,
        ExportSegmentUnsupported { name: s("a") },
        ExportNotEnoughSpace {
            needed: s("1"),
            free: s("0"),
        },
        ExportDestReadOnly,
        ExportWorkingFolderUnset,
        WorkingFolderCreateFailed,
        WorkingFolderReadOnly,
        ExportSourceChanged { clip: s("a") },
        ExportDiskFull,
        ExportCancelled,
        ExportFailed { name: s("a") },
        ExportChaptersSkipped { container: s("a") },
        ExportAvOffset { ms: 12 },
        ExportHdrNotice,
        ExportCropShows { container: s("a") },
        ExportRotationLost { container: s("a") },
        ExportContainerChanged {
            wanted: s("a"),
            used: s("b"),
        },
        ExportDone { count: 2 },
    ]
}

#[test]
fn every_export_message_key_has_an_english_msgid() {
    for k in export_keys() {
        assert!(!k.msgid().is_empty(), "{k:?}");
    }
}

#[test]
fn export_message_keys_declare_the_arguments_their_msgid_uses() {
    for k in export_keys() {
        let id = k.msgid();
        let names: Vec<_> = k.args().into_iter().map(|(n, _)| n).collect();
        for n in &names {
            assert!(id.contains(&format!("{{{n}}}")), "{k:?}: {n} unused");
        }
        let mut rest = id;
        while let Some(i) = rest.find('{') {
            let j = rest[i..].find('}').unwrap() + i;
            assert!(names.contains(&&rest[i + 1..j]), "{k:?}: {}", &rest[i..=j]);
            rest = &rest[j + 1..];
        }
    }
}

#[test]
fn new_media_errors_map_to_export_message_keys() {
    assert_eq!(
        MessageKey::from(MediaError::DiskFull),
        MessageKey::ExportDiskFull
    );
    assert_eq!(
        MessageKey::from(MediaError::Cancelled),
        MessageKey::ExportCancelled
    );
    let _ = MessageKey::from(MediaError::Unsupported);
    let _ = MessageKey::from(MediaError::Mux);
    assert_eq!(MediaError::Mux.to_string(), "Mux");
}

#[test]
fn container_helpers_describe_each_format() {
    assert_eq!(Container::Mp4.ext(), "mp4");
    assert_eq!(Container::MpegTs.ext(), "ts");
    assert!(Container::Mp4.supports_edit_list() && Container::Mov.supports_edit_list());
    assert!(!Container::Mkv.supports_edit_list());
    assert!(Container::Mkv.supports_chapters() && !Container::WebM.supports_chapters());
    assert!(!Container::MpegTs.supports_chapters());
}

#[test]
fn stream_keys_order_by_clip_then_index() {
    let a = StreamKey {
        clip: ClipId(1),
        index: 5,
    };
    let b = StreamKey {
        clip: ClipId(2),
        index: 0,
    };
    assert!(a < b);
    let _ = Rational::new(1, 1);
}
