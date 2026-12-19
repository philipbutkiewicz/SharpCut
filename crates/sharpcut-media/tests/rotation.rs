mod support;

use std::process::Command;

use sharpcut_media::thumb::{ThumbDecoder, decode_jpeg};
use sharpcut_media::{Demuxer, StreamKind, probe};
use support::ffmpeg;

#[test]
fn a_display_rotation_is_reported_and_turns_thumbnails() {
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        let status = Command::new(ffmpeg())
            .args(["-hide_banner", "-loglevel", "error", "-y"])
            .args(args)
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success());
    };
    // White on the left, black on the right.
    run(&[
        "-f",
        "lavfi",
        "-i",
        "color=black:s=160x90:d=1,drawbox=w=80:h=90:color=white:t=fill",
        "-pix_fmt",
        "yuv420p",
        "flat.mp4",
    ]);
    // ffmpeg counts counterclockwise: the first is a clockwise 270.
    for (ffmpeg_angle, rotation, white) in [
        ("90", 270, (45, 140)),
        ("-90", 90, (45, 20)),
        ("180", 180, (120, 45)),
    ] {
        run(&[
            "-display_rotation",
            ffmpeg_angle,
            "-i",
            "flat.mp4",
            "-c",
            "copy",
            "turned.mp4",
        ]);
        let path = dir.path().join("turned.mp4");
        assert_eq!(probe(&path).unwrap().video.unwrap().rotation, rotation);
        let mut demuxer = Demuxer::open(&path, Some(usize::MAX)).unwrap();
        let packet = loop {
            let p = demuxer.read().unwrap().unwrap();
            if p.kind == StreamKind::Video {
                break p;
            }
        };
        let mut thumbs = ThumbDecoder::new(demuxer.video_parameters(), 90).unwrap();
        let (w, h, rgba) = decode_jpeg(&thumbs.jpeg(packet).unwrap()).unwrap();
        assert_eq!(w > h, rotation == 180, "{w}x{h} at {rotation}");
        let luma = |x: u32, y: u32| rgba[(y * w + x) as usize * 4];
        // `white` and its mirror through the centre.
        let (x, y) = (
            white.0 * w / if w > h { 160 } else { 90 },
            white.1 * h / if w > h { 90 } else { 160 },
        );
        assert!(luma(x, y) > 200, "{rotation}: white is elsewhere");
        assert!(
            luma(w - 1 - x, h - 1 - y) < 60,
            "{rotation}: black is elsewhere"
        );
    }
}
