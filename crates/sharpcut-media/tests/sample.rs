use std::path::Path;
use std::process::Command;

use sharpcut_media::{picture_at, sample_pictures};
use sharpcut_testmedia::ffmpeg_bin;

fn make(path: &Path, args: &[&str]) {
    let status = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-y"])
        .args(args)
        .arg(path)
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn one_picture_per_interval_at_the_asked_size() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.mkv");
    let source = "testsrc=s=128x64:r=10:d=3";
    make(&file, &["-f", "lavfi", "-i", source, "-c:v", "mpeg4"]);
    let mut seen = Vec::new();
    sample_pictures(&file, 1000, &|w, h| (w / 2, h / 2), &|| false, &mut |p| {
        assert_eq!((p.width, p.height), (64, 32));
        assert_eq!(p.rgb.len(), 64 * 32 * 3);
        seen.push((p.time_ms, p.duration_ms));
        true
    })
    .unwrap();
    let times: Vec<i64> = seen.iter().map(|s| s.0).collect();
    assert_eq!(times, [0, 1000, 2000]);
    assert!(
        seen.iter().all(|s| (2900..=3100).contains(&s.1)),
        "{seen:?}"
    );
}

#[test]
fn pictures_are_upright() {
    let dir = tempfile::tempdir().unwrap();
    let flat = dir.path().join("flat.mp4");
    let turned = dir.path().join("turned.mp4");
    // Red on the left, blue on the right.
    let source = "color=red:s=32x32:r=5:d=1[l];color=blue:s=32x32:r=5:d=1[r];[l][r]hstack";
    make(&flat, &["-f", "lavfi", "-i", source, "-c:v", "mpeg4"]);
    let flat = flat.to_str().unwrap();
    make(
        &turned,
        &["-display_rotation", "-90", "-i", flat, "-c", "copy"],
    );
    let mut checked = false;
    sample_pictures(&turned, 1000, &|w, h| (w, h), &|| false, &mut |p| {
        assert_eq!((p.width, p.height), (32, 64));
        let at = |y: usize| &p.rgb[(y * 32 + 16) * 3..][..3];
        // Turned clockwise: red on top.
        assert!(at(8)[0] > 180 && at(8)[2] < 80, "{:?}", at(8));
        assert!(at(56)[2] > 180 && at(56)[0] < 80, "{:?}", at(56));
        checked = true;
        false
    })
    .unwrap();
    assert!(checked);
}

#[test]
fn cancelling_stops_the_read() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.mkv");
    let source = "testsrc=s=32x32:r=10:d=2";
    make(&file, &["-f", "lavfi", "-i", source, "-c:v", "mpeg4"]);
    let result = sample_pictures(&file, 100, &|w, h| (w, h), &|| true, &mut |_| {
        panic!("sampled")
    });
    assert_eq!(result, Err(sharpcut_media::MediaError::Cancelled));
}

#[test]
fn one_picture_at_a_time() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.mkv");
    // Black for a second, then white.
    let source = "color=black:s=64x32:r=10:d=1[a];color=white:s=64x32:r=10:d=1[b];[a][b]concat";
    make(&file, &["-f", "lavfi", "-i", source, "-c:v", "mpeg4"]);
    for (at, white) in [(200, false), (1500, true)] {
        let p = picture_at(&file, at).unwrap();
        assert_eq!((p.width, p.height, p.rgb.len()), (64, 32, 64 * 32 * 3));
        assert_eq!(p.rgb[0] > 128, white, "at {at}");
        assert!((p.time_ms - at).abs() <= 100, "{}", p.time_ms);
    }
}
