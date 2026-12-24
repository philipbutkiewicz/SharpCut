//! A damaged or cut off source: the job says so and the file is kept. A whole one is not.

mod support;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sharpcut_engine::MessageKey;
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::disposal::{Keep, Trasher};
use sharpcut_engine::export::types::*;
use sharpcut_engine::jobs::JobState;
use sharpcut_engine::session::{
    DisposalEvent, Session, SessionDeps, SessionEvent, TestHooks, UiCommand,
};
use sharpcut_engine::settings::AfterMode;
use sharpcut_engine::tools::transform::{Change, CropShare, Method};
use sharpcut_engine::tools::{
    Destination, ToolCommand, ToolEvent, ToolRequest, ToolSpec, TrackLayout, TranscodeOptions,
};
use sharpcut_media::export::{Container, CutMode, SnapMode};
use sharpcut_media::transcode::Rotate;
use sharpcut_testmedia::ffmpeg_bin;
use support::{RecordingSink, ms};

const WAIT: Duration = Duration::from_secs(60);

/// Answers like a trash and never touches a file.
struct NoTrash;

impl Trasher for NoTrash {
    fn available(&self, _: &Path) -> Option<bool> {
        Some(true)
    }

    fn trash(&self, _: &Path) -> io::Result<()> {
        panic!("nothing is deleted without an answer")
    }

    fn delete(&self, _: &Path) -> io::Result<()> {
        panic!("nothing is deleted without an answer")
    }
}

struct Rig {
    session: Session,
    events: Receiver<SessionEvent>,
    dir: tempfile::TempDir,
    whole: PathBuf,
}

/// 10 s of video and sound.
fn rig(ext: &str) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let whole = dir.path().join(format!("whole.{ext}"));
    let made = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .args(["testsrc2=size=320x180:rate=25:duration=10", "-f", "lavfi"])
        .args(["-i", "sine=duration=10", "-c:v", "libx264", "-g", "25"])
        .args(["-pix_fmt", "yuv420p", "-c:a", "aac"])
        .args(if ext == "mp4" {
            &["-movflags", "+faststart"][..]
        } else {
            &[]
        })
        .arg(&whole)
        .status();
    assert!(made.unwrap().success());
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
    session.set_test_hooks(TestHooks {
        trasher: Some(Arc::new(NoTrash)),
        ..Default::default()
    });
    Rig {
        session,
        events,
        dir,
        whole,
    }
}

impl Rig {
    fn until<T>(&self, mut pick: impl FnMut(&SessionEvent) -> Option<T>) -> T {
        loop {
            let e = self.events.recv_timeout(WAIT).expect("event");
            if let Some(found) = pick(&e) {
                return found;
            }
        }
    }

    fn cut(&self, percent: usize) -> PathBuf {
        let bytes = fs::read(&self.whole).unwrap();
        let path = self.whole.with_file_name(format!(
            "cut{percent}.{}",
            self.whole.extension().unwrap().to_string_lossy()
        ));
        fs::write(&path, &bytes[..bytes.len() * percent / 100]).unwrap();
        path
    }

    fn holed(&self) -> PathBuf {
        let mut bytes = fs::read(&self.whole).unwrap();
        let n = bytes.len();
        bytes[n * 2 / 5..n * 3 / 5].fill(0);
        let path = self.whole.with_file_name("holed.mkv");
        fs::write(&path, bytes).unwrap();
        path
    }

    /// Runs one job over `files`, to be deleted after: its warnings, and whether they were kept.
    fn run(&self, files: &[&Path], spec: ToolSpec) -> (Vec<MessageKey>, bool) {
        let tool = |c| self.session.send(UiCommand::Tools(c));
        let inputs: Vec<u64> = (1..=files.len() as u64).collect();
        for (&id, path) in inputs.iter().zip(files) {
            tool(ToolCommand::Inspect {
                id,
                path: path.to_path_buf(),
                login: None,
            });
            self.until(|e| match e {
                SessionEvent::Tools(ToolEvent::Inspected(n, r)) if *n == id => {
                    r.as_ref().map(drop).expect("inspected");
                    Some(())
                }
                _ => None,
            });
        }
        tool(ToolCommand::Enqueue(ToolRequest {
            request_id: 1,
            inputs,
            spec,
            dest: Destination::Folder(self.dir.path().join("out")),
            template: "${FILENAME}${EXT}".into(),
            on_exists: OnExists::AutoNumber,
            write_log: false,
            after: AfterMode::Delete,
        }));
        self.ended()
    }

    fn ended(&self) -> (Vec<MessageKey>, bool) {
        let mut warnings = Vec::new();
        let kept = self.until(|e| match e {
            SessionEvent::Tools(ToolEvent::Preview(p)) => panic!("blocked: {:?}", p.issues),
            SessionEvent::Tools(ToolEvent::Jobs(jobs)) => {
                let job = jobs.last()?;
                assert!(
                    job.state.pending() || job.state == JobState::Done,
                    "{:?}",
                    job.error
                );
                warnings = job.warnings.clone();
                None
            }
            SessionEvent::Disposal(DisposalEvent::Confirm(c)) => {
                assert!(c.kept.is_empty(), "{:?}", c.kept);
                Some(false)
            }
            SessionEvent::Disposal(DisposalEvent::NoneLeft { kept, .. }) => {
                assert!(kept.iter().all(|(_, why)| *why == Keep::Damaged));
                Some(true)
            }
            _ => None,
        });
        (warnings, kept)
    }

    /// Exports `from` to `to` (open when `None`) of `path`, to be deleted after.
    fn export(
        &self,
        path: &Path,
        (from, to): (i64, Option<i64>),
        reencode: bool,
        cut_mode: CutMode,
    ) -> (Vec<MessageKey>, bool) {
        let edit = |at: i64, command: UiCommand| {
            self.session.send(UiCommand::Seek {
                target: ms(at),
                scrub: false,
            });
            self.session.send(command);
            self.until(|e| match e {
                SessionEvent::SegmentsChanged(s, _) => s.first().map(|s| s.id),
                _ => None,
            })
        };
        // A copy of its own: a file opened again brings its segments back.
        let folder = tempfile::tempdir_in(self.dir.path()).unwrap().keep();
        let media = folder.join(path.file_name().unwrap());
        fs::copy(path, &media).unwrap();
        self.session.send(UiCommand::OpenMedia(vec![media]));
        self.until(|e| match e {
            SessionEvent::Rejected(k) => panic!("{k:?}"),
            SessionEvent::SegmentsChanged(..) => Some(()),
            _ => None,
        });
        let segment = edit(from, UiCommand::InsertCut);
        if let Some(to) = to {
            edit(to, UiCommand::SetEnd);
        }
        self.session.send(UiCommand::ExportStart(ExportRequest {
            request_id: 1,
            mode: ExportMode::Separate,
            cut_mode,
            snap: SnapMode::Before,
            container: Container::Mkv,
            same_as_source: false,
            chapters: false,
            template: "${FILENAME}-part${EXT}".into(),
            location: OutputLocation::NextToSource,
            working_folder: None,
            on_exists: OnExists::AutoNumber,
            consent: [(segment, Consent::Reencode)].into(),
            streams: Default::default(),
            segments: None,
            write_log: false,
            after: AfterMode::Delete,
            reencode: reencode.then(options),
        }));
        self.until(|e| match e {
            SessionEvent::ExportPlan(p) => panic!("blocked: {:?}", p.blockers),
            SessionEvent::ExportQueued(_) => Some(()),
            _ => None,
        });
        // An open file is kept for that reason alone.
        self.session.send(UiCommand::Close);
        self.ended()
    }
}

fn options() -> TranscodeOptions {
    TranscodeOptions {
        container: Container::Mkv,
        encoder: Some("libx264".into()),
        ..Default::default()
    }
}

fn specs() -> Vec<(&'static str, ToolSpec)> {
    let transform = |change, method| ToolSpec::Transform {
        change,
        method,
        quality: 50,
    };
    let crop = Change::Crop(CropShare {
        left: 0.25,
        ..Default::default()
    });
    vec![
        (
            "remux",
            ToolSpec::Remux {
                container: Container::Mkv,
                drop: Default::default(),
                skip: Default::default(),
            },
        ),
        ("transcode", ToolSpec::Transcode { options: options() }),
        (
            "rotate",
            transform(Change::Rotate(Rotate::Quarter), Method::Lossless),
        ),
        ("crop", transform(crop, Method::Lossless)),
        ("crop, re-encoded", transform(crop, Method::Reencode)),
    ]
}

fn merges() -> [(&'static str, ToolSpec); 2] {
    [None, Some(options())].map(|reencode| {
        let name = if reencode.is_some() {
            "merge, re-encoded"
        } else {
            "merge"
        };
        let spec = ToolSpec::Merge {
            container: Container::Mkv,
            reencode,
            chapters: false,
            layout: TrackLayout::KeepAll,
        };
        (name, spec)
    })
}

fn told(warnings: &[MessageKey]) -> bool {
    warnings.contains(&MessageKey::MediaTruncatedPartial)
}

#[test]
fn a_tool_keeps_a_cut_off_source_and_says_so() {
    let r = rig("mkv");
    let (cut, holed) = (r.cut(50), r.holed());
    for (name, spec) in specs() {
        for path in [&cut, &holed] {
            let (warnings, kept) = r.run(&[path], spec.clone());
            assert!(told(&warnings) && kept, "{name} of {path:?}: {warnings:?}");
        }
        let (warnings, kept) = r.run(&[&r.whole], spec);
        assert!(!told(&warnings) && !kept, "{name}: {warnings:?}");
    }
    let second = r.whole.with_file_name("second.mkv");
    fs::copy(&r.whole, &second).unwrap();
    for (name, spec) in merges() {
        let (warnings, kept) = r.run(&[&r.whole, &cut], spec.clone());
        assert!(told(&warnings) && kept, "{name}: {warnings:?}");
        let (warnings, kept) = r.run(&[&r.whole, &second], spec);
        assert!(!told(&warnings) && !kept, "{name}: {warnings:?}");
    }
}

#[test]
fn a_tool_keeps_a_cut_off_mp4_and_says_so() {
    let r = rig("mp4");
    let cut = r.cut(50);
    for (name, spec) in specs() {
        let (warnings, kept) = r.run(&[&cut], spec.clone());
        assert!(told(&warnings) && kept, "{name}: {warnings:?}");
        let (warnings, kept) = r.run(&[&r.whole], spec);
        assert!(!told(&warnings) && !kept, "{name}: {warnings:?}");
    }
}

/// Files that lack more than a fifth do not open at all.
#[test]
fn an_export_judges_only_its_part() {
    for ext in ["mkv", "mp4"] {
        let r = rig(ext);
        let cut = r.cut(85);
        for (reencode, mode) in [
            (false, CutMode::Keyframe),
            (false, CutMode::Exact),
            (true, CutMode::Exact),
        ] {
            let what = format!("{ext}, re-encoded: {reencode}, {mode:?}");
            let (warnings, kept) = r.export(&cut, (3200, None), reencode, mode);
            assert!(told(&warnings) && kept, "{what}: {warnings:?}");
            let (warnings, kept) = r.export(&cut, (3200, Some(6000)), reencode, mode);
            assert!(!told(&warnings) && !kept, "{what}, inside: {warnings:?}");
            let (warnings, kept) = r.export(&r.whole, (3200, None), reencode, mode);
            assert!(!told(&warnings) && !kept, "{what}, whole: {warnings:?}");
        }
    }
}

#[test]
fn an_export_across_a_hole_keeps_the_source_and_says_so() {
    let r = rig("mkv");
    let holed = r.holed();
    for reencode in [false, true] {
        let across = (1000, Some(9000));
        let (warnings, kept) = r.export(&holed, across, reencode, CutMode::Keyframe);
        assert!(told(&warnings) && kept, "{reencode}: {warnings:?}");
        let before = (1000, Some(3000));
        let (warnings, kept) = r.export(&holed, before, reencode, CutMode::Keyframe);
        assert!(!told(&warnings) && !kept, "{reencode}: {warnings:?}");
    }
}
