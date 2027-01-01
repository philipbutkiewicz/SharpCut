#[path = "support/compare.rs"]
mod compare;
mod export_rig;
mod support;

use std::path::{Path, PathBuf};
use std::process::Command;

use compare::{assert_once, audio, frames, output, uses};
use export_rig::*;
use sharpcut_engine::export::types::*;
use sharpcut_engine::session::{SessionEvent, TestHooks, UiCommand};
use sharpcut_media::export::{Container, CutMode, SnapMode};
use sharpcut_testmedia::{Cont, Kind, ffmpeg_bin, x264_or_skip, x265_or_skip};

const FRAMES: u32 = 1800;
const SNAPS: [SnapMode; 3] = [SnapMode::Before, SnapMode::Nearest, SnapMode::After];
const X264: [&str; 6] = [
    "-c:v",
    "libx264",
    "-preset",
    "ultrafast",
    "-x264-params",
    "keyint=120:min-keyint=120:scenecut=0:open-gop=0:bframes=2",
];
const X265: [&str; 6] = [
    "-c:v",
    "libx265",
    "-preset",
    "ultrafast",
    "-x265-params",
    "keyint=120:min-keyint=120:scenecut=0:open-gop=1:bframes=3:log-level=error",
];

/// 60 s at 30 fps, a keyframe every 4 s, no two pictures or audio packets alike.
fn source(ext: &str, codec: &[&str]) -> Rig {
    let rig = source_of_input(ext, "testsrc2=size=320x180:rate=30:duration=60", codec);
    assert_eq!(rig.sources[0].len(), FRAMES);
    rig
}

fn source_of_input(ext: &str, video: &str, codec: &[&str]) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("clip.{ext}"));
    output(
        Command::new(ffmpeg_bin())
            .args(["-hide_banner", "-loglevel", "error", "-f", "lavfi"])
            .args(["-i", video])
            .args(["-f", "lavfi", "-i"])
            .arg("aevalsrc=0.5*sin(2*PI*(200+50*t)*t):s=48000:d=60")
            .args(["-shortest", "-fps_mode", "passthrough"])
            .args(codec)
            .args(["-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "96k"])
            .arg(&path),
    );
    Rig::open(dir, vec![path])
}

fn export(rig: &Rig, mode: ExportMode, snap: SnapMode, container: Container) -> Vec<PathBuf> {
    let mut req = request(mode, CutMode::Keyframe, container);
    req.snap = snap;
    let (_, report) = rig.run(&req);
    report.outputs.into_iter().map(|o| o.path).collect()
}

fn separate(rig: &Rig, snap: SnapMode) -> Vec<PathBuf> {
    export(rig, ExportMode::Separate, snap, Container::Mp4)
}

fn counts(files: &[PathBuf]) -> Vec<usize> {
    files.iter().map(|f| frames(f).len()).collect()
}

fn assert_partition(rig: &Rig, files: &[PathBuf], what: &str) {
    assert_partition_from(rig, 0, files, what);
}

/// Without the first `skip` audio packets.
fn assert_partition_from(rig: &Rig, skip: usize, files: &[PathBuf], what: &str) {
    let source = &rig.sources[0].path;
    let each = |read: fn(&Path) -> Vec<String>| files.iter().map(|f| read(f)).collect::<Vec<_>>();
    assert_once(
        &audio(source)[skip..],
        &each(audio),
        &format!("{what}, audio"),
    );
    assert_once(&frames(source), &each(frames), &format!("{what}, video"));
}

fn cut_at_21_s(snap: SnapMode, want: [usize; 2]) {
    if !x264_or_skip() {
        return;
    }
    let mut rig = source("mp4", &X264);
    rig.mark(0, 0, 630);
    rig.mark(0, 630, FRAMES);
    let files = separate(&rig, snap);
    assert_eq!(counts(&files), want);
    assert_partition(&rig, &files, "21 s");
}

#[test]
fn before_ends_at_the_shared_keyframe() {
    cut_at_21_s(SnapMode::Before, [600, 1200]);
}

#[test]
fn after_runs_on_to_the_shared_keyframe() {
    cut_at_21_s(SnapMode::After, [720, 1080]);
}

#[test]
fn nearest_shares_a_keyframe() {
    cut_at_21_s(SnapMode::Nearest, [600, 1200]);
}

#[test]
fn what_an_earlier_request_read_is_not_enough_for_a_shared_keyframe() {
    if !x264_or_skip() {
        return;
    }
    let exact = |_: &Rig| request(ExportMode::Separate, CutMode::Exact, Container::Mp4);
    let alone = |rig: &Rig| ExportRequest {
        segments: Some(vec![rig.segments[0].id]),
        ..request(ExportMode::Separate, CutMode::Keyframe, Container::Mp4)
    };
    for earlier in [&exact as &dyn Fn(&Rig) -> ExportRequest, &alone] {
        let mut rig = source("mp4", &X264);
        rig.mark(0, 0, 630);
        rig.mark(0, 630, FRAMES);
        rig.plan(&earlier(&rig));
        let files = separate(&rig, SnapMode::Before);
        assert_eq!(counts(&files), [600, 1200]);
        assert_partition(&rig, &files, "planned before");
    }
}

#[test]
fn on_a_keyframe_no_audio_packet_twice() {
    if !x264_or_skip() {
        return;
    }
    let mut rig = source("mp4", &X264);
    rig.mark(0, 0, 600);
    rig.mark(0, 600, FRAMES);
    for snap in SNAPS {
        let files = separate(&rig, snap);
        assert_eq!(counts(&files), [600, 1200], "{snap:?}");
        assert_partition(&rig, &files, &format!("{snap:?}"));
    }
}

#[test]
fn merged_touching_segments_play_once() {
    if !x264_or_skip() {
        return;
    }
    let mut rig = source("mp4", &X264);
    rig.mark(0, 0, 630);
    rig.mark(0, 630, FRAMES);
    let source = rig.sources[0].path.clone();
    for snap in SNAPS {
        let files = export(&rig, ExportMode::Merge, snap, Container::Mp4);
        assert_eq!(counts(&files), [1800], "{snap:?}");
        assert!(frames(&files[0]) == frames(&source), "{snap:?}");
        assert!(audio(&files[0]) == audio(&source), "{snap:?}");
    }
}

#[test]
fn open_gop_loses_nothing() {
    if !x265_or_skip() {
        return;
    }
    let mut rig = source("mp4", &X265);
    rig.mark(0, 0, 630);
    rig.mark(0, 630, FRAMES);
    let all = frames(&rig.sources[0].path);
    for snap in SNAPS {
        let files = separate(&rig, snap);
        let parts: Vec<_> = files.iter().map(|f| frames(f)).collect();
        let uses = uses(&all, &parts);
        let lost: Vec<usize> = (0..uses.len()).filter(|&i| uses[i] == 0).collect();
        assert!(lost.is_empty(), "{snap:?}: lost {lost:?}");
        let twice = uses.iter().filter(|&&n| n > 1).count();
        assert!(twice <= 1, "{snap:?}: {twice} pictures repeated");
    }
}

#[test]
fn a_segment_between_two_keyframes_exports_as_before() {
    if !x264_or_skip() {
        return;
    }
    let mut rig = source("mp4", &X264);
    rig.mark(0, 615, 630);
    rig.mark(0, 630, FRAMES);
    let files = separate(&rig, SnapMode::Before);
    assert_eq!(counts(&files), [30, 1200]);
    let all = frames(&rig.sources[0].path);
    assert!(frames(&files[0]) == all[600..630]);
    assert!(frames(&files[1]) == all[600..]);
}

#[test]
fn a_middle_segment_without_a_keyframe_leaves_its_neighbours_whole() {
    if !x264_or_skip() {
        return;
    }
    let mut rig = source("mp4", &X264);
    rig.mark(0, 0, 615);
    rig.mark(0, 615, 630);
    rig.mark(0, 630, FRAMES);
    let files = separate(&rig, SnapMode::Before);
    assert_eq!(counts(&files), [600, 30, 1200]);
    let all = frames(&rig.sources[0].path);
    assert!(frames(&files[1]) == all[600..630]);
    assert!([frames(&files[0]), frames(&files[2])].concat() == all);
    let sound = [audio(&files[0]), audio(&files[2])];
    let uses = uses(&audio(&rig.sources[0].path), &sound);
    assert!(uses.iter().all(|&n| n > 0), "{uses:?}");
    // The packet across the keyframe: the last segment joins nothing.
    assert_eq!(uses.iter().filter(|&&n| n > 1).count(), 1);
}

#[test]
fn merged_segments_of_a_source_that_starts_late_play_once() {
    if !x264_or_skip() {
        return;
    }
    for (ext, container) in [("mkv", Container::Mkv), ("ts", Container::MpegTs)] {
        let plain = source(ext, &X264);
        let dir = tempfile::tempdir().unwrap();
        let late = dir.path().join(format!("late.{ext}"));
        output(
            Command::new(ffmpeg_bin())
                .args(["-hide_banner", "-loglevel", "error", "-i"])
                .arg(&plain.sources[0].path)
                .args(["-c", "copy", "-output_ts_offset", "7.013"])
                .arg(&late),
        );
        assert!(sharpcut_media::probe(&late).unwrap().start.to_seconds() > 6.9);
        let mut rig = Rig::open(dir, vec![late]);
        rig.mark(0, 0, 630);
        rig.mark(0, 630, FRAMES);
        let source = rig.sources[0].path.clone();
        for snap in SNAPS {
            let files = export(&rig, ExportMode::Merge, snap, container);
            assert!(frames(&files[0]) == frames(&source), "{ext}, {snap:?}");
            // The first packet ends where the first picture, and so the segment, starts.
            assert!(audio(&files[0]) == audio(&source)[1..], "{ext}, {snap:?}");
        }
    }
}

#[test]
fn segments_that_do_not_touch_are_unchanged() {
    if !x264_or_skip() {
        return;
    }
    let mut rig = source("mp4", &X264);
    rig.mark(0, 0, 630);
    rig.mark(0, 660, FRAMES);
    for (snap, want) in SNAPS
        .into_iter()
        .zip([[630, 1200], [630, 1200], [630, 1080]])
    {
        assert_eq!(counts(&separate(&rig, snap)), want, "{snap:?}");
    }
}

#[test]
fn other_containers_split_as_exactly() {
    if !x264_or_skip() {
        return;
    }
    for (ext, container, skip) in [
        ("mkv", Container::Mkv, 0),
        // Its first packet ends where the first picture, and so the segment, starts.
        ("ts", Container::MpegTs, 1),
        ("mov", Container::Mov, 0),
    ] {
        let mut rig = source(ext, &X264);
        rig.mark(0, 0, 630);
        rig.mark(0, 630, 1100);
        rig.mark(0, 1100, FRAMES);
        for snap in SNAPS {
            let files = export(&rig, ExportMode::Separate, snap, container);
            assert_partition_from(&rig, skip, &files, &format!("{ext}, {snap:?}"));
        }
    }
}

#[test]
fn merged_segments_keep_the_sound_of_a_gap_in_the_picture() {
    if !x264_or_skip() {
        return;
    }
    // No pictures for 0.67 s before the shared keyframe.
    let mut rig = source_of_input(
        "mp4",
        "testsrc2=size=320x180:rate=30:duration=20,select='not(between(n,220,239))'",
        &[&X264[..], &["-force_key_frames", "0,4,8,12,16"]].concat(),
    );
    rig.mark(0, 0, 230);
    rig.mark(0, 230, 580);
    let files = export(&rig, ExportMode::Merge, SnapMode::Before, Container::Mp4);
    assert_partition(&rig, &files, "gap");
}

#[test]
fn the_plan_keeps_the_end_that_was_asked_for() {
    let mut rig = Rig::new(Kind::ClosedGop, Cont::Mp4);
    rig.mark(0, 0, 100);
    rig.mark(0, 100, 200);
    let plan = rig.plan(&request(
        ExportMode::Separate,
        CutMode::Keyframe,
        Container::Mp4,
    ));
    let (a, b) = (&plan.outputs[0].parts[0], &plan.outputs[1].parts[0]);
    assert_eq!(a.requested_end, b.requested_start);
    assert_eq!(a.end, b.actual_start);
    assert!(a.end < a.requested_end);
    assert_eq!((a.joins_before, b.joins_before), (false, true));
}

/// Split Every with 21 s parts: the cuts move to the keyframes at 24 s and 44 s.
fn split_every(rig: &mut Rig) {
    rig.session.set_test_hooks(TestHooks {
        split_seconds: Some(21),
        ..TestHooks::default()
    });
    rig.session.send(UiCommand::SplitEvery { minutes: 1 });
    rig.segments = rig.until(|e| match e {
        SessionEvent::SegmentsChanged(s, _) => Some(s.clone()),
        SessionEvent::Rejected(k) => panic!("rejected: {k:?}"),
        _ => None,
    });
}

#[test]
fn exporting_them_loses_and_repeats_nothing() {
    if !x264_or_skip() {
        return;
    }
    // TS starts at 1.4 s, and its first audio packet ends where the first picture starts.
    for (ext, container, skip) in [("mp4", Container::Mp4, 0), ("ts", Container::MpegTs, 1)] {
        let mut rig = source(ext, &X264);
        split_every(&mut rig);
        assert_eq!(rig.segments.len(), 3, "{ext}");
        assert!(
            rig.segments
                .windows(2)
                .all(|w| w[0].end == Some(w[1].start))
        );
        for snap in SNAPS {
            let files = export(&rig, ExportMode::Separate, snap, container);
            assert_eq!(counts(&files), [720, 600, 480], "{ext}, {snap:?}");
            assert_partition_from(&rig, skip, &files, &format!("{ext}, {snap:?}"));
        }
    }
}
