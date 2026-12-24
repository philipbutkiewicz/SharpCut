//! Batch export: the pre-flight on real project files, then a real Session.

#[path = "support/gate.rs"]
mod gate;
mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gate::Gate;
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::batch::{
    BatchOptions, BatchPlan, BatchStatus, check, check_until, list_projects, loss_reading, losses,
};
use sharpcut_engine::export::types::{OnExists, OutputLocation};
use sharpcut_engine::job::CancelToken;
use sharpcut_engine::jobs::{JobState, JobView};
use sharpcut_engine::project::{
    EndSpec, FORMAT_VERSION, MediaRef, Project, SegmentData, ViewState,
};
use sharpcut_engine::session::{
    BatchCommand, BatchEvent, Session, SessionDeps, SessionEvent, TestHooks, UiCommand,
};
use sharpcut_engine::settings::ExportSettings;
use sharpcut_engine::store::MediaIdentity;
use sharpcut_engine::tools::{ToolCommand, ToolEvent};
use sharpcut_engine::{ClipId, MessageKey};
use sharpcut_media::export::{Container, CutMode};
use sharpcut_testmedia::{
    Cont, EVEN_CUT, Kind, assert_clean, ffmpeg_bin, generate, inspect, set_crop,
};
use support::{RecordingSink, ms};

const WAIT: Duration = Duration::from_secs(60);

fn settings() -> ExportSettings {
    ExportSettings::default()
}

fn options() -> BatchOptions {
    BatchOptions::from_settings(&settings())
}

/// Copies of one 30 fps fixture and project files that cut them.
struct Folder(tempfile::TempDir);

impl Folder {
    fn new() -> Folder {
        Folder(tempfile::tempdir().unwrap())
    }

    fn path(&self, name: &str) -> PathBuf {
        fs::canonicalize(self.0.path()).unwrap().join(name)
    }

    fn video(&self, name: &str) -> PathBuf {
        let path = self.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::copy(&generate(Kind::ClosedGop, Cont::Mp4).path, &path).unwrap();
        path
    }

    /// `cuts` in milliseconds; an end of 0 leaves the segment open.
    fn project(&self, name: &str, videos: &[&Path], cuts: &[(usize, i64, i64)]) -> PathBuf {
        let path = self.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let clips = videos
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let id = MediaIdentity::of(v).unwrap();
                MediaRef {
                    id: ClipId(i as u64),
                    path: id.path,
                    size: id.size,
                    mtime_unix_ms: id.mtime_unix_ms,
                    duration: None,
                }
            })
            .collect();
        let segments = cuts
            .iter()
            .map(|&(clip, start, end)| SegmentData {
                clip: ClipId(clip as u64),
                start: ms(start),
                end: if end == 0 {
                    EndSpec::Open
                } else {
                    EndSpec::At(ms(end))
                },
                name: String::new(),
                color: (1, 2, 3),
            })
            .collect();
        let project = Project {
            format_version: FORMAT_VERSION,
            clips,
            segments,
            audio_track: None,
            view: ViewState::default(),
            markers: Vec::new(),
            detections: Vec::new(),
            working_folder: None,
        };
        project.write(&path).unwrap();
        path
    }

    /// A video and its project, both named `stem`.
    fn pair(&self, stem: &str) -> PathBuf {
        let video = self.video(&format!("{stem}.mp4"));
        self.project(&format!("{stem}.sharpcut"), &[&video], &[(0, 1000, 3000)])
    }

    fn files(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.0.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| !n.starts_with("._"))
            .collect();
        names.sort();
        names
    }
}

fn statuses(plan: &BatchPlan) -> Vec<BatchStatus> {
    plan.items.iter().map(|i| i.status.clone()).collect()
}

fn outputs(plan: &BatchPlan) -> Vec<String> {
    plan.items
        .iter()
        .map(|i| {
            let path = i.output.as_ref();
            path.and_then(|p| p.file_name())
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
        })
        .collect()
}

#[test]
fn a_folder_is_listed_with_and_without_subfolders() {
    let folder = Folder::new();
    for name in [
        "b10.sharpcut",
        "b2.SharpCut",
        ".hidden.sharpcut",
        "._b2.sharpcut",
        "b2.sharpcut.bak",
        "notes.txt",
        "sub/a.sharpcut",
        "sub/deeper/c.sharpcut",
        ".git/d.sharpcut",
    ] {
        let path = folder.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "x").unwrap();
    }
    let names = |subfolders| -> Vec<String> {
        list_projects(&folder.path(""), subfolders)
            .projects
            .iter()
            .map(|p| {
                let rest = p.strip_prefix(folder.path("")).unwrap();
                rest.to_string_lossy().replace('\\', "/")
            })
            .collect()
    };
    assert_eq!(names(false), ["b2.SharpCut", "b10.sharpcut"]);
    assert_eq!(
        names(true),
        [
            "b2.SharpCut",
            "b10.sharpcut",
            "sub/a.sharpcut",
            "sub/deeper/c.sharpcut"
        ]
    );
}

#[test]
fn every_pre_flight_flag() {
    let folder = Folder::new();
    folder.pair("a-ready");
    fs::write(folder.path("b-unreadable.sharpcut"), "not a project").unwrap();

    let gone = folder.video("c-gone.mp4");
    folder.project("c-gone.sharpcut", &[&gone], &[(0, 1000, 3000)]);
    fs::remove_file(gone).unwrap();

    let changed = folder.video("d-changed.mp4");
    folder.project("d-changed.sharpcut", &[&changed], &[(0, 1000, 3000)]);
    fs::write(&changed, "shorter now").unwrap();

    let video = folder.video("e.mp4");
    folder.project("e-none.sharpcut", &[&video], &[]);
    folder.project("f-only-open.sharpcut", &[&video], &[(0, 1000, 0)]);
    folder.project(
        "g-unfinished.sharpcut",
        &[&video],
        &[(0, 1000, 3000), (0, 5000, 0)],
    );

    folder.pair("h-exported");
    fs::write(folder.path("h-exported-cut-merged.mp4"), "done before").unwrap();

    let projects = list_projects(&folder.path(""), false).projects;
    let plan = check(&projects, &options(), &settings());
    use BatchStatus::*;
    assert_eq!(
        statuses(&plan),
        [
            Ready,
            Unreadable,
            MissingVideo,
            ChangedVideo,
            NoSegments,
            NoSegments,
            Unfinished,
            Exported
        ]
    );
    assert_eq!(plan.ready(), 1);
    assert_eq!(outputs(&plan)[0], "a-ready-cut-merged.mp4");

    let again = BatchOptions {
        again: true,
        ..options()
    };
    let plan = check(&projects, &again, &settings());
    assert_eq!(statuses(&plan)[7], Ready);
    assert_eq!(outputs(&plan)[7], "h-exported-cut-merged (1).mp4");

    let overwrite = ExportSettings {
        on_exists: OnExists::Overwrite,
        ..settings()
    };
    let plan = check(&projects, &again, &overwrite);
    assert_eq!(outputs(&plan)[7], "h-exported-cut-merged.mp4");

    let unset = BatchOptions {
        location: OutputLocation::WorkingFolder,
        ..options()
    };
    let plan = check(&projects[..1], &unset, &settings());
    assert_eq!(
        statuses(&plan),
        [Blocked(MessageKey::ExportWorkingFolderUnset)]
    );
}

#[test]
fn each_project_exports_to_its_own_working_folder() {
    let folder = Folder::new();
    let projects: Vec<PathBuf> = ["a", "b", "c"].iter().map(|n| folder.pair(n)).collect();
    for (file, own) in projects.iter().zip([Some("out-a"), Some("out-b"), None]) {
        let mut p = Project::read(file).unwrap();
        p.working_folder = own.map(|o| folder.path(o));
        p.write(file).unwrap();
    }
    let fallback = folder.path("fallback");
    let options = BatchOptions {
        location: OutputLocation::WorkingFolder,
        working_folder: Some(fallback.clone()),
        ..options()
    };
    let plan = check(&projects, &options, &settings());
    let dirs: Vec<PathBuf> = plan
        .items
        .iter()
        .map(|i| i.output.as_ref().unwrap().parent().unwrap().to_path_buf())
        .collect();
    assert_eq!(dirs, [folder.path("out-a"), folder.path("out-b"), fallback]);

    let none = BatchOptions {
        working_folder: None,
        ..options
    };
    let plan = check(&projects, &none, &settings());
    assert_eq!(
        statuses(&plan),
        [
            BatchStatus::Ready,
            BatchStatus::Ready,
            BatchStatus::Blocked(MessageKey::ExportWorkingFolderUnset)
        ]
    );
}

#[test]
fn an_output_that_is_a_source_of_the_batch_is_never_chosen() {
    let folder = Folder::new();
    let video = folder.video("x.mp4");
    let other = folder.video("x-cut-merged.mp4");
    folder.project("a.sharpcut", &[&video], &[(0, 1000, 3000)]);
    folder.project("b.sharpcut", &[&other], &[(0, 1000, 3000)]);
    let projects = list_projects(&folder.path(""), false).projects;
    let overwrite = ExportSettings {
        on_exists: OnExists::Overwrite,
        ..settings()
    };
    for again in [false, true] {
        let same = BatchOptions {
            template: "${FILENAME}${EXT}".into(),
            again,
            ..options()
        };
        let plan = check(&projects, &same, &overwrite);
        assert_eq!(plan.ready(), 0, "{:?}", plan.items);
        let merged = BatchOptions { again, ..options() };
        let plan = check(&projects, &merged, &overwrite);
        // The first project's name is the second one's video.
        assert!(matches!(plan.items[0].status, BatchStatus::Blocked(_)));
        assert_eq!(plan.items[1].status, BatchStatus::Ready);
    }
}

struct Rig {
    session: Session,
    events: Receiver<SessionEvent>,
    dir: tempfile::TempDir,
}

impl Rig {
    fn new() -> Rig {
        let dir = tempfile::tempdir().unwrap();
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

    fn check(&self, folder: &Folder, options: BatchOptions) -> BatchPlan {
        let projects = list_projects(&folder.path(""), false).projects;
        self.session.send(UiCommand::Batch(BatchCommand::Check {
            request_id: 7,
            projects,
            options,
        }));
        self.until(|e| match e {
            SessionEvent::Batch(BatchEvent::Checked {
                request_id: 7,
                plan,
                ..
            }) => Some(plan.as_ref().clone()),
            _ => None,
        })
    }

    fn start(&self, plan: &BatchPlan) {
        let start = BatchCommand::Start(Box::new(plan.clone()));
        self.session.send(UiCommand::Batch(start));
    }

    /// Every event up to the one where no job is left to do.
    fn finish(&self) -> (Vec<JobView>, Vec<SessionEvent>) {
        let mut seen = Vec::new();
        loop {
            let e = self.events.recv_timeout(WAIT).expect("event");
            let over = match &e {
                SessionEvent::Tools(ToolEvent::Jobs(jobs))
                    if jobs.iter().all(|j| !j.state.pending()) =>
                {
                    Some(jobs.clone())
                }
                _ => None,
            };
            seen.push(e);
            if let Some(jobs) = over {
                return (jobs, seen);
            }
        }
    }

    fn run(&self, folder: &Folder, options: BatchOptions) -> (BatchPlan, Vec<JobView>) {
        let plan = self.check(folder, options);
        self.start(&plan);
        (plan, self.finish().0)
    }
}

/// Counter values of the frames in the file, which must be clean.
fn counters(path: &Path) -> Vec<u32> {
    let f = inspect(path);
    assert_clean(&f);
    f.frame_counters.iter().map(|c| c.unwrap()).collect()
}

fn states(jobs: &[JobView]) -> Vec<JobState> {
    jobs.iter().map(|j| j.state).collect()
}

#[test]
fn projects_are_exported_once_and_skipped_on_the_next_run() {
    let folder = Folder::new();
    let video = folder.video("a.mp4");
    let second = folder.video("second.mp4");
    // Two segments from two videos, joined.
    folder.project(
        "a.sharpcut",
        &[&video, &second],
        &[(0, 1000, 3000), (1, 2000, 4000)],
    );
    folder.pair("b");
    let rig = Rig::new();
    let (plan, jobs) = rig.run(&folder, options());
    assert_eq!(plan.ready(), 2);
    assert_eq!(states(&jobs), [JobState::Done, JobState::Done], "{jobs:?}");
    assert_eq!(jobs[0].title, "a.sharpcut");
    let joined = counters(&folder.path("a-cut-merged.mp4"));
    for n in (30..90).chain(60..120) {
        assert!(joined.contains(&n), "{n} missing from {joined:?}");
    }
    let first = fs::read(folder.path("b-cut-merged.mp4")).unwrap();

    let again = rig.check(&folder, options());
    assert_eq!(
        statuses(&again),
        [BatchStatus::Exported, BatchStatus::Exported]
    );

    let (_, jobs) = rig.run(
        &folder,
        BatchOptions {
            again: true,
            ..options()
        },
    );
    assert!(jobs.iter().all(|j| j.state == JobState::Done), "{jobs:?}");
    assert!(folder.path("a-cut-merged (1).mp4").is_file());
    assert!(folder.path("b-cut-merged (1).mp4").is_file());
    assert_eq!(fs::read(folder.path("b-cut-merged.mp4")).unwrap(), first);
    assert!(!folder.files().iter().any(|n| n.ends_with(".part")));
}

#[test]
fn two_projects_with_one_output_name() {
    let folder = Folder::new();
    let video = folder.video("x.mp4");
    folder.project("a.sharpcut", &[&video], &[(0, 1000, 3000)]);
    folder.project("b.sharpcut", &[&video], &[(0, 5000, 7000)]);
    let rig = Rig::new();
    let (plan, jobs) = rig.run(&folder, options());
    assert_eq!(outputs(&plan), ["x-cut-merged.mp4", "x-cut-merged (1).mp4"]);
    assert_eq!(states(&jobs), [JobState::Done, JobState::Done], "{jobs:?}");
    assert_eq!(counters(&folder.path("x-cut-merged.mp4"))[0], 30);
    assert_eq!(counters(&folder.path("x-cut-merged (1).mp4"))[0], 150);

    let done = rig.check(&folder, options());
    assert_eq!(done.ready(), 0);

    // Interrupted after the first: the second is still to do.
    fs::remove_file(folder.path("x-cut-merged (1).mp4")).unwrap();
    let rest = rig.check(&folder, options());
    assert_eq!(statuses(&rest), [BatchStatus::Exported, BatchStatus::Ready]);
    assert_eq!(outputs(&rest)[1], "x-cut-merged (1).mp4");
}

#[test]
fn a_cancelled_export_is_not_skipped_on_the_next_run() {
    let folder = Folder::new();
    folder.pair("a");
    folder.pair("b");
    let rig = Rig::new();
    let gate = Gate::default();
    rig.session.set_test_hooks(TestHooks {
        executor: Some(Arc::new(gate.clone())),
        ..Default::default()
    });
    let plan = rig.check(&folder, options());
    rig.start(&plan);
    gate.wait_reached();
    // Mid-write: the file under way has no final name.
    assert!(
        !folder.path("a-cut-merged.mp4").exists(),
        "{:?}",
        folder.files()
    );
    rig.session
        .send(UiCommand::Tools(ToolCommand::CancelAllJobs));
    let (jobs, _) = rig.finish();
    assert_eq!(states(&jobs), [JobState::Cancelled, JobState::Cancelled]);
    gate.open();
    assert!(
        !folder
            .files()
            .iter()
            .any(|n| n.contains("merged") || n.ends_with(".part")),
        "{:?}",
        folder.files()
    );
    let rest = rig.check(&folder, options());
    assert_eq!(statuses(&rest), [BatchStatus::Ready, BatchStatus::Ready]);
}

#[test]
fn a_failing_project_does_not_stop_the_others() {
    let folder = Folder::new();
    let broken = folder.path("a.mp4");
    fs::write(&broken, vec![7u8; 4096]).unwrap();
    folder.project("a.sharpcut", &[&broken], &[(0, 1000, 3000)]);
    let video = folder.video("b.mp4");
    // Past the end of the video.
    folder.project("b.sharpcut", &[&video], &[(0, 1000, 9_000_000)]);
    folder.pair("c");
    let rig = Rig::new();
    let (plan, jobs) = rig.run(&folder, options());
    assert_eq!(plan.ready(), 3);
    assert_eq!(
        states(&jobs),
        [JobState::Failed, JobState::Failed, JobState::Done],
        "{jobs:?}"
    );
    assert!(jobs[0].error.is_some() && jobs[1].error.is_some());
    assert!(folder.path("c-cut-merged.mp4").is_file());
    assert!(!folder.path("a-cut-merged.mp4").exists());
    assert!(!folder.path("b-cut-merged.mp4").exists());
}

#[test]
fn the_open_session_is_left_alone() {
    let folder = Folder::new();
    let project = folder.pair("a");
    folder.pair("b");
    let rig = Rig::new();
    let open = rig.dir.path().join("open.mp4");
    fs::copy(&generate(Kind::ClosedGop, Cont::Mp4).path, &open).unwrap();
    rig.session.send(UiCommand::OpenMedia(vec![open]));
    rig.until(|e| matches!(e, SessionEvent::SegmentsChanged(..)).then_some(()));
    rig.session.send(UiCommand::InsertCut);
    rig.until(|e| matches!(e, SessionEvent::SegmentsChanged(..)).then_some(()));
    let before = fs::read(&project).unwrap();

    let plan = rig.check(&folder, options());
    rig.start(&plan);
    let (jobs, events) = rig.finish();
    assert_eq!(states(&jobs), [JobState::Done, JobState::Done], "{jobs:?}");
    let touched = events.iter().find(|e| {
        matches!(
            e,
            SessionEvent::ProjectState(_)
                | SessionEvent::SegmentsChanged(..)
                | SessionEvent::UndoState { .. }
                | SessionEvent::Unsaved(_)
                | SessionEvent::Recovery(_)
                | SessionEvent::Recents(_)
                | SessionEvent::ExportDone(..)
        )
    });
    assert!(touched.is_none(), "{touched:?}");
    assert_eq!(fs::read(&project).unwrap(), before);
    rig.session.send(UiCommand::Undo);
    let left = rig.until(|e| match e {
        SessionEvent::SegmentsChanged(s, _) => Some(s.len()),
        _ => None,
    });
    assert_eq!(left, 0);
}

#[test]
fn exact_mode_re_encodes_edges_without_asking() {
    if !sharpcut_testmedia::x264_or_skip() {
        return;
    }
    let folder = Folder::new();
    let video = folder.video("a.mp4");
    // Both starts are between keyframes.
    folder.project("a.sharpcut", &[&video], &[(0, 1500, 3000), (0, 5500, 7000)]);
    let rig = Rig::new();
    let exact = BatchOptions {
        cut_mode: CutMode::Exact,
        ..options()
    };
    let (_, jobs) = rig.run(&folder, exact);
    assert_eq!(states(&jobs), [JobState::Done], "{jobs:?}");
    let got = counters(&folder.path("a-cut-merged.mp4"));
    assert_eq!(got[0], 45);
    assert!(got.contains(&165) && !got.contains(&164), "{got:?}");
}

#[test]
fn a_project_without_segments_still_holds_its_name() {
    let folder = Folder::new();
    let video = folder.video("x.mp4");
    folder.project("a.sharpcut", &[&video], &[]);
    folder.project("b.sharpcut", &[&video], &[(0, 1000, 3000)]);
    let projects = list_projects(&folder.path(""), false).projects;
    let plan = check(&projects, &options(), &settings());
    assert_eq!(plan.items[0].status, BatchStatus::NoSegments);
    assert_eq!(outputs(&plan)[1], "x-cut-merged (1).mp4");
}

#[cfg(unix)]
#[test]
fn one_folder_under_two_spellings_is_one_name() {
    let folder = Folder::new();
    let video = folder.video("real/x.mp4");
    std::os::unix::fs::symlink(folder.path("real"), folder.path("link")).unwrap();
    folder.project("a.sharpcut", &[&video], &[(0, 1000, 3000)]);
    let b = folder.project("b.sharpcut", &[&video], &[(0, 1000, 3000)]);
    let mut project = Project::read(&b).unwrap();
    project.clips[0].path = folder.path("link").join("x.mp4");
    project.write(&b).unwrap();
    let projects = list_projects(&folder.path(""), false).projects;
    let plan = check(&projects, &options(), &settings());
    assert_eq!(outputs(&plan), ["x-cut-merged.mp4", "x-cut-merged (1).mp4"]);
}

#[cfg(unix)]
#[test]
fn a_folder_that_cannot_be_read_is_reported() {
    use std::os::unix::fs::PermissionsExt;
    let folder = Folder::new();
    folder.pair("a");
    folder.pair("locked/b");
    let locked = folder.path("locked");
    let mode = |m| fs::set_permissions(&locked, fs::Permissions::from_mode(m)).unwrap();
    mode(0o000);
    let listing = list_projects(&folder.path(""), true);
    mode(0o755);
    assert_eq!(listing.projects, [folder.path("a.sharpcut")]);
    assert!(listing.incomplete);
    assert!(!list_projects(&folder.path(""), true).incomplete);
    assert!(list_projects(&folder.path("nowhere"), false).incomplete);
}

#[test]
fn an_output_that_appears_before_its_turn_is_reported() {
    let folder = Folder::new();
    folder.pair("a");
    let rig = Rig::new();
    let plan = rig.check(&folder, options());
    fs::write(folder.path("a-cut-merged.mp4"), "someone else's").unwrap();
    rig.start(&plan);
    let (jobs, _) = rig.finish();
    assert_eq!(states(&jobs), [JobState::Done]);
    assert_eq!(
        jobs[0].warnings,
        [MessageKey::ExportSkippedExisting {
            name: "a-cut-merged.mp4".into()
        }]
    );
    let kept = fs::read(folder.path("a-cut-merged.mp4")).unwrap();
    assert_eq!(kept, b"someone else's");
}

#[test]
fn a_cancelled_check_gives_no_plan() {
    let cancel = CancelToken::new();
    cancel.cancel();
    let projects = vec![PathBuf::from("a.sharpcut")];
    assert!(check_until(&projects, &options(), &settings(), &cancel).is_none());
}

fn encode(folder: &Folder, name: &str, args: &[&str]) -> PathBuf {
    let path = folder.path(name);
    let out = std::process::Command::new(sharpcut_testmedia::ffmpeg_bin())
        .args(["-v", "error", "-y"])
        .args([
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x120:rate=25:duration=6",
        ])
        .args(["-f", "lavfi", "-i", "sine=duration=6", "-shortest"])
        .args(["-g", "5", "-bf", "0"])
        .args(args)
        .arg(&path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    path
}

#[test]
fn a_batch_keeps_each_sources_container_and_falls_back_where_it_must() {
    let folder = Folder::new();
    let avi = encode(&folder, "old.avi", &["-c:v", "mpeg4", "-c:a", "libmp3lame"]);
    let liar = encode(
        &folder,
        "liar.avi",
        &["-c:v", "libvpx", "-c:a", "libopus", "-f", "matroska"],
    );
    folder.project("old.sharpcut", &[&avi], &[(0, 1000, 3000)]);
    folder.project("liar.sharpcut", &[&liar], &[(0, 1000, 3000)]);
    let rig = Rig::new();
    let (plan, jobs) = rig.run(&folder, options());
    assert_eq!(plan.options.container, None);
    assert_eq!(states(&jobs), [JobState::Done, JobState::Done], "{jobs:?}");
    let files = folder.files();
    assert!(
        files.contains(&"old-cut-merged.avi".to_string()),
        "{files:?}"
    );
    assert!(
        files.contains(&"liar-cut-merged.mkv".to_string()),
        "{files:?}"
    );
    assert!(!files.contains(&"liar-cut-merged.avi".to_string()));
}

impl Folder {
    fn cropped(&self, name: &str) -> PathBuf {
        let path = self.path(name);
        set_crop(&generate(Kind::ClosedGop, Cont::Mp4).path, &path, EVEN_CUT);
        path
    }

    /// A copy of `from`, made first if it is not there, that is shown turned.
    fn turned(&self, name: &str, from: &str) -> PathBuf {
        let mut source = self.path(from);
        if !source.exists() {
            source = self.video(from);
        }
        let path = self.path(name);
        let done = std::process::Command::new(ffmpeg_bin())
            .args(["-v", "error", "-y", "-display_rotation", "90", "-i"])
            .arg(&source)
            .args(["-map", "0", "-c", "copy"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(done.success());
        path
    }

    /// The fixture in another format.
    fn converted(&self, name: &str, args: &[&str]) -> PathBuf {
        let path = self.path(name);
        let done = std::process::Command::new(ffmpeg_bin())
            .args(["-v", "error", "-y", "-i"])
            .arg(&generate(Kind::ClosedGop, Cont::Mp4).path)
            .args(args)
            .arg(&path)
            .status()
            .unwrap();
        assert!(done.success());
        path
    }
}

/// What the dialog says about a batch of one project with these videos.
fn said(folder: &Folder, videos: &[&Path], container: Option<Container>) -> Vec<MessageKey> {
    let cuts: Vec<(usize, i64, i64)> = (0..videos.len()).map(|i| (i, 1000, 2000)).collect();
    let project = folder.project("p.sharpcut", videos, &cuts);
    let options = BatchOptions {
        container,
        ..options()
    };
    let plan = check(&[project], &options, &settings());
    assert_eq!(statuses(&plan), [BatchStatus::Ready]);
    losses(&plan, &CancelToken::new())
}

fn warns(folder: &Folder, videos: &[&Path], container: Option<Container>) -> bool {
    !said(folder, videos, container).is_empty()
}

fn crop_shows(container: Container) -> MessageKey {
    let container = container.label().into();
    MessageKey::ExportCropShows { container }
}

fn rotation_lost(container: Container) -> MessageKey {
    let container = container.label().into();
    MessageKey::ExportRotationLost { container }
}

#[test]
fn a_batch_copy_warns_about_a_rotation_it_loses() {
    let folder = Folder::new();
    let turned = folder.turned("turned.mp4", "plain.mp4");
    let cropped = folder.cropped("cropped.mkv");
    let both = folder.turned("both.mkv", "cropped.mkv");
    let plain = folder.path("plain.mp4");
    let ts = Container::MpegTs;
    assert_eq!(said(&folder, &[&turned], Some(ts)), [rotation_lost(ts)]);
    assert!(said(&folder, &[&plain], Some(ts)).is_empty());
    for keeps in [Container::Mp4, Container::Mov, Container::Mkv] {
        assert!(said(&folder, &[&turned], Some(keeps)).is_empty());
    }
    let all = [crop_shows(ts), rotation_lost(ts)];
    assert_eq!(said(&folder, &[&both], Some(ts)), all);
    assert_eq!(said(&folder, &[&cropped, &turned], Some(ts)), all);

    // Same as source: the first video decides.
    let avi = folder.converted("a.avi", &["-c", "copy"]);
    let lost = [rotation_lost(Container::Avi)];
    assert_eq!(said(&folder, &[&avi, &turned], None), lost);
    assert!(said(&folder, &[&avi, &plain], None).is_empty());
    assert!(said(&folder, &[&turned, &avi], None).is_empty());
}

#[test]
fn a_batch_copy_into_ts_warns_about_a_container_crop() {
    let folder = Folder::new();
    let cropped = folder.cropped("cropped.mkv");
    let plain = folder.video("plain.mp4");
    let ts = Some(Container::MpegTs);
    assert!(warns(&folder, &[&cropped], ts));
    assert!(warns(&folder, &[&plain, &cropped], ts));
    assert!(warns(&folder, &[&cropped], Some(Container::M2ts)));
    assert!(!warns(&folder, &[&plain], ts));
    assert!(!warns(&folder, &[&cropped], Some(Container::Mp4)));
    assert!(!warns(&folder, &[&cropped], Some(Container::Mkv)));
    assert!(!warns(&folder, &[&cropped], None));
}

#[test]
fn a_batch_same_as_source_warns_when_it_ends_up_in_ts() {
    let folder = Folder::new();
    let cropped = folder.cropped("cropped.mkv");
    let ts = folder.converted("a.ts", &["-c", "copy"]);
    // MPEG-PS cannot hold H.264, so the batch falls back to MPEG-TS.
    let mpg = folder.converted("b.mpg", &["-c:v", "mpeg2video", "-c:a", "mp2"]);
    assert!(warns(&folder, &[&ts, &cropped], None));
    assert!(warns(&folder, &[&mpg, &cropped], None));
    assert!(!warns(&folder, &[&ts], None));
    assert!(!warns(&folder, &[&mpg], None));
    assert!(!warns(&folder, &[&cropped, &ts], None));
}

#[test]
fn a_batch_same_as_source_warns_when_it_ends_up_in_flv_wmv_avi_or_mpg() {
    let folder = Folder::new();
    let cropped = folder.cropped("cropped.mkv");
    let flv = folder.converted("a.flv", &["-c", "copy"]);
    let wmv = folder.converted("b.wmv", &["-c", "copy"]);
    assert!(warns(&folder, &[&flv, &cropped], None));
    assert!(warns(&folder, &[&wmv, &cropped], None));
    assert!(!warns(&folder, &[&flv], None));
    assert!(!warns(&folder, &[&wmv], None));
    assert!(!warns(&folder, &[&cropped, &flv], None));
    let avi = folder.converted("c.avi", &["-c", "copy"]);
    assert_eq!(
        said(&folder, &[&avi, &cropped], None),
        [crop_shows(Container::Avi)]
    );
    let mpeg2 = folder.path("m.mkv");
    let whole = folder.converted("whole.mkv", &["-c:v", "mpeg2video", "-c:a", "mp2"]);
    sharpcut_testmedia::set_crop(&whole, &mpeg2, sharpcut_testmedia::EVEN_CUT);
    let mpg = folder.converted("d.mpg", &["-c:v", "mpeg2video", "-c:a", "mp2"]);
    assert_eq!(
        said(&folder, &[&mpg, &mpeg2], None),
        [crop_shows(Container::MpegPs)]
    );
}

#[test]
fn a_project_that_is_not_exported_again_does_not_warn() {
    let folder = Folder::new();
    let cropped = folder.cropped("cropped.mkv");
    let project = folder.project("p.sharpcut", &[&cropped], &[(0, 1000, 2000)]);
    let options = BatchOptions {
        container: Some(Container::MpegTs),
        ..options()
    };
    fs::write(folder.path("cropped-cut-merged.ts"), "done").unwrap();
    let plan = check(&[project], &options, &settings());
    assert_eq!(statuses(&plan), [BatchStatus::Exported]);
    assert!(loss_reading(&plan).is_empty());
}

#[test]
fn a_check_reports_what_is_lost_after_its_answer() {
    let folder = Folder::new();
    let cropped = folder.cropped("cropped.mkv");
    folder.project("p.sharpcut", &[&cropped], &[(0, 1000, 2000)]);
    let rig = Rig::new();
    let options = BatchOptions {
        container: Some(Container::MpegTs),
        ..options()
    };
    rig.check(&folder, options);
    let warnings = rig.until(|e| match e {
        SessionEvent::Batch(BatchEvent::LossesRead {
            request_id: 7,
            warnings,
        }) => Some(warnings.clone()),
        _ => None,
    });
    assert_eq!(warnings, [crop_shows(Container::MpegTs)]);
}

#[test]
fn only_a_container_that_loses_something_makes_start_wait() {
    let folder = Folder::new();
    let cropped = folder.cropped("cropped.mkv");
    let ts = folder.converted("a.ts", &["-c", "copy"]);
    let waits = |videos: &[&Path], container| {
        let cuts: Vec<(usize, i64, i64)> = (0..videos.len()).map(|i| (i, 1000, 2000)).collect();
        let project = folder.project("p.sharpcut", videos, &cuts);
        let options = BatchOptions {
            container,
            ..options()
        };
        let plan = check(&[project], &options, &settings());
        !loss_reading(&plan).is_empty()
    };
    assert!(waits(&[&cropped], Some(Container::MpegTs)));
    assert!(!waits(&[&cropped], Some(Container::Mp4)));
    assert!(!waits(&[&cropped], None));
    assert!(waits(&[&ts, &cropped], None));
    let avi = folder.converted("b.avi", &["-c", "copy"]);
    assert!(waits(&[&avi, &cropped], None));
    assert!(!waits(&[&avi], None));
    // No video that could carry either.
    assert!(!waits(&[&ts], None));
}

#[test]
fn what_to_read_is_known_from_the_check_alone() {
    let folder = Folder::new();
    let cropped = folder.cropped("cropped.mkv");
    let project = folder.project("p.sharpcut", &[&cropped], &[(0, 1000, 2000)]);
    let options = BatchOptions {
        container: Some(Container::MpegTs),
        ..options()
    };
    let plan = check(std::slice::from_ref(&project), &options, &settings());
    fs::remove_file(project).unwrap();
    let said = losses(&plan, &CancelToken::new());
    assert_eq!(said, [crop_shows(Container::MpegTs)]);
}

/// A project with so many videos that reading them outlasts a command sent on `Checked`.
fn many_videos(folder: &Folder) {
    let first = folder.cropped("v0.mkv");
    let mut videos = vec![first.clone()];
    for i in 1..600 {
        let next = folder.path(&format!("v{i}.mkv"));
        fs::hard_link(&first, &next).unwrap();
        videos.push(next);
    }
    let videos: Vec<&Path> = videos.iter().map(PathBuf::as_path).collect();
    let cuts: Vec<(usize, i64, i64)> = (0..videos.len()).map(|i| (i, 1000, 2000)).collect();
    folder.project("p.sharpcut", &videos, &cuts);
}

/// Checks, sends `then` once the list is answered, and says whether the reading still reported.
fn reads_after(then: impl FnOnce(BatchPlan) -> BatchCommand) {
    let folder = Folder::new();
    many_videos(&folder);
    let rig = Rig::new();
    let options = BatchOptions {
        container: Some(Container::MpegTs),
        ..options()
    };
    let read = |e: &SessionEvent| matches!(e, SessionEvent::Batch(BatchEvent::LossesRead { .. }));
    rig.check(&folder, options.clone());
    let started = Instant::now();
    rig.until(|e| read(e).then_some(()));
    let whole = started.elapsed();

    let plan = rig.check(&folder, options);
    rig.session.send(UiCommand::Batch(then(plan)));
    let end = Instant::now() + (whole * 3).max(Duration::from_secs(1));
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        let Ok(e) = rig.events.recv_timeout(left) else {
            break;
        };
        assert!(!read(&e), "still reported");
    }
}

#[test]
fn a_cancelled_check_reports_no_reading() {
    reads_after(|_| BatchCommand::CancelCheck);
}

#[test]
fn a_start_stops_the_reading() {
    reads_after(|mut plan| {
        // Nothing to queue: only the reading matters here.
        plan.items.clear();
        BatchCommand::Start(Box::new(plan))
    });
}
