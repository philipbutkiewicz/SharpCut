//! Signal analysis on generated media.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::sync::mpsc::channel;
use std::time::Duration;

use sharpcut_engine::markers::{Marker, MarkerKind};
use sharpcut_engine::tools::detect::{
    BlankOptions, DetectOptions, FrozenOptions, LowMotionOptions, QuietOptions, detect,
};
use sharpcut_media::MediaError;
use sharpcut_testmedia::ffmpeg_bin;
use sharpcut_testmedia::process_dir;

fn ffmpeg(args: &[&str], out: &Path) {
    let result = Command::new(ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .arg(out)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

fn scratch() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| process_dir("detect"))
}

/// Moving picture: the whole frame scrolls.
fn moving(secs: f32) -> String {
    format!("testsrc2=s=320x240:r=25:d={secs},scroll=horizontal=0.01,format=yuv420p")
}

/// 0-4 moving, 4-6.4 black, 6.4-10 moving, 10-14 still, 14-16 moving.
/// Tone except 4-7.
fn programme() -> &'static Path {
    static FILE: OnceLock<PathBuf> = OnceLock::new();
    FILE.get_or_init(|| {
        let out = scratch().join("programme.mkv");
        let graph = format!(
            "{}[a];color=black:s=320x240:r=25:d=2.4,format=yuv420p[b];{}[c];\
             testsrc2=s=320x240:r=25:d=0.04,format=yuv420p,loop=loop=99:size=1[d];{}[e];\
             [a][b][c][d][e]concat=n=5[v];\
             sine=f=440:d=16,volume=0:enable='between(t,4,7)'[au]",
            moving(4.0),
            moving(3.6),
            moving(2.0),
        );
        ffmpeg(
            &[
                "-filter_complex",
                &graph,
                "-map",
                "[v]",
                "-map",
                "[au]",
                "-c:v",
                "mpeg4",
                "-q:v",
                "2",
                "-g",
                "25",
                "-c:a",
                "pcm_s16le",
            ],
            &out,
        );
        out
    })
}

/// 1 fps camera: noisy still scene with a blinking clock, a figure from 15 to 25 s.
fn camera() -> &'static Path {
    static FILE: OnceLock<PathBuf> = OnceLock::new();
    FILE.get_or_init(|| {
        let out = scratch().join("camera.mkv");
        ffmpeg(
            &[
                "-filter_complex",
                "color=gray:s=320x240:r=1:d=45,drawbox=y=150:w=320:h=90:color=black:t=fill,\
                 noise=alls=8:allf=t,\
                 drawbox=x=8:y=8:w=20:h=8:color=white:t=fill:enable='eq(mod(n,2),0)'[bg];\
                 color=white:s=80x120:r=1:d=45[man];\
                 [bg][man]overlay=x='mod(t*97,240)':y=60:enable='between(t,15,24.5)',\
                 format=yuv420p",
                "-c:v",
                "mpeg4",
                "-q:v",
                "2",
            ],
            &out,
        );
        out
    })
}

fn only(kind: MarkerKind) -> DetectOptions {
    let all = DetectOptions::default();
    let mut o = DetectOptions::none();
    match kind {
        MarkerKind::Blank => o.blank = all.blank,
        MarkerKind::Frozen => o.frozen = all.frozen,
        MarkerKind::LowMotion => o.low_motion = all.low_motion,
        MarkerKind::Quiet => o.quiet = all.quiet,
        MarkerKind::Object => unreachable!(),
    }
    o
}

fn run(path: &Path, o: &DetectOptions) -> Vec<Marker> {
    detect(path, o, &mut |_| {}, &|| false).unwrap()
}

fn secs(m: &Marker) -> (f64, f64) {
    let s = |r: sharpcut_media::Rational| f64::from(r.num) / f64::from(r.den);
    (s(m.start), s(m.end))
}

#[track_caller]
fn assert_ranges(markers: &[Marker], kind: MarkerKind, want: &[(f64, f64)], tolerance: f64) {
    let got: Vec<(f64, f64)> = markers
        .iter()
        .filter(|m| m.kind == kind)
        .map(secs)
        .collect();
    assert_eq!(got.len(), want.len(), "{kind:?}: {got:?}, wanted {want:?}");
    for (g, w) in got.iter().zip(want) {
        assert!(
            (g.0 - w.0).abs() <= tolerance && (g.1 - w.1).abs() <= tolerance,
            "{kind:?}: {got:?}, wanted {want:?}"
        );
    }
}

#[test]
fn finds_the_black_pause() {
    let m = run(programme(), &only(MarkerKind::Blank));
    assert_ranges(&m, MarkerKind::Blank, &[(4.0, 6.4)], 0.1);
    assert!(m[0].confidence > 0.9 && m[0].confidence <= 1.0);
}

#[test]
fn finds_frozen_pictures() {
    let m = run(programme(), &only(MarkerKind::Frozen));
    assert_ranges(&m, MarkerKind::Frozen, &[(4.0, 6.4), (10.0, 14.0)], 0.1);
}

#[test]
fn finds_the_silence() {
    let m = run(programme(), &only(MarkerKind::Quiet));
    assert_ranges(&m, MarkerKind::Quiet, &[(4.0, 7.0)], 0.1);
}

#[test]
fn all_kinds_in_one_pass_come_sorted_by_start() {
    let m = run(programme(), &DetectOptions::default());
    assert!(m.windows(2).all(|w| secs(&w[0]).0 <= secs(&w[1]).0));
    assert_ranges(&m, MarkerKind::Blank, &[(4.0, 6.4)], 0.1);
    assert_ranges(&m, MarkerKind::Quiet, &[(4.0, 7.0)], 0.1);
    assert_ranges(&m, MarkerKind::LowMotion, &[], 0.1);
}

#[test]
fn minimum_duration_drops_short_ranges() {
    let mut o = DetectOptions::none();
    o.blank = Some(BlankOptions {
        min_secs: 3.0,
        ..Default::default()
    });
    o.quiet = Some(QuietOptions {
        min_secs: 3.5,
        ..Default::default()
    });
    o.frozen = Some(FrozenOptions {
        min_secs: 3.0,
        ..Default::default()
    });
    assert_ranges(
        &run(programme(), &o),
        MarkerKind::Frozen,
        &[(10.0, 14.0)],
        0.1,
    );
    assert!(
        run(programme(), &o)
            .iter()
            .all(|m| m.kind == MarkerKind::Frozen)
    );
}

#[test]
fn a_low_frame_rate_camera_is_low_motion_but_not_frozen() {
    let mut o = only(MarkerKind::LowMotion);
    o.frozen = only(MarkerKind::Frozen).frozen;
    o.blank = only(MarkerKind::Blank).blank;
    let m = run(camera(), &o);
    assert_ranges(&m, MarkerKind::LowMotion, &[(0.0, 15.0), (25.0, 45.0)], 1.0);
    assert_ranges(&m, MarkerKind::Frozen, &[], 0.0);
    assert_ranges(&m, MarkerKind::Blank, &[], 0.0);
}

#[test]
fn a_longer_minimum_applies_to_low_motion() {
    let mut o = DetectOptions::none();
    o.low_motion = Some(LowMotionOptions {
        min_secs: 17.0,
        ..Default::default()
    });
    assert_ranges(
        &run(camera(), &o),
        MarkerKind::LowMotion,
        &[(25.0, 45.0)],
        1.0,
    );
}

#[test]
fn a_blue_screen_is_blank() {
    let out = scratch().join("blue.mkv");
    let graph = format!(
        "{}[a];color=blue:s=320x240:r=25:d=2,format=yuv420p[b];[a][b]concat=n=2",
        moving(2.0)
    );
    ffmpeg(&["-filter_complex", &graph, "-c:v", "mpeg4"], &out);
    let m = run(&out, &only(MarkerKind::Blank));
    assert_ranges(&m, MarkerKind::Blank, &[(2.0, 4.0)], 0.1);
}

#[test]
fn times_start_at_zero_in_a_stream_that_does_not() {
    let out = scratch().join("offset.ts");
    ffmpeg(
        &[
            "-i",
            programme().to_str().unwrap(),
            "-c:v",
            "mpeg2video",
            "-q:v",
            "2",
            "-c:a",
            "mp2",
            "-output_ts_offset",
            "100",
        ],
        &out,
    );
    let m = run(&out, &DetectOptions::default());
    assert_ranges(&m, MarkerKind::Blank, &[(4.0, 6.4)], 0.15);
    assert_ranges(&m, MarkerKind::Quiet, &[(4.0, 7.0)], 0.15);
}

#[test]
fn interlaced_dvd_video_is_measured() {
    let out = scratch().join("dvd.vob");
    ffmpeg(
        &[
            "-i",
            programme().to_str().unwrap(),
            "-s",
            "720x576",
            "-c:v",
            "mpeg2video",
            "-flags",
            "+ildct+ilme",
            "-q:v",
            "3",
            "-c:a",
            "mp2",
            "-ar",
            "48000",
            "-f",
            "vob",
        ],
        &out,
    );
    let m = run(&out, &DetectOptions::default());
    assert_ranges(&m, MarkerKind::Blank, &[(4.0, 6.4)], 0.15);
    assert_ranges(&m, MarkerKind::Frozen, &[(4.0, 6.4), (10.0, 14.0)], 0.6);
}

#[test]
fn audio_alone_gives_quiet_ranges_only() {
    let out = scratch().join("talk.wav");
    ffmpeg(
        &[
            "-filter_complex",
            "sine=d=6,volume=0:enable='between(t,2,4)'",
        ],
        &out,
    );
    let m = run(&out, &DetectOptions::default());
    assert!(m.iter().all(|m| m.kind == MarkerKind::Quiet));
    assert_ranges(&m, MarkerKind::Quiet, &[(2.0, 4.0)], 0.1);
    assert_eq!(
        detect(&out, &only(MarkerKind::Blank), &mut |_| {}, &|| false),
        Err(MediaError::NoVideo)
    );
}

#[test]
fn the_chosen_audio_track_is_read() {
    let out = scratch().join("tracks.mka");
    ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "sine=d=3",
            "-f",
            "lavfi",
            "-i",
            "anullsrc=d=3",
            "-map",
            "0",
            "-map",
            "1",
            "-t",
            "3",
            "-c:a",
            "pcm_s16le",
            "-disposition:a:0",
            "default",
            "-disposition:a:1",
            "0",
        ],
        &out,
    );
    let mut o = only(MarkerKind::Quiet);
    assert_ranges(&run(&out, &o), MarkerKind::Quiet, &[], 0.0);
    o.audio_track = Some(1);
    assert_ranges(&run(&out, &o), MarkerKind::Quiet, &[(0.0, 3.0)], 0.1);
}

#[test]
fn missing_stretches_of_audio_are_quiet() {
    let out = scratch().join("gap.mka");
    ffmpeg(
        &[
            "-filter_complex",
            "sine=d=6,aselect='not(between(t,2,4))'",
            "-c:a",
            "pcm_s16le",
        ],
        &out,
    );
    let m = run(&out, &only(MarkerKind::Quiet));
    assert_ranges(&m, MarkerKind::Quiet, &[(2.0, 4.0)], 0.1);
}

#[test]
fn progress_rises_to_one() {
    let seen = RefCell::new(Vec::new());
    detect(
        programme(),
        &DetectOptions::default(),
        &mut |p| seen.borrow_mut().push(p),
        &|| false,
    )
    .unwrap();
    let seen = seen.into_inner();
    assert!(seen.len() > 10);
    assert!(seen.windows(2).all(|w| w[0] <= w[1]));
    assert_eq!(seen.last(), Some(&1.0));
}

#[test]
fn cancel_stops_the_read() {
    let calls = Cell::new(0);
    let result = detect(programme(), &DetectOptions::default(), &mut |_| {}, &|| {
        calls.set(calls.get() + 1);
        calls.get() > 20
    });
    assert_eq!(result, Err(MediaError::Cancelled));
    assert_eq!(calls.get(), 21);
}

#[test]
fn a_missing_file_is_an_error() {
    let result = detect(
        Path::new("/nonexistent.mkv"),
        &DetectOptions::default(),
        &mut |_| {},
        &|| false,
    );
    assert_eq!(result, Err(MediaError::NotFound));
}

#[test]
fn markers_survive_serialisation() {
    let m = run(programme(), &only(MarkerKind::Blank));
    let json = serde_json::to_string(&m).unwrap();
    assert_eq!(serde_json::from_str::<Vec<Marker>>(&json).unwrap(), m);
}

#[test]
fn a_batch_runs_on_the_job_queue() {
    use sharpcut_engine::jobs::{JobKind, Queue, QueueMsg, TaskReport};
    use sharpcut_engine::messages::MessageKey;
    use sharpcut_engine::tools::detect::job;

    let silent = scratch().join("silent-video.mkv");
    ffmpeg(&["-filter_complex", &moving(2.0), "-c:v", "mpeg4"], &silent);
    let (tx, rx) = channel::<QueueMsg>();
    let mut queue = Queue::new(std::sync::Arc::new(move |m| {
        let _ = tx.send(m);
    }));
    let options = DetectOptions::default();
    for path in [programme(), &silent, Path::new("/nonexistent.mkv")] {
        let spec = job(path.to_path_buf(), options.clone());
        assert_eq!(spec.kind, JobKind::Detect);
        queue.push(spec);
    }
    let mut reports: Vec<TaskReport> = Vec::new();
    while reports.len() < 3 {
        let msg = rx.recv_timeout(Duration::from_secs(60)).unwrap();
        reports.extend(queue.on_msg(msg).and_then(|(_, r)| r));
    }
    let found = reports[0].detected.as_ref().unwrap();
    assert_eq!(found.path, programme());
    assert!(found.markers.iter().any(|m| m.kind == MarkerKind::Blank));
    assert!(reports[0].warnings.is_empty() && reports[0].outputs.is_empty());
    assert_eq!(
        reports[1].warnings,
        [MessageKey::DetectNoAudio {
            name: "silent-video.mkv".into()
        }]
    );
    assert!(reports[1].detected.is_some());
    assert!(reports[2].detected.is_none() && reports[2].error.is_some());

    let mut missing_track = only(MarkerKind::Quiet);
    missing_track.audio_track = Some(4);
    queue.push(job(programme().to_path_buf(), missing_track));
    let report = loop {
        let msg = rx.recv_timeout(Duration::from_secs(60)).unwrap();
        if let Some((_, Some(report))) = queue.on_msg(msg) {
            break report;
        }
    };
    assert_eq!(
        report.error,
        Some(MessageKey::DetectNoAudio {
            name: "programme.mkv".into()
        })
    );
}
