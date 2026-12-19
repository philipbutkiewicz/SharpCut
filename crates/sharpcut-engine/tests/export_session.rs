//! Export end to end: a real Session, real files, the golden verifier.

#[path = "support/gate.rs"]
mod gate;
mod support;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gate::Gate;
use sharpcut_engine::MessageKey;
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::export::types::*;
use sharpcut_engine::job::JobId;
use sharpcut_engine::session::{Session, SessionDeps, SessionEvent, TestHooks, UiCommand};
use sharpcut_media::export::{Container, CutMode, SnapMode, VideoMethod};
use sharpcut_testmedia::{Cont, Kind, assert_clean, generate, inspect};
use support::{RecordingSink, ms};

const WAIT: Duration = Duration::from_secs(30);

struct Rig {
    session: Session,
    events: Receiver<SessionEvent>,
    media: PathBuf,
    dir: tempfile::TempDir,
}

impl Rig {
    fn new(cont: Cont) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let fixture = generate(Kind::ClosedGop, cont);
        let media = dir.path().join(fixture.path.file_name().unwrap());
        fs::copy(&fixture.path, &media).unwrap();
        let sink = RecordingSink::new();
        let (tx, events) = channel();
        let tx = Mutex::new(tx);
        let session = Session::new(SessionDeps {
            sink: sink.clone(),
            audio: Box::new(NullBackend::new()),
            config_dir: dir.path().join("cfg"),
            data_dir: dir.path().join("data"),
            on_event: Box::new(move |e| {
                let _ = tx.lock().unwrap().send(e);
            }),
        });
        sink.attach(session.clock());
        Rig {
            session,
            events,
            media,
            dir,
        }
    }

    fn until<T>(&self, mut pick: impl FnMut(&SessionEvent) -> Option<T>) -> T {
        loop {
            let e = self.events.recv_timeout(WAIT).expect("event");
            if let Some(found) = pick(&e) {
                return found;
            }
        }
    }

    fn edit(&self, at_ms: i64, command: UiCommand) {
        self.session.send(UiCommand::Seek {
            target: ms(at_ms),
            scrub: false,
        });
        self.session.send(command);
        self.until(|e| matches!(e, SessionEvent::SegmentsChanged(..)).then_some(()));
    }

    /// Opens the file and marks 1..3 s and 5.5..7 s.
    fn open_with_two_segments(&self) {
        self.session
            .send(UiCommand::OpenMedia(vec![self.media.clone()]));
        self.until(|e| matches!(e, SessionEvent::SegmentsChanged(..)).then_some(()));
        self.edit(1000, UiCommand::InsertCut);
        self.edit(3000, UiCommand::SetEnd);
        self.edit(5500, UiCommand::InsertCut);
        self.edit(7000, UiCommand::SetEnd);
    }

    fn plan(&self, req: &ExportRequest) -> ExportPlan {
        self.session.send(UiCommand::ExportPrepare(req.clone()));
        self.until(|e| match e {
            SessionEvent::ExportPlan(p) if p.request_id == req.request_id => {
                Some(p.as_ref().clone())
            }
            _ => None,
        })
    }

    fn export(&self, req: &ExportRequest) -> ExportReport {
        self.session.send(UiCommand::ExportStart(req.clone()));
        self.until(|e| match e {
            SessionEvent::ExportDone(_, r) => Some(r.clone()),
            _ => None,
        })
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

fn request(mode: ExportMode, container: Container) -> ExportRequest {
    ExportRequest {
        request_id: 1,
        mode,
        cut_mode: CutMode::Keyframe,
        snap: SnapMode::Before,
        container,
        same_as_source: false,
        chapters: mode == ExportMode::Merge,
        template: match mode {
            ExportMode::Separate => "${FILENAME}-${SEG_NUM}${EXT}".into(),
            ExportMode::Merge => "${FILENAME}-merged${EXT}".into(),
        },
        location: OutputLocation::NextToSource,
        working_folder: None,
        on_exists: OnExists::AutoNumber,
        consent: Default::default(),
        streams: Default::default(),
        segments: None,
        write_log: false,
        after: sharpcut_engine::settings::AfterMode::Keep,
        reencode: None,
    }
}

/// Counter values of the frames a part must hold, at 30 fps.
fn frames(part: &PartPlan) -> Vec<u32> {
    let at = |t: sharpcut_media::Timestamp| (t.to_seconds() * 30.0).round() as u32;
    (at(part.actual_start)..at(part.end)).collect()
}

fn counters(path: &Path) -> Vec<u32> {
    let f = inspect(path);
    assert_clean(&f);
    assert!(f.audio_samples > 0, "no audio");
    f.frame_counters.iter().map(|c| c.unwrap()).collect()
}

/// A P frame at the end may be kept as a reference: one frame more.
fn assert_holds(got: &[u32], want: &[u32]) {
    assert!(
        got.starts_with(want) && got.len() <= want.len() + 1,
        "got {got:?}, want {want:?}"
    );
}

#[test]
fn separate_keyframe_export_from_a_session() {
    let rig = Rig::new(Cont::Mp4);
    rig.open_with_two_segments();
    let req = request(ExportMode::Separate, Container::Mp4);
    let plan = rig.plan(&req);
    assert!(plan.can_start(), "{:?}", plan.blockers);
    assert_eq!(plan.outputs.len(), 2);
    // 5.5 s is between keyframes.
    assert_eq!(plan.outputs[1].parts[0].video, VideoMethod::KeyframeSnap);

    let report = rig.export(&req);
    assert!(report.error.is_none() && !report.cancelled, "{report:?}");
    for (planned, done) in plan.outputs.iter().zip(&report.outputs) {
        assert_eq!(done.path, planned.path);
        assert!(matches!(done.parts[0].1, PartResult::Done { .. }));
        assert_holds(&counters(&done.path), &frames(&planned.parts[0]));
    }
    assert_eq!(frames(&plan.outputs[1].parts[0])[0], 150);
    assert_eq!(rig.part_files(), 0);
}

#[test]
fn merge_keyframe_export_from_a_session() {
    for (cont, container) in [(Cont::Mp4, Container::Mp4), (Cont::Mkv, Container::Mkv)] {
        let rig = Rig::new(cont);
        rig.open_with_two_segments();
        let req = request(ExportMode::Merge, container);
        let plan = rig.plan(&req);
        assert!(plan.can_start(), "{:?}", plan.blockers);
        let report = rig.export(&req);
        assert!(report.error.is_none(), "{report:?}");
        assert_eq!(report.outputs.len(), 1);
        let want: Vec<u32> = plan.outputs[0].parts.iter().flat_map(frames).collect();
        let got = counters(&report.outputs[0].path);
        assert!(
            want.iter().all(|n| got.contains(n)) && got.len() <= want.len() + 2,
            "got {got:?}, want {want:?}"
        );
        assert_eq!(inspect(&report.outputs[0].path).chapters.len(), 2);
        assert_eq!(rig.part_files(), 0);
    }
}

#[test]
fn start_without_media_ends_with_done() {
    let rig = Rig::new(Cont::Mp4);
    let report = rig.export(&request(ExportMode::Separate, Container::Mp4));
    assert!(report.error.is_some() && report.outputs.is_empty());
}

#[test]
fn overwrite_never_reaches_the_source() {
    let rig = Rig::new(Cont::Mp4);
    rig.open_with_two_segments();
    let mut req = request(ExportMode::Merge, Container::Mp4);
    req.template = "${FILENAME}${EXT}".into();
    req.on_exists = OnExists::Overwrite;
    let before = fs::read(&rig.media).unwrap();
    let report = rig.export(&req);
    assert!(report.error.is_some() && report.outputs.is_empty());
    assert_eq!(fs::read(&rig.media).unwrap(), before);
}

impl Rig {
    fn gated(cont: Cont) -> (Rig, Gate) {
        let rig = Rig::new(cont);
        let gate = Gate::default();
        rig.session.set_test_hooks(TestHooks {
            executor: Some(Arc::new(gate.clone())),
            ..Default::default()
        });
        (rig, gate)
    }

    fn queued(&self) -> JobId {
        self.until(|e| match e {
            SessionEvent::ExportQueued(id) => Some(*id),
            _ => None,
        })
    }

    fn done(&self, job: JobId) -> ExportReport {
        self.until(|e| match e {
            SessionEvent::ExportDone(Some(id), r) if *id == job => Some(r.clone()),
            _ => None,
        })
    }

    fn copy_of_media(&self, name: &str) -> PathBuf {
        let path = self.dir.path().join(name);
        fs::copy(&self.media, &path).unwrap();
        path
    }

    fn files(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.dir.path())
            .unwrap()
            .filter_map(|e| {
                let e = e.unwrap();
                let name = e.file_name().to_string_lossy().into_owned();
                (e.file_type().unwrap().is_file() && !name.starts_with("._")).then_some(name)
            })
            .collect();
        names.sort();
        names
    }

    fn open(&self, path: &Path) {
        self.session
            .send(UiCommand::OpenMedia(vec![path.to_path_buf()]));
        self.until(|e| matches!(e, SessionEvent::SegmentsChanged(..)).then_some(()));
    }
}

#[test]
fn open_other_media_keeps_export_running() {
    let (rig, gate) = Rig::gated(Cont::Mp4);
    rig.open_with_two_segments();
    let req = request(ExportMode::Merge, Container::Mp4);
    let plan = rig.plan(&req);
    let other = rig.copy_of_media("other.mp4");
    rig.session.send(UiCommand::ExportStart(req));
    let job = rig.queued();
    gate.wait_reached();
    rig.open(&other);
    rig.session.send(UiCommand::Close);
    rig.open(&other);
    gate.open();
    let report = rig.done(job);
    assert!(report.error.is_none() && !report.cancelled, "{report:?}");
    let want: Vec<u32> = plan.outputs[0].parts.iter().flat_map(frames).collect();
    let got = counters(&report.outputs[0].path);
    assert!(want.iter().all(|n| got.contains(n)), "got {got:?}");
    assert_eq!(rig.part_files(), 0);
}

#[test]
fn second_export_queues_and_completes() {
    let (rig, gate) = Rig::gated(Cont::Mp4);
    rig.open_with_two_segments();
    let req = request(ExportMode::Merge, Container::Mp4);
    rig.plan(&req);
    rig.session.send(UiCommand::ExportStart(req.clone()));
    let first = rig.queued();
    gate.wait_reached();
    rig.session.send(UiCommand::ExportStart(req));
    let second = rig.queued();
    assert_ne!(first, second);
    gate.open();
    let a = rig.done(first);
    let b = rig.done(second);
    assert!(a.error.is_none() && b.error.is_none(), "{a:?} {b:?}");
    assert_ne!(a.outputs[0].path, b.outputs[0].path);
    assert!(!counters(&a.outputs[0].path).is_empty());
    assert!(!counters(&b.outputs[0].path).is_empty());
}

#[test]
fn a_cancelled_queued_export_still_ends() {
    let (rig, gate) = Rig::gated(Cont::Mp4);
    rig.open_with_two_segments();
    let req = request(ExportMode::Merge, Container::Mp4);
    rig.session.send(UiCommand::ExportStart(req.clone()));
    let first = rig.queued();
    gate.wait_reached();
    rig.session.send(UiCommand::ExportStart(req));
    let second = rig.queued();
    // Cancels the newest export.
    rig.session.send(UiCommand::ExportCancel);
    assert!(rig.done(second).cancelled);
    gate.open();
    assert!(!rig.done(first).cancelled);
}

#[test]
fn export_over_a_queued_jobs_input_fails() {
    let (rig, gate) = Rig::gated(Cont::Mp4);
    let victim = rig.copy_of_media("victim.mp4");
    let before = fs::read(&victim).unwrap();
    rig.open_with_two_segments();
    let mut over = request(ExportMode::Merge, Container::Mp4);
    over.template = "victim${EXT}".into();
    over.on_exists = OnExists::Overwrite;
    rig.session.send(UiCommand::ExportStart(over));
    let first = rig.queued();
    gate.wait_reached();
    rig.open(&victim);
    rig.edit(1000, UiCommand::InsertCut);
    rig.edit(3000, UiCommand::SetEnd);
    rig.session.send(UiCommand::ExportStart(request(
        ExportMode::Merge,
        Container::Mp4,
    )));
    let second = rig.queued();
    // The project is gone, so only the queued job protects the file.
    rig.session.send(UiCommand::Close);
    gate.open();
    let report = rig.done(first);
    assert!(report.error.is_some(), "{report:?}");
    assert_eq!(fs::read(&victim).unwrap(), before);
    assert!(rig.done(second).error.is_none());
    assert_eq!(fs::read(&victim).unwrap(), before);
    assert_eq!(rig.part_files(), 0);
}

#[test]
fn source_modified_during_run_fails_and_leaves_no_file() {
    let (rig, gate) = Rig::gated(Cont::Mp4);
    rig.open_with_two_segments();
    let before = rig.files();
    rig.session.send(UiCommand::ExportStart(request(
        ExportMode::Merge,
        Container::Mp4,
    )));
    let job = rig.queued();
    gate.wait_reached();
    let mut f = fs::OpenOptions::new()
        .append(true)
        .open(&rig.media)
        .unwrap();
    f.write_all(b"more").unwrap();
    drop(f);
    gate.open();
    let report = rig.done(job);
    let failed = report.outputs[0].parts.iter().any(|(_, r)| {
        matches!(
            r,
            PartResult::Failed(MessageKey::ExportSourceChanged { .. })
        )
    });
    assert!(failed, "{report:?}");
    assert_eq!(rig.files(), before);
}

#[test]
fn drop_session_mid_job_removes_part() {
    let (rig, gate) = Rig::gated(Cont::Mp4);
    rig.open_with_two_segments();
    let before = rig.files();
    rig.session.send(UiCommand::ExportStart(request(
        ExportMode::Merge,
        Container::Mp4,
    )));
    rig.queued();
    gate.wait_reached();
    assert_eq!(rig.part_files(), 1);
    let Rig {
        session,
        dir,
        events: _events,
        ..
    } = rig;
    drop(session);
    let after: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| {
            let e = e.unwrap();
            let name = e.file_name().to_string_lossy().into_owned();
            (e.file_type().unwrap().is_file() && !name.starts_with("._")).then_some(name)
        })
        .collect();
    assert_eq!(after.len(), before.len(), "{after:?}");
}

fn tool(name: &std::path::Path, args: &[&str]) -> String {
    let out = std::process::Command::new(name)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("{}: {e}", name.display()));
    assert!(
        out.status.success(),
        "{} {args:?}: {}",
        name.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn facts(path: &Path) -> String {
    tool(
        sharpcut_testmedia::ffprobe_bin(),
        &[
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=sample_aspect_ratio:format_tags=title,creation_time,location",
            "-of",
            "default=nw=1",
            path.to_str().unwrap(),
        ],
    )
}

#[test]
fn export_keeps_container_aspect_and_file_tags() {
    for (cont, container) in [(Cont::Mp4, Container::Mp4), (Cont::Mkv, Container::Mkv)] {
        let mut rig = Rig::new(cont);
        let tagged = rig.dir.path().join(format!(
            "tagged.{}",
            rig.media.extension().unwrap().to_str().unwrap()
        ));
        tool(
            sharpcut_testmedia::ffmpeg_bin(),
            &[
                "-v",
                "error",
                "-i",
                rig.media.to_str().unwrap(),
                "-map",
                "0",
                "-c",
                "copy",
                "-aspect",
                "3:1",
                "-metadata",
                "title=Trip",
                "-metadata",
                "creation_time=2020-05-04T03:02:01.000000Z",
                "-metadata",
                "location=+52.2297+021.0122/",
                tagged.to_str().unwrap(),
            ],
        );
        rig.media = tagged;
        let want = facts(&rig.media);
        assert!(
            want.contains("title=Trip") && !want.contains("=1:1"),
            "{want}"
        );

        rig.open_with_two_segments();
        let req = request(ExportMode::Merge, container);
        let plan = rig.plan(&req);
        assert!(plan.can_start(), "{:?}", plan.blockers);
        let report = rig.export(&req);
        assert!(report.error.is_none(), "{report:?}");
        let got = facts(&report.outputs[0].path);
        for line in want.lines().filter(|l| !l.is_empty()) {
            assert!(got.contains(line), "{container:?}: want {line}, got {got}");
        }
    }
}
