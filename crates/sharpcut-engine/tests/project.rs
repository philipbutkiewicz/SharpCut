use std::io;
use std::path::PathBuf;

use sharpcut_engine::project::{
    EndSpec, FORMAT_VERSION, MediaRef, Project, ProjectError, RejectReason, SegmentData, ViewState,
};
use sharpcut_engine::{ClipId, ClipInfo, Editor, FrameIndex};
use sharpcut_media::{Rational, Timestamp};

const TB: Rational = Rational::new(1, 25);

fn ts(frame: i64) -> Timestamp {
    Timestamp::new(frame, TB)
}

fn secs(s: i64) -> Timestamp {
    ts(s * 25)
}

fn media(id: u64, path: &str, s: i64) -> MediaRef {
    MediaRef {
        id: ClipId(id),
        path: PathBuf::from(path),
        size: 1234 + id,
        mtime_unix_ms: 1_700_000_000_000 + id as i64,
        duration: Some(secs(s)),
    }
}

fn seg(clip: u64, start: Timestamp, end: EndSpec, name: &str) -> SegmentData {
    SegmentData {
        clip: ClipId(clip),
        start,
        end,
        name: name.to_string(),
        color: (10, 20, 30),
    }
}

fn sample() -> Project {
    Project {
        format_version: FORMAT_VERSION,
        clips: vec![
            media(1, "/動画/映画 一.mp4", 10),
            media(2, "/動画/映画 二.mkv", 6),
        ],
        segments: vec![
            seg(1, secs(0), EndSpec::At(secs(4)), "導入"),
            seg(1, secs(4), EndSpec::Open, "本編"),
            seg(2, secs(1), EndSpec::ToMediaEnd, "終わり"),
        ],
        audio_track: Some(1),
        view: ViewState {
            zoom: 2.5,
            scroll: 0.25,
        },
        markers: Vec::new(),
        detections: Vec::new(),
        working_folder: None,
    }
}

fn editor() -> Editor {
    let clip = |id: u64, s: i64| ClipInfo {
        id: ClipId(id),
        name: format!("c{id}"),
        duration: secs(s),
        frames: FrameIndex::new((0..s * 25).collect(), TB),
    };
    Editor::with_clips(vec![clip(1, 10), clip(2, 6)])
}

#[test]
fn round_trip_with_japanese_text() {
    let p = sample();
    let back = Project::from_ron(&p.to_ron().unwrap()).unwrap();
    assert_eq!(back, p);
    assert_eq!(back.clips[0].path, PathBuf::from("/動画/映画 一.mp4"));
    assert_eq!(back.segments[1].end, EndSpec::Open);
}

#[test]
fn ron_text_names_version() {
    assert!(sample().to_ron().unwrap().contains("format_version: 1"));
}

#[test]
fn future_version_is_refused() {
    let text = sample()
        .to_ron()
        .unwrap()
        .replace("format_version: 1", "format_version: 2");
    assert!(matches!(
        Project::from_ron(&text),
        Err(ProjectError::UnsupportedVersion { found: 2 })
    ));
}

#[test]
fn future_version_with_unknown_shape_is_still_unsupported() {
    let text = "(format_version: 7, brand_new: [1, 2])";
    assert!(matches!(
        Project::from_ron(text),
        Err(ProjectError::UnsupportedVersion { found: 7 })
    ));
}

#[test]
fn a_project_without_a_version_or_with_version_zero_is_unsupported() {
    let with = sample().to_ron().unwrap();
    for text in [
        with.replace("format_version: 1", "format_version: 0"),
        with.replace("format_version: 1,", ""),
    ] {
        assert_ne!(text, with);
        assert!(matches!(
            Project::from_ron(&text),
            Err(ProjectError::UnsupportedVersion { found: 0 })
        ));
    }
    // v1 files are JSON, and the caller tries them on a syntax error.
    assert!(matches!(
        Project::from_ron(r#"{"cutSegments": []}"#),
        Err(ProjectError::Syntax(_))
    ));
}

fn found(text: &str) -> Option<u32> {
    match Project::from_ron(text) {
        Err(ProjectError::UnsupportedVersion { found }) => Some(found),
        _ => None,
    }
}

#[test]
fn a_newer_version_is_read_from_text_that_does_not_parse() {
    for text in [
        "(format_version: 2, output_fit: @black)",
        "\u{feff}(format_version: 2, output_fit: @black)",
        "#![enable(implicit_some)]\n// (format_version: 1)\n/* a /* nested */ one */\n\
         Project ( // the version\n format_version /* it */ : 2 , @",
        "(note: \"a ) format_version: 1 \\\" ) \", raw: r#\"\") format_version: 1\"#, \
         mark: ')', inner: (format_version: 1), format_version: 3, @",
        "(format_version: 2",
        "(format_version: 4_000, @",
    ] {
        assert!(found(text).is_some_and(|v| v > FORMAT_VERSION), "{text}");
    }
    assert_eq!(
        found("(format_version: 99999999999999999999, @"),
        Some(u32::MAX)
    );
}

#[test]
fn a_damaged_file_is_not_taken_for_a_newer_one() {
    for text in [
        "(format_version: 1, nonsense",
        "(format_version: 0, nonsense",
        "(note: \"format_version: 2\", nonsense",
        "(note: r#\"\" format_version: 2\"#, nonsense",
        "(// format_version: 2\n nonsense",
        "(/* format_version: 2 */ nonsense",
        "(view: (format_version: 2), nonsense",
        "(clips: [(format_version: 2)] nonsense",
        "(format_version: \"2\", nonsense",
        "(a: format_version, b: 2, nonsense",
        "{\"format_version\": 2}",
        "format_version: 2",
        "",
        "(",
        "/*",
        "\"",
    ] {
        assert!(
            matches!(Project::from_ron(text), Err(ProjectError::Syntax(_))),
            "{text}"
        );
    }
}

#[test]
fn hostile_text_is_read_without_a_panic() {
    let whole = "#![enable(x)] P(a: r##\"é\"##, b: 'é', /* é */ format_version: 2, c: @)";
    for (end, _) in whole.char_indices() {
        let _ = Project::from_ron(&whole[..end]);
    }
    for open in ["(", "[", "/*", "(a: ", "Some(", "#![", "r#", "'", "\\"] {
        let _ = Project::from_ron(&open.repeat(300_000));
    }
    let _ = Project::from_ron(&format!("(format_version: 1, a: {}", "(".repeat(1_000_000)));
    let hashes = "#".repeat(200_000);
    let _ = Project::from_ron(&format!("(a: r{hashes}\"{}", "\"#".repeat(200_000)));
}

#[test]
fn writing_over_a_newer_or_unreadable_file_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("p.sharpcut");
    for newer in ["(format_version: 2)", "(format_version: 2, x: @)"] {
        std::fs::write(&path, newer).unwrap();
        assert!(sample().write(&path).unwrap_err().newer());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), newer);
    }
    // Not text: damaged, so it is replaced as before.
    std::fs::write(&path, b"(format_version: 2, \xff").unwrap();
    sample().write(&path).unwrap();
}

#[test]
fn a_file_that_turns_newer_during_a_write_stays() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("p.sharpcut");
    sample().write(&path).unwrap();
    let theirs = "(format_version: 2)";
    let refused = sample().write_with_hook(&path, || std::fs::write(&path, theirs));
    assert!(refused.unwrap_err().newer());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), theirs);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

/// The permission bits mean nothing to root.
#[cfg(unix)]
#[test]
fn a_file_that_cannot_be_read_is_not_written_over() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("p.sharpcut");
    std::fs::write(&path, "(format_version: 2)").unwrap();
    let mode = |bits| std::fs::set_permissions(&path, std::fs::Permissions::from_mode(bits));
    mode(0o000).unwrap();
    if std::fs::read(&path).is_ok() {
        return;
    }
    let refused = sample().write(&path);
    mode(0o600).unwrap();
    assert!(matches!(refused, Err(ProjectError::Io(_))));
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "(format_version: 2)"
    );
}

#[test]
fn unknown_extra_fields_are_ignored() {
    let text = sample()
        .to_ron()
        .unwrap()
        .replacen("view:", "future_thing: Some(3),\n    view:", 1);
    assert_eq!(Project::from_ron(&text).unwrap(), sample());
}

#[test]
fn syntax_error_is_reported() {
    assert!(matches!(
        Project::from_ron("(format_version: 1, clips: [").map(|_| ()),
        Err(ProjectError::Syntax(_))
    ));
}

#[test]
fn missing_file_is_io() {
    let dir = tempfile::tempdir().unwrap();
    match Project::read(&dir.path().join("nope.sharpcut")) {
        Err(ProjectError::Io(e)) => assert_eq!(e.kind(), io::ErrorKind::NotFound),
        other => panic!("{other:?}"),
    }
}

#[test]
fn write_then_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("プロジェクト.sharpcut");
    sample().write(&path).unwrap();
    assert_eq!(Project::read(&path).unwrap(), sample());
}

#[test]
fn crash_between_temp_write_and_rename_keeps_old_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("p.sharpcut");
    sample().write(&path).unwrap();
    let mut newer = sample();
    newer.audio_track = None;
    let r = newer.write_with_hook(&path, || Err(io::Error::other("simulated crash")));
    assert!(r.is_err());
    assert_eq!(Project::read(&path).unwrap(), sample());
}

#[test]
fn apply_resolves_to_media_end_and_keeps_open() {
    let mut e = editor();
    let rejected = sample().apply_to(&mut e);
    assert!(rejected.is_empty());
    let s = e.segments();
    assert_eq!(s.len(), 3);
    assert_eq!(s[0].end, Some(secs(4)));
    assert_eq!(s[1].end, None);
    assert_eq!(s[2].end, Some(secs(6)));
    assert_eq!(s[2].clip, ClipId(2));
    assert_eq!(s[0].name, "導入");
    assert_eq!(s[0].color.0, 10);
    assert_ne!(s[0].id, s[1].id);
}

#[test]
fn apply_rejects_bad_segments_and_applies_the_rest() {
    let mut p = sample();
    p.segments = vec![
        seg(1, secs(0), EndSpec::At(secs(11)), "past end"),
        seg(1, secs(0), EndSpec::At(secs(4)), "ok"),
        seg(9, secs(0), EndSpec::Open, "unknown clip"),
        seg(2, secs(6), EndSpec::Open, "start at duration"),
        seg(2, secs(3), EndSpec::At(secs(3)), "empty"),
        seg(1, secs(0), EndSpec::At(secs(5)), "same start"),
    ];
    let mut e = editor();
    let rejected = p.apply_to(&mut e);
    let got: Vec<_> = rejected.iter().map(|r| (r.index, r.reason)).collect();
    assert_eq!(
        got,
        vec![
            (0, RejectReason::EndPastDuration),
            (2, RejectReason::UnknownClip),
            (3, RejectReason::StartAtOrAfterDuration),
            (4, RejectReason::EndNotAfterStart),
        ]
    );
    let names: Vec<_> = e.segments().iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["ok", "same start"]);
}

#[test]
fn from_editor_round_trips_through_apply() {
    let mut e = editor();
    sample().apply_to(&mut e);
    let clips = sample().clips;
    let p = Project::from_editor(clips, &e, Some(1), ViewState::default());
    let mut e2 = editor();
    assert!(p.apply_to(&mut e2).is_empty());
    assert_eq!(e2.segments().len(), e.segments().len());
    for (a, b) in e.segments().iter().zip(e2.segments()) {
        assert_eq!(
            (a.clip, a.start, a.end, &a.name),
            (b.clip, b.start, b.end, &b.name)
        );
    }
    assert_eq!(p.segments[1].end, EndSpec::Open);
}

#[test]
fn apply_clears_undo_history() {
    let mut e = editor();
    e.insert_cut(ts(50)).unwrap();
    sample().apply_to(&mut e);
    assert!(!e.undo());
    assert_eq!(e.selected(), None);
    assert_eq!(e.segments().len(), 3);
}

#[cfg(unix)]
#[test]
fn non_utf8_path_is_an_error_and_keeps_old_file() {
    use std::os::unix::ffi::OsStrExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("p.sharpcut");
    sample().write(&path).unwrap();
    let mut bad = sample();
    bad.clips[0].path = PathBuf::from(std::ffi::OsStr::from_bytes(b"/m/\xff\xfe.mp4"));
    assert!(matches!(bad.write(&path), Err(ProjectError::Serialize(_))));
    assert!(matches!(bad.to_ron(), Err(ProjectError::Serialize(_))));
    assert_eq!(Project::read(&path).unwrap(), sample());
}

#[test]
fn degenerate_time_base_is_a_read_error() {
    for tb in ["(1, 0)", "(1, -25)", "(0, 25)"] {
        let text = sample()
            .to_ron()
            .unwrap()
            .replacen("(0, (1, 25))", &format!("(0, {tb})"), 1);
        assert!(
            matches!(Project::from_ron(&text), Err(ProjectError::Syntax(_))),
            "{tb}"
        );
    }
}

#[test]
fn documented_example_parses() {
    let doc = include_str!("../../../docs/PROJECT_FORMAT.md");
    let body = doc
        .split("```ron\n")
        .nth(1)
        .unwrap()
        .split("```")
        .next()
        .unwrap();
    let p = Project::from_ron(body).unwrap();
    assert_eq!(p.clips.len(), 2);
    assert_eq!(p.segments.len(), 3);
    assert_eq!(p.segments[1].end, EndSpec::Open);
    assert_eq!(p.segments[2].end, EndSpec::ToMediaEnd);
}

#[test]
fn whole_file_segments_are_saved_as_to_media_end() {
    let mut e = Editor::with_clips(Vec::new());
    for c in editor().clips() {
        e.add_clip(c.clone());
    }
    let clips = vec![media(1, "/a.mp4", 10), media(2, "/b.mp4", 6)];
    let p = Project::from_editor(clips, &e, None, ViewState::default());
    let ends: Vec<_> = p.segments.iter().map(|s| s.end).collect();
    assert_eq!(ends, [EndSpec::ToMediaEnd, EndSpec::ToMediaEnd]);
}

#[test]
fn media_beside_the_project_is_stored_relative_and_follows_a_move() {
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let mut p = sample();
    let mut far = p.clips[0].clone();
    p.clips[0].path = dir.path().join("near.mp4");
    far.id = sharpcut_engine::ClipId(far.id.0 + 1);
    far.path = elsewhere.path().join("far.mp4");
    p.clips.push(far);
    let file = dir.path().join("near.sharpcut");
    p.write(&file).unwrap();

    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("path: \"near.mp4\""), "{text}");
    assert!(text.contains(elsewhere.path().file_name().unwrap().to_str().unwrap()));
    assert_eq!(Project::read(&file).unwrap(), p);

    let moved = tempfile::tempdir().unwrap();
    let to = moved.path().join("near.sharpcut");
    std::fs::rename(&file, &to).unwrap();
    assert_eq!(
        Project::read(&to).unwrap().clips[0].path,
        moved.path().join("near.mp4")
    );
}

#[cfg(unix)]
#[test]
fn a_relative_name_with_a_colon_reads_back() {
    let dir = tempfile::tempdir().unwrap();
    let mut p = sample();
    p.clips[0].path = dir.path().join("a:b.mp4");
    let file = dir.path().join("x.sharpcut");
    p.write(&file).unwrap();
    assert_eq!(Project::read(&file).unwrap(), p);
}

#[test]
fn a_working_folder_is_left_out_when_unset() {
    let p = sample();
    assert_eq!(p.working_folder, None);
    let text = p.to_ron().unwrap();
    assert!(!text.contains("working_folder"));
    assert_eq!(Project::from_ron(&text).unwrap().working_folder, None);
}

#[test]
fn a_working_folder_survives_a_round_trip() {
    let mut p = sample();
    p.working_folder = Some(PathBuf::from("/動画/書き出し"));
    let back = Project::from_ron(&p.to_ron().unwrap()).unwrap();
    assert_eq!(back.working_folder, p.working_folder);
    assert_eq!(back.format_version, FORMAT_VERSION);
}

#[test]
fn a_working_folder_in_the_project_folder_is_stored_relative_and_follows_a_move() {
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let file = dir.path().join("p.sharpcut");
    let mut p = sample();
    let text_of = |p: &Project| {
        p.write(&file).unwrap();
        std::fs::read_to_string(&file).unwrap()
    };

    p.working_folder = Some(dir.path().join("out"));
    assert!(text_of(&p).contains("working_folder: Some(\"out\")"));
    assert_eq!(Project::read(&file).unwrap(), p);

    p.working_folder = Some(dir.path().to_path_buf());
    assert!(text_of(&p).contains("working_folder: Some(\".\")"));
    assert_eq!(
        Project::read(&file).unwrap().working_folder,
        p.working_folder
    );

    p.working_folder = Some(elsewhere.path().join("x"));
    let text = text_of(&p);
    assert!(text.contains(elsewhere.path().file_name().unwrap().to_str().unwrap()));
    assert_eq!(Project::read(&file).unwrap(), p);

    p.working_folder = Some(dir.path().join("out"));
    p.write(&file).unwrap();
    let moved = tempfile::tempdir().unwrap();
    let to = moved.path().join("p.sharpcut");
    std::fs::rename(&file, &to).unwrap();
    assert_eq!(
        Project::read(&to).unwrap().working_folder,
        Some(moved.path().join("out"))
    );
}

#[test]
fn a_file_from_before_working_folders_loads_and_an_unknown_field_is_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("old.sharpcut");
    std::fs::write(
        &file,
        "(format_version: 1, clips: [], segments: [], future_thing: 3)",
    )
    .unwrap();
    assert_eq!(Project::read(&file).unwrap().working_folder, None);
    std::fs::write(
        &file,
        "(format_version: 1, clips: [], segments: [], working_folder: Some(\"/w\"))",
    )
    .unwrap();
    assert_eq!(
        Project::read(&file).unwrap().working_folder,
        Some(PathBuf::from("/w"))
    );
}

#[test]
fn an_empty_working_folder_reads_as_unset() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("e.sharpcut");
    std::fs::write(
        &file,
        "(format_version: 1, clips: [], segments: [], working_folder: Some(\"\"))",
    )
    .unwrap();
    assert_eq!(Project::read(&file).unwrap().working_folder, None);
}
