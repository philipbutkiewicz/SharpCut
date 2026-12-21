use std::process::Command;

use sharpcut_testmedia::{Cont, Kind, generate};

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
