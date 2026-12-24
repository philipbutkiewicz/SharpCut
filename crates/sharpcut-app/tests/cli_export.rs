use std::process::Command;

use sharpcut_testmedia::{Cont, EVEN_CUT, Kind, cropped_clip, ffmpeg_bin, generate, spatial_clip};

/// Runs the real program, the way a script would.
#[test]
fn export_writes_the_segments_of_a_project_file() {
    let media = generate(Kind::ClosedGop, Cont::Mp4);
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out");
    let video = dir.path().join("v.mp4");
    std::fs::copy(&media.path, &video).unwrap();
    let meta = std::fs::metadata(&video).unwrap();
    let size = meta.len();
    let modified = meta.modified().unwrap();
    let mtime = modified
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let project = dir.path().join("p.sharpcut");
    std::fs::write(
        &project,
        format!(
            r#"(format_version: 1, clips: [(id: 0, path: "v.mp4", size: {size}, mtime_unix_ms: {mtime}, duration: None)],
            segments: [(clip: 0, start: (1, (1, 1)), end: At((3, (1, 1))), name: "", color: (1, 2, 3))])"#
        ),
    )
    .unwrap();
    let run = |args: &[&std::ffi::OsStr]| {
        Command::new(env!("CARGO_BIN_EXE_sharpcut-app"))
            .args(args)
            .env("SHARPCUT_CONFIG_DIR", dir.path().join("cfg"))
            .env("SHARPCUT_DATA_DIR", dir.path().join("data"))
            .output()
            .unwrap()
    };
    let done = run(&["--export".as_ref(), project.as_ref(), out.as_ref()]);
    let text =
        String::from_utf8_lossy(&done.stdout).into_owned() + &String::from_utf8_lossy(&done.stderr);
    assert!(done.status.success(), "{text}");
    assert!(text.contains("EXPORT_RESULT ok=1 failed=0"), "{text}");
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 1, "{text}");
    assert!(video.exists());

    let merged = dir.path().join("merged");
    let flags = "--mode merge --reencode --height 240 --quality 40 --audio none --after list --out";
    let mut line: Vec<&std::ffi::OsStr> = vec!["--export".as_ref(), project.as_ref()];
    line.extend(flags.split(' ').map(std::ffi::OsStr::new));
    line.push(merged.as_ref());
    let done = run(&line);
    let text =
        String::from_utf8_lossy(&done.stdout).into_owned() + &String::from_utf8_lossy(&done.stderr);
    assert!(done.status.success(), "{text}");
    assert!(text.contains("delete list"), "{text}");
    assert!(video.exists());

    let mistake = run(&[
        "--export".as_ref(),
        project.as_ref(),
        "--cut".as_ref(),
        "no".as_ref(),
    ]);
    assert_eq!(mistake.status.code(), Some(2));

    let missing = run(&["--export".as_ref(), dir.path().join("no.sharpcut").as_ref()]);
    assert_eq!(missing.status.code(), Some(1));
}

#[test]
fn export_says_that_a_cut_off_video_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let whole = dir.path().join("whole.mp4");
    let made = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-f", "lavfi", "-i"])
        .args(["testsrc2=size=160x90:rate=25:duration=10", "-c:v"])
        .args(["libx264", "-g", "25", "-pix_fmt", "yuv420p"])
        .args(["-movflags", "+faststart"])
        .arg(&whole)
        .status();
    assert!(made.unwrap().success());
    let bytes = std::fs::read(&whole).unwrap();
    let video = dir.path().join("v.mp4");
    for (kept, cut_off) in [(100, false), (88, true)] {
        std::fs::write(&video, &bytes[..bytes.len() * kept / 100]).unwrap();
        let meta = std::fs::metadata(&video).unwrap();
        let size = meta.len();
        let modified = meta.modified().unwrap();
        let mtime = modified
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let project = dir.path().join("p.sharpcut");
        std::fs::write(
            &project,
            format!(
                r#"(format_version: 1, clips: [(id: 0, path: "v.mp4", size: {size}, mtime_unix_ms: {mtime}, duration: None)],
                segments: [(clip: 0, start: (1, (1, 1)), end: At((10, (1, 1))), name: "", color: (1, 2, 3))])"#
            ),
        )
        .unwrap();
        let done = Command::new(env!("CARGO_BIN_EXE_sharpcut-app"))
            .arg("--export")
            .arg(&project)
            .arg(dir.path().join(format!("out{kept}")))
            .args(["--after", "list"])
            .env("SHARPCUT_CONFIG_DIR", dir.path().join("cfg"))
            .env("SHARPCUT_DATA_DIR", dir.path().join("data"))
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&done.stderr);
        let out = String::from_utf8_lossy(&done.stdout);
        assert!(done.status.success(), "{out}{err}");
        assert_eq!(err.contains("cut short"), cut_off, "{kept}: {err}");
        assert_eq!(out.contains("(Damaged)"), cut_off, "{kept}: {out}");
        assert_eq!(out.contains("delete list"), !cut_off, "{kept}: {out}");
    }
}

#[test]
fn export_warns_once_about_a_crop_and_a_rotation_that_are_lost() {
    let dir = tempfile::tempdir().unwrap();
    let codec = ["-c:v", "libx264", "-pix_fmt", "yuv420p"];
    let upright = cropped_clip(&dir.path().join("u.mp4"), (320, 240), EVEN_CUT, &codec);
    let video = dir.path().join("v.mp4");
    let turned = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-display_rotation", "90", "-i"])
        .arg(&upright)
        .args(["-c", "copy"])
        .arg(&video)
        .status()
        .unwrap();
    assert!(turned.success());
    let meta = std::fs::metadata(&video).unwrap();
    let size = meta.len();
    let mtime = meta
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let project = dir.path().join("p.sharpcut");
    // Two segments: one line for the run, not one for each file.
    std::fs::write(
        &project,
        format!(
            r#"(format_version: 1, clips: [(id: 0, path: "v.mp4", size: {size}, mtime_unix_ms: {mtime}, duration: None)],
            segments: [(clip: 0, start: (0, (1, 1)), end: At((1, (1, 1))), name: "", color: (1, 2, 3)),
                (clip: 0, start: (1, (1, 1)), end: At((2, (1, 1))), name: "", color: (1, 2, 3))])"#
        ),
    )
    .unwrap();
    let warnings = |flags: &str, container: &str| {
        let done = Command::new(env!("CARGO_BIN_EXE_sharpcut-app"))
            .arg("--export")
            .arg(&project)
            .args(flags.split(' '))
            .arg("--out")
            .arg(dir.path().join("out"))
            .env("SHARPCUT_CONFIG_DIR", dir.path().join("cfg"))
            .env("SHARPCUT_DATA_DIR", dir.path().join("data"))
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&done.stderr).into_owned();
        assert_eq!(done.status.success(), !flags.contains("exact"), "{text}");
        let crop = format!("Cropped edges will show in {container}");
        let rotation = format!("{container} cannot keep the rotation");
        [crop, rotation].map(|w| text.matches(&w).count())
    };
    assert_eq!(warnings("--container ts", "MPEG-TS"), [1, 1]);
    assert_eq!(warnings("--container m2ts", "M2TS"), [1, 1]);
    assert_eq!(warnings("--container avi", "AVI"), [1, 1]);
    assert_eq!(warnings("--container mp4", "MP4"), [0, 0]);
    let reencoded = "--container ts --reencode --audio none";
    assert_eq!(warnings(reencoded, "MPEG-TS"), [0, 0]);
    // Refused for want of --boundary: nothing is written, so nothing shows.
    assert_eq!(warnings("--container ts --cut exact", "MPEG-TS"), [0, 0]);
}

#[test]
fn export_says_that_a_reencode_loses_the_second_view() {
    let dir = tempfile::tempdir().unwrap();
    let video = spatial_clip(dir.path());
    let meta = std::fs::metadata(&video).unwrap();
    let size = meta.len();
    let mtime = meta
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let project = dir.path().join("p.sharpcut");
    std::fs::write(
        &project,
        format!(
            r#"(format_version: 1, clips: [(id: 0, path: "spatial.mov", size: {size}, mtime_unix_ms: {mtime}, duration: None)],
            segments: [(clip: 0, start: (0, (1, 1)), end: At((1, (1, 5))), name: "", color: (1, 2, 3))])"#
        ),
    )
    .unwrap();
    for (flags, lost) in [("--reencode", true), ("--container mkv", false)] {
        let done = Command::new(env!("CARGO_BIN_EXE_sharpcut-app"))
            .arg("--export")
            .arg(&project)
            .args(flags.split(' '))
            .arg("--out")
            .arg(dir.path().join("out"))
            .env("SHARPCUT_CONFIG_DIR", dir.path().join("cfg"))
            .env("SHARPCUT_DATA_DIR", dir.path().join("data"))
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&done.stderr);
        assert!(done.status.success(), "{text}");
        let said = text.contains("spatial.mov: the second view or transparency will be lost");
        assert_eq!(said, lost, "{flags}: {text}");
    }
}
