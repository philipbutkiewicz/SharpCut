#[path = "support/compare.rs"]
mod compare;
#[path = "support/gate.rs"]
mod gate;
mod support;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use compare::{assert_once, frames, output, packets, sized_frames, uses};
use gate::Gate;
use sharpcut_engine::MessageKey;
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::disposal::{Keep, Trasher};
use sharpcut_engine::export::ExportExecutor;
use sharpcut_engine::export::run::MediaExecutor;
use sharpcut_engine::export::types::{ExportPlan, ExportProgress, ExportReport, OutputLocation};
use sharpcut_engine::job::JobCtx;
use sharpcut_engine::jobs::{JobKind, JobState, JobView, Protected};
use sharpcut_engine::session::{
    DisposalCommand, DisposalEvent, Session, SessionDeps, SessionEvent, SplitCommand, SplitEvent,
    TestHooks, UiCommand,
};
use sharpcut_engine::settings::{AfterMode, Settings, settings_path};
use sharpcut_engine::split::{SplitOptions, SplitPlan, SplitStatus};
use sharpcut_engine::tools::{ToolCommand, ToolEvent};
use sharpcut_media::{Rational, Timestamp};
use sharpcut_testmedia::{SecondPps, ffmpeg_bin, second_pps, x264_or_skip, x265_or_skip};
use support::RecordingSink;

const WAIT: Duration = Duration::from_secs(60);
const LENGTH_S: u32 = 5;

/// A keyframe every second.
const X264: &str = "-c:v libx264 -preset ultrafast -pix_fmt yuv420p \
    -x264-params keyint=25:min-keyint=25:scenecut=0:open-gop=0:bframes=2";
const PICTURE: &str = "testsrc2=size=160x120:rate=25:duration=16";
const SOUND: &str = "aevalsrc=0.5*sin(2*PI*(200+50*t)*t):s=48000:d=16";

/// Deletes for real, next to the test's own files only.
struct Remover;

impl Trasher for Remover {
    fn available(&self, _: &Path) -> Option<bool> {
        Some(true)
    }

    fn trash(&self, path: &Path) -> io::Result<()> {
        fs::remove_file(path)
    }

    fn delete(&self, path: &Path) -> io::Result<()> {
        fs::remove_file(path)
    }
}

struct Rig {
    session: Session,
    events: Receiver<SessionEvent>,
    dir: tempfile::TempDir,
}

struct Ended {
    jobs: Vec<JobView>,
    disposal: Option<DisposalEvent>,
}

impl Rig {
    fn new() -> Rig {
        Rig::with(TestHooks::default())
    }

    fn with(hooks: TestHooks) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("videos")).unwrap();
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
            trasher: Some(Arc::new(Remover)),
            split_seconds: Some(LENGTH_S),
            ..hooks
        });
        Rig {
            session,
            events,
            dir,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join("videos").join(name)
    }

    fn ffmpeg(&self, name: &str, inputs: &[&str], args: &str) -> PathBuf {
        let path = self.path(name);
        let mut command = Command::new(ffmpeg_bin());
        command.args(["-hide_banner", "-loglevel", "error", "-y"]);
        for input in inputs {
            let (before, input) = input.rsplit_once(' ').unwrap_or(("", input));
            command.args(before.split_whitespace());
            if !Path::new(input).is_file() {
                command.args(["-f", "lavfi"]);
            }
            command.args(["-i", input]);
        }
        output(command.args(args.split_whitespace()).arg(&path));
        path
    }

    /// 16 s, so three parts, and no two pictures or sound packets alike.
    fn video(&self, name: &str) -> PathBuf {
        self.ffmpeg(name, &[PICTURE, SOUND], &format!("{X264} -c:a aac"))
    }

    fn files(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.dir.path().join("videos"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| !n.starts_with("._"))
            .collect();
        names.sort();
        names
    }

    fn until<T>(&self, mut pick: impl FnMut(&SessionEvent) -> Option<T>) -> T {
        loop {
            let e = self.events.recv_timeout(WAIT).expect("event");
            if let Some(found) = pick(&e) {
                return found;
            }
        }
    }

    fn send(&self, cmd: SplitCommand) {
        self.session.send(UiCommand::Split(cmd));
    }

    fn check(&self, files: &[&Path], options: SplitOptions) -> SplitPlan {
        self.send(SplitCommand::Check {
            request_id: 7,
            files: files.iter().map(|p| p.to_path_buf()).collect(),
            options,
        });
        self.until(|e| match e {
            SessionEvent::Split(SplitEvent::Checked {
                request_id: 7,
                plan,
            }) => Some(plan.as_ref().clone()),
            _ => None,
        })
    }

    fn start(&self, plan: &SplitPlan) {
        self.send(SplitCommand::Start(Box::new(plan.clone())));
    }

    fn finish(&self, after: AfterMode) -> Ended {
        let (mut jobs, mut disposal) = (Vec::new(), None);
        self.until(|e| {
            match e {
                SessionEvent::Tools(ToolEvent::Jobs(views)) => jobs = views.clone(),
                SessionEvent::Disposal(e) => disposal = Some(e.clone()),
                _ => {}
            }
            let over = !jobs.is_empty() && jobs.iter().all(|j| !j.state.pending());
            (over && (after == AfterMode::Keep || disposal.is_some())).then_some(())
        });
        Ended { jobs, disposal }
    }

    fn run(&self, files: &[&Path], options: SplitOptions) -> Ended {
        let after = options.after;
        let plan = self.check(files, options);
        assert!(plan.ready() > 0, "{plan:?}");
        self.start(&plan);
        self.finish(after)
    }

    /// The parts of one file, in order.
    fn split(&self, file: &Path) -> Vec<PathBuf> {
        let ended = self.run(&[file], options());
        let job = ended.jobs.last().unwrap();
        assert_eq!(job.state, JobState::Done, "{job:?}");
        assert_eq!(job.warnings, [], "{}", file.display());
        job.outputs.clone()
    }
}

fn options() -> SplitOptions {
    SplitOptions {
        minutes: 60,
        location: OutputLocation::NextToSource,
        working_folder: None,
        after: AfterMode::Keep,
    }
}

fn deleting() -> SplitOptions {
    SplitOptions {
        after: AfterMode::Delete,
        ..options()
    }
}

fn states(ended: &Ended) -> Vec<JobState> {
    ended.jobs.iter().map(|j| j.state).collect()
}

fn statuses(plan: &SplitPlan) -> Vec<SplitStatus> {
    plan.items.iter().map(|i| i.status).collect()
}

fn names(paths: &[PathBuf]) -> Vec<String> {
    paths
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect()
}

fn kept(ended: &Ended, source: &Path) -> Option<Keep> {
    let kept = match ended.disposal.as_ref()? {
        DisposalEvent::NoneLeft { kept, .. } => kept,
        DisposalEvent::Confirm(c) => &c.kept,
        e => panic!("{e:?}"),
    };
    kept.iter().find(|k| k.0 == source).map(|k| k.1.clone())
}

fn assert_streams(source: &Path, parts: &[PathBuf], streams: &[&str]) {
    for stream in streams {
        let each: Vec<_> = parts.iter().map(|p| packets(p, stream)).collect();
        let what = format!("{}, {stream}", source.display());
        assert_once(&packets(source, stream), &each, &what);
    }
}

fn assert_pictures(source: &Path, parts: &[PathBuf]) {
    let each: Vec<_> = parts.iter().map(|p| frames(p)).collect();
    let what = format!("{}, pictures", source.display());
    assert_once(&frames(source), &each, &what);
}

/// First and past-the-last time of a stream, in seconds.
fn span(path: &Path, stream: &str) -> (f64, f64) {
    let times = output(
        Command::new(sharpcut_testmedia::ffprobe_bin())
            .args(["-v", "error", "-select_streams", stream])
            .args(["-show_entries", "packet=pts_time,duration_time"])
            .args(["-of", "csv=p=0"])
            .arg(path),
    );
    let times: Vec<(f64, f64)> = times
        .lines()
        .filter_map(|l| {
            let mut fields = l.split(',').map(|f| f.parse().ok());
            let from: f64 = fields.next()??;
            Some((from, from + fields.next().flatten().unwrap_or(0.0)))
        })
        .collect();
    let from = times.iter().map(|t| t.0).fold(f64::MAX, f64::min);
    (from, times.iter().map(|t| t.1).fold(f64::MIN, f64::max))
}

#[test]
fn parts_hold_every_packet_once() {
    if !x264_or_skip() {
        return;
    }
    for ext in ["mp4", "mov", "mkv", "ts"] {
        let rig = Rig::new();
        let source = rig.video(&format!("clip.{ext}"));
        let parts = rig.split(&source);
        let want: Vec<String> = (0..3).map(|i| format!("clip_part{i}.{ext}")).collect();
        assert_eq!(names(&parts), want);
        assert_eq!(rig.files().len(), 4, "{:?}", rig.files());
        assert_streams(&source, &parts, &["a:0"]);
        let counts: Vec<usize> = parts.iter().map(|p| packets(p, "v:0").len()).collect();
        assert_eq!(counts, [125, 125, 150], "{ext}");
    }
}

#[test]
fn parts_decode_to_the_source() {
    if !x264_or_skip() {
        return;
    }
    for ext in ["mp4", "mov", "mkv", "ts"] {
        let rig = Rig::new();
        let source = rig.video(&format!("clip.{ext}"));
        let parts = rig.split(&source);
        let joined: Vec<String> = parts.iter().flat_map(|p| frames(p)).collect();
        assert!(joined == frames(&source), "{ext}");
    }
}

#[test]
fn open_gops_lose_no_picture() {
    if !x265_or_skip() {
        return;
    }
    let codec = "-c:v libx265 -preset ultrafast -pix_fmt yuv420p -x265-params \
        keyint=25:min-keyint=25:scenecut=0:open-gop=1:bframes=3:log-level=error -c:a aac";
    for ext in ["mp4", "mkv", "ts"] {
        let rig = Rig::new();
        let source = rig.ffmpeg(&format!("clip.{ext}"), &[PICTURE, SOUND], codec);
        let parts = rig.split(&source);
        assert_eq!(parts.len(), 3);
        assert_streams(&source, &parts, &["a:0"]);
        let each: Vec<_> = parts.iter().map(|p| frames(p)).collect();
        let uses = uses(&frames(&source), &each);
        assert!(uses.iter().all(|&n| n > 0), "{ext}: {uses:?}");
        let twice = uses.iter().filter(|&&n| n > 1).count();
        assert!(twice <= 2, "{ext}: {twice} pictures repeated");
    }
}

#[test]
fn keeps_all_audio_tracks() {
    if !x264_or_skip() {
        return;
    }
    for ext in ["mp4", "mov", "mkv", "ts"] {
        let rig = Rig::new();
        let source = rig.ffmpeg(
            &format!("clip.{ext}"),
            &[
                PICTURE,
                SOUND,
                "sine=frequency=300:beep_factor=3:duration=16",
            ],
            &format!("-map 0 -map 1 -map 2 {X264} -c:a:0 aac -c:a:1 ac3"),
        );
        let parts = rig.split(&source);
        assert_streams(&source, &parts, &["a:0"]);
        let second: Vec<String> = parts.iter().flat_map(|p| packets(p, "a:1")).collect();
        assert!(second == packets(&source, "a:1"), "{ext}");
    }
}

#[test]
fn other_containers_and_codecs_split_too() {
    if !x264_or_skip() {
        return;
    }
    let mpeg2 = "-c:v mpeg2video -b:v 2M -bf 2 -g 25 -c:a ac3";
    let pcm = format!("{X264} -c:a pcm_s16le");
    let mp3 = format!("{X264} -c:a libmp3lame");
    let vp8 = "-c:v libvpx -deadline realtime -cpu-used 8 -g 25 -c:a libopus";
    for (name, codecs) in [
        ("clip.mpg", mpeg2),
        ("clip.m2ts", mpeg2),
        ("clip.avi", "-c:v mpeg4 -g 25 -c:a libmp3lame"),
        (
            "b-frames.avi",
            "-c:v mpeg4 -bf 2 -g 25 -flags +cgop -sc_threshold 1000000000 -c:a mp2",
        ),
        ("clip.flv", "-c:v flv1 -g 25 -c:a libmp3lame -ar 44100"),
        ("clip.wmv", "-c:v wmv2 -g 25 -c:a wmav2"),
        ("clip.webm", vp8),
        ("clip.mov", &pcm),
        ("clip.mkv", &mp3),
    ] {
        let rig = Rig::new();
        let source = rig.ffmpeg(name, &[PICTURE, SOUND], codecs);
        let parts = rig.split(&source);
        assert_eq!(parts.len(), 3, "{name}");
        let each: Vec<_> = parts.iter().map(|p| frames(p)).collect();
        let uses = uses(&frames(&source), &each);
        assert!(uses.iter().all(|&n| n > 0), "{name}: {uses:?}");
        let twice = uses.iter().filter(|&&n| n > 1).count();
        assert!(twice <= 2, "{name}: {twice} pictures repeated");
    }
    // No keyframe says which pictures are shown before it.
    let rig = Rig::new();
    let source = rig.ffmpeg("open.avi", &[PICTURE], "-c:v mpeg4 -bf 2 -g 25");
    let ended = rig.run(&[&source], options());
    assert_eq!(ended.jobs[0].error, Some(MessageKey::SplitNoKeyframe));
}

#[test]
fn too_short_is_skipped_and_untouched() {
    if !x264_or_skip() {
        return;
    }
    let rig = Rig::new();
    let short = "testsrc2=size=160x120:rate=25:duration=7";
    let source = rig.ffmpeg("clip.mp4", &[short], X264);
    let before = fs::read(&source).unwrap();
    let plan = rig.check(&[&source], deleting());
    assert_eq!(statuses(&plan), [SplitStatus::TooShort]);
    assert_eq!((plan.ready(), plan.items[0].parts), (0, 1));
    assert!(plan.items[0].duration.is_some());
    rig.start(&plan);
    rig.until(|e| {
        matches!(e, SessionEvent::Tools(ToolEvent::Jobs(j)) if j.is_empty()).then_some(())
    });
    assert_eq!(rig.files(), ["clip.mp4"]);
    assert_eq!(fs::read(&source).unwrap(), before);
}

#[test]
fn existing_parts_are_not_split_again() {
    if !x264_or_skip() {
        return;
    }
    let rig = Rig::new();
    let source = rig.video("clip.mp4");
    let status = |options| statuses(&rig.check(&[&source], options))[0];
    for (name, taken) in [
        ("clip_part12.mp4", true),
        ("clip_part.mp4", false),
        ("clip_part1b.mp4", false),
        ("clip_part0.mkv", false),
        ("other_part0.mp4", false),
    ] {
        fs::write(rig.path(name), "x").unwrap();
        let want = [SplitStatus::Ready, SplitStatus::PartsExist][usize::from(taken)];
        assert_eq!(status(options()), want, "{name}");
        fs::remove_file(rig.path(name)).unwrap();
    }
    rig.split(&source);
    assert_eq!(status(options()), SplitStatus::PartsExist);
    let elsewhere = SplitOptions {
        location: OutputLocation::WorkingFolder,
        working_folder: Some(rig.path("out")),
        ..options()
    };
    assert_eq!(status(elsewhere), SplitStatus::Ready);
    let parts: Vec<PathBuf> = (0..3)
        .map(|i| rig.path(&format!("clip_part{i}.mp4")))
        .collect();
    let parts: Vec<&Path> = parts.iter().map(PathBuf::as_path).collect();
    let again = rig.check(&parts, options());
    assert_eq!(statuses(&again), [SplitStatus::TooShort; 3]);
}

#[test]
fn a_part_that_appears_later_is_not_overwritten() {
    if !x264_or_skip() {
        return;
    }
    let gate = Gate::default();
    let rig = Rig::with(TestHooks {
        executor: Some(Arc::new(gate.clone())),
        ..Default::default()
    });
    let source = rig.video("clip.mp4");
    let plan = rig.check(&[&source], deleting());
    rig.start(&plan);
    gate.wait_reached();
    fs::write(rig.path("clip_part1.mp4"), "someone else's").unwrap();
    gate.open();
    let ended = rig.finish(AfterMode::Delete);
    assert_eq!(states(&ended), [JobState::Failed]);
    let name = "clip_part1.mp4".to_string();
    let error = MessageKey::ExportSkippedExisting { name };
    assert_eq!(ended.jobs[0].error, Some(error));
    assert_eq!(rig.files(), ["clip.mp4", "clip_part1.mp4"]);
    let left = fs::read(rig.path("clip_part1.mp4")).unwrap();
    assert_eq!(left, b"someone else's");
    assert_eq!(kept(&ended, &source), Some(Keep::Unfinished));
}

#[test]
fn two_video_tracks_are_refused_cover_art_is_not() {
    if !x264_or_skip() {
        return;
    }
    let rig = Rig::new();
    let args = format!("-map 0 -map 1 {X264}");
    let two = rig.ffmpeg("b.mkv", &[PICTURE, PICTURE], &args);
    let plan = rig.check(&[&two], options());
    assert_eq!(statuses(&plan), [SplitStatus::SeveralVideoTracks]);

    let plain = rig.video("plain.mp4");
    let png = rig.ffmpeg("cover.png", &["color=red:size=64x64"], "-frames:v 1");
    let covered = rig.ffmpeg(
        "a.mp4",
        &[plain.to_str().unwrap(), png.to_str().unwrap()],
        "-map 0 -map 1 -c copy -disposition:v:1 attached_pic",
    );
    let parts = rig.split(&covered);
    assert_streams(&covered, &parts, &["a:0"]);
    for part in &parts {
        assert_eq!(packets(part, "v:1").len(), 1, "{}", part.display());
    }
}

#[test]
fn late_start_joins_without_a_gap() {
    if !x264_or_skip() {
        return;
    }
    // A container start that is not 0, sound that starts late, a picture that starts late.
    for (n, delays) in [["", ""], ["", "-itsoffset 1.3 "], ["-itsoffset 1.3 ", ""]]
        .into_iter()
        .enumerate()
    {
        for ext in ["mp4", "mkv", "ts"] {
            let rig = Rig::new();
            let plain = rig.video("plain.mkv");
            let plain = plain.to_str().unwrap();
            let start = if n == 0 {
                "-output_ts_offset 7.013"
            } else {
                ""
            };
            let source = rig.ffmpeg(
                &format!("clip.{ext}"),
                &[
                    &format!("{}{plain}", delays[0]),
                    &format!("{}{plain}", delays[1]),
                ],
                &format!("-map 0:v -map 1:a -c copy {start}"),
            );
            let what = format!("{ext}, {delays:?}");
            let parts = rig.split(&source);
            assert_eq!(parts.len(), 3, "{what}");
            assert_streams(&source, &parts, &["a:0"]);
            assert_pictures(&source, &parts);
            let lead = |path: &Path| span(path, "v:0").0 - span(path, "a:0").0;
            let moved = (lead(&parts[0]) - lead(&source)).abs();
            assert!(moved < 0.002, "{what}: sound moved by {moved} s");
            let length: f64 = parts
                .iter()
                .map(|p| span(p, "v:0"))
                .map(|(from, to)| to - from)
                .sum();
            assert!((length - 16.0).abs() < 0.01, "{what}: {length} s");
        }
    }
}

#[test]
fn sound_that_ends_early_or_late_is_kept() {
    if !x264_or_skip() {
        return;
    }
    let long = SOUND.replace("d=16", "d=19");
    let short = SOUND.replace("d=16", "d=8.3");
    for ext in ["mp4", "mkv", "ts"] {
        for sound in [&long, &short] {
            let rig = Rig::new();
            let args = format!("{X264} -c:a aac");
            let source = rig.ffmpeg(&format!("clip.{ext}"), &[PICTURE, sound], &args);
            let parts = rig.split(&source);
            assert_streams(&source, &parts, &["a:0"]);
            assert_pictures(&source, &parts);
        }
    }
}

#[test]
fn a_recording_that_starts_between_keyframes_is_kept_whole() {
    if !x264_or_skip() {
        return;
    }
    let rig = Rig::new();
    let whole = rig.video("whole.ts");
    let bytes = fs::read(&whole).unwrap();
    let source = rig.path("clip.ts");
    let from = bytes.len() / 188 / 40 * 188;
    // The tables come first, or the streams would not be known yet.
    fs::write(&source, [&bytes[..3 * 188], &bytes[from..]].concat()).unwrap();
    let keys = output(
        Command::new(sharpcut_testmedia::ffprobe_bin())
            .args(["-v", "error", "-select_streams", "v:0"])
            .args(["-show_entries", "packet=flags", "-of", "csv=p=0"])
            .arg(&source),
    );
    assert!(!keys.starts_with('K'), "the cut fell on a keyframe");
    let parts = rig.split(&source);
    assert_streams(&source, &parts, &["a:0"]);
    let of = |p: &PathBuf| packets(p, "v:0").len();
    assert_eq!(parts.iter().map(of).sum::<usize>(), of(&source));
}

#[test]
fn subtitles_are_kept_and_what_does_not_fit_is_named() {
    if !x264_or_skip() {
        return;
    }
    let rig = Rig::new();
    let srt = rig.path("s.srt");
    let cues: String = (0..8)
        .map(|n| {
            format!(
                "{}\n00:00:{:02},000 --> 00:00:{:02},500\ncue {n}\n\n",
                n + 1,
                2 * n,
                2 * n + 1
            )
        })
        .collect();
    fs::write(&srt, cues).unwrap();
    let plain = rig.video("plain.mkv");
    let source = rig.ffmpeg(
        "clip.mkv",
        &[plain.to_str().unwrap(), srt.to_str().unwrap()],
        "-map 0 -map 1 -c copy",
    );
    let parts = rig.split(&source);
    let all: usize = parts.iter().map(|p| packets(p, "s:0").len()).sum();
    // The one across the first cut is in both parts.
    assert_eq!(all, 9);

    let png = rig.ffmpeg("cover.png", &["color=red:size=64x64"], "-frames:v 1");
    let mp4 = rig.ffmpeg(
        "covered.mp4",
        &[plain.to_str().unwrap(), png.to_str().unwrap()],
        "-map 0 -map 1 -c copy -disposition:v:1 attached_pic",
    );
    let mov = rig.path("covered.mov");
    fs::rename(mp4, &mov).unwrap();
    let ended = rig.run(&[&mov], options());
    assert_eq!(ended.jobs[1].state, JobState::Done, "{:?}", ended.jobs);
    let dropped = &ended.jobs[1].warnings;
    assert!(
        matches!(&dropped[..], [MessageKey::ToolStreamDropped { .. }]),
        "{dropped:?}"
    );
    assert!(rig.path("covered_part2.mov").is_file());
}

#[test]
fn abort_leaves_no_parts_and_keeps_the_source() {
    if !x264_or_skip() {
        return;
    }
    for output in 0..3 {
        let gate = Gate::at_output(output);
        let rig = Rig::with(TestHooks {
            executor: Some(Arc::new(gate.clone())),
            ..Default::default()
        });
        let source = rig.video("clip.mkv");
        let plan = rig.check(&[&source], deleting());
        rig.start(&plan);
        gate.wait_reached();
        for i in 0..3 {
            let part = rig.path(&format!("clip_part{i}.mkv"));
            assert_eq!(part.is_file(), i < output, "{:?}", rig.files());
        }
        rig.session
            .send(UiCommand::Tools(ToolCommand::CancelAllJobs));
        let ended = rig.finish(AfterMode::Delete);
        assert_eq!(states(&ended), [JobState::Cancelled]);
        assert_eq!(rig.files(), ["clip.mkv"]);
        assert_eq!(kept(&ended, &source), Some(Keep::Unfinished));
    }
}

#[test]
fn a_cut_off_source_is_never_deleted() {
    if !x264_or_skip() {
        return;
    }
    for (ext, extra) in [("mp4", "-movflags +faststart"), ("mkv", "")] {
        let rig = Rig::new();
        let args = format!("{X264} -c:a aac {extra}");
        let whole = rig.ffmpeg(&format!("whole.{ext}"), &[PICTURE, SOUND], &args);
        let bytes = fs::read(&whole).unwrap();
        fs::remove_file(whole).unwrap();
        let source = rig.path(&format!("clip.{ext}"));
        fs::write(&source, &bytes[..bytes.len() * 4 / 5]).unwrap();
        let ended = rig.run(&[&source], deleting());
        assert_eq!(states(&ended), [JobState::Done], "{:?}", ended.jobs);
        assert_eq!(ended.jobs[0].warnings, [MessageKey::MediaTruncatedPartial]);
        assert_eq!(kept(&ended, &source), Some(Keep::Damaged), "{ext}");
        assert!(source.is_file());
    }
}

#[test]
fn delete_removes_the_source_after_a_clean_split() {
    if !x264_or_skip() {
        return;
    }
    let rig = Rig::new();
    let source = rig.video("clip.mp4");
    let ended = rig.run(&[&source], deleting());
    let Some(DisposalEvent::Confirm(confirm)) = ended.disposal else {
        panic!("{:?}", ended.disposal);
    };
    assert!(source.is_file(), "deleted without an answer");
    let run = confirm.run;
    let answer = DisposalCommand::Answer { run, delete: true };
    rig.session.send(UiCommand::Disposal(answer));
    rig.until(|e| matches!(e, SessionEvent::Disposal(DisposalEvent::Removed { .. })).then_some(()));
    let parts = ["clip_part0.mp4", "clip_part1.mp4", "clip_part2.mp4"];
    assert_eq!(rig.files(), parts);
}

type Tamper = Box<dyn Fn(&mut ExportPlan) + Send + Sync>;
type Meddle = Box<dyn Fn(&mut ExportReport) + Send + Sync>;

/// Changes the plan before the real executor sees it, or the files after it.
struct Saboteur {
    before: Tamper,
    after: Meddle,
}

impl Saboteur {
    fn plan(f: impl Fn(&mut ExportPlan) + Send + Sync + 'static) -> Rig {
        Saboteur {
            before: Box::new(f),
            after: Box::new(|_| {}),
        }
        .rig()
    }

    fn files(f: impl Fn(&mut ExportReport) + Send + Sync + 'static) -> Rig {
        Saboteur {
            before: Box::new(|_| {}),
            after: Box::new(f),
        }
        .rig()
    }

    fn rig(self) -> Rig {
        Rig::with(TestHooks {
            executor: Some(Arc::new(self)),
            ..Default::default()
        })
    }
}

impl ExportExecutor for Saboteur {
    fn run(&self, plan: &ExportPlan, ctx: &JobCtx<ExportProgress>) -> ExportReport {
        self.run_protected(plan, ctx, &Protected::default())
    }

    fn run_protected(
        &self,
        plan: &ExportPlan,
        ctx: &JobCtx<ExportProgress>,
        protected: &Protected,
    ) -> ExportReport {
        let mut plan = plan.clone();
        (self.before)(&mut plan);
        let mut report = MediaExecutor.run_protected(&plan, ctx, protected);
        (self.after)(&mut report);
        report
    }
}

fn assert_incomplete(rig: &Rig, left: &[&str]) {
    let source = rig.video("clip.mp4");
    let ended = rig.run(&[&source], deleting());
    assert_eq!(states(&ended), [JobState::Failed]);
    assert_eq!(ended.jobs[0].error, Some(MessageKey::SplitIncomplete));
    assert_eq!(rig.files(), left);
    assert_eq!(kept(&ended, &source), Some(Keep::Unfinished));
}

/// One AAC packet is 21.3 ms.
fn later(t: Timestamp, us: i64) -> Timestamp {
    let us_base = Rational::new(1, 1_000_000);
    Timestamp::new(t.rescale(us_base).pts + us, us_base)
}

#[test]
fn a_lost_packet_fails_the_job_and_keeps_the_source() {
    if !x264_or_skip() {
        return;
    }
    let rig = Saboteur::plan(|p| {
        let part = &mut p.outputs[1].parts[0];
        part.end = later(part.end, -21_400);
    });
    assert_incomplete(&rig, &["clip.mp4"]);
}

#[test]
fn a_repeated_packet_does_not_make_up_for_a_lost_one() {
    if !x264_or_skip() {
        return;
    }
    let rig = Saboteur::plan(|p| {
        let end = p.outputs[0].parts[0].end;
        p.outputs[0].parts[0].end = later(end, 21_400);
        let end = p.outputs[1].parts[0].end;
        p.outputs[1].parts[0].end = later(end, -21_400);
    });
    assert_incomplete(&rig, &["clip.mp4"]);
}

#[test]
fn a_packet_that_is_not_the_scanned_one_fails_the_job() {
    if !x264_or_skip() {
        return;
    }
    for time in [false, true] {
        let rig = Saboteur::plan(move |p| {
            let mut index = (*p.sources[0].index).clone();
            let packet = &mut index.streams[1].packets[300];
            if time {
                packet.pts = packet.pts.map(|t| t + 1);
            } else {
                packet.size += 1;
            }
            p.sources[0].index = Arc::new(index);
        });
        assert_incomplete(&rig, &["clip.mp4"]);
    }
}

#[test]
fn a_file_that_replaced_a_part_is_not_removed() {
    if !x264_or_skip() {
        return;
    }
    let rig = Saboteur::files(|r| {
        fs::write(&r.outputs[0].path, "someone else's").unwrap();
    });
    assert_incomplete(&rig, &["clip.mp4", "clip_part0.mp4"]);
    let left = fs::read(rig.path("clip_part0.mp4")).unwrap();
    assert_eq!(left, b"someone else's");
}

#[test]
fn a_part_cut_short_before_the_end_keeps_the_source() {
    if !x264_or_skip() {
        return;
    }
    let rig = Saboteur::files(|r| {
        let file = fs::OpenOptions::new().write(true).open(&r.outputs[1].path);
        file.unwrap().set_len(1000).unwrap();
    });
    assert_incomplete(&rig, &["clip.mp4", "clip_part1.mp4"]);
}

/// Ends clean with every picture right, or fails and leaves nothing but the source.
fn assert_right_or_refused(rig: &Rig, source: &Path, what: &str) -> bool {
    let before = rig.files();
    let ended = rig.run(&[source], deleting());
    let job = &ended.jobs[0];
    if job.state == JobState::Failed {
        assert_eq!(rig.files(), before, "{what}");
        assert_eq!(kept(&ended, source), Some(Keep::Unfinished), "{what}");
        return false;
    }
    assert_eq!(job.state, JobState::Done, "{what}: {job:?}");
    let each: Vec<_> = job.outputs.iter().map(|p| sized_frames(p)).collect();
    let uses = uses(&sized_frames(source), &each);
    assert!(uses.iter().all(|&n| n > 0), "{what}: {uses:?}");
    let twice = uses.iter().filter(|&&n| n > 1).count();
    assert!(twice < job.outputs.len(), "{what}: {twice} repeated");
    true
}

#[test]
fn an_intra_refresh_is_no_place_to_split() {
    if !x264_or_skip() {
        return;
    }
    let refresh = "-c:v libx264 -preset ultrafast -pix_fmt yuv420p \
        -x264-params intra-refresh=1:keyint=25:bframes=0 -c:a aac";
    for ext in ["ts", "mkv", "mp4"] {
        let rig = Rig::new();
        let source = rig.ffmpeg(&format!("clip.{ext}"), &[PICTURE, SOUND], refresh);
        let ended = rig.run(&[&source], deleting());
        let error = Some(MessageKey::SplitNoKeyframe);
        assert_eq!(ended.jobs[0].error, error, "{ext}");
        assert_eq!(kept(&ended, &source), Some(Keep::Unfinished), "{ext}");
        assert_eq!(rig.files().len(), 1, "{ext}");
    }
}

#[test]
fn whole_pictures_that_are_no_idr_are_split_at() {
    if !x264_or_skip() {
        return;
    }
    for bframes in [0, 3] {
        for ext in ["ts", "mkv", "mp4"] {
            let rig = Rig::new();
            let codec = format!(
                "-c:v libx264 -preset ultrafast -pix_fmt yuv420p -x264-params \
                 keyint=25:min-keyint=25:scenecut=0:open-gop=1:bframes={bframes} -c:a aac"
            );
            let source = rig.ffmpeg(&format!("clip.{ext}"), &[PICTURE, SOUND], &codec);
            let what = format!("{ext}, {bframes}");
            assert!(assert_right_or_refused(&rig, &source, &what), "{what}");
            assert_eq!(rig.files().len(), 4, "{what}");
        }
    }
}

impl Rig {
    /// Two files whose times follow on; the gap leaves room for the decoding times.
    fn halves(&self, ext: &str, first: &str, second: &str) -> [PathBuf; 2] {
        let sound = "sine=frequency=300:beep_factor=3:duration=8";
        [("one", "0", first), ("two", "8.2", second)].map(|(name, at, size)| {
            let picture = format!("testsrc2=size={size}:rate=25:duration=8");
            self.ffmpeg(
                &format!("{name}.{ext}"),
                &[&picture, sound],
                &format!("{X264} -c:a aac -output_ts_offset {at}"),
            )
        })
    }

    fn keep_only(&self, source: &Path) {
        for name in self.files() {
            if self.path(&name) != source {
                fs::remove_file(self.path(&name)).unwrap();
            }
        }
    }
}

#[test]
fn a_header_that_changes_midway_is_refused() {
    if !x264_or_skip() {
        return;
    }
    let rig = Rig::new();
    let [one, two] = rig
        .halves("flv", "160x120", "320x240")
        .map(|p| fs::read(p).unwrap());
    let source = rig.path("clip.flv");
    // The second file's own start is 13 bytes long; its codec headers follow.
    fs::write(&source, [&one[..], &two[13..]].concat()).unwrap();
    rig.keep_only(&source);
    let ended = rig.run(&[&source], deleting());
    assert_eq!(states(&ended), [JobState::Failed]);
    assert_eq!(ended.jobs[0].error, Some(MessageKey::SplitTracksChange));
    assert_eq!(rig.files(), ["clip.flv"]);
    assert_eq!(kept(&ended, &source), Some(Keep::Unfinished));
}

/// Split Every on an open file; `None` when it replaced the segments.
fn split_every(rig: &Rig, source: &Path) -> Option<MessageKey> {
    rig.session
        .send(UiCommand::OpenMedia(vec![source.to_path_buf()]));
    rig.until(|e| matches!(e, SessionEvent::MarkersChanged(_)).then_some(()));
    rig.session.send(UiCommand::SplitEvery { minutes: 1 });
    let (mut refused, mut replaced) = (None, false);
    rig.until(|e| {
        match e {
            SessionEvent::Rejected(k) => refused = Some(k.clone()),
            SessionEvent::SegmentsChanged(s, _) => replaced |= !s.is_empty(),
            _ => {}
        }
        matches!(e, SessionEvent::SplitEveryDone).then_some(())
    });
    assert_eq!(replaced, refused.is_none(), "{refused:?}");
    refused
}

#[test]
fn split_every_refuses_what_the_job_refuses() {
    if !x264_or_skip() {
        return;
    }
    let rig = Rig::new();
    let one_keyframe = "-c:v libx264 -preset ultrafast -pix_fmt yuv420p \
        -x264-params keyint=600:min-keyint=600:scenecut=0 -c:a aac";
    let still = rig.ffmpeg("still.mp4", &[PICTURE, SOUND], one_keyframe);
    assert_eq!(split_every(&rig, &still), Some(MessageKey::SplitNoKeyframe));

    let [one, two] = rig
        .halves("flv", "160x120", "320x240")
        .map(|p| fs::read(p).unwrap());
    let changing = rig.path("clip.flv");
    // The second file's own start is 13 bytes long; its codec headers follow.
    fs::write(&changing, [&one[..], &two[13..]].concat()).unwrap();
    assert_eq!(
        split_every(&rig, &changing),
        Some(MessageKey::SplitTracksChange)
    );
}

#[test]
fn a_size_that_changes_inside_the_stream_is_split_right_or_refused() {
    if !x264_or_skip() {
        return;
    }
    for ext in ["ts", "mp4", "mkv"] {
        let rig = Rig::new();
        let halves = rig.halves("ts", "160x120", "320x240");
        let bytes = halves.map(|p| fs::read(p).unwrap()).concat();
        let joined = rig.path("joined.ts");
        fs::write(&joined, bytes).unwrap();
        let source = rig.ffmpeg(
            &format!("clip.{ext}"),
            &[joined.to_str().unwrap()],
            "-c copy",
        );
        rig.keep_only(&source);
        let split = assert_right_or_refused(&rig, &source, ext);
        assert!(
            split || ext != "ts",
            "the TS has its headers at every keyframe"
        );
    }
}

/// Picture and encoder settings of the second recording.
struct Second {
    picture: &'static str,
    x264: &'static str,
    x265: &'static str,
}

const NEW_SIZE: Second = Second {
    picture: "testsrc2=size=320x240",
    x264: "",
    x265: "",
};
const NEW_SETTINGS: Second = Second {
    picture: "testsrc2=size=160x120,negate",
    x264: ":bframes=0:ref=3",
    x265: ":ctu=64",
};

/// Turns the headers of keyframes that `kept` refuses, counted from 0, into filler.
fn without_headers(ts: &mut [u8], hevc: bool, aud: bool, kept: impl Fn(usize) -> bool) {
    let mut keyframes = 0;
    for i in 3..ts.len() {
        if ts[i - 3..i] != [0, 0, 1] {
            continue;
        }
        let kind = if hevc { ts[i] >> 1 } else { ts[i] & 31 };
        let (is_header, first, is_aud) = match hevc {
            true => (ts[i + 1] == 1 && matches!(kind, 32..=34), 32, ts[i] == 0x46),
            false => (matches!(ts[i], 0x67 | 0x68), 7, false),
        };
        keyframes += usize::from(is_header && kind == first);
        if (is_header && !kept(keyframes - 1)) || (is_aud && !aud) {
            ts[i] = if hevc { 38 << 1 } else { 12 };
        }
    }
    assert!(keyframes > 3, "{keyframes}");
}

impl Rig {
    /// 6 s, then 14 s of `second`; `kept` counts the keyframes of the second recording.
    fn two_recordings(
        &self,
        ext: &str,
        hevc: bool,
        aud: bool,
        second: &Second,
        kept: impl Fn(usize) -> bool,
    ) -> PathBuf {
        let encoder = match hevc {
            true => {
                "-c:v libx265 -preset ultrafast -pix_fmt yuv420p -x265-params \
                 log-level=error:keyint=25:min-keyint=25:scenecut=0:open-gop=0:bframes=2"
            }
            false => X264,
        };
        let encode = |name: &str, picture: String, settings: &str, at: &str| {
            let args = format!("{encoder}{settings} -output_ts_offset {at}");
            fs::read(self.ffmpeg(&format!("{name}.{ext}"), &[&picture], &args)).unwrap()
        };
        let first = "testsrc2=size=160x120:rate=25:duration=6".to_string();
        let (picture, filter) = second
            .picture
            .split_once(',')
            .unwrap_or((second.picture, ""));
        let filter = if filter.is_empty() { "null" } else { filter };
        let picture = format!("{picture}:rate=25:duration=14,{filter}");
        let mut one = encode("one", first, "", "0");
        let mut two = encode(
            "two",
            picture,
            if hevc { second.x265 } else { second.x264 },
            "6.2",
        );
        without_headers(&mut one, hevc, aud, |_| true);
        without_headers(&mut two, hevc, aud, kept);
        let source = self.path(&format!("clip.{ext}"));
        fs::write(&source, [one, two].concat()).unwrap();
        self.keep_only(&source);
        source
    }
}

fn codecs() -> Vec<bool> {
    let (x264, x265) = (x264_or_skip(), x265_or_skip());
    [(false, x264), (true, x265)]
        .into_iter()
        .filter_map(|(hevc, there)| there.then_some(hevc))
        .collect()
}

type Kept = fn(usize) -> bool;
const FIRST_ONLY: Kept = |n| n == 0;
const EVERY_OTHER: Kept = |n| n % 2 == 0;

#[test]
fn headers_the_muxer_would_put_back_are_refused() {
    for hevc in codecs() {
        for (n, kept) in [FIRST_ONLY, EVERY_OTHER].into_iter().enumerate() {
            for (m, second) in [NEW_SIZE, NEW_SETTINGS].iter().enumerate() {
                for ext in ["ts", "m2ts"] {
                    let rig = Rig::new();
                    let source = rig.two_recordings(ext, hevc, false, second, kept);
                    let ended = rig.run(&[&source], deleting());
                    let what = format!("{ext}, hevc {hevc}, pattern {n}, second {m}");
                    let error = Some(MessageKey::SplitTracksChange);
                    assert_eq!(ended.jobs[0].error, error, "{what}");
                    assert_eq!(rig.files().len(), 1, "{what}");
                    assert_eq!(
                        self::kept(&ended, &source),
                        Some(Keep::Unfinished),
                        "{what}"
                    );
                }
            }
        }
    }
}

#[test]
fn changes_no_muxer_undoes_are_split_right() {
    for hevc in codecs() {
        for ext in ["ts", "m2ts"] {
            let rig = Rig::new();
            let source = rig.two_recordings(ext, hevc, false, &NEW_SIZE, |_| true);
            let what = format!("{ext}, hevc {hevc}, every keyframe");
            assert!(assert_right_or_refused(&rig, &source, &what), "{what}");
        }
        for ext in ["mp4", "mkv"] {
            let rig = Rig::new();
            let ts = rig.two_recordings("ts", hevc, false, &NEW_SIZE, |_| true);
            let name = format!("copy.{ext}");
            let source = rig.ffmpeg(&name, &[ts.to_str().unwrap()], "-c copy");
            rig.keep_only(&source);
            let what = format!("{ext}, hevc {hevc}, copied");
            assert!(assert_right_or_refused(&rig, &source, &what), "{what}");
        }
    }
    if x264_or_skip() {
        // The muxer puts the same headers back.
        let rig = Rig::new();
        let mut bytes = fs::read(rig.video("whole.ts")).unwrap();
        without_headers(&mut bytes, false, true, FIRST_ONLY);
        let source = rig.path("clip.ts");
        fs::write(&source, bytes).unwrap();
        rig.keep_only(&source);
        assert!(assert_right_or_refused(&rig, &source, "start only"));
        assert_eq!(rig.files().len(), 4);
    }
    if !x265_or_skip() {
        return;
    }
    // With an AUD the muxer adds nothing to HEVC.
    for kept in [FIRST_ONLY, EVERY_OTHER] {
        for second in [NEW_SIZE, NEW_SETTINGS] {
            let rig = Rig::new();
            let source = rig.two_recordings("ts", true, true, &second, kept);
            assert!(assert_right_or_refused(&rig, &source, "AUD"));
        }
    }
}

#[test]
fn headers_missing_at_a_keyframe_do_not_end_in_damage() {
    if !x264_or_skip() {
        return;
    }
    let rig = Rig::new();
    let codec = "-c:v libx264 -preset ultrafast -pix_fmt yuv420p -x264-params \
        keyint=25:min-keyint=25:scenecut=0:open-gop=1:bframes=3";
    let plain = rig.ffmpeg("plain.mkv", &[PICTURE], codec);
    // Copied from MKV, only the IDR picture gets its headers back.
    let source = rig.ffmpeg("clip.ts", &[plain.to_str().unwrap()], "-c copy");
    rig.keep_only(&source);
    assert_right_or_refused(&rig, &source, "ts");
}

impl Rig {
    /// A keyframe every 25 pictures; the MP4 is a copy of the TS.
    fn two_sets(&self, ext: &str, open: u8, picture: impl Fn(usize) -> SecondPps) -> PathBuf {
        let codec = X264.replace("open-gop=0", &format!("open-gop={open}"));
        let plain = self.ffmpeg("plain.ts", &[PICTURE, SOUND], &format!("{codec} -c:a aac"));
        let mut source = self.path("clip.ts");
        second_pps(&plain, &source, picture);
        if ext != "ts" {
            let ts = source.to_str().unwrap();
            source = self.ffmpeg(&format!("clip.{ext}"), &[ts], "-map 0 -c copy");
        }
        self.keep_only(&source);
        source
    }

    fn picture_counts(&self, ext: &str) -> Vec<usize> {
        (0..)
            .map(|i| self.path(&format!("clip_part{i}.{ext}")))
            .take_while(|p| p.is_file())
            .map(|p| sized_frames(&p).len())
            .collect()
    }
}

#[test]
fn a_second_set_sent_only_where_it_is_used_is_split_as_usual() {
    if !x264_or_skip() {
        return;
    }
    for open in [0, 1] {
        for ext in ["ts", "mp4"] {
            let rig = Rig::new();
            let source = rig.two_sets(ext, open, |n| {
                let used = n % 25 == 9;
                SecondPps { sent: used, used }
            });
            let what = format!("{ext}, open {open}");
            assert!(assert_right_or_refused(&rig, &source, &what), "{what}");
            let counts = rig.picture_counts(ext);
            assert_eq!(counts.len(), 3, "{what}: {counts:?}");
            if open == 0 {
                assert_eq!(counts, [125, 125, 150], "{what}");
            }
        }
    }
}

#[test]
fn a_keyframe_is_passed_over_while_a_set_sent_before_it_is_used() {
    if !x264_or_skip() {
        return;
    }
    // Used up to the keyframe at 5 s and past it, so the cut moves to 6 s.
    for ext in ["ts", "mp4"] {
        let rig = Rig::new();
        let source = rig.two_sets(ext, 0, |n| SecondPps {
            sent: n == 30,
            used: (30..140).contains(&n) && n % 25 == 9,
        });
        assert!(assert_right_or_refused(&rig, &source, ext), "{ext}");
        assert_eq!(rig.picture_counts(ext), [150, 100, 150], "{ext}");
    }
    // Used to the end.
    for ext in ["ts", "mp4"] {
        let rig = Rig::new();
        let source = rig.two_sets(ext, 0, |n| SecondPps {
            sent: n == 30,
            used: n > 30 && n % 25 == 9,
        });
        let ended = rig.run(&[&source], deleting());
        let error = Some(MessageKey::SplitNoKeyframe);
        assert_eq!(ended.jobs[0].error, error, "{ext}");
        assert_eq!(rig.files().len(), 1, "{ext}");
    }
}

#[test]
fn a_set_sent_only_at_the_start_reaches_the_parts_or_the_job_fails() {
    if !x264_or_skip() {
        return;
    }
    // MP4 has it in its header; the TS muxer adds none where a keyframe brings its own sets.
    for (ext, split) in [("ts", false), ("mp4", true)] {
        let rig = Rig::new();
        let source = rig.two_sets(ext, 0, |n| SecondPps {
            sent: n == 0,
            used: n % 25 == 9,
        });
        assert_eq!(assert_right_or_refused(&rig, &source, ext), split, "{ext}");
    }
}

#[test]
fn a_track_that_appears_late_is_not_dropped_in_silence() {
    if !x264_or_skip() {
        return;
    }
    let rig = Rig::new();
    // More than is read to find the tracks, and none at the end, which is looked at too.
    let noise = "testsrc2=size=640x360:rate=25:duration=12,noise=alls=60:allf=t";
    let short = "testsrc2=size=640x360:rate=25:duration=4";
    let sound = "sine=duration=4";
    let args = |at| format!("{X264} -c:a aac -output_ts_offset {at}");
    let three = [
        rig.ffmpeg("one.ts", &[noise], X264),
        rig.ffmpeg("two.ts", &[short, sound], &args(12.2)),
        rig.ffmpeg("three.ts", &[short], &args(16.4)),
    ];
    let source = rig.path("clip.ts");
    let bytes = three.map(|p| fs::read(p).unwrap()).concat();
    fs::write(&source, bytes).unwrap();
    rig.keep_only(&source);
    let ended = rig.run(&[&source], deleting());
    assert_eq!(states(&ended), [JobState::Failed]);
    assert_eq!(ended.jobs[0].error, Some(MessageKey::SplitTracksChange));
    assert_eq!(rig.files(), ["clip.ts"]);
    assert_eq!(kept(&ended, &source), Some(Keep::Unfinished));
}

#[test]
fn a_cue_stored_long_before_it_is_shown_is_kept() {
    if !x264_or_skip() {
        return;
    }
    for shift in [3, 9, 0] {
        let rig = Rig::new();
        let srt = rig.path("s.srt");
        let cues: String = (0..6)
            .map(|n| format!("{0}\n00:00:0{n},100 --> 00:00:0{n},700\ncue {0}\n\n", n + 1))
            .collect();
        fs::write(&srt, cues).unwrap();
        let plain = rig.video("plain.mkv");
        let source = rig.ffmpeg(
            "clip.mkv",
            &[plain.to_str().unwrap(), srt.to_str().unwrap()],
            &format!("-map 0 -map 1 -c copy -bsf:s setts=pts=PTS+{shift}/TB:dts=DTS"),
        );
        let parts = rig.split(&source);
        let all = packets(&source, "s:0");
        assert_eq!(all.len(), 6);
        let each: Vec<_> = parts.iter().map(|p| packets(p, "s:0")).collect();
        let uses = uses(&all, &each);
        assert!(uses.iter().all(|&n| n > 0), "{shift}: {uses:?}");
    }
}

#[test]
fn two_sources_with_one_name_keep_the_first_ones_parts() {
    if !x264_or_skip() {
        return;
    }
    let rig = Rig::new();
    let first = rig.video("clip.mp4");
    fs::create_dir(rig.path("sub")).unwrap();
    let second = rig.path("sub/clip.mp4");
    fs::copy(&first, &second).unwrap();
    let options = SplitOptions {
        location: OutputLocation::WorkingFolder,
        working_folder: Some(rig.path("out")),
        ..deleting()
    };
    let ended = rig.run(&[&first, &second], options);
    assert_eq!(states(&ended), [JobState::Done, JobState::Failed]);
    let name = "clip_part0.mp4".to_string();
    let error = MessageKey::ExportSkippedExisting { name };
    assert_eq!(ended.jobs[1].error, Some(error));
    let parts: Vec<PathBuf> = (0..3)
        .map(|i| rig.path(&format!("out/clip_part{i}.mp4")))
        .collect();
    assert_pictures(&first, &parts);
    assert_eq!(kept(&ended, &second), Some(Keep::Unfinished));
    assert_eq!(kept(&ended, &first), None);
}

#[test]
fn a_bad_file_does_not_stop_the_rest() {
    if !x264_or_skip() {
        return;
    }
    let rig = Rig::new();
    let garbage = rig.path("a.mp4");
    fs::write(&garbage, vec![7u8; 4096]).unwrap();
    let gop = X264.replace("keyint=25:min-keyint=25", "keyint=1000:min-keyint=1000");
    let one_key = rig.ffmpeg("b.mkv", &[PICTURE], &gop);
    let ts = rig.video("once.ts");
    let bytes = fs::read(&ts).unwrap();
    fs::remove_file(ts).unwrap();
    let twice = rig.path("c.ts");
    fs::write(&twice, [bytes.clone(), bytes].concat()).unwrap();
    let good = rig.video("d.mp4");
    let gone = rig.path("e.mp4");
    fs::copy(&good, &gone).unwrap();

    let files = [&garbage, &one_key, &twice, &good, &gone].map(|p| p.as_path());
    let plan = rig.check(&files, deleting());
    let ready = SplitStatus::Ready;
    assert_eq!(
        statuses(&plan),
        [SplitStatus::Unreadable, ready, ready, ready, ready]
    );
    assert_eq!((plan.items[0].parts, plan.items[0].duration), (0, None));
    fs::remove_file(&gone).unwrap();
    rig.start(&plan);
    let ended = rig.finish(AfterMode::Delete);
    assert!(ended.jobs.iter().all(|j| j.kind == JobKind::Split));
    use JobState::*;
    assert_eq!(
        states(&ended),
        [Failed, Failed, Done, Failed],
        "{:?}",
        ended.jobs
    );
    assert_eq!(ended.jobs[0].error, Some(MessageKey::SplitNoKeyframe));
    assert_eq!(ended.jobs[1].error, Some(MessageKey::SplitJumpsBack));
    let clip = "e.mp4".to_string();
    assert_eq!(
        ended.jobs[3].error,
        Some(MessageKey::ExportSourceChanged { clip })
    );
    let want = [
        "a.mp4",
        "b.mkv",
        "c.ts",
        "d.mp4",
        "d_part0.mp4",
        "d_part1.mp4",
        "d_part2.mp4",
    ];
    assert_eq!(rig.files(), want);
    assert_eq!(kept(&ended, &one_key), Some(Keep::Unfinished));
    assert_eq!(kept(&ended, &good), None);
}

#[test]
fn percent_and_unicode_names() {
    if !x264_or_skip() {
        return;
    }
    let rig = Rig::new();
    let plain = rig.video("plain.mp4");
    for stem in ["100% %d ${EXT}", "żółć 録画 [1]", "a.b_part0"] {
        let source = rig.path(&format!("{stem}.mp4"));
        fs::copy(&plain, &source).unwrap();
        let parts = rig.split(&source);
        let want: Vec<String> = (0..3).map(|i| format!("{stem}_part{i}.mp4")).collect();
        assert_eq!(names(&parts), want);
        assert!(parts.iter().all(|p| p.is_file()));
    }
}

#[test]
fn the_output_folder_is_used_and_needed() {
    if !x264_or_skip() {
        return;
    }
    let rig = Rig::new();
    let source = rig.video("clip.mp4");
    let to = |folder: Option<PathBuf>| SplitOptions {
        location: OutputLocation::WorkingFolder,
        working_folder: folder,
        ..options()
    };
    let ended = rig.run(&[&source], to(None));
    let unset = MessageKey::ExportWorkingFolderUnset;
    assert_eq!(ended.jobs[0].error, Some(unset));
    let ended = rig.run(&[&source], to(Some(rig.path("out"))));
    assert_eq!(ended.jobs[1].state, JobState::Done, "{:?}", ended.jobs);
    assert!(rig.path("out/clip_part2.mp4").is_file());
    assert_eq!(rig.files(), ["clip.mp4", "out"]);
}

#[test]
fn a_folder_is_listed_with_and_without_subfolders() {
    let rig = Rig::new();
    for name in ["b10.mp4", "b2.TS", ".hidden.mp4", "notes.txt", "sub/a.mkv"] {
        let path = rig.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "x").unwrap();
    }
    let list = |token, dir: PathBuf, subfolders| {
        rig.send(SplitCommand::ListFolder {
            token,
            dir,
            subfolders,
        });
        rig.until(|e| match e {
            SessionEvent::Split(SplitEvent::Listed {
                token: t,
                files,
                incomplete,
            }) if *t == token => Some((names(files), *incomplete)),
            _ => None,
        })
    };
    let found = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
    let (all, one) = (
        found(&["b2.TS", "b10.mp4", "a.mkv"]),
        found(&["b2.TS", "b10.mp4"]),
    );
    assert_eq!(list(1, rig.path(""), false), (one, false));
    assert_eq!(list(2, rig.path(""), true), (all, false));
    assert_eq!(list(3, rig.path("nowhere"), false), (Vec::new(), true));
}

#[test]
fn the_length_and_what_happens_after_are_remembered() {
    let rig = Rig::new();
    let options = SplitOptions {
        minutes: 45,
        after: AfterMode::SaveList,
        ..options()
    };
    let items = Vec::new();
    rig.start(&SplitPlan { items, options });
    let saved = rig.until(|e| match e {
        SessionEvent::SettingsChanged(s) if s.split_minutes == 45 => Some(s.after.split),
        _ => None,
    });
    assert_eq!(saved, AfterMode::SaveList);
    let file = settings_path(&rig.dir.path().join("cfg"));
    drop(rig.session);
    assert_eq!(Settings::load(&file).split_minutes, 45);
}

#[test]
fn a_video_that_starts_late_and_has_one_part_is_called_too_short() {
    if !x264_or_skip() {
        return;
    }
    let rig = Rig::new();
    let picture = "testsrc2=size=160x120:rate=25:duration=6";
    let sound = "sine=duration=6";
    // MKV counts from 0: 13 s stated, 6 s there.
    let args = format!("{X264} -c:a aac -output_ts_offset 7");
    let source = rig.ffmpeg("clip.mkv", &[picture, sound], &args);
    assert_eq!(split_every(&rig, &source), Some(MessageKey::SplitTooShort));
    let ended = rig.run(&[&source], deleting());
    assert_eq!(states(&ended), [JobState::Failed]);
    assert_eq!(ended.jobs[0].error, Some(MessageKey::SplitTooShort));
    assert_eq!(rig.files(), ["clip.mkv"]);
}

#[test]
fn a_source_cut_off_within_its_first_part_is_called_damaged() {
    if !x264_or_skip() {
        return;
    }
    for (ext, extra) in [("mp4", "-movflags +faststart"), ("mkv", "")] {
        let rig = Rig::new();
        let args = format!("{X264} -c:a aac {extra}");
        let whole = rig.ffmpeg(&format!("whole.{ext}"), &[PICTURE, SOUND], &args);
        let bytes = fs::read(&whole).unwrap();
        fs::remove_file(whole).unwrap();
        let source = rig.path(&format!("clip.{ext}"));
        fs::write(&source, &bytes[..bytes.len() * 3 / 10]).unwrap();
        let ended = rig.run(&[&source], deleting());
        assert_eq!(states(&ended), [JobState::Failed], "{ext}");
        let error = ended.jobs[0].error.clone();
        assert_eq!(error, Some(MessageKey::MediaTruncated), "{ext}");
        assert!(source.is_file());
    }
}

#[test]
fn chapters_that_are_not_carried_are_named() {
    if !x264_or_skip() {
        return;
    }
    for ext in ["mkv", "mp4", "mov"] {
        let rig = Rig::new();
        let list = rig.dir.path().join("chapters.txt");
        let chapter = |from: u32, to: u32| {
            format!("[CHAPTER]\nTIMEBASE=1/1\nSTART={from}\nEND={to}\ntitle=From {from}\n")
        };
        let two = [";FFMETADATA1\n", &chapter(0, 8), &chapter(8, 16)].concat();
        fs::write(&list, two).unwrap();
        let list = format!("-f ffmetadata {}", list.display());
        let name = format!("clip.{ext}");
        let inputs = [PICTURE, SOUND, &list];
        let source = rig.ffmpeg(&name, &inputs, &format!("{X264} -c:a aac"));
        let ended = rig.run(&[&source], options());
        let job = &ended.jobs[0];
        assert_eq!(job.state, JobState::Done, "{job:?}");
        let lost = MessageKey::ToolChaptersNotCarried { name };
        assert_eq!(job.warnings, [lost], "{ext}");
    }
}
