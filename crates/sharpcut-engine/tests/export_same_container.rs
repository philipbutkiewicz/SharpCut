//! "Same as source" through a real Session: each container comes out as itself where it can, else as the nearest one, said in a warning.

mod export_rig;
mod support;

use std::fs;
use std::process::Command;

use export_rig::*;
use sharpcut_engine::export::types::*;
use sharpcut_engine::messages::MessageKey;
use sharpcut_media::export::containers::all_containers;
use sharpcut_media::export::index::scan_packets;
use sharpcut_media::export::{Container, CutMode};
use sharpcut_media::probe;
use sharpcut_testmedia::{ffmpeg_bin, x264_or_skip};

struct Case {
    file: &'static str,
    video: &'static [&'static str],
    audio: &'static [&'static str],
    extra: &'static [&'static str],
    out_ext: &'static str,
    format: &'static str,
    container: Container,
}

const MPEG2: &[&str] = &["-c:v", "mpeg2video", "-b:v", "1M"];
const X264: &[&str] = &[
    "-c:v",
    "libx264",
    "-preset",
    "ultrafast",
    "-pix_fmt",
    "yuv420p",
];

fn cases() -> Vec<Case> {
    let case = |file, video, audio, extra, out_ext, format, container| Case {
        file,
        video,
        audio,
        extra,
        out_ext,
        format,
        container,
    };
    let mp3: &[&str] = &["-c:a", "libmp3lame", "-ar", "44100"];
    let aac: &[&str] = &["-c:a", "aac"];
    let ac3: &[&str] = &["-c:a", "ac3"];
    let mp2: &[&str] = &["-c:a", "mp2", "-ar", "44100"];
    vec![
        case("a.mp4", X264, aac, &[], "mp4", "mov,mp4", Container::Mp4),
        case(
            "a.m4v",
            X264,
            aac,
            &["-f", "mp4"],
            "mp4",
            "mov,mp4",
            Container::Mp4,
        ),
        case("a.mov", X264, aac, &[], "mov", "mov,mp4", Container::Mov),
        case("a.mkv", X264, aac, &[], "mkv", "matroska", Container::Mkv),
        case(
            "a.webm",
            &["-c:v", "libvpx", "-b:v", "500k"],
            &["-c:a", "libopus"],
            &[],
            "webm",
            "matroska",
            Container::WebM,
        ),
        case("a.ts", X264, aac, &[], "ts", "mpegts", Container::MpegTs),
        case(
            "a.mts",
            X264,
            ac3,
            &["-f", "mpegts"],
            "m2ts",
            "mpegts",
            Container::M2ts,
        ),
        case(
            "a.m2ts",
            X264,
            ac3,
            &["-f", "mpegts", "-mpegts_m2ts_mode", "1"],
            "m2ts",
            "mpegts",
            Container::M2ts,
        ),
        case(
            "a.avi",
            &["-c:v", "mpeg4", "-b:v", "1M"],
            mp3,
            &[],
            "avi",
            "avi",
            Container::Avi,
        ),
        case("a.mpg", MPEG2, mp2, &[], "mpg", "mpeg", Container::MpegPs),
        case("a.vob", MPEG2, ac3, &[], "mpg", "mpeg", Container::MpegPs),
        case(
            "a.wmv",
            &["-c:v", "wmv2", "-b:v", "1M"],
            &["-c:a", "wmav2"],
            &[],
            "wmv",
            "asf",
            Container::Asf,
        ),
        case(
            "a.flv",
            &["-c:v", "flv", "-b:v", "1M"],
            mp3,
            &[],
            "flv",
            "flv",
            Container::Flv,
        ),
        case(
            "a.ogv",
            &["-c:v", "libvpx", "-b:v", "500k"],
            &["-c:a", "libopus"],
            &["-f", "ogg"],
            "ogv",
            "ogg",
            Container::Ogg,
        ),
    ]
}

fn make(dir: &std::path::Path, c: &Case, force_format: Option<&str>) -> std::path::PathBuf {
    let path = dir.join(c.file);
    let mut cmd = Command::new(ffmpeg_bin());
    cmd.args(["-v", "error", "-y"])
        .args([
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x120:rate=25:duration=3",
        ])
        .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=3"])
        .args(c.video)
        .args(["-g", "5", "-bf", "0", "-shortest"])
        .args(c.audio)
        .args(c.extra);
    if let Some(f) = force_format {
        cmd.args(["-f", f]);
    }
    let out = cmd.arg(&path).output().unwrap();
    assert!(
        out.status.success(),
        "{}: {}",
        c.file,
        String::from_utf8_lossy(&out.stderr)
    );
    path
}

fn same(container: Container) -> ExportRequest {
    ExportRequest {
        same_as_source: true,
        ..request(ExportMode::Separate, CutMode::Keyframe, container)
    }
}

fn video_packets(path: &std::path::Path) -> usize {
    let info = probe(path).unwrap();
    let index = scan_packets(path, &|| false).unwrap();
    let vi = info.video.as_ref().unwrap().index;
    index
        .streams
        .iter()
        .find(|s| s.stream == vi)
        .unwrap()
        .packets
        .len()
}

#[test]
fn every_source_container_exports_as_itself() {
    if !x264_or_skip() {
        return;
    }
    let mut failures = Vec::new();
    for c in cases() {
        let dir = tempfile::tempdir().unwrap();
        let path = make(dir.path(), &c, None);
        let mut rig = Rig::open(dir, vec![path]);
        let id = rig.mark(0, 10, 40);
        let req = same(Container::Mkv);
        let plan = rig.plan(&req);
        if plan.container != c.container
            || !plan.can_start()
            || plan
                .warnings
                .iter()
                .any(|w| matches!(w, MessageKey::ExportContainerChanged { .. }))
        {
            failures.push(format!(
                "{}: planned {:?}, blockers {:?}, warnings {:?}",
                c.file, plan.container, plan.blockers, plan.warnings
            ));
            continue;
        }
        let report = rig.export(&req);
        let out = &report.outputs[0].path;
        let probed = probe(out).unwrap();
        let ext = out.extension().unwrap().to_string_lossy().into_owned();
        let frames = video_packets(out);
        let wanted = rig.frames(
            plan.outputs[0]
                .parts
                .iter()
                .find(|p| p.segment == id)
                .unwrap(),
        );
        let m2ts_ok = c.container != Container::M2ts || {
            let b = fs::read(out).unwrap();
            b[4] == 0x47 && b.len().is_multiple_of(192)
        };
        if report.error.is_some()
            || ext != c.out_ext
            || !c.format.split(',').any(|f| probed.container.contains(f))
            || frames != wanted.len()
            || !m2ts_ok
        {
            failures.push(format!(
                "{}: error {:?}, out {out:?}, format {}, frames {frames} vs {}, m2ts {m2ts_ok}",
                c.file,
                report.error,
                probed.container,
                wanted.len()
            ));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn a_source_whose_container_cannot_hold_its_streams_falls_back_and_says_so() {
    if !x264_or_skip() {
        return;
    }
    // MPEG-1 video is not something the DVD program stream muxer takes.
    let c = Case {
        file: "mpeg1.mpg",
        video: &["-c:v", "mpeg1video", "-b:v", "1M"],
        audio: &["-c:a", "mp2", "-ar", "44100"],
        extra: &[],
        out_ext: "ts",
        format: "mpegts",
        container: Container::MpegTs,
    };
    let dir = tempfile::tempdir().unwrap();
    let path = make(dir.path(), &c, None);
    let mut rig = Rig::open(dir, vec![path]);
    rig.mark(0, 10, 40);
    let req = same(Container::Mp4);
    let plan = rig.plan(&req);
    assert_eq!(plan.container, Container::MpegTs);
    assert!(plan.warnings.contains(&MessageKey::ExportContainerChanged {
        wanted: "MPG".into(),
        used: "MPEG-TS".into(),
    }));
    let report = rig.export(&req);
    let out = &report.outputs[0].path;
    assert_eq!(out.extension().unwrap(), "ts");
    assert!(probe(out).unwrap().container.contains("mpegts"));
}

#[test]
fn a_mislabelled_extension_is_judged_by_its_streams() {
    if !x264_or_skip() {
        return;
    }
    // VP8 is not an AVI stream, whatever the file is called.
    let c = Case {
        file: "liar.avi",
        video: &["-c:v", "libvpx", "-b:v", "500k"],
        audio: &["-c:a", "libopus"],
        extra: &[],
        out_ext: "mkv",
        format: "matroska",
        container: Container::Mkv,
    };
    let dir = tempfile::tempdir().unwrap();
    let path = make(dir.path(), &c, Some("matroska"));
    let mut rig = Rig::open(dir, vec![path]);
    rig.mark(0, 10, 40);
    let plan = rig.plan(&same(Container::Mp4));
    assert_eq!(plan.container, Container::Mkv);
    assert!(plan.warnings.contains(&MessageKey::ExportContainerChanged {
        wanted: "AVI".into(),
        used: "MKV".into(),
    }));
}

/// Measured with a real copy into each container, next to what the plan says.
#[test]
fn which_copies_lose_the_rotation() {
    if !x264_or_skip() {
        return;
    }
    use Container::*;
    let vp8: &[&str] = &["-c:v", "libvpx", "-b:v", "500k"];
    let mut tried = Vec::new();
    for (name, video, containers) in [
        (
            "h264",
            X264,
            &[Mp4, Mov, Mkv, MpegTs, M2ts, Avi, Flv, Asf][..],
        ),
        ("mpeg2", MPEG2, &[MpegPs]),
        ("vp8", vp8, &[WebM, Ogg]),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let ext = if name == "vp8" { "mkv" } else { "mp4" };
        let flat = dir.path().join(format!("flat.{ext}"));
        let turned = dir.path().join(format!("turned.{ext}"));
        let ffmpeg = |args: &[&str], out: &std::path::Path| {
            let mut cmd = Command::new(ffmpeg_bin());
            cmd.args(["-v", "error", "-y"]).args(args).arg(out);
            assert!(cmd.status().unwrap().success(), "{args:?}");
        };
        let source = "testsrc2=size=160x120:rate=25:duration=2";
        let gop = ["-g", "5", "-bf", "0"];
        ffmpeg(
            &[&["-f", "lavfi", "-i", source], video, &gop].concat(),
            &flat,
        );
        let input = ["-display_rotation", "90", "-i", flat.to_str().unwrap()];
        ffmpeg(&[&input[..], &["-c", "copy"]].concat(), &turned);
        assert_eq!(probe(&turned).unwrap().video.unwrap().rotation, 270);
        for (path, is_turned) in [(flat, false), (turned, true)] {
            let copies = tempfile::tempdir().unwrap();
            let mut rig = Rig::open(copies, vec![path]);
            rig.mark(0, 10, 40);
            for &container in containers {
                let req = request(ExportMode::Separate, CutMode::Keyframe, container);
                let (plan, report) = rig.run(&req);
                let rotation = probe(&report.outputs[0].path)
                    .unwrap()
                    .video
                    .unwrap()
                    .rotation;
                let lost = is_turned && container.loses_rotation();
                let wanted = if is_turned && !lost { 270 } else { 0 };
                assert_eq!(rotation, wanted, "{name} {container:?}");
                let message = MessageKey::ExportRotationLost {
                    container: container.label().into(),
                };
                assert_eq!(plan.warnings.contains(&message), lost, "{container:?}");
                tried.push(container);
            }
        }
    }
    for container in all_containers() {
        assert!(tried.contains(container), "{container:?}");
    }
}

#[test]
fn a_chosen_container_is_never_replaced() {
    if !x264_or_skip() {
        return;
    }
    let c = &cases()[8];
    let dir = tempfile::tempdir().unwrap();
    let path = make(dir.path(), c, None);
    let mut rig = Rig::open(dir, vec![path]);
    rig.mark(0, 10, 40);
    let mut req = same(Container::Mkv);
    req.same_as_source = false;
    let plan = rig.plan(&req);
    assert_eq!(plan.container, Container::Mkv);
    assert!(plan.warnings.is_empty());
}
