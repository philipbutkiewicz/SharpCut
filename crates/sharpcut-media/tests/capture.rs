mod support;

use std::path::{Path, PathBuf};
use std::process::Command;

use sharpcut_media::{Capture, ImageFormat, Rational, Timestamp, capture_at};
use support::ffmpeg;

const SEC: Rational = Rational::new(1, 1);
const FRAME: Rational = Rational::new(1, 25);

fn make(dir: &Path, name: &str, args: &[&str]) -> PathBuf {
    let out = dir.join(name);
    let status = Command::new(ffmpeg())
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .arg(&out)
        .status()
        .unwrap();
    assert!(status.success(), "ffmpeg {args:?}");
    out
}

/// Red, green and blue for one second each at 25 fps; tagged BT.709.
fn colours(dir: &Path, extra: &[&str]) -> PathBuf {
    let mut args = vec![
        "-f",
        "lavfi",
        "-i",
        "color=c=0xC86432:s=64x48:r=25:d=1,format=rgb24",
        "-f",
        "lavfi",
        "-i",
        "color=c=0x32C864:s=64x48:r=25:d=1,format=rgb24",
        "-f",
        "lavfi",
        "-i",
        "color=c=0x3264C8:s=64x48:r=25:d=1,format=rgb24",
        "-filter_complex",
        "[0][1][2]concat=n=3,scale=out_color_matrix=bt709:out_range=tv,format=yuv420p",
        "-c:v",
        "libx264",
        "-colorspace",
        "bt709",
        "-color_primaries",
        "bt709",
        "-color_trc",
        "bt709",
        "-g",
        "10",
    ];
    args.extend(extra);
    make(dir, "colours.mp4", &args)
}

fn at(n: i64) -> Timestamp {
    Timestamp::new(n, FRAME)
}

fn middle(c: &Capture) -> [u8; 3] {
    let i = ((c.height / 2 * c.width + c.width / 2) * 3) as usize;
    [c.rgb[i], c.rgb[i + 1], c.rgb[i + 2]]
}

fn near(got: [u8; 3], want: [u8; 3], tol: i32) {
    for (g, w) in got.iter().zip(want) {
        assert!(
            (i32::from(*g) - i32::from(w)).abs() <= tol,
            "got {got:?}, want {want:?}"
        );
    }
}

#[test]
fn the_first_middle_and_last_frames_have_their_colours_at_full_size() {
    let dir = tempfile::tempdir().unwrap();
    let file = colours(dir.path(), &[]);
    for (frame, want) in [
        (0, [0xC8, 0x64, 0x32]),
        (24, [0xC8, 0x64, 0x32]),
        (25, [0x32, 0xC8, 0x64]),
        (37, [0x32, 0xC8, 0x64]),
        (50, [0x32, 0x64, 0xC8]),
        (74, [0x32, 0x64, 0xC8]),
    ] {
        let c = capture_at(&file, at(frame)).unwrap();
        assert_eq!(c.pts, at(frame));
        assert_eq!((c.width, c.height), (64, 48));
        assert!(!c.tone_mapped);
        near(middle(&c), want, 4);
    }
}

#[test]
fn times_count_from_the_start_of_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let shifted = make(
        dir.path(),
        "shifted.mkv",
        &[
            "-i",
            colours(dir.path(), &[]).to_str().unwrap(),
            "-c",
            "copy",
            "-output_ts_offset",
            "1.4",
        ],
    );
    let c = capture_at(&shifted, at(0)).unwrap();
    near(middle(&c), [0xC8, 0x64, 0x32], 4);
    let c = capture_at(&shifted, at(30)).unwrap();
    near(middle(&c), [0x32, 0xC8, 0x64], 4);
}

#[test]
fn a_time_past_the_end_gives_the_last_frame() {
    let dir = tempfile::tempdir().unwrap();
    let file = colours(dir.path(), &[]);
    let c = capture_at(&file, Timestamp::new(100, SEC)).unwrap();
    assert_eq!(c.pts, at(74));
    near(middle(&c), [0x32, 0x64, 0xC8], 4);
}

#[test]
fn pixel_aspect_and_rotation_give_the_shape_that_is_shown() {
    let dir = tempfile::tempdir().unwrap();
    let wide = make(
        dir.path(),
        "wide.mp4",
        &[
            "-f",
            "lavfi",
            "-i",
            "color=c=0xC86432:s=64x48:r=25:d=1",
            "-vf",
            "setsar=2/1,format=yuv420p",
            "-c:v",
            "libx264",
        ],
    );
    let c = capture_at(&wide, at(0)).unwrap();
    assert_eq!((c.width, c.height), (128, 48));
    let turned = make(
        dir.path(),
        "turned.mp4",
        &[
            "-display_rotation",
            "90",
            "-i",
            wide.to_str().unwrap(),
            "-c",
            "copy",
        ],
    );
    let c = capture_at(&turned, at(0)).unwrap();
    assert_eq!((c.width, c.height), (48, 128));
}

#[test]
fn rotation_turns_the_content_clockwise() {
    let dir = tempfile::tempdir().unwrap();
    let flat = make(
        dir.path(),
        "flat.mp4",
        &[
            "-f",
            "lavfi",
            "-i",
            "color=black:s=160x90:d=1,drawbox=w=80:h=90:color=white:t=fill",
            "-pix_fmt",
            "yuv420p",
        ],
    );
    let turned = make(
        dir.path(),
        "t.mp4",
        &[
            "-display_rotation",
            "-90",
            "-i",
            flat.to_str().unwrap(),
            "-c",
            "copy",
        ],
    );
    let c = capture_at(&turned, at(0)).unwrap();
    assert_eq!((c.width, c.height), (90, 160));
    let px = |x: u32, y: u32| c.rgb[((y * c.width + x) * 3) as usize];
    // Clockwise 90: the white left half ends up on top.
    assert!(px(45, 20) > 200);
    assert!(px(45, 140) < 60);
}

#[test]
fn png_and_jpeg_decode_back_to_the_picture() {
    let dir = tempfile::tempdir().unwrap();
    let file = colours(dir.path(), &[]);
    let c = capture_at(&file, at(30)).unwrap();
    let png = c.encode(ImageFormat::Png).unwrap();
    assert_eq!(&png[1..4], b"PNG");
    let png_path = dir.path().join("c.png");
    std::fs::write(&png_path, &png).unwrap();
    let raw = Command::new(ffmpeg())
        .args(["-v", "error", "-i"])
        .arg(&png_path)
        .args(["-f", "rawvideo", "-pix_fmt", "rgb24", "-"])
        .output()
        .unwrap()
        .stdout;
    assert_eq!(raw, c.rgb, "PNG is lossless");
    let jpeg = c.encode(ImageFormat::Jpeg).unwrap();
    assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
    let jpg_path = dir.path().join("c.jpg");
    std::fs::write(&jpg_path, &jpeg).unwrap();
    let raw = Command::new(ffmpeg())
        .args(["-v", "error", "-i"])
        .arg(&jpg_path)
        .args(["-f", "rawvideo", "-pix_fmt", "rgb24", "-"])
        .output()
        .unwrap()
        .stdout;
    let mid = ((c.height / 2 * c.width + c.width / 2) * 3) as usize;
    near([raw[mid], raw[mid + 1], raw[mid + 2]], middle(&c), 4);
}

#[test]
fn hdr_is_tone_mapped_to_sdr() {
    if !sharpcut_testmedia::x265_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    // PQ codes: 509 is 100 nits, 723 is 1000 nits.
    let file = make(
        dir.path(),
        "hdr.mp4",
        &[
            "-f",
            "lavfi",
            "-i",
            "color=black:s=64x48:r=25:d=2,format=yuv420p10le,geq=lum='if(lt(T,1),509,723)':cb=512:cr=512",
            "-c:v",
            "libx265",
            "-pix_fmt",
            "yuv420p10le",
            "-x265-params",
            "log-level=error:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:range=limited",
            "-tag:v",
            "hvc1",
        ],
    );
    let c = capture_at(&file, at(0)).unwrap();
    assert!(c.tone_mapped);
    // 100 nits is half of reference white: sRGB 187.
    near(middle(&c), [187, 187, 187], 4);
    let c = capture_at(&file, at(30)).unwrap();
    near(middle(&c), [255, 255, 255], 6);
}

/// Reordered pictures and timestamps that start at zero, as our own MPEG-TS files have: a seek
/// by time lands behind the only keyframe that will do.
#[test]
fn the_first_pictures_of_an_mpegts_file_are_found() {
    let d = tempfile::tempdir().unwrap();
    for group in ["12", "250"] {
        let args = [
            &[
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x180:rate=25",
                "-t",
                "2",
            ][..],
            &["-c:v", "mpeg2video", "-g", group, "-bf", "2"],
            &["-muxdelay", "0", "-muxpreload", "0"],
        ]
        .concat();
        let path = make(d.path(), &format!("{group}.ts"), &args);
        let start = sharpcut_media::probe(&path).unwrap().start;
        let start = start.rescale(Rational::new(1, 1000)).pts;
        assert!(start > 0, "no picture is reordered");
        for ms in [0, 40, 200, 1000, 1960] {
            let c = capture_at(&path, Timestamp::new(ms, Rational::new(1, 1000))).unwrap();
            let at = c.pts.rescale(Rational::new(1, 1000)).pts;
            assert_eq!(at, start + ms, "group of {group} at {ms} ms");
        }
    }
}
