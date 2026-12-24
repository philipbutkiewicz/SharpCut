//! Export failure modes: nothing partial is left behind and nothing is lost.

mod export_rig;
mod support;

use std::fs;
use std::path::Path;
#[cfg(target_os = "macos")]
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use export_rig::*;
use sharpcut_engine::export::ExportExecutor;
use sharpcut_engine::export::run::MediaExecutor;
use sharpcut_engine::export::types::*;
use sharpcut_engine::job::{CancelToken, JobCtx};
use sharpcut_engine::messages::MessageKey;
use sharpcut_engine::session::{SessionEvent, UiCommand};
use sharpcut_media::export::{Container, CutMode};
#[cfg(unix)]
use sharpcut_testmedia::generate;
use sharpcut_testmedia::{Cont, Kind, x264_or_skip};

fn keyframe(mode: ExportMode) -> ExportRequest {
    request(mode, CutMode::Keyframe, Container::Mp4)
}

/// Files in `dir` other than the source and the session's own folders.
fn outputs_in(dir: &Path, source: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap())
        .filter(|e| e.path().is_file() && e.path() != source)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        // macOS adds these on exFAT.
        .filter(|n| !n.starts_with("._") && n != ".DS_Store" && !n.ends_with(".sharpcut"))
        .collect();
    names.sort();
    names
}

/// Runs a plan on this thread; `at` sees every progress report before the job goes on.
fn execute(
    plan: &ExportPlan,
    at: impl Fn(&ExportProgress) + Send + Sync + 'static,
) -> ExportReport {
    let ctx = JobCtx::new(
        CancelToken::new(),
        Box::new(move |p: ExportProgress| at(&p)),
    );
    MediaExecutor.run(plan, &ctx)
}

/// Calls `f` at the first report about output `output`.
fn once_at(
    output: usize,
    f: impl Fn() + Send + Sync + 'static,
) -> impl Fn(&ExportProgress) + Send + Sync + 'static {
    let done = AtomicBool::new(false);
    move |p| {
        if p.output == output && !done.swap(true, Ordering::SeqCst) {
            f();
        }
    }
}

/// Twenty outputs of up to half an hour each.
fn long_rig() -> Rig {
    let mut rig = Rig::new(Kind::LongSparse, Cont::Mp4);
    let len = rig.sources[0].len();
    for i in 0..20 {
        rig.mark(0, i * 100, len);
    }
    rig
}

fn cancel_at(rig: &Rig, req: &ExportRequest, output: usize) -> (ExportReport, Duration) {
    rig.start(req);
    rig.until(|e| match e {
        SessionEvent::ExportProgress(_, p) if p.output >= output => Some(()),
        SessionEvent::ExportDone(_, r) => panic!("finished before the cancel: {r:?}"),
        _ => None,
    });
    let asked = Instant::now();
    rig.session.send(UiCommand::ExportCancel);
    let report = rig.done();
    (report, asked.elapsed())
}

#[test]
fn cancel_during_copy_leaves_no_part_and_no_partial_final() {
    if !x264_or_skip() {
        return;
    }
    let rig = long_rig();
    let source = rig.sources[0].path.clone();

    let (report, _) = cancel_at(&rig, &keyframe(ExportMode::Merge), 0);
    assert!(report.cancelled, "{report:?}");
    assert!(outputs_in(rig.dir.path(), &source).is_empty());

    let (report, _) = cancel_at(&rig, &keyframe(ExportMode::Separate), 1);
    assert!(report.cancelled, "{report:?}");
    let done: Vec<&OutputResult> = report
        .outputs
        .iter()
        .filter(|o| matches!(o.parts[0].1, PartResult::Done { .. }))
        .collect();
    assert!(!done.is_empty() && done.len() < 20, "{}", done.len());
    let mut listed: Vec<String> = done
        .iter()
        .map(|o| o.path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    listed.sort();
    assert_eq!(outputs_in(rig.dir.path(), &source), listed);
    let f = clean(&done[0].path);
    assert_eq!(f.frame_counters.len() as u32, rig.sources[0].len());
}

#[test]
fn cancel_latency_under_one_second_on_long_sparse() {
    if !x264_or_skip() {
        return;
    }
    let rig = long_rig();
    let (report, took) = cancel_at(&rig, &keyframe(ExportMode::Merge), 0);
    assert!(report.cancelled, "{report:?}");
    assert!(took < Duration::from_secs(1), "{took:?}");
}

#[test]
fn cancel_during_boundary_encode_cleans_up() {
    if !x264_or_skip() {
        return;
    }
    let mut rig = Rig::new(Kind::Hd1080, Cont::Mkv);
    rig.mark(0, 31, 200);
    let mut req = request(ExportMode::Separate, CutMode::Exact, Container::Mkv);
    let plan = rig.plan(&req);
    consent_all(&mut req, &plan, Consent::Reencode);
    rig.start(&req);
    rig.until(|e| match e {
        SessionEvent::ExportProgress(_, p) if matches!(p.phase, Phase::Reencoding) => Some(()),
        SessionEvent::ExportDone(_, r) => panic!("finished before the cancel: {r:?}"),
        _ => None,
    });
    rig.session.send(UiCommand::ExportCancel);
    let report = rig.done();
    assert!(report.cancelled, "{report:?}");
    assert!(outputs_in(rig.dir.path(), &rig.sources[0].path).is_empty());
}

#[test]
fn destination_exists_autonumber_never_overwrites() {
    if !x264_or_skip() {
        return;
    }
    let mut rig = Rig::new(Kind::ClosedGop, Cont::Mp4);
    rig.mark(0, 30, 90);
    let taken = rig.dir.path().join("ClosedGop-01.mp4");
    fs::write(&taken, b"mine").unwrap();
    let req = keyframe(ExportMode::Separate);
    let (plan, report) = rig.run(&req);
    assert_eq!(fs::read(&taken).unwrap(), b"mine");
    assert_ne!(report.outputs[0].path, taken);
    assert_ne!(plan.outputs[0].path.file_name(), taken.file_name());
    clean(&report.outputs[0].path);

    // A file that appears between planning and writing.
    let plan = rig.plan(&ExportRequest {
        request_id: 2,
        ..req
    });
    let late = plan.outputs[0].path.clone();
    let write = late.clone();
    let report = execute(
        &plan,
        once_at(0, move || fs::write(&write, b"late").unwrap()),
    );
    assert!(report.error.is_none(), "{report:?}");
    assert_eq!(fs::read(&late).unwrap(), b"late");
    assert_ne!(report.outputs[0].path, late);
    clean(&report.outputs[0].path);
}

#[test]
fn overwrite_keeps_old_file_if_new_write_fails() {
    if !x264_or_skip() {
        return;
    }
    let mut rig = Rig::new(Kind::ClosedGop, Cont::Mp4);
    rig.mark(0, 30, 90);
    let old = rig.dir.path().join("ClosedGop-01.mp4");
    fs::write(&old, b"old").unwrap();
    let mut req = keyframe(ExportMode::Separate);
    req.on_exists = OnExists::Overwrite;
    let plan = rig.plan(&req);
    assert_eq!(plan.outputs[0].path.file_name(), old.file_name());

    let source = rig.sources[0].path.clone();
    let original = fs::read(&source).unwrap();
    let modified = fs::metadata(&source).unwrap().modified().unwrap();
    let report = execute(&plan, once_at(0, move || append(&source)));
    assert!(
        matches!(report.outputs[0].parts[0].1, PartResult::Failed(_)),
        "{report:?}"
    );
    assert_eq!(fs::read(&old).unwrap(), b"old");
    assert!(part_files(rig.dir.path()).is_empty());

    let restored = &rig.sources[0].path;
    fs::write(restored, original).unwrap();
    let file = fs::OpenOptions::new().write(true).open(restored).unwrap();
    file.set_modified(modified).unwrap();
    drop(file);
    let (_, report) = rig.run(&ExportRequest {
        request_id: 2,
        ..req
    });
    assert_eq!(report.outputs[0].path.file_name(), old.file_name());
    clean(&old);
}

fn append(path: &Path) {
    use std::io::Write;
    fs::OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(&[0; 16])
        .unwrap();
}

fn failed_as_changed(report: &ExportReport) {
    for o in &report.outputs {
        assert!(
            matches!(
                o.parts[0].1,
                PartResult::Failed(MessageKey::ExportSourceChanged { .. })
            ),
            "{report:?}"
        );
    }
}

#[test]
fn source_modified_after_plan_fails_cleanly() {
    if !x264_or_skip() {
        return;
    }
    let mut rig = Rig::new(Kind::ClosedGop, Cont::Mp4);
    rig.mark(0, 30, 90);
    rig.mark(0, 150, 210);
    let req = keyframe(ExportMode::Separate);
    let plan = rig.plan(&req);
    assert!(plan.can_start(), "{:?}", plan.blockers);
    let source = rig.sources[0].path.clone();
    append(&source);

    let report = execute(&plan, |_| {});
    failed_as_changed(&report);
    assert!(outputs_in(rig.dir.path(), &source).is_empty());

    // Through the session the new plan refuses before anything is written.
    let report = rig.export(&req);
    assert!(
        report.error.is_some() && report.outputs.is_empty(),
        "{report:?}"
    );
    assert!(outputs_in(rig.dir.path(), &source).is_empty());
}

// Windows cannot delete an open file.
#[cfg(unix)]
#[test]
fn source_deleted_mid_export_reports_it_and_cleans_up() {
    if !x264_or_skip() {
        return;
    }
    let mut rig = Rig::new(Kind::ClosedGop, Cont::Mp4);
    rig.mark(0, 30, 90);
    rig.mark(0, 150, 210);
    rig.mark(0, 270, 330);
    let plan = rig.plan(&keyframe(ExportMode::Separate));
    assert!(plan.can_start(), "{:?}", plan.blockers);
    let source = rig.sources[0].path.clone();
    let gone = source.clone();
    let report = execute(&plan, once_at(1, move || fs::remove_file(&gone).unwrap()));

    assert!(matches!(
        report.outputs[0].parts[0].1,
        PartResult::Done { .. }
    ));
    clean(&report.outputs[0].path);
    for o in &report.outputs[1..] {
        assert!(matches!(o.parts[0].1, PartResult::Failed(_)), "{report:?}");
        assert!(!o.path.exists());
    }
    assert_eq!(outputs_in(rig.dir.path(), &source), ["ClosedGop-01.mp4"]);
}

#[cfg(unix)]
#[test]
fn read_only_source_dir_blocks_unless_working_folder_then_exports() {
    use std::os::unix::fs::PermissionsExt;
    if !x264_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let media = dir.path().join("media");
    fs::create_dir(&media).unwrap();
    let source = media.join("clip.mp4");
    fs::copy(&generate(Kind::ClosedGop, Cont::Mp4).path, &source).unwrap();
    let out = dir.path().join("out");
    fs::create_dir(&out).unwrap();
    let mut rig = Rig::open(dir, vec![source.clone()]);
    rig.mark(0, 30, 90);

    let mode = |m| fs::set_permissions(&media, fs::Permissions::from_mode(m)).unwrap();
    mode(0o555);
    let req = keyframe(ExportMode::Separate);
    let plan = rig.plan(&req);
    assert!(
        plan.blockers
            .iter()
            .any(|b| b.kind == BlockerKind::ReadOnlyDestination),
        "{:?}",
        plan.blockers
    );
    let report = rig.export(&req);
    assert!(report.error.is_some() && report.outputs.is_empty());

    let mut req = req;
    req.request_id = 2;
    req.location = OutputLocation::WorkingFolder;
    req.working_folder = Some(out.clone());
    let (_, report) = rig.run(&req);
    mode(0o755);
    assert_eq!(
        report.outputs[0].path.parent().unwrap().file_name(),
        out.file_name()
    );
    clean(&report.outputs[0].path);
    assert!(outputs_in(&media, &source).is_empty());
}

// Windows blocks these paths as longer than 260.
#[cfg(unix)]
#[test]
fn unicode_and_long_names_fit_volume_profile() {
    if !x264_or_skip() {
        return;
    }
    // 243 bytes and 110 UTF-16 units: the output suffix does not fit untouched.
    let stem = format!("{}{}", "zażółć 漢字 🎬".repeat(10), "xxx");
    assert!(stem.len() > 200 && stem.len() + 4 <= 255, "{}", stem.len());
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join(format!("{stem}.mp4"));
    fs::copy(&generate(Kind::ClosedGop, Cont::Mp4).path, &source).unwrap();
    let mut rig = Rig::open(dir, vec![source.clone()]);
    rig.mark(0, 30, 90);
    let id = rig.mark(0, 150, 210);
    rig.rename(id, &"Ünïcode 🎞 ".repeat(20));
    let mut req = keyframe(ExportMode::Separate);
    req.template = "${FILENAME}-${SEG_NUM}-${SEG_LABEL}${EXT}".into();
    let (_, report) = rig.run(&req);
    for o in &report.outputs {
        let name = o.path.file_name().unwrap().to_str().unwrap();
        assert!(name.len() <= 255 && name.ends_with(".mp4"), "{name}");
        clean(&o.path);
    }
    assert_ne!(report.outputs[0].path, report.outputs[1].path);
}

#[cfg(target_os = "macos")]
mod volumes {
    use std::io::Write;
    use std::process::Command;

    use super::*;

    /// A private disk image mounted inside a temp dir.
    struct Volume {
        mount: PathBuf,
        _dir: tempfile::TempDir,
    }

    impl Volume {
        fn new(fs_type: &str) -> Volume {
            let dir = tempfile::tempdir().unwrap();
            let image = dir.path().join("v.dmg");
            let mount = dir.path().join("m");
            fs::create_dir(&mount).unwrap();
            sharpcut_testmedia::hdiutil(&[
                "create",
                "-size",
                "48m",
                "-fs",
                fs_type,
                "-volname",
                "sctest",
                "-layout",
                "NONE",
                image.to_str().unwrap(),
            ]);
            sharpcut_testmedia::hdiutil(&[
                "attach",
                "-nobrowse",
                "-mountpoint",
                mount.to_str().unwrap(),
                image.to_str().unwrap(),
            ]);
            let mount = fs::canonicalize(mount).unwrap();
            Volume { mount, _dir: dir }
        }
    }

    impl Drop for Volume {
        fn drop(&mut self) {
            let _ = Command::new("hdiutil")
                .args(["detach", "-force"])
                .arg(&self.mount)
                .output();
        }
    }

    /// Fills the volume, then gives `spare` bytes back.
    fn fill(path: &Path, spare: u64) {
        let mut f = fs::File::create(path).unwrap();
        for size in [1 << 20, 1 << 16, 1 << 12] {
            let chunk = vec![1u8; size];
            while f.write_all(&chunk).and_then(|()| f.sync_data()).is_ok() {}
        }
        let len = f.metadata().unwrap().len();
        f.set_len(len - spare).unwrap();
    }

    #[test]
    fn disk_full_midway_discards_part_keeps_earlier_files_reports_message() {
        if !x264_or_skip() {
            return;
        }
        // No room at all, and room for the start of the file only.
        for spare in [0, 64 * 1024] {
            let volume = Volume::new("HFS+");
            let mut rig = Rig::new(Kind::Hd1080, Cont::Mp4);
            rig.mark(0, 0, 90);
            rig.mark(0, 30, 360);
            rig.mark(0, 90, 150);
            let mut req = keyframe(ExportMode::Separate);
            req.location = OutputLocation::WorkingFolder;
            req.working_folder = Some(volume.mount.clone());
            let plan = rig.plan(&req);
            assert!(plan.can_start(), "{:?}", plan.blockers);
            // The second file is an overwrite that must not happen.
            let old = plan.outputs[1].path.clone();
            fs::write(&old, b"old").unwrap();
            let mut plan = plan;
            plan.on_exists = OnExists::Overwrite;

            let filler = volume.mount.join("filler");
            let at = filler.clone();
            let report = execute(&plan, once_at(1, move || fill(&at, spare)));

            assert_eq!(report.error, Some(MessageKey::ExportDiskFull), "{report:?}");
            assert!(matches!(
                report.outputs[0].parts[0].1,
                PartResult::Done { .. }
            ));
            assert!(matches!(
                report.outputs[1].parts[0].1,
                PartResult::Failed(MessageKey::ExportDiskFull)
            ));
            assert!(matches!(report.outputs[2].parts[0].1, PartResult::Skipped));
            assert_eq!(fs::read(&old).unwrap(), b"old");
            assert!(part_files(&volume.mount).is_empty());
            assert!(!plan.outputs[2].path.exists());
            fs::remove_file(&filler).unwrap();
            clean(&report.outputs[0].path);
        }
    }

    /// The source lives on the volume that fills up. Whatever the export wrote is gone and the source is byte for byte what it was.
    #[test]
    fn disk_full_on_the_sources_own_volume_leaves_no_output_and_the_source_intact() {
        if !x264_or_skip() {
            return;
        }
        for (mode, cut) in [
            (ExportMode::Merge, CutMode::Keyframe),
            (ExportMode::Merge, CutMode::Exact),
            (ExportMode::Separate, CutMode::Exact),
        ] {
            let volume = Volume::new("HFS+");
            let source = volume.mount.join("clip.mp4");
            fs::copy(&generate(Kind::ClosedGop, Cont::Mp4).path, &source).unwrap();
            let before = fs::read(&source).unwrap();
            let mut rig = Rig::open(tempfile::tempdir().unwrap(), vec![source.clone()]);
            rig.mark(0, 45, 100);
            rig.mark(0, 220, 280);
            let mut req = request(mode, cut, Container::Mp4);
            req.location = OutputLocation::NextToSource;
            let first = rig.plan(&req);
            consent_all(&mut req, &first, Consent::Reencode);
            let plan = rig.plan(&req);
            assert!(plan.can_start(), "{:?}", plan.blockers);

            let filler = volume.mount.join("filler");
            let at = filler.clone();
            let report = execute(&plan, once_at(0, move || fill(&at, 0)));

            assert_eq!(report.error, Some(MessageKey::ExportDiskFull), "{report:?}");
            for o in &report.outputs {
                for (_, r) in &o.parts {
                    assert!(!matches!(r, PartResult::Done { .. }), "{report:?}");
                }
            }
            assert_eq!(fs::read(&source).unwrap(), before, "{mode:?} {cut:?}");
            for o in &plan.outputs {
                assert!(!o.path.exists(), "{:?}", o.path);
            }
            assert!(part_files(&volume.mount).is_empty());
            assert_eq!(outputs_in(&volume.mount, &source), ["filler"]);
        }
    }

    #[test]
    fn exfat_volume_exports_and_is_detected() {
        if !x264_or_skip() {
            return;
        }
        let volume = Volume::new("ExFAT");
        let source = volume.mount.join("clip.mp4");
        fs::copy(&generate(Kind::ClosedGop, Cont::Mp4).path, &source).unwrap();
        let mut rig = Rig::open(tempfile::tempdir().unwrap(), vec![source.clone()]);
        rig.mark(0, 30, 90);
        rig.mark(0, 150, 210);
        let mut req = keyframe(ExportMode::Separate);
        // 280 bytes but 140 UTF-16 units: fits exFAT, not a byte-counting volume.
        req.template = format!("{}-${{SEG_NUM}}${{EXT}}", "🎬".repeat(70));
        let (plan, report) = rig.run(&req);
        let dest = plan.dest.unwrap();
        assert!(
            dest.fs_label.to_ascii_lowercase().contains("exfat"),
            "{dest:?}"
        );
        for o in &report.outputs {
            let name = o.path.file_name().unwrap().to_str().unwrap();
            assert!(name.encode_utf16().count() <= 255, "{name}");
            clean(&o.path);
        }
        assert!(part_files(&volume.mount).is_empty());
    }
}
