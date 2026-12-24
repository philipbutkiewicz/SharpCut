//! MPEG-2 and AC-3 in a program stream, within DVD-Video limits.

use std::path::{Path, PathBuf};
use std::process::Command;

use sharpcut_media::Rational;
use sharpcut_media::export::Container;
use sharpcut_media::transcode::*;
use sharpcut_testmedia::{ffmpeg_bin, ffprobe_bin};

fn source(dir: &Path, size: &str) -> PathBuf {
    let out = dir.join(format!("{size}.mkv"));
    let args = format!(
        "-hide_banner -loglevel error -y -f lavfi -i color=c=white:s={size}:r=30000/1001:d=3 \
         -f lavfi -i sine=r=44100:d=3 -c:v mpeg4 -q:v 3 -c:a pcm_s16le"
    );
    let status = Command::new(ffmpeg_bin())
        .args(args.split_whitespace())
        .arg(&out)
        .status()
        .expect("run ffmpeg");
    assert!(status.success());
    out
}

fn dvd(input: &Path, height: u32, display: (u32, u32), fps: Rational) -> PathBuf {
    let output = input.with_extension("mpg");
    let job = TranscodeJob {
        inputs: vec![InputSpec {
            path: input.into(),
            range: None,
        }],
        output: output.clone(),
        container: Container::MpegPs,
        video: VideoTarget {
            encoder: "mpeg2video".into(),
            size: Some((720, height)),
            display: Some(display),
            fps: Some(fps),
            scaler: Scaler::Bicubic,
            speed: Speed::Medium,
            rate: RateControl::Bitrate {
                kbps: 6000,
                two_pass: false,
            },
            hdr: HdrMode::Keep,
            deinterlace: false,
            filters: Default::default(),
            auto_deinterlace: false,
            stretch: false,
        },
        audio: AudioTarget::Encode {
            codec: AudioCodec::Ac3,
            kbps: 448,
            channels: None,
            sample_rate: Some(48000),
        },
        subtitles: true,
        chapters: Vec::new(),
        threads: 4,
        tracks: None,
        extras: None,
        planned: None,
    };
    transcode(&job, &|_| {}, &|| false).expect("transcode");
    output
}

fn probe(path: &Path, args: &str) -> String {
    let out = Command::new(ffprobe_bin())
        .args(["-v", "error", "-of", "default=nw=1"])
        .args(args.split_whitespace())
        .arg(path)
        .output()
        .expect("run ffprobe");
    String::from_utf8(out.stdout).unwrap()
}

/// The first picture's grey values.
fn luma(path: &Path) -> Vec<u8> {
    Command::new(ffmpeg_bin())
        .args(["-loglevel", "error", "-i"])
        .arg(path)
        .args(["-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "gray", "-"])
        .output()
        .expect("run ffmpeg")
        .stdout
}

fn check(out: &Path, lines: &[&str], gop: usize) {
    let video = probe(
        out,
        "-select_streams v:0 -show_entries \
         stream=codec_name,profile,level,width,height,sample_aspect_ratio,display_aspect_ratio,r_frame_rate,pix_fmt",
    );
    for line in lines {
        assert!(video.contains(line), "{line} not in {video}");
    }
    assert!(video.contains("codec_name=mpeg2video"), "{video}");
    assert!(video.contains("profile=Main"), "{video}");
    assert!(video.contains("level=8"), "{video}");
    assert!(video.contains("pix_fmt=yuv420p"), "{video}");
    let audio = probe(
        out,
        "-select_streams a:0 -show_entries stream=codec_name,sample_rate,bit_rate",
    );
    assert!(audio.contains("codec_name=ac3"), "{audio}");
    assert!(audio.contains("sample_rate=48000"), "{audio}");
    assert!(audio.contains("bit_rate=448000"), "{audio}");
    assert!(probe(out, "-show_entries format=format_name").contains("format_name=mpeg"));
    let types = probe(out, "-select_streams v:0 -show_entries frame=pict_type");
    let types: Vec<&str> = types
        .lines()
        .filter(|l| l.starts_with("pict_type"))
        .collect();
    assert!(types.len() > 60, "{}", types.len());
    let longest = types
        .split(|t| t.ends_with('I'))
        .map(|g| g.len() + 1)
        .max()
        .unwrap();
    assert!(longest <= gop, "GOP of {longest}");
    let bytes = std::fs::read(out).unwrap();
    // DVD sectors, each starting with a pack header.
    assert_eq!(bytes.len() % 2048, 0);
    assert!(bytes.chunks(2048).all(|s| s.starts_with(&[0, 0, 1, 0xba])));
}

#[test]
fn ntsc_widescreen_dvd() {
    let dir = tempfile::tempdir().unwrap();
    let out = dvd(
        &source(dir.path(), "1920x1080"),
        480,
        (16, 9),
        Rational::new(30000, 1001),
    );
    check(
        &out,
        &[
            "width=720",
            "height=480",
            "sample_aspect_ratio=32:27",
            "display_aspect_ratio=16:9",
            "r_frame_rate=30000/1001",
        ],
        18,
    );
    let y = luma(&out);
    assert!(y[240 * 720 + 4] > 200, "full frame");
}

#[test]
fn pal_full_screen_dvd_letterboxes_a_wide_picture() {
    let dir = tempfile::tempdir().unwrap();
    let out = dvd(
        &source(dir.path(), "1280x720"),
        576,
        (4, 3),
        Rational::new(25, 1),
    );
    check(
        &out,
        &[
            "height=576",
            "sample_aspect_ratio=16:15",
            "display_aspect_ratio=4:3",
            "r_frame_rate=25/1",
        ],
        15,
    );
    let y = luma(&out);
    assert!(y[10 * 720 + 360] < 40, "bar above");
    assert!(y[288 * 720 + 360] > 200, "picture");
}

#[test]
fn a_narrow_picture_is_pillarboxed_not_stretched() {
    let dir = tempfile::tempdir().unwrap();
    let out = dvd(
        &source(dir.path(), "640x480"),
        480,
        (16, 9),
        Rational::new(30000, 1001),
    );
    let y = luma(&out);
    assert!(y[240 * 720 + 10] < 40, "bar at the side");
    assert!(y[240 * 720 + 360] > 200, "picture");
}
