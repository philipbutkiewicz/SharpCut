use std::path::Path;
use std::process::Command;

use sharpcut_media::export::cutplan::plan_video_cut;
use sharpcut_media::export::index::{StreamIndex, scan_packets};
use sharpcut_media::export::split::{SplitError, split_points};
use sharpcut_media::export::{CutMode, SnapMode, VideoMethod};
use sharpcut_media::{Rational, Timestamp, probe};
use sharpcut_testmedia::{Cont, Kind, ffmpeg_bin, generate, x264_or_skip};

fn split(path: &Path, length_s: u32) -> Result<Vec<Timestamp>, SplitError> {
    let info = probe(path).unwrap();
    let index = scan_packets(path, &|| false).unwrap();
    let video = info.video.unwrap().index;
    let v: &StreamIndex = index.streams.iter().find(|s| s.stream == video).unwrap();
    let duration = info.duration.unwrap();
    let points = split_points(v, info.start, duration, length_s)?;
    for &p in &points {
        let cut = plan_video_cut(
            v,
            info.start,
            p,
            duration,
            CutMode::Keyframe,
            SnapMode::Before,
            false,
        );
        assert_eq!(cut.method, VideoMethod::Copy, "{}", path.display());
        assert_eq!(cut.actual_start, p, "{}", path.display());
    }
    Ok(points)
}

fn ffmpeg(args: &str, out: &Path) {
    let done = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-y"])
        .args(args.split_whitespace())
        .arg(out)
        .status()
        .unwrap();
    assert!(done.success(), "{args}");
}

#[test]
fn valid_files_are_not_refused() {
    let kinds = [
        Kind::ClosedGop,
        Kind::BFrames,
        Kind::OpenGopH264,
        Kind::OpenGopHevc,
        Kind::Vfr,
        Kind::Ntsc2997,
        Kind::AudioOffset,
    ];
    for kind in kinds {
        for cont in [Cont::Mp4, Cont::Mov, Cont::Mkv, Cont::Ts] {
            let points = split(&generate(kind, cont).path, 4);
            let points = points.unwrap_or_else(|e| panic!("{kind:?} {cont:?}: {e:?}"));
            assert_eq!(points.len(), 2, "{kind:?} {cont:?}");
        }
    }
}

#[test]
fn deep_b_frames_and_open_gops_are_not_refused() {
    if !x264_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    for ext in ["mp4", "mkv", "ts"] {
        for params in [
            "open-gop=1:bframes=8:b-pyramid=normal:b-adapt=0",
            "open-gop=0:bframes=16:b-pyramid=strict:b-adapt=0",
        ] {
            let path = dir.path().join(format!("a.{ext}"));
            ffmpeg(
                &format!(
                    "-f lavfi -i testsrc2=size=160x120:rate=24000/1001:duration=12 -c:v libx264 \
                     -pix_fmt yuv420p -x264-params keyint=24:min-keyint=24:scenecut=0:{params}"
                ),
                &path,
            );
            let points = split(&path, 4).unwrap_or_else(|e| panic!("{ext} {params}: {e:?}"));
            assert_eq!(points.len(), 2, "{ext} {params}");
        }
    }
}

#[test]
fn older_containers_are_not_refused() {
    let dir = tempfile::tempdir().unwrap();
    for (name, codec) in [
        ("a.avi", "mpeg4"),
        ("a.mpg", "mpeg2video -bf 2 -b:v 2M"),
        ("a.m2ts", "mpeg2video -bf 2 -b:v 2M"),
        ("a.flv", "flv1"),
        ("a.wmv", "wmv2"),
    ] {
        let path = dir.path().join(name);
        ffmpeg(
            &format!(
                "-f lavfi -i testsrc2=size=160x120:rate=25:duration=12 \
                 -f lavfi -i sine=duration=12 -g 25 -c:v {codec}"
            ),
            &path,
        );
        let points = split(&path, 4).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert_eq!(points.len(), 2, "{name}");
    }
}

#[test]
fn a_clock_that_starts_over_is_refused() {
    let one = std::fs::read(generate(Kind::ClosedGop, Cont::Ts).path).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("twice.ts");
    std::fs::write(&path, [one.clone(), one].concat()).unwrap();
    let info = probe(&path).unwrap();
    let index = scan_packets(&path, &|| false).unwrap();
    let duration = Timestamp::new(24, Rational::new(1, 1));
    let points = split_points(&index.streams[0], info.start, duration, 6);
    assert_eq!(points, Err(SplitError::JumpsBack));
}
