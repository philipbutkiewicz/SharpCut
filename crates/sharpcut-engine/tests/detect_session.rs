mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::detect::DetectRequest as ObjectsRequest;
use sharpcut_engine::detection::{DetectRequest, MarkerSpan};
use sharpcut_engine::jobs::JobState;
use sharpcut_engine::markers::{Marker, MarkerKind};
use sharpcut_engine::messages::MessageKey;
use sharpcut_engine::ml::{Accel, ModelStore, testmodel};
use sharpcut_engine::player::Event;
use sharpcut_engine::project::Project;
use sharpcut_engine::session::{Session, SessionDeps, SessionEvent, UiCommand};
use sharpcut_engine::settings::Settings;
use sharpcut_engine::tools::detect::DetectOptions;
use sharpcut_engine::tools::{ToolCommand, ToolEvent};
use sharpcut_media::Rational;
use support::RecordingSink;
use tempfile::TempDir;

const WAIT: Duration = Duration::from_secs(20);

/// Six seconds, black from 1 to 2 and silent from 3 to 4.5.
fn programme() -> &'static Path {
    static FILE: OnceLock<(TempDir, PathBuf)> = OnceLock::new();
    let (_, path) = FILE.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("programme.mp4");
        let done = Command::new(sharpcut_testmedia::ffmpeg_bin())
            .args(["-hide_banner", "-loglevel", "error", "-y"])
            .args([
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x240:rate=25:duration=6",
            ])
            .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=6"])
            .args([
                "-vf",
                "drawbox=t=fill:c=black:enable='between(t,0.99,1.97)'",
            ])
            .args(["-af", "volume=0:enable='between(t,3,4.5)'"])
            .args([
                "-c:v", "libx264", "-g", "25", "-pix_fmt", "yuv420p", "-c:a", "aac",
            ])
            .arg(&path)
            .status()
            .unwrap();
        assert!(done.success());
        (dir, path)
    });
    path
}

fn options(kinds: &[MarkerKind]) -> DetectOptions {
    let all = DetectOptions::default();
    let mut o = DetectOptions::none();
    for kind in kinds {
        match kind {
            MarkerKind::Blank => o.blank.clone_from(&all.blank),
            MarkerKind::Frozen => o.frozen.clone_from(&all.frozen),
            MarkerKind::Quiet => o.quiet.clone_from(&all.quiet),
            _ => unimplemented!(),
        }
    }
    o
}

type Log = Arc<(Mutex<Vec<SessionEvent>>, Condvar)>;

struct Rig {
    session: Session,
    log: Log,
    dir: TempDir,
}

fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let log: Log = Arc::default();
    let inner = log.clone();
    let session = Session::new(SessionDeps {
        sink: Arc::new(RecordingSink::default()),
        audio: Box::new(NullBackend::new()),
        config_dir: dir.path().join("cfg"),
        data_dir: dir.path().join("data"),
        on_event: Box::new(move |e| {
            inner.0.lock().unwrap().push(e);
            inner.1.notify_all();
        }),
    });
    Rig { session, log, dir }
}

impl Rig {
    fn mark(&self) -> usize {
        self.log.0.lock().unwrap().len()
    }

    fn wait<T>(&self, mark: usize, pick: impl Fn(&SessionEvent) -> Option<T>) -> T {
        let deadline = Instant::now() + WAIT;
        let mut g = self.log.0.lock().unwrap();
        loop {
            if let Some(found) = g.iter().skip(mark).find_map(&pick) {
                return found;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "timed out: {:?}", &g[mark..]);
            g = self.log.1.wait_timeout(g, left).unwrap().0;
        }
    }

    fn media(&self, name: &str) -> PathBuf {
        let path = self.dir.path().join(name);
        fs::copy(programme(), &path).unwrap();
        fs::canonicalize(path).unwrap()
    }

    fn open(&self, media: &Path) {
        let mark = self.mark();
        self.session
            .send(UiCommand::OpenMedia(vec![media.to_path_buf()]));
        self.wait(mark, |e| {
            matches!(e, SessionEvent::SegmentsChanged(..)).then_some(())
        });
    }

    fn markers(&self, mark: usize, count: usize) -> Vec<MarkerSpan> {
        self.wait(mark, |e| match e {
            SessionEvent::MarkersChanged(m) if m.len() == count => Some(m.clone()),
            _ => None,
        })
    }

    fn detect(&self, files: Option<Vec<PathBuf>>, kinds: &[MarkerKind]) {
        let options = options(kinds);
        self.session
            .send(UiCommand::Detect(DetectRequest { files, options }));
    }

    fn notice(&self, mark: usize) -> MessageKey {
        self.wait(mark, |e| match e {
            SessionEvent::Player(Event::Notice(k)) => Some(k.clone()),
            SessionEvent::Rejected(k) => Some(k.clone()),
            _ => None,
        })
    }
}

fn wait_file(path: &Path, pred: impl Fn(&Project) -> bool) -> Project {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Ok(p) = Project::read(path)
            && pred(&p)
        {
            return p;
        }
        assert!(Instant::now() < deadline, "no such project at {path:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn markers_of_the_current_file_are_saved_and_come_back() {
    let r = rig();
    let media = r.media("a.mp4");
    r.open(&media);
    let mark = r.mark();
    r.detect(None, &[MarkerKind::Blank]);
    let found = r.markers(mark, 1);
    assert_eq!(found[0].marker.kind, MarkerKind::Blank);
    assert!((found[0].start.to_seconds() - 1.0).abs() < 0.1, "{found:?}");
    assert_eq!(r.notice(mark), MessageKey::MarkersFound { count: 1 });
    r.wait(mark, |e| match e {
        SessionEvent::Tools(ToolEvent::Jobs(j)) => {
            j.iter().any(|j| j.state == JobState::Done).then_some(())
        }
        _ => None,
    });
    let sidecar = media.with_extension("sharpcut");
    wait_file(&sidecar, |p| p.markers.len() == 1);

    let mark = r.mark();
    r.session.send(UiCommand::Close);
    r.markers(mark, 0);
    let mark = r.mark();
    r.session.send(UiCommand::OpenMedia(vec![media.clone()]));
    r.markers(mark, 1);
}

#[test]
fn a_new_run_replaces_only_the_kinds_it_looked_for() {
    let r = rig();
    r.open(&r.media("a.mp4"));
    let mark = r.mark();
    r.detect(None, &[MarkerKind::Blank, MarkerKind::Quiet]);
    r.markers(mark, 2);
    r.notice(mark);
    let mark = r.mark();
    r.detect(None, &[MarkerKind::Quiet]);
    assert_eq!(r.notice(mark), MessageKey::MarkersFound { count: 1 });
    let found = r.markers(mark, 2);
    let quiet = found.iter().find(|m| m.marker.kind == MarkerKind::Quiet);
    assert!(
        (quiet.unwrap().start.to_seconds() - 3.0).abs() < 0.2,
        "{found:?}"
    );
}

#[test]
fn batch_results_for_a_file_that_is_not_open_go_to_its_sidecar() {
    let r = rig();
    let (a, b) = (r.media("a.mp4"), r.media("b.mp4"));
    r.open(&a);
    r.session.send(UiCommand::InsertCut);
    wait_file(&a.with_extension("sharpcut"), |p| p.segments.len() == 1);
    let mark = r.mark();
    r.session.send(UiCommand::Close);
    r.markers(mark, 0);

    let mark = r.mark();
    r.detect(Some(vec![a.clone(), b.clone()]), &[MarkerKind::Quiet]);
    let kept = wait_file(&a.with_extension("sharpcut"), |p| p.markers.len() == 1);
    assert_eq!(kept.segments.len(), 1);
    let made = wait_file(&b.with_extension("sharpcut"), |p| p.markers.len() == 1);
    assert!(made.segments.is_empty());
    assert_eq!(r.notice(mark), MessageKey::MarkersFound { count: 1 });

    let mark = r.mark();
    r.session.send(UiCommand::OpenMedia(vec![b]));
    r.markers(mark, 1);
}

#[test]
fn create_segments_from_markers_remove_and_clear() {
    let r = rig();
    r.open(&r.media("a.mp4"));
    let mark = r.mark();
    r.detect(None, &[MarkerKind::Blank, MarkerKind::Quiet]);
    r.markers(mark, 2);

    let segments = |mark: usize| {
        r.wait(mark, |e| match e {
            SessionEvent::SegmentsChanged(s, _) => Some(s.clone()),
            _ => None,
        })
    };
    let mark = r.mark();
    r.session
        .send(UiCommand::CreateSegments { keep_markers: true });
    assert_eq!(segments(mark).len(), 2);
    let mark = r.mark();
    r.session.send(UiCommand::Undo);
    assert!(segments(mark).is_empty());

    let mark = r.mark();
    r.session.send(UiCommand::RemoveMarker(0));
    assert_eq!(r.markers(mark, 1)[0].marker.kind, MarkerKind::Quiet);
    let mark = r.mark();
    r.session.send(UiCommand::ClearMarkers);
    r.markers(mark, 0);
}

#[test]
fn the_tool_command_stores_the_markers_and_reports_them() {
    let r = rig();
    let media = r.media("a.mp4");
    r.open(&media);
    let mark = r.mark();
    r.session.send(UiCommand::Tools(ToolCommand::Detect {
        inputs: vec![media.clone()],
        options: options(&[MarkerKind::Blank]),
    }));
    r.markers(mark, 1);
    let reported = r.wait(mark, |e| match e {
        SessionEvent::Tools(ToolEvent::Detected { markers, .. }) => Some(markers.len()),
        _ => None,
    });
    assert_eq!(reported, 1);
}

#[test]
fn a_clip_added_after_an_undone_one_does_not_inherit_its_markers() {
    let r = rig();
    let (a, b, c) = (r.media("a.mp4"), r.media("b.mp4"), r.media("c.mp4"));
    r.open(&a);
    let added = |media: &Path, clips: usize| {
        let mark = r.mark();
        r.session
            .send(UiCommand::AddMedia(vec![media.to_path_buf()]));
        r.wait(mark, |e| match e {
            SessionEvent::SegmentsChanged(s, _) => (s.len() == clips).then_some(()),
            _ => None,
        });
    };
    added(&b, 2);
    let mark = r.mark();
    r.detect(Some(vec![b.clone()]), &[MarkerKind::Blank]);
    r.markers(mark, 1);
    r.notice(mark);
    let mark = r.mark();
    r.session.send(UiCommand::Undo);
    r.markers(mark, 0);
    let mark = r.mark();
    added(&c, 2);
    r.markers(mark, 0);
}

#[test]
fn object_markers_join_the_others_and_are_saved() {
    let r = rig();
    let media = r.media("a.mp4");
    r.open(&media);
    let mark = r.mark();
    r.detect(None, &[MarkerKind::Blank]);
    r.markers(mark, 1);
    r.notice(mark);
    let object = |label: &str| Marker {
        kind: MarkerKind::Object,
        start: Rational::new(2, 1),
        end: Rational::new(3, 1),
        label: label.into(),
        confidence: 0.5,
    };
    for label in ["cat", "dog"] {
        let mark = r.mark();
        r.session.send(UiCommand::StoreMarkers {
            path: media.clone(),
            markers: vec![object(label)],
        });
        let spans = r.markers(mark, 2);
        assert!(spans.iter().any(|m| m.marker.label == label), "{spans:?}");
    }
    let sidecar = media.with_extension("sharpcut");
    wait_file(&sidecar, |p| {
        p.markers.iter().any(|m| m.marker.label == "dog")
    });
}

#[test]
fn an_unreadable_project_is_not_overwritten_by_detection() {
    let r = rig();
    let media = r.media("a.mp4");
    r.session.send(UiCommand::UpdateSettings(Settings {
        autosave_project: false,
        ..Settings::default()
    }));
    let mark = r.mark();
    r.detect(Some(vec![media.clone()]), &[MarkerKind::Blank]);
    assert_eq!(r.notice(mark), MessageKey::MarkersFound { count: 1 });
    let implicit = project_files(&r.dir.path().join("data"));
    assert_eq!(implicit.len(), 1, "{implicit:?}");
    fs::write(&implicit[0], "from a newer version").unwrap();
    let mark = r.mark();
    r.detect(Some(vec![media]), &[MarkerKind::Blank]);
    assert!(matches!(r.notice(mark), MessageKey::MarkersNotSaved { .. }));
    assert_eq!(
        fs::read_to_string(&implicit[0]).unwrap(),
        "from a newer version"
    );
}

fn project_files(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(project_files(&path));
        } else if path.extension().is_some_and(|e| e == "sharpcut") {
            found.push(path);
        }
    }
    found
}

/// Black, white from 2 s to 5 s, black until 7 s: what the test model finds.
fn white_part(dir: &Path) -> PathBuf {
    let video = dir.join("white.mkv");
    let source = "color=black:s=64x64:r=10:d=2[a];color=white:s=64x64:r=10:d=3[b];\
                  color=black:s=64x64:r=10:d=2[c];[a][b][c]concat=n=3";
    let done = Command::new(sharpcut_testmedia::ffmpeg_bin())
        .args([
            "-v", "error", "-y", "-f", "lavfi", "-i", source, "-c:v", "mpeg4",
        ])
        .arg(&video)
        .status()
        .unwrap();
    assert!(done.success());
    fs::canonicalize(video).unwrap()
}

#[test]
fn detected_boxes_are_saved_in_the_project_come_back_and_clear() {
    let r = rig();
    let video = white_part(r.dir.path());
    testmodel::write(&r.dir.path().join("src")).unwrap();
    let models = r.dir.path().join("models");
    let model = ModelStore::new(models.clone())
        .import(&r.dir.path().join("src"))
        .unwrap();
    r.open(&video);
    let mark = r.mark();
    r.session.send(UiCommand::Tools(ToolCommand::DetectObjects(
        ObjectsRequest {
            source: video.clone(),
            models_dir: models,
            model,
            every_ms: 500,
            confidence: 0.5,
            iou: None,
            classes: None,
            accel: Accel::Auto,
        },
    )));
    let found = r.wait(mark, |e| match e {
        SessionEvent::Tools(ToolEvent::Objects { found, .. }) => Some(found.clone()),
        _ => None,
    });
    let path = r.wait(mark, |e| match e {
        SessionEvent::ProjectState(p) => p.explicit_path.clone(),
        _ => None,
    });
    let saved = Project::read(&path).unwrap();
    let kept = &saved.detections[0];
    assert_eq!(kept.classes, found.result.classes);
    let drawn: Vec<i64> = found
        .result
        .frames
        .iter()
        .filter(|f| !f.boxes.is_empty())
        .map(|f| f.time_ms)
        .collect();
    assert_eq!(
        kept.frames.iter().map(|f| f.time_ms).collect::<Vec<_>>(),
        drawn
    );
    assert_eq!(Project::from_ron(&saved.to_ron().unwrap()).unwrap(), saved);

    let again = rig();
    let mark = again.mark();
    again.session.send(UiCommand::OpenProject(path.clone()));
    let loaded = again.wait(mark, |e| match e {
        SessionEvent::Detections(d) => Some(d.clone()),
        _ => None,
    });
    assert_eq!(loaded[0].source, video);
    assert_eq!(loaded[0].frames, kept.frames);
    assert_eq!(loaded[0].markers.len(), found.result.markers.len());
    again.wait(mark, |e| {
        matches!(e, SessionEvent::SegmentsChanged(..)).then_some(())
    });

    // Deleting the only marker takes its boxes with it.
    let mark = again.mark();
    again.session.send(UiCommand::RemoveMarker(0));
    let gone = again.wait(mark, |e| match e {
        SessionEvent::Detections(d) => Some(d.clone()),
        _ => None,
    });
    assert!(gone[0].frames.is_empty());

    drop(again);
    assert!(Project::read(&path).unwrap().detections.is_empty());

    saved.write(&path).unwrap();
    let third = rig();
    let mark = third.mark();
    third.session.send(UiCommand::OpenProject(path.clone()));
    third.wait(mark, |e| {
        matches!(e, SessionEvent::SegmentsChanged(..)).then_some(())
    });
    let mark = third.mark();
    third.session.send(UiCommand::ClearMarkers);
    let cleared = third.wait(mark, |e| match e {
        SessionEvent::Detections(d) => Some(d.clone()),
        _ => None,
    });
    assert!(cleared[0].frames.is_empty());
    drop(third);
    assert!(Project::read(&path).unwrap().detections.is_empty());
}
