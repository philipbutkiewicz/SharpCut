use std::fs;
use std::path::{Path, PathBuf};

use sharpcut_engine::import::{
    ImportError, ImportNotice, ImportOptions, MediaProbe, convert_file, find_llc, import_v1,
    import_v1_with, list_llc, read_llc,
};
use sharpcut_engine::project::EndSpec;
use sharpcut_engine::{FrameIndex, TIMELINE_BASE};
use sharpcut_media::{Rational, Timestamp};

const TB: Rational = Rational::new(1, 25);

fn ts(frame: i64) -> Timestamp {
    Timestamp::new(frame, TB)
}

fn probe_with(tb: Rational, frames: i64, duration: Timestamp) -> MediaProbe {
    MediaProbe {
        duration,
        time_base: tb,
        frames: FrameIndex::new((0..frames).collect(), tb),
    }
}

fn probe() -> MediaProbe {
    probe_with(TB, 2500, ts(2500))
}

fn fixture(name: &str) -> String {
    fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name),
    )
    .unwrap()
}

#[test]
fn v1_basic_snaps_to_frames() {
    let p = probe();
    let got = import_v1(&fixture("v1_basic.json"), Some(&p)).unwrap();
    assert!(got.notices.is_empty());
    assert_eq!(got.project.clips.len(), 1);
    assert_eq!(got.project.clips[0].path, PathBuf::from("clip.mp4"));
    assert_eq!(got.project.clips[0].duration, Some(ts(2500)));
    let s = &got.project.segments;
    assert_eq!(s.len(), 2);
    assert_eq!(s[0].start, ts(38));
    assert_eq!(s[0].end, EndSpec::At(ts(101)));
    assert_eq!(s[0].name, "intro");
    assert_eq!(s[0].color, (100, 149, 237));
    assert_eq!(s[1].start, ts(250));
    assert_eq!(s[1].end, EndSpec::At(ts(313)));
    assert_eq!(s[1].color, (255, 128, 0));
    assert_eq!(s[0].clip, s[1].clip);
    assert_eq!(s[0].clip, got.project.clips[0].id);
}

#[test]
fn end_zero_is_open_ended_and_start_zero_kept() {
    let p = probe();
    let got = import_v1(&fixture("v1_unset_end.json"), Some(&p)).unwrap();
    assert_eq!(got.project.segments[0].start, ts(125));
    assert_eq!(got.project.segments[0].end, EndSpec::Open);
    assert_eq!(got.project.segments[0].color, (1, 2, 3));

    let j = r#"{"cutSegments":[{"start":0,"end":3}],"mediaFileName":"a.mp4"}"#;
    let got = import_v1(j, Some(&p)).unwrap();
    assert_eq!(got.project.segments.len(), 1);
    assert_eq!(got.project.segments[0].start, ts(0));
}

#[test]
fn end_at_or_before_start_is_open_ended() {
    let p = probe();
    let j = r#"{"cutSegments":[{"start":5,"end":5},{"start":6,"end":2}],"mediaFileName":"a.mp4"}"#;
    let got = import_v1(j, Some(&p)).unwrap();
    assert_eq!(got.project.segments[0].end, EndSpec::Open);
    assert_eq!(got.project.segments[1].end, EndSpec::Open);
    assert!(got.notices.is_empty());
}

#[test]
fn llc_absent_keys() {
    let p = probe();
    let got = import_v1(&fixture("llc_absent_keys.json"), Some(&p)).unwrap();
    let s = &got.project.segments;
    assert_eq!(s.len(), 3);
    assert_eq!((s[0].start, s[0].end), (ts(0), EndSpec::At(ts(2500))));
    assert_eq!((s[1].start, s[1].end), (ts(500), EndSpec::At(ts(2500))));
    assert_eq!((s[2].start, s[2].end), (ts(0), EndSpec::At(ts(750))));
    assert_eq!(s[0].name, "");
}

#[test]
fn absent_colour_is_seeded_and_deterministic() {
    let p = probe();
    let j = fixture("llc_absent_keys.json");
    let a = import_v1(&j, Some(&p)).unwrap();
    let b = import_v1(&j, Some(&p)).unwrap();
    assert_eq!(a.project, b.project);
    let c = import_v1_with(&j, Some(&p), ImportOptions { seed: 99 }).unwrap();
    let colours = |i: &sharpcut_engine::import::Imported| {
        i.project
            .segments
            .iter()
            .map(|s| s.color)
            .collect::<Vec<_>>()
    };
    assert_ne!(colours(&a), colours(&c));
}

#[test]
fn japanese_survives() {
    let p = probe();
    let got = import_v1(&fixture("v1_japanese.json"), Some(&p)).unwrap();
    assert_eq!(got.project.segments[0].name, "開始シーン");
    assert_eq!(got.project.clips[0].path, PathBuf::from("動画/テスト.mp4"));
    assert_eq!(got.project.segments[0].color, (0x33, 0x66, 0x99));
}

#[test]
fn media_missing() {
    let got = import_v1(&fixture("v1_basic.json"), None).unwrap();
    assert_eq!(got.notices, vec![ImportNotice::MediaMissing]);
    let c = &got.project.clips[0];
    assert_eq!((c.size, c.mtime_unix_ms, c.duration), (0, 0, None));
    let s = &got.project.segments[0];
    assert_eq!(s.start, Timestamp::new(1_520_000, TIMELINE_BASE));
    assert_eq!(s.start.tb.den, 1_000_000);
    assert_eq!(s.end, EndSpec::At(Timestamp::new(4_040_000, TIMELINE_BASE)));

    let got = import_v1(&fixture("llc_absent_keys.json"), None).unwrap();
    assert_eq!(got.project.segments[0].end, EndSpec::ToMediaEnd);
    assert_eq!(got.project.segments[0].start.pts, 0);
}

#[test]
fn end_past_duration_is_clamped() {
    let p = probe_with(TB, 250, ts(250));
    let j = r#"{"cutSegments":[{"start":2,"end":50},{"start":3,"end":4}],"mediaFileName":"a.mp4"}"#;
    let got = import_v1(j, Some(&p)).unwrap();
    assert_eq!(got.project.segments[0].end, EndSpec::At(ts(250)));
    assert_eq!(got.notices, vec![ImportNotice::EndClamped { index: 0 }]);
}

#[test]
fn start_past_duration_is_dropped() {
    let p = probe_with(TB, 250, ts(250));
    let j = r#"{"cutSegments":[{"start":2,"end":3},{"start":10,"end":11},{"start":11}],"mediaFileName":"a.mp4"}"#;
    let got = import_v1(j, Some(&p)).unwrap();
    assert_eq!(got.project.segments.len(), 1);
    assert_eq!(
        got.notices,
        vec![
            ImportNotice::SegmentDropped { index: 1 },
            ImportNotice::SegmentDropped { index: 2 }
        ]
    );
}

#[test]
fn bom_is_accepted() {
    let j = format!("\u{feff}{}", fixture("v1_basic.json"));
    assert!(import_v1(&j, None).is_ok());
}

#[test]
fn errors() {
    assert!(matches!(import_v1("{", None), Err(ImportError::Syntax(_))));
    assert!(matches!(
        import_v1("{}", None),
        Err(ImportError::NotAProject)
    ));
    assert!(matches!(
        import_v1(r#"{"cutSegments":[]}"#, None),
        Err(ImportError::NotAProject)
    ));
    assert!(matches!(
        import_v1(r#"{"mediaFileName":"a"}"#, None),
        Err(ImportError::NotAProject)
    ));
    assert!(matches!(
        import_v1("[1]", None),
        Err(ImportError::NotAProject)
    ));
}

#[test]
fn ntsc_frames_snap_to_nearest() {
    let tb = Rational::new(1001, 30000);
    let p = probe_with(tb, 3000, Timestamp::new(3000, tb));
    let j = r#"{"cutSegments":[{"start":1.0,"end":2.0},{"start":0.0166,"end":0.0168}],"mediaFileName":"a.mp4"}"#;
    let got = import_v1(j, Some(&p)).unwrap();
    // 1.0 s is frame 29.97 -> 30; 2.0 s is frame 59.94 -> 60
    assert_eq!(got.project.segments[0].start, Timestamp::new(30, tb));
    assert_eq!(
        got.project.segments[0].end,
        EndSpec::At(Timestamp::new(60, tb))
    );
    // frame 0 at 0 s, frame 1 at 0.03337 s; 0.0166 is closer to 0, 0.0168 to frame 1
    assert_eq!(got.project.segments[1].start, Timestamp::new(0, tb));
    assert_eq!(
        got.project.segments[1].end,
        EndSpec::At(Timestamp::new(1, tb))
    );
}

#[test]
fn exact_tie_goes_to_earlier_frame() {
    let p = probe();
    let j = r#"{"cutSegments":[{"start":0.02,"end":1.0}],"mediaFileName":"a.mp4"}"#;
    let got = import_v1(j, Some(&p)).unwrap();
    assert_eq!(got.project.segments[0].start, ts(0));

    let tb = Rational::new(1, 1000);
    let p = probe_with(tb, 10, Timestamp::new(10, tb));
    let j = r#"{"cutSegments":[{"start":0.0005,"end":0.0095}],"mediaFileName":"a.mp4"}"#;
    let got = import_v1(j, Some(&p)).unwrap();
    assert_eq!(got.project.segments[0].start, Timestamp::new(0, tb));
}

fn hash(p: &Path) -> Vec<u8> {
    fs::read(p).unwrap()
}

#[test]
fn convert_file_naming_and_original_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let v1 = dir.path().join("x.json");
    fs::write(&v1, fixture("v1_basic.json")).unwrap();
    let before = hash(&v1);
    let seen = std::cell::RefCell::new(Vec::new());
    let pr = |p: &Path| {
        seen.borrow_mut().push(p.to_path_buf());
        Some(probe())
    };

    let (out1, imp) = convert_file(&v1, pr).unwrap();
    assert_eq!(out1, dir.path().join("x.sharpcut"));
    assert_eq!(imp.project.clips[0].path, dir.path().join("clip.mp4"));
    assert_eq!(seen.borrow()[0], dir.path().join("clip.mp4"));
    assert!(!out1.exists(), "converting writes nothing");
    imp.project.write(&out1).unwrap();

    assert_eq!(convert_file(&v1, pr).unwrap().0, out1);
    assert!(!dir.path().join("x-2.sharpcut").exists());

    assert_eq!(hash(&v1), before);

    let changed = fixture("v1_basic.json").replacen("\"start\"", "\"begin\"", 1);
    assert_ne!(changed, fixture("v1_basic.json"));
    fs::write(&v1, &changed).unwrap();
    let before = hash(&v1);
    let (out2, imp2) = convert_file(&v1, |_| None).unwrap();
    assert_eq!(out2, dir.path().join("x-2.sharpcut"));
    imp2.project.write(&out2).unwrap();
    let (out3, imp3) = convert_file(&v1, |_| None).unwrap();
    assert_eq!(out3, out2);
    assert_eq!(imp3.notices, vec![ImportNotice::MediaMissing]);

    assert_eq!(hash(&v1), before);
    assert!(out1.exists());
}

#[test]
fn convert_file_keeps_absolute_media_path() {
    let dir = tempfile::tempdir().unwrap();
    let v1 = dir.path().join("y.json");
    let abs = dir.path().join("media.mp4");
    let j = serde_json::json!({"cutSegments": [], "mediaFileName": abs.to_str().unwrap()});
    fs::write(&v1, j.to_string()).unwrap();
    let (_, imp) = convert_file(&v1, |_| None).unwrap();
    assert_eq!(imp.project.clips[0].path, abs);
}

#[test]
fn convert_file_missing_input_is_io() {
    let dir = tempfile::tempdir().unwrap();
    let r = convert_file(&dir.path().join("none.json"), |_| None);
    assert!(matches!(r, Err(ImportError::Io(_))));
}

fn probe_short() -> MediaProbe {
    probe_with(TB, 2500, ts(2500))
}

fn one_end(json_end: &str, p: &MediaProbe) -> (EndSpec, Vec<ImportNotice>) {
    let j =
        format!(r#"{{"cutSegments":[{{"start":1,"end":{json_end}}}],"mediaFileName":"a.mp4"}}"#);
    let got = import_v1(&j, Some(p)).unwrap();
    (got.project.segments[0].end, got.notices)
}

#[test]
fn end_at_duration_matches_absent_end() {
    let p = probe_short();
    // frames are 0..2499, duration is 2500 (100 s)
    assert_eq!(one_end("100", &p), (EndSpec::At(ts(2500)), vec![]));
    assert_eq!(one_end("99.98", &p), (EndSpec::At(ts(2500)), vec![]));
    assert_eq!(one_end("99.96", &p), (EndSpec::At(ts(2499)), vec![]));
    assert_eq!(one_end("99.97", &p), (EndSpec::At(ts(2500)), vec![]));
    assert_eq!(one_end("100.5", &p).0, EndSpec::At(ts(2500)));
}

#[test]
fn short_segment_gets_one_frame() {
    let p = probe();
    let (end, notices) = one_end("1.01", &p);
    assert_eq!(end, EndSpec::At(ts(26)));
    assert!(notices.is_empty());
    let j = r#"{"cutSegments":[{"start":99.99,"end":99.995}],"mediaFileName":"a.mp4"}"#;
    let got = import_v1(j, Some(&p)).unwrap();
    assert_eq!(got.project.segments[0].start, ts(2499));
}

#[test]
fn malformed_colours_fall_back_without_panic() {
    let p = probe();
    for c in [
        "#aあbcde",
        "#+12345",
        "#あいう",
        "#12345",
        "#zzzzzz",
        "#+1234567",
        "#",
    ] {
        let j = serde_json::json!({
            "cutSegments": [{"start": 1, "end": 2, "sectionColor": c}],
            "mediaFileName": "a.mp4"
        })
        .to_string();
        let a = import_v1(&j, Some(&p)).unwrap();
        let j2 = r#"{"cutSegments":[{"start":1,"end":2}],"mediaFileName":"a.mp4"}"#;
        let b = import_v1(j2, Some(&p)).unwrap();
        assert_eq!(
            a.project.segments[0].color, b.project.segments[0].color,
            "{c}"
        );
    }
}

#[test]
fn windows_style_paths() {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, media: &str| {
        let v1 = dir.path().join(name);
        let j = serde_json::json!({"cutSegments": [], "mediaFileName": media});
        fs::write(&v1, j.to_string()).unwrap();
        v1
    };
    let seen = std::cell::RefCell::new(Vec::new());
    let pr = |p: &Path| {
        seen.borrow_mut().push(p.to_path_buf());
        Some(probe())
    };
    let (_, imp) = convert_file(&write("a.json", r"sub\clip.mp4"), pr).unwrap();
    assert_eq!(imp.project.clips[0].path, dir.path().join("sub/clip.mp4"));
    assert_eq!(seen.borrow()[0], dir.path().join("sub/clip.mp4"));

    let (_, imp) = convert_file(&write("b.json", r"C:\x\a.mp4"), |_| None).unwrap();
    assert_eq!(imp.project.clips[0].path, PathBuf::from(r"C:\x\a.mp4"));
    let (_, imp) = convert_file(&write("c.json", r"\\server\share\a.mp4"), |_| None).unwrap();
    assert_eq!(
        imp.project.clips[0].path,
        PathBuf::from(r"\\server\share\a.mp4")
    );
    let (_, imp) = convert_file(&write("d.json", r"sub\clip.mp4"), |_| None).unwrap();
    assert_eq!(imp.project.clips[0].path, dir.path().join("sub/clip.mp4"));
}

#[test]
fn a_json5_llc_from_losslesscut_imports() {
    let got = import_v1(&fixture("losslesscut.llc"), None).unwrap();
    let p = got.project;
    assert_eq!(p.clips[0].path, PathBuf::from("My Video's.mp4"));
    assert_eq!(p.segments.len(), 2);
    assert_eq!(p.segments[0].name, "intro");

    let dir = tempfile::tempdir().unwrap();
    let llc = dir.path().join("a.llc");
    fs::write(&llc, fixture("losslesscut.llc")).unwrap();
    assert!(convert_file(&llc, |_| None).is_ok());
}

#[test]
fn convert_file_stores_the_resolved_path_of_missing_media() {
    let dir = tempfile::tempdir().unwrap();
    let v1 = dir.path().join("x.json");
    fs::write(&v1, r#"{"cutSegments":[],"mediaFileName":"gone.mp4"}"#).unwrap();
    let (_, imported) = convert_file(&v1, |_| None).unwrap();
    assert_eq!(imported.project.clips[0].path, dir.path().join("gone.mp4"));
}

#[test]
fn a_very_deeply_nested_file_is_refused() {
    let deep = "[".repeat(200_000);
    assert!(matches!(
        import_v1(&deep, None),
        Err(ImportError::NotAProject)
    ));
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.llc");
    fs::write(&file, &deep).unwrap();
    assert!(matches!(
        convert_file(&file, |_| None),
        Err(ImportError::NotAProject)
    ));
}

#[test]
fn an_llc_is_found_by_either_name() {
    let dir = tempfile::tempdir().unwrap();
    let video = dir.path().join("v.mp4");
    let found = || find_llc(&video, &list_llc(dir.path()));
    let touch = |name: &str| fs::write(dir.path().join(name), "{}").unwrap();
    touch("other-proj.llc");
    touch("v-proj.json");
    assert_eq!(found(), None);
    touch("v.LLC");
    assert_eq!(found(), Some(dir.path().join("v.LLC")));
    touch("v-proj.Llc");
    assert_eq!(found(), Some(dir.path().join("v-proj.Llc")));
}

#[test]
fn a_found_llc_must_name_the_video() {
    let dir = tempfile::tempdir().unwrap();
    let llc = dir.path().join("v-proj.llc");
    let video = dir.path().join("v.mp4");
    let read = |media: &str| {
        let j =
            serde_json::json!({"mediaFileName": media, "cutSegments": [{"start": 1, "end": 2}]});
        fs::write(&llc, j.to_string()).unwrap();
        read_llc(&llc, &video, &probe())
    };
    assert!(read("w.mp4").is_none());
    assert!(read("v.mkv").is_none());
    for name in ["v.mp4", "V.MP4", r"C:\clips\v.mp4", "/old/place/v.mp4"] {
        let got = read(name).unwrap();
        assert_eq!(got.project.clips[0].path, video);
        assert_eq!(got.project.segments.len(), 1);
    }
    fs::write(&llc, "{ not json").unwrap();
    assert!(read_llc(&llc, &video, &probe()).is_none());
}

#[test]
fn old_projects_with_the_sections_key_import() {
    let j = r#"{"sections":[{"start":1,"end":2,"name":"a"}],"mediaFileName":"a.mp4"}"#;
    let got = import_v1(j, Some(&probe())).unwrap();
    assert_eq!(got.project.segments.len(), 1);
    assert_eq!(got.project.segments[0].name, "a");
}

#[test]
fn a_url_media_path_stays_a_url() {
    let dir = tempfile::tempdir().unwrap();
    let v1 = dir.path().join("net.json");
    let url = "https://example.com/v/a.mp4";
    let j = serde_json::json!({"cutSegments": [{"start": 1, "end": 2}], "mediaFileName": url});
    fs::write(&v1, j.to_string()).unwrap();
    let seen = std::cell::RefCell::new(Vec::new());
    let (_, imp) = convert_file(&v1, |p| {
        seen.borrow_mut().push(p.to_path_buf());
        None
    })
    .unwrap();
    assert_eq!(imp.project.clips[0].path, PathBuf::from(url));
    assert!(seen.borrow().is_empty(), "a URL is not probed on import");
}

#[test]
fn colour_and_name_survive_import() {
    let j = r#"{"cutSegments":[{"start":1,"end":2,"name":"n","sectionColor":{"A":255,"R":10,"G":20,"B":30,"IsEmpty":false,"Name":"x"}}],"mediaFileName":"a.mp4"}"#;
    let got = import_v1(j, Some(&probe())).unwrap();
    assert_eq!(got.project.segments[0].color, (10, 20, 30));
    assert_eq!(got.project.segments[0].name, "n");
}
