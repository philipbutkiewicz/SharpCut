//! The optional `<output>.log` next to each exported file.

mod export_rig;
mod support;

use std::fs;
use std::path::{Path, PathBuf};

use export_rig::*;
use sharpcut_engine::export::types::*;
#[cfg(unix)]
use sharpcut_engine::messages::MessageKey;
use sharpcut_engine::session::{SessionEvent, UiCommand};
use sharpcut_engine::settings::{Settings, settings_path};
use sharpcut_media::export::{Container, CutMode, StreamType};
use sharpcut_testmedia::{Cont, Kind};

fn logged() -> ExportRequest {
    let mut req = request(ExportMode::Separate, CutMode::Keyframe, Container::Mp4);
    req.write_log = true;
    req
}

fn log_of(output: &Path) -> PathBuf {
    let mut name = output.as_os_str().to_os_string();
    name.push(".log");
    name.into()
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// 5.5 s to 8 s: the start is between keyframes.
fn rig() -> Rig {
    let mut rig = Rig::new(Kind::ClosedGop, Cont::Mp4);
    let id = rig.mark(0, 165, 240);
    rig.rename(id, "intro");
    rig
}

#[test]
fn no_log_unless_asked() {
    let rig = rig();
    let mut req = logged();
    req.write_log = false;
    let (_, report) = rig.run(&req);
    assert!(!log_of(&report.outputs[0].path).exists());
}

#[test]
fn a_done_output_gets_a_log_saying_how_the_cut_moved() {
    let rig = rig();
    let (_, report) = rig.run(&logged());
    let out = &report.outputs[0].path;
    let log = read(&log_of(out));
    assert!(
        log.starts_with("SharpCut export log\nSharpCut 2.1.0\nDate: "),
        "{log}"
    );
    let source = fs::canonicalize(&rig.sources[0].path).unwrap();
    for want in [
        format!(
            "Source: {}",
            source.display().to_string().replace(r"\\?\", "")
        ),
        format!("Output: {}", out.file_name().unwrap().to_string_lossy()),
        "Mode: separate".into(),
        "Cut mode: keyframe".into(),
        "Snap: before".into(),
        "Container: MP4".into(),
        "Segment: intro".into(),
        "  Requested: 00:00:05.500 - 00:00:08.000".into(),
        "  Actual: 00:00:05.000 - 00:00:08.000".into(),
        "  Moved by: start -0.500 s".into(),
        "  Method: snapped to keyframe".into(),
        "  Audio offset: ".into(),
        "  Dropped streams: none".into(),
        "Result: done".into(),
    ] {
        assert!(log.contains(&want), "missing {want:?} in\n{log}");
    }
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
}

#[test]
fn a_dropped_stream_is_listed() {
    let mut rig = Rig::new(Kind::TwoAudio, Cont::Mp4);
    rig.mark(0, 0, 90);
    let mut req = logged();
    let plan = rig.plan(&req);
    let audio = plan
        .streams
        .iter()
        .find(|s| s.kind == StreamType::Audio)
        .unwrap();
    req.streams.insert(audio.key, StreamAction::Drop);
    req.request_id = 2;
    let (_, report) = rig.run(&req);
    let log = read(&log_of(&report.outputs[0].path));
    let want = format!(
        "  Dropped streams: #{} {} (audio)",
        audio.key.index, audio.codec
    );
    assert!(log.contains(&want), "{log}");
    assert!(log.contains("  Moved by: nothing"), "{log}");
}

#[test]
fn a_users_file_at_the_log_name_is_left_alone() {
    let rig = rig();
    let name = rig.plan(&logged()).outputs[0].path.clone();
    fs::write(log_of(&name), "mine").unwrap();
    let (_, report) = rig.run(&logged());
    assert_eq!(read(&log_of(&name)), "mine");
    let file = name.file_name().unwrap().to_string_lossy();
    let numbered = name.with_file_name(format!("{file} (1).log"));
    assert!(read(&numbered).contains("Result: done"));
    assert!(report.warnings.is_empty());
}

#[test]
fn an_old_log_of_ours_is_replaced() {
    let rig = rig();
    let name = rig.plan(&logged()).outputs[0].path.clone();
    fs::write(log_of(&name), "SharpCut export log\nstale\n").unwrap();
    rig.run(&logged());
    let log = read(&log_of(&name));
    assert!(
        !log.contains("stale") && log.contains("Result: done"),
        "{log}"
    );
}

// Windows blocks the path before the export.
#[cfg(unix)]
#[test]
fn a_log_that_cannot_be_written_only_warns() {
    let rig = rig();
    let mut req = logged();
    // 252 bytes is a legal name, 256 is not.
    req.template = format!("{}${{EXT}}", "a".repeat(248));
    let (_, report) = rig.run(&req);
    let name = report.outputs[0]
        .path
        .file_name()
        .unwrap()
        .to_string_lossy();
    assert_eq!(
        report.warnings,
        [MessageKey::ExportLogFailed { name: name.into() }]
    );
}

#[test]
fn the_session_remembers_the_choice() {
    let rig = rig();
    let path = settings_path(&rig.dir.path().join("cfg"));
    rig.session.send(UiCommand::ExportStart(logged()));
    let stored = rig.until(|e| match e {
        SessionEvent::SettingsChanged(s) => Some(s.export.write_log),
        _ => None,
    });
    assert!(stored);
    rig.done();
    assert!(Settings::load(&path).export.write_log);
}
