use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use sharpcut_engine::export::ExportExecutor;
use sharpcut_engine::export::run::MediaExecutor;
use sharpcut_engine::export::types::*;
use sharpcut_engine::job::{CancelToken, JobCtx};
use sharpcut_engine::messages::MessageKey;
use sharpcut_engine::store::MediaIdentity;
use sharpcut_engine::{ClipId, SegmentId};
use sharpcut_media::export::cutplan::plan_video_cut;
use sharpcut_media::export::index::scan_packets;
use sharpcut_media::export::{Container, CutMode, SnapMode, StreamType, VideoMethod};
use sharpcut_media::{Timestamp, probe};
use sharpcut_testmedia::{Cont, Fixture, Kind, assert_clean, assert_frames, generate, inspect};

fn never() -> bool {
    false
}

struct Rig {
    fixture: Fixture,
    out: tempfile::TempDir,
    source: SourcePlan,
}

fn rig(kind: Kind, cont: Cont) -> Rig {
    let fixture = generate(kind, cont);
    let info = probe(&fixture.path).unwrap();
    let index = scan_packets(&fixture.path, &never).unwrap();
    let video_stream = info.video.as_ref().unwrap().index;
    let mut streams = vec![(video_stream, StreamType::Video)];
    streams.extend(
        index
            .streams
            .iter()
            .filter(|s| s.kind == StreamType::Audio)
            .map(|s| (s.stream, s.kind)),
    );
    let on_disk = MediaIdentity::of(&fixture.path).unwrap();
    let source = SourcePlan {
        size: on_disk.size,
        mtime_unix_ms: on_disk.mtime_unix_ms,
        clip: ClipId(0),
        path: fixture.path.clone(),
        origin: info.start,
        index: Arc::new(index),
        video_stream,
        video: sharpcut_engine::export::planner::VideoParams {
            stream: video_stream,
            codec: "h264".into(),
            width: 320,
            height: 240,
            pix_fmt: "yuv420p".into(),
            frame_rate: (30, 1),
            extradata: Vec::new(),
            hdr: false,
            display: Default::default(),
            encoder: Ok("libx264".into()),
            unsupported_in: Vec::new(),
        },
        streams,
    };
    Rig {
        fixture,
        out: tempfile::tempdir().unwrap(),
        source,
    }
}

impl Rig {
    /// Segment time of frame `n` of the 30 fps fixtures.
    fn frame(&self, n: i64) -> Timestamp {
        let v = self
            .source
            .index
            .streams
            .iter()
            .find(|s| s.stream == self.source.video_stream)
            .unwrap();
        let mut times: Vec<i64> = v.packets.iter().filter_map(|p| p.time()).collect();
        times.sort_unstable();
        let origin = self.source.origin.rescale(v.time_base).pts;
        Timestamp::new(times[n as usize] - origin, v.time_base)
    }

    fn part(&self, segment: u64, from: i64, to: i64, mode: CutMode, edit_list: bool) -> PartPlan {
        let v = self
            .source
            .index
            .streams
            .iter()
            .find(|s| s.stream == self.source.video_stream)
            .unwrap();
        let mut cut = plan_video_cut(
            v,
            self.source.origin,
            self.frame(from),
            self.frame(to),
            mode,
            SnapMode::Before,
            edit_list,
        );
        if let VideoMethod::BoundaryReencode { frames, .. } = cut.method {
            cut.method = VideoMethod::BoundaryReencode {
                frames,
                codec: "h264".into(),
                encoder: "libx264".into(),
            };
        }
        PartPlan {
            segment: SegmentId(segment),
            clip: self.source.clip,
            requested_start: self.frame(from),
            actual_start: cut.actual_start,
            end: self.frame(to),
            video: cut.method.clone(),
            cut,
            title: format!("Part {segment}"),
            audio_offset_us: 0,
            est_bytes: 100_000,
        }
    }

    fn keyframe(&self, segment: u64, from: i64, to: i64) -> PartPlan {
        self.part(segment, from, to, CutMode::Keyframe, false)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.out.path().join(name)
    }

    fn plan(&self, mode: ExportMode, outputs: Vec<(&str, Vec<PartPlan>)>) -> ExportPlan {
        let container = match self.fixture.path.extension().unwrap().to_str().unwrap() {
            "mkv" => Container::Mkv,
            "ts" => Container::MpegTs,
            "mov" => Container::Mov,
            _ => Container::Mp4,
        };
        let outputs: Vec<OutputPlan> = outputs
            .into_iter()
            .map(|(name, parts)| OutputPlan {
                file_name: name.into(),
                path: self.path(name),
                est_bytes: parts.iter().map(|p| p.est_bytes).sum(),
                parts,
                collides: false,
            })
            .collect();
        ExportPlan {
            request_id: 1,
            mode,
            container,
            on_exists: OnExists::AutoNumber,
            chapters: false,
            sources: vec![self.source.clone()],
            protected: vec![self.fixture.path.clone()],
            est_total_bytes: outputs.iter().map(|o| o.est_bytes).sum(),
            outputs,
            streams: Vec::new(),
            consent_needed: Vec::new(),
            blockers: Vec::new(),
            log: None,
            reencode: None,
            warnings: Vec::new(),
            template_issues: Vec::new(),
            dest: None,
            chapters_supported: true,
        }
    }

    fn files(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.out.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            // exFAT and SMB add these on macOS.
            .filter(|n| !n.starts_with("._"))
            .collect();
        names.sort();
        names
    }
}

fn run_with(
    plan: &ExportPlan,
    cancel: CancelToken,
    on_progress: impl Fn(&ExportProgress) + Send + Sync + 'static,
) -> ExportReport {
    let ctx = JobCtx::new(cancel, Box::new(move |p: ExportProgress| on_progress(&p)));
    MediaExecutor.run(plan, &ctx)
}

fn run(plan: &ExportPlan) -> ExportReport {
    run_with(plan, CancelToken::new(), |_| {})
}

fn frames_of(path: &Path, expect: std::ops::Range<u32>) {
    let f = inspect(path);
    assert_clean(&f);
    assert_frames(&f, expect);
}

fn done(r: &ExportReport) -> usize {
    r.outputs
        .iter()
        .flat_map(|o| &o.parts)
        .filter(|(_, p)| matches!(p, PartResult::Done { .. }))
        .count()
}

fn with_log(mut plan: ExportPlan) -> ExportPlan {
    plan.log = Some(LogOptions {
        cut_mode: CutMode::Keyframe,
        snap: SnapMode::Before,
    });
    plan
}

/// Its cut names no packets, so writing it fails.
fn broken(mut p: PartPlan) -> PartPlan {
    p.cut.end_pos = p.cut.first_pos;
    p
}

#[test]
fn separate_keyframe_two_segments_two_files_counters_match_plan() {
    let r = rig(Kind::ClosedGop, Cont::Mp4);
    let plan = r.plan(
        ExportMode::Separate,
        vec![
            ("a.mp4", vec![r.keyframe(1, 30, 90)]),
            ("b.mp4", vec![r.keyframe(2, 160, 210)]),
        ],
    );
    let report = run(&plan);
    assert!(report.error.is_none() && !report.cancelled, "{report:?}");
    assert_eq!(done(&report), 2);
    assert_eq!(r.files(), ["a.mp4", "b.mp4"]);
    frames_of(&r.path("a.mp4"), 30..90);
    frames_of(&r.path("b.mp4"), 150..210);
    assert_eq!(
        report.outputs[0].bytes,
        std::fs::metadata(r.path("a.mp4")).unwrap().len()
    );
}

#[test]
fn merge_reorders_segments_in_list_order() {
    let r = rig(Kind::ClosedGop, Cont::Mkv);
    let plan = r.plan(
        ExportMode::Merge,
        vec![(
            "m.mkv",
            vec![r.keyframe(2, 150, 210), r.keyframe(1, 30, 90)],
        )],
    );
    let report = run(&plan);
    assert_eq!(done(&report), 2, "{report:?}");
    let f = inspect(&r.path("m.mkv"));
    let got: Vec<u32> = f.frame_counters.iter().map(|c| c.unwrap()).collect();
    let want: Vec<u32> = (150..210).chain(30..90).collect();
    assert_eq!(got, want);
    assert_eq!(f.decode_errors, 0);
    assert_eq!(f.dts_errors, 0);
}

#[test]
fn edit_list_hides_the_lead_in_and_ends_at_the_cut() {
    let r = rig(Kind::ClosedGop, Cont::Mp4);
    let part = r.part(1, 40, 80, CutMode::Exact, true);
    assert!(matches!(part.video, VideoMethod::EditList { .. }));
    let report = run(&r.plan(ExportMode::Separate, vec![("e.mp4", vec![part])]));
    assert!(report.error.is_none(), "{report:?}");
    let f = inspect(&r.path("e.mp4"));
    let got: Vec<u32> = f.frame_counters.iter().map(|c| c.unwrap()).collect();
    assert_eq!(got, (40..80).collect::<Vec<_>>());
}

#[test]
fn boundary_reencode_starts_on_the_requested_frame() {
    let r = rig(Kind::ClosedGop, Cont::Mkv);
    let part = r.part(1, 40, 90, CutMode::Exact, false);
    assert!(matches!(part.video, VideoMethod::BoundaryReencode { .. }));
    let report = run(&r.plan(ExportMode::Separate, vec![("x.mkv", vec![part])]));
    assert!(report.error.is_none(), "{report:?}");
    frames_of(&r.path("x.mkv"), 40..90);
}

#[test]
fn report_lists_method_per_segment() {
    let r = rig(Kind::ClosedGop, Cont::Mp4);
    let plan = r.plan(
        ExportMode::Separate,
        vec![
            ("a.mp4", vec![r.keyframe(1, 30, 90)]),
            ("b.mp4", vec![r.keyframe(2, 160, 210)]),
        ],
    );
    let report = run(&plan);
    let methods: Vec<(u64, VideoMethod)> = report
        .outputs
        .iter()
        .flat_map(|o| &o.parts)
        .map(|(id, p)| match p {
            PartResult::Done { method, .. } => (id.0, method.clone()),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        methods,
        [(1, VideoMethod::Copy), (2, VideoMethod::KeyframeSnap)]
    );
}

#[test]
fn progress_is_monotonic_and_ends_at_one() {
    let r = rig(Kind::ClosedGop, Cont::Mp4);
    let plan = r.plan(
        ExportMode::Separate,
        vec![
            ("a.mp4", vec![r.keyframe(1, 0, 90)]),
            ("b.mp4", vec![r.keyframe(2, 150, 299)]),
        ],
    );
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    run_with(&plan, CancelToken::new(), move |p| {
        sink.lock().unwrap().push(p.clone())
    });
    let seen = seen.lock().unwrap();
    assert!(seen.len() > 2);
    assert!(seen.windows(2).all(|w| w[0].fraction <= w[1].fraction));
    assert!(seen.windows(2).all(|w| w[0].output <= w[1].output));
    assert_eq!(seen.first().unwrap().output, 0);
    assert_eq!(seen.last().unwrap().output, 1);
    assert!(seen.iter().all(|p| p.outputs_total == 2));
    assert_eq!(seen.last().unwrap().fraction, 1.0);
}

#[test]
fn cancel_removes_running_part_keeps_finished() {
    let r = rig(Kind::ClosedGop, Cont::Mp4);
    let plan = r.plan(
        ExportMode::Separate,
        vec![
            ("a.mp4", vec![r.keyframe(1, 0, 90)]),
            ("b.mp4", vec![r.keyframe(2, 90, 180)]),
            ("c.mp4", vec![r.keyframe(3, 180, 270)]),
        ],
    );
    let cancel = CancelToken::new();
    let token = cancel.clone();
    let report = run_with(&plan, cancel, move |p| {
        if p.output == 1 {
            token.cancel();
        }
    });
    assert!(report.cancelled);
    assert_eq!(r.files(), ["a.mp4"]);
    assert_eq!(done(&report), 1);
    assert!(matches!(report.outputs[1].parts[0].1, PartResult::Skipped));
    assert!(matches!(report.outputs[2].parts[0].1, PartResult::Skipped));
}

#[test]
fn failure_in_one_separate_part_does_not_stop_the_rest() {
    let r = rig(Kind::ClosedGop, Cont::Mp4);
    let plan = r.plan(
        ExportMode::Separate,
        vec![
            ("a.mp4", vec![broken(r.keyframe(1, 0, 90))]),
            ("b.mp4", vec![r.keyframe(2, 90, 180)]),
        ],
    );
    let report = run(&plan);
    assert!(matches!(
        report.outputs[0].parts[0].1,
        PartResult::Failed(_)
    ));
    assert_eq!(done(&report), 1);
    assert_eq!(r.files(), ["b.mp4"]);
}

#[test]
fn merge_failure_leaves_no_part() {
    let r = rig(Kind::ClosedGop, Cont::Mp4);
    let plan = r.plan(
        ExportMode::Merge,
        vec![(
            "m.mp4",
            vec![r.keyframe(1, 0, 90), broken(r.keyframe(2, 90, 180))],
        )],
    );
    let report = run(&plan);
    assert!(report.error.is_some());
    assert!(r.files().is_empty(), "{:?}", r.files());
    assert!(matches!(report.outputs[0].parts[0].1, PartResult::Skipped));
    assert!(matches!(
        report.outputs[0].parts[1].1,
        PartResult::Failed(_)
    ));
}

#[test]
fn overwrite_replaces_only_after_success() {
    let r = rig(Kind::ClosedGop, Cont::Mp4);
    std::fs::write(r.path("a.mp4"), b"old").unwrap();
    let mut plan = r.plan(
        ExportMode::Separate,
        vec![("a.mp4", vec![broken(r.keyframe(1, 0, 90))])],
    );
    plan.on_exists = OnExists::Overwrite;
    run(&plan);
    assert_eq!(std::fs::read(r.path("a.mp4")).unwrap(), b"old");
    assert_eq!(r.files(), ["a.mp4"]);

    plan.outputs[0].parts = vec![r.keyframe(1, 0, 90)];
    let report = run(&plan);
    assert!(report.error.is_none(), "{report:?}");
    frames_of(&r.path("a.mp4"), 0..90);
    assert_eq!(r.files(), ["a.mp4"]);
}

#[test]
fn a_file_that_appeared_after_planning_is_kept_and_the_output_renamed() {
    let r = rig(Kind::ClosedGop, Cont::Mp4);
    std::fs::write(r.path("a.mp4"), b"old").unwrap();
    let plan = r.plan(
        ExportMode::Separate,
        vec![("a.mp4", vec![r.keyframe(1, 0, 90)])],
    );
    let report = run(&plan);
    assert_eq!(std::fs::read(r.path("a.mp4")).unwrap(), b"old");
    assert_eq!(report.outputs[0].path, r.path("a (1).mp4"));
    frames_of(&r.path("a (1).mp4"), 0..90);
}

#[test]
fn a_source_is_never_written_over() {
    let r = rig(Kind::ClosedGop, Cont::Mp4);
    let mut plan = r.plan(
        ExportMode::Separate,
        vec![("a.mp4", vec![r.keyframe(1, 0, 90)])],
    );
    plan.on_exists = OnExists::Overwrite;
    plan.outputs[0].path = r.fixture.path.clone();
    let before = std::fs::metadata(&r.fixture.path).unwrap().len();
    let report = run(&plan);
    assert!(matches!(
        report.outputs[0].parts[0].1,
        PartResult::Failed(MessageKey::ExportFailed { .. })
    ));
    assert_eq!(std::fs::metadata(&r.fixture.path).unwrap().len(), before);
}

#[test]
fn chapters_written_for_merge_relative_to_output() {
    let r = rig(Kind::ClosedGop, Cont::Mkv);
    let mut plan = r.plan(
        ExportMode::Merge,
        vec![(
            "m.mkv",
            vec![r.keyframe(2, 150, 210), r.keyframe(1, 30, 75)],
        )],
    );
    plan.chapters = true;
    let report = run(&plan);
    assert!(report.error.is_none(), "{report:?}");
    let chapters = inspect(&r.path("m.mkv")).chapters;
    let titles: Vec<&str> = chapters.iter().map(|c| c.2.as_str()).collect();
    assert_eq!(titles, ["Part 2", "Part 1"]);
    let near = |a: i64, b: i64| (a - b).abs() < 2_000;
    assert!(
        near(chapters[0].0, 0) && near(chapters[0].1, 2_000_000),
        "{chapters:?}"
    );
    assert!(
        near(chapters[1].0, 2_000_000) && near(chapters[1].1, 3_500_000),
        "{chapters:?}"
    );
}

#[test]
fn a_source_that_changed_since_planning_fails_the_output_and_keeps_the_old_file() {
    let r = rig(Kind::ClosedGop, Cont::Mp4);
    std::fs::write(r.path("a.mp4"), b"old").unwrap();
    let mut plan = r.plan(
        ExportMode::Separate,
        vec![("a.mp4", vec![r.keyframe(1, 0, 90)])],
    );
    plan.on_exists = OnExists::Overwrite;
    let clip = r.fixture.path.file_name().unwrap().to_string_lossy();
    let changed = MessageKey::ExportSourceChanged { clip: clip.into() };
    for stale in [
        |s: &mut SourcePlan| s.size += 1,
        |s: &mut SourcePlan| s.mtime_unix_ms -= 1000,
    ] {
        plan.sources = vec![r.source.clone()];
        stale(&mut plan.sources[0]);
        let report = run(&plan);
        let PartResult::Failed(key) = &report.outputs[0].parts[0].1 else {
            panic!("{report:?}");
        };
        assert_eq!(*key, changed);
        assert_eq!(std::fs::read(r.path("a.mp4")).unwrap(), b"old");
        assert_eq!(r.files(), ["a.mp4"]);
    }
}

#[test]
fn a_keyframe_cut_in_mp4_hides_the_reference_frame_past_the_end() {
    let r = rig(Kind::BFrames, Cont::Mp4);
    let part = r.keyframe(1, 30, 50);
    let report = run(&r.plan(ExportMode::Separate, vec![("t.mp4", vec![part])]));
    assert!(report.error.is_none(), "{report:?}");
    let f = inspect(&r.path("t.mp4"));
    let got: Vec<u32> = f.frame_counters.iter().map(|c| c.unwrap()).collect();
    assert_eq!(got, (30..50).collect::<Vec<_>>());
}

#[test]
fn a_failed_output_is_logged_with_the_reason() {
    let r = rig(Kind::ClosedGop, Cont::Mp4);
    let plan = with_log(r.plan(
        ExportMode::Separate,
        vec![("f.mp4", vec![broken(r.keyframe(1, 30, 90))])],
    ));
    let report = run(&plan);
    let PartResult::Failed(key) = &report.outputs[0].parts[0].1 else {
        panic!("{report:?}");
    };
    let log = std::fs::read_to_string(r.path("f.mp4.log")).unwrap();
    assert!(log.contains("Result: failed: "), "{log}");
    assert!(log.contains("  Error: "), "{log}");
    assert!(!log.contains('{'), "{key:?} {log}");
}

#[test]
fn cancelled_outputs_are_logged() {
    let r = rig(Kind::ClosedGop, Cont::Mp4);
    let plan = with_log(r.plan(
        ExportMode::Separate,
        vec![
            ("a.mp4", vec![r.keyframe(1, 30, 90)]),
            ("b.mp4", vec![r.keyframe(2, 150, 210)]),
        ],
    ));
    let cancel = CancelToken::new();
    cancel.cancel();
    let report = run_with(&plan, cancel, |_| {});
    assert!(report.cancelled);
    assert_eq!(r.files(), ["a.mp4.log", "b.mp4.log"]);
    let log = std::fs::read_to_string(r.path("b.mp4.log")).unwrap();
    assert!(log.contains("Result: cancelled"), "{log}");
}
