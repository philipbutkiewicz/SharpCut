//! Export with the Re-encode toggle on, through a real session.

mod export_rig;
mod support;

use std::path::PathBuf;
use std::process::Command;

use export_rig::{Rig, clean, counters, request};
use sharpcut_engine::export::ExportExecutor;
use sharpcut_engine::export::run::MediaExecutor;
use sharpcut_engine::export::types::*;
use sharpcut_engine::job::{CancelToken, JobCtx};
use sharpcut_engine::messages::MessageKey;
use sharpcut_engine::tools::TranscodeOptions;
use sharpcut_media::export::streams::probe_streams;
use sharpcut_media::export::{Container, CutMode, StreamType, VideoMethod};
use sharpcut_media::transcode::{AudioTarget, VideoCodec};
use sharpcut_testmedia::{
    Cont, Cut, EVEN_CUT, Kind, StreamKind, cropped_clip, ffmpeg_bin, generate,
};

fn reencoded(mode: ExportMode, container: Container) -> ExportRequest {
    let mut req = request(mode, CutMode::Keyframe, container);
    req.reencode = Some(TranscodeOptions {
        container,
        ..Default::default()
    });
    req
}

fn aac(mut req: ExportRequest) -> ExportRequest {
    if let Some(o) = &mut req.reencode {
        o.audio = AudioTarget::Encode {
            codec: sharpcut_media::transcode::AudioCodec::Aac,
            kbps: 128,
            channels: None,
            sample_rate: None,
        };
    }
    req
}

fn has(plan: &ExportPlan, kind: BlockerKind) -> bool {
    plan.blockers.iter().any(|b| b.kind == kind)
}

fn all_reencoded(plan: &ExportPlan) -> bool {
    plan.outputs
        .iter()
        .flat_map(|o| &o.parts)
        .all(|p| matches!(p.video, VideoMethod::Reencode { .. }))
}

/// A ClosedGop file whose audio is stereo.
fn stereo(dir: &tempfile::TempDir) -> PathBuf {
    let from = generate(Kind::ClosedGop, Cont::Mp4);
    let to = dir.path().join("stereo.mp4");
    let status = Command::new(ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "error", "-i"])
        .arg(&from.path)
        .args(["-c:v", "copy", "-c:a", "aac", "-ac", "2"])
        .arg(&to)
        .status()
        .unwrap();
    assert!(status.success());
    to
}

#[test]
fn toggle_off_plans_copy_as_before() {
    let mut rig = Rig::new(Kind::ClosedGop, Cont::Mp4);
    rig.mark(0, 30, 90);
    let plan = rig.plan(&request(
        ExportMode::Separate,
        CutMode::Keyframe,
        Container::Mp4,
    ));
    assert!(plan.reencode.is_none());
    assert_eq!(plan.outputs[0].parts[0].video, VideoMethod::Copy);
}

#[test]
fn reencode_removes_the_incompatible_merge_block() {
    let mut rig = Rig::of(&[(Kind::ClosedGop, Cont::Mp4), (Kind::Ntsc2997, Cont::Mp4)]);
    rig.mark(0, 30, 90);
    rig.mark(1, 30, 90);
    let mut copy = request(ExportMode::Merge, CutMode::Keyframe, Container::Mp4);
    assert!(has(&rig.plan(&copy), BlockerKind::MergeIncompatible));

    copy = reencoded(ExportMode::Merge, Container::Mp4);
    copy.request_id = 2;
    let (plan, _) = rig.run(&copy);
    assert!(all_reencoded(&plan));
    assert!(
        plan.warnings
            .iter()
            .any(|w| matches!(w, MessageKey::ExportJoinMatched { .. })),
        "{:?}",
        plan.warnings
    );
}

/// Both show the same picture; only a copy cannot join them.
#[test]
fn a_reencoded_join_does_not_convert_a_clip_for_its_crop() {
    let dir = tempfile::tempdir().unwrap();
    let none = Cut {
        top: 0,
        bottom: 0,
        left: 0,
        right: 0,
    };
    let codec = ["-c:v", "libx264", "-pix_fmt", "yuv420p", "-g", "25"];
    let paths = [("plain.mp4", none), ("cropped.mp4", EVEN_CUT)]
        .map(|(name, cut)| cropped_clip(&dir.path().join(name), (320, 240), cut, &codec));
    let mut rig = Rig::open(dir, paths.to_vec());
    rig.mark(0, 0, 25);
    rig.mark(1, 0, 25);
    let copy = request(ExportMode::Merge, CutMode::Keyframe, Container::Mp4);
    assert!(has(&rig.plan(&copy), BlockerKind::MergeIncompatible));

    let mut join = reencoded(ExportMode::Merge, Container::Mp4);
    join.request_id = 2;
    let plan = rig.plan(&join);
    assert!(plan.blockers.is_empty(), "{:?}", plan.blockers);
    assert!(
        !plan
            .warnings
            .iter()
            .any(|w| matches!(w, MessageKey::ExportJoinMatched { .. })),
        "{:?}",
        plan.warnings
    );
}

#[test]
fn a_copied_merge_of_hevc_open_gop_parts_is_blocked() {
    let mut rig = Rig::new(Kind::OpenGopHevc, Cont::Mkv);
    rig.mark(0, 0, 30);
    rig.mark(0, 180, 210);
    let merge = request(ExportMode::Merge, CutMode::Keyframe, Container::Mkv);
    let plan = rig.plan(&merge);
    assert!(
        plan.blockers
            .iter()
            .any(|b| matches!(b.message, MessageKey::ExportMergeOpenGop { .. })),
        "{:?}",
        plan.blockers
    );
}

#[test]
fn reencode_removes_the_open_gop_block() {
    let mut rig = Rig::new(Kind::OpenGopHevc, Cont::Mkv);
    rig.mark(0, 40, 90);
    let copy = request(ExportMode::Separate, CutMode::Exact, Container::Mkv);
    assert!(!rig.plan(&copy).can_start());

    let mut req = reencoded(ExportMode::Separate, Container::Mkv);
    req.cut_mode = CutMode::Exact;
    req.request_id = 2;
    let plan = rig.plan(&req);
    assert!(plan.can_start(), "{:?}", plan.blockers);
    assert!(plan.consent_needed.is_empty());
    assert!(all_reencoded(&plan));
}

#[test]
fn reencode_cut_is_frame_exact_separate_and_merge() {
    let mut rig = Rig::new(Kind::ClosedGop, Cont::Mp4);
    rig.mark(0, 40, 90);
    rig.mark(0, 155, 200);

    let (plan, report) = rig.run(&reencoded(ExportMode::Separate, Container::Mp4));
    assert!(all_reencoded(&plan));
    for part in plan.outputs.iter().flat_map(|o| &o.parts) {
        assert_eq!(part.actual_start, part.requested_start);
    }
    assert_eq!(
        counters(&clean(&report.outputs[0].path)),
        (40..90).collect::<Vec<_>>()
    );
    assert_eq!(
        counters(&clean(&report.outputs[1].path)),
        (155..200).collect::<Vec<_>>()
    );

    let mut req = reencoded(ExportMode::Merge, Container::Mp4);
    req.request_id = 2;
    let (_, report) = rig.run(&req);
    let want: Vec<u32> = (40..90).chain(155..200).collect();
    let file = clean(&report.outputs[0].path);
    assert_eq!(counters(&file), want);
}

#[test]
fn dropped_subtitle_listed_before_start() {
    let mut rig = Rig::new(Kind::SubtitleTrack, Cont::Mkv);
    rig.mark(0, 30, 90);
    let req = reencoded(ExportMode::Separate, Container::Mp4);
    let plan = rig.plan(&req);
    assert!(plan.can_start(), "{:?}", plan.blockers);
    let subtitle = plan
        .streams
        .iter()
        .find(|s| s.kind == StreamType::Subtitle)
        .unwrap();
    assert_eq!(subtitle.action, StreamAction::Drop);
    assert!(!subtitle.compatible);
    assert!(
        plan.warnings
            .iter()
            .any(|w| matches!(w, MessageKey::ToolStreamDropped { .. })),
        "{:?}",
        plan.warnings
    );
    let (_, report) = rig.run(&req);
    let facts = clean(&report.outputs[0].path);
    assert_eq!(facts.streams.len(), 2);
}

#[test]
fn extra_and_missing_audio_in_a_join_are_shown() {
    let mut rig = Rig::of(&[(Kind::ClosedGop, Cont::Mp4), (Kind::TwoAudio, Cont::Mp4)]);
    rig.mark(0, 30, 90);
    rig.mark(1, 30, 90);
    let plan = rig.plan(&reencoded(ExportMode::Merge, Container::Mp4));
    assert!(plan.can_start(), "{:?}", plan.blockers);
    assert!(
        plan.warnings
            .iter()
            .any(|w| matches!(w, MessageKey::ToolStreamDropped { .. })),
        "{:?}",
        plan.warnings
    );
}

#[test]
fn copied_audio_cannot_fill_a_missing_track() {
    let mut rig = Rig::of(&[(Kind::TwoAudio, Cont::Mp4), (Kind::ClosedGop, Cont::Mp4)]);
    rig.mark(0, 30, 90);
    rig.mark(1, 30, 90);
    let copy = reencoded(ExportMode::Merge, Container::Mp4);
    let plan = rig.plan(&copy);
    assert!(has(&plan, BlockerKind::MergeIncompatible));

    let mut req = aac(reencoded(ExportMode::Merge, Container::Mp4));
    req.request_id = 2;
    let (plan, report) = rig.run(&req);
    assert!(plan.warnings.contains(&MessageKey::ToolMatchRules));
    let file = clean(&report.outputs[0].path);
    let audio = file.streams.iter().filter(|s| s.kind == StreamKind::Audio);
    assert_eq!(audio.count(), 2);
}

#[test]
fn downmixed_channels_are_shown() {
    let dir = tempfile::tempdir().unwrap();
    let mono = dir.path().join("mono.mp4");
    std::fs::copy(&generate(Kind::ClosedGop, Cont::Mp4).path, &mono).unwrap();
    let two = stereo(&dir);
    let mut rig = Rig::open(dir, vec![mono, two]);
    rig.mark(0, 30, 90);
    rig.mark(1, 30, 90);
    let plan = rig.plan(&reencoded(ExportMode::Merge, Container::Mp4));
    assert!(has(&plan, BlockerKind::MergeIncompatible));

    let mut req = aac(reencoded(ExportMode::Merge, Container::Mp4));
    req.request_id = 2;
    let (plan, _) = rig.run(&req);
    assert!(
        plan.warnings.contains(&MessageKey::ExportDownmixed {
            clip: "stereo.mp4".into(),
            from: 2,
            to: 1,
        }),
        "{:?}",
        plan.warnings
    );
}

#[test]
fn chapters_of_a_reencoded_merge_follow_the_parts() {
    let mut rig = Rig::new(Kind::ClosedGop, Cont::Mp4);
    let a = rig.mark(0, 30, 90);
    rig.rename(a, "one");
    rig.mark(0, 150, 180);
    let (_, report) = rig.run(&reencoded(ExportMode::Merge, Container::Mp4));
    let facts = clean(&report.outputs[0].path);
    assert_eq!(facts.chapters.len(), 2, "{:?}", facts.chapters);
}

#[test]
fn a_failed_encoder_is_named_and_leaves_no_file() {
    let mut rig = Rig::new(Kind::ClosedGop, Cont::Mp4);
    rig.mark(0, 30, 90);
    let mut plan = rig.plan(&reencoded(ExportMode::Separate, Container::Mp4));
    plan.reencode.as_mut().unwrap().encoder = Some("h264_nvenc_missing".into());
    let ctx = JobCtx::new(CancelToken::new(), Box::new(|_| {}));
    let report = MediaExecutor.run(&plan, &ctx);
    assert!(
        matches!(
            &report.outputs[0].parts[0].1,
            PartResult::Failed(MessageKey::ToolEncoderFailed { .. })
        ),
        "{report:?}"
    );
    assert!(!plan.outputs[0].path.exists());
}

#[test]
fn an_unticked_attachment_is_not_carried() {
    let dir = tempfile::tempdir().unwrap();
    let from = generate(Kind::ClosedGop, Cont::Mkv);
    std::fs::write(dir.path().join("a.ttf"), [7u8; 300]).unwrap();
    let to = dir.path().join("font.mkv");
    let status = Command::new(ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "error", "-i"])
        .arg(&from.path)
        .args(["-map", "0", "-c", "copy", "-attach"])
        .arg(dir.path().join("a.ttf"))
        .args(["-metadata:s:t", "mimetype=font/ttf"])
        .arg(&to)
        .status()
        .unwrap();
    assert!(status.success());
    let mut rig = Rig::open(dir, vec![to]);
    rig.mark(0, 30, 90);
    let mut req = reencoded(ExportMode::Separate, Container::Mkv);
    let attachments = |req: &ExportRequest, rig: &mut Rig| {
        let plan = rig.plan(req);
        let ctx = JobCtx::new(CancelToken::new(), Box::new(|_| {}));
        let report = MediaExecutor.run(&plan, &ctx);
        assert!(
            matches!(report.outputs[0].parts[0].1, PartResult::Done { .. }),
            "{report:?}"
        );
        let count = probe_streams(&plan.outputs[0].path)
            .unwrap()
            .iter()
            .filter(|s| s.kind == StreamType::Attachment)
            .count();
        std::fs::remove_file(&plan.outputs[0].path).unwrap();
        count
    };
    assert_eq!(attachments(&req, &mut rig), 1);
    let font = probe_streams(&rig.sources[0].path)
        .unwrap()
        .iter()
        .find(|s| s.kind == StreamType::Attachment)
        .unwrap()
        .index;
    let clip = rig.segments[0].clip;
    let key = StreamKey { clip, index: font };
    req.streams.insert(key, StreamAction::Drop);
    assert_eq!(attachments(&req, &mut rig), 0);
}

#[test]
fn a_preset_size_follows_each_separate_files_shape() {
    let dir = tempfile::tempdir().unwrap();
    let wide = dir.path().join("wide.mp4");
    std::fs::copy(&generate(Kind::ClosedGop, Cont::Mp4).path, &wide).unwrap();
    let tall = dir.path().join("tall.mp4");
    let status = Command::new(ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "error", "-i"])
        .arg(&wide)
        .args([
            "-vf",
            "scale=360:640,setsar=1",
            "-c:v",
            "libx264",
            "-c:a",
            "copy",
        ])
        .arg(&tall)
        .status()
        .unwrap();
    assert!(status.success());
    let mut rig = Rig::open(dir, vec![wide, tall]);
    rig.mark(0, 30, 60);
    rig.mark(1, 30, 60);
    let mut req = reencoded(ExportMode::Separate, Container::Mp4);
    if let Some(o) = &mut req.reencode {
        o.size = Some((426, 240));
        o.short_side = Some(240);
    }
    let (plan, report) = rig.run(&req);
    let size = |path: &std::path::Path| {
        let v = probe_streams(path).unwrap();
        let v = v.iter().find(|s| s.kind == StreamType::Video).unwrap();
        (v.width, v.height)
    };
    let shape = |source: usize| size(&rig.sources[source].path);
    for (n, output) in report.outputs.iter().enumerate() {
        let (w, h) = shape(n);
        let want = sharpcut_engine::tools::options::preset_size(240, (w, h));
        assert_eq!(size(&output.path), want, "{:?}", plan.outputs[n].file_name);
    }
}

#[test]
fn a_lost_second_view_or_transparency_is_said_where_all_is_reencoded() {
    let dir = tempfile::tempdir().unwrap();
    let clip = |name: &str, format: &str| {
        let args = format!("-c:v ffv1 -g 1 -pix_fmt {format}");
        sharpcut_testmedia::alpha_clip(&dir.path().join(name), 0.5, &args)
    };
    let paths = vec![
        clip("plain.mkv", "yuv420p"),
        clip("clear.mkv", "yuva420p"),
        sharpcut_testmedia::spatial_clip(dir.path()),
    ];
    let mut rig = Rig::open(dir, paths);
    for i in 0..3 {
        rig.mark(i, 0, 10);
    }
    let mut id = 0;
    let mut lost = |mode, codec: Option<VideoCodec>| {
        id += 1;
        let mut req = request(mode, CutMode::Keyframe, Container::Mkv);
        req.request_id = id;
        req.reencode = codec.map(|codec| TranscodeOptions {
            container: Container::Mkv,
            codec,
            ..Default::default()
        });
        let plan = rig.plan(&req);
        (plan.warnings.into_iter())
            .filter_map(|w| match w {
                MessageKey::ToolSecondViewLost { name } => Some(name),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    use ExportMode::{Merge, Separate};
    let both = ["clear.mkv", "spatial.mov"];
    assert_eq!(lost(Separate, Some(VideoCodec::Mpeg4)), both);
    // Each file by itself keeps its pixel format, but a join takes the first one's.
    assert_eq!(lost(Separate, Some(VideoCodec::Ffv1)), ["spatial.mov"]);
    let mut joined = lost(Merge, Some(VideoCodec::Ffv1));
    joined.sort();
    assert_eq!(joined, both);
    assert!(lost(Separate, None).is_empty());
}
