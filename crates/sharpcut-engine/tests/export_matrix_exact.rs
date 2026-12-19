//! Exact cut matrix: the first and last frame shown are the ones asked for.

mod export_rig;
mod support;

use std::ops::Range;

use export_rig::*;
use sharpcut_engine::export::types::*;
use sharpcut_engine::messages::MessageKey;
use sharpcut_media::export::{Container, CutMode, VideoMethod};
use sharpcut_testmedia::{Cont, Kind, x264_or_skip, x265_or_skip};

fn encoders() -> bool {
    x264_or_skip() && x265_or_skip()
}

fn exact(container: Container) -> ExportRequest {
    request(ExportMode::Separate, CutMode::Exact, container)
}

/// Plans, consents to every re-encode, exports.
fn consented(rig: &Rig, mut req: ExportRequest) -> (ExportPlan, ExportReport) {
    let first = rig.plan(&req);
    consent_all(&mut req, &first, Consent::Reencode);
    req.request_id += 1;
    rig.run(&req)
}

/// Each output holds exactly the asked frames; MKV and TS may carry reference frames after them.
fn holds(plan: &ExportPlan, report: &ExportReport, asked: &[Range<u32>]) {
    assert_eq!(report.outputs.len(), asked.len());
    for (output, asked) in report.outputs.iter().zip(asked) {
        let f = clean(&output.path);
        assert_parts(
            &counters(&f),
            std::slice::from_ref(asked),
            trims(plan.container),
        );
    }
}

fn blocked(plan: &ExportPlan, kind: BlockerKind) -> bool {
    plan.blockers.iter().any(|b| b.kind == kind)
}

#[test]
fn exact_mp4_edit_list_first_frame_is_requested_frame_for_every_gop_kind() {
    if !encoders() {
        return;
    }
    use Kind::*;
    for kind in [ClosedGop, OpenGopH264, OpenGopHevc, BFrames, Ntsc2997] {
        for cont in [Cont::Mp4, Cont::Mov] {
            let mut rig = Rig::new(kind, cont);
            // 59 is shown before keyframe 60 but, with open GOP, decoded after it.
            let asked = [47..100, 59..120, 61..100];
            for r in &asked {
                rig.mark(0, r.start, r.end);
            }
            let (plan, report) = rig.run(&exact(container_of(cont)));
            assert!(plan.consent_needed.is_empty());
            for o in &plan.outputs {
                assert!(
                    matches!(o.parts[0].video, VideoMethod::EditList { .. }),
                    "{kind:?} {:?}",
                    o.parts[0].video
                );
            }
            holds(&plan, &report, &asked);
        }
    }
}

#[test]
fn exact_mkv_boundary_reencode_with_consent_frames_contiguous_no_green() {
    if !x264_or_skip() {
        return;
    }
    use Kind::*;
    for kind in [ClosedGop, BFrames, Ntsc2997, Vfr, TwoAudio, AudioOffset] {
        for cont in [Cont::Mkv, Cont::Ts] {
            let mut rig = Rig::new(kind, cont);
            let asked = [47..100, 61..75, 215..300];
            for r in &asked {
                rig.mark(0, r.start, r.end);
            }
            let (plan, report) = consented(&rig, exact(container_of(cont)));
            assert_eq!(plan.consent_needed.len(), 3, "{kind:?}");
            holds(&plan, &report, &asked);
        }
    }
}

#[test]
fn exact_mkv_off_keyframe_where_reencode_cannot_splice_is_blocked() {
    if !encoders() {
        return;
    }
    {
        let kind = Kind::OpenGopH264;
        let mut rig = Rig::new(kind, Cont::Mkv);
        rig.mark(0, 47, 100);
        let mut req = exact(Container::Mkv);
        let plan = rig.plan(&req);
        assert!(
            blocked(&plan, BlockerKind::SegmentUnsupported),
            "{kind:?} {:?}",
            plan.blockers
        );
        let open_gop = plan
            .blockers
            .iter()
            .any(|b| matches!(b.message, MessageKey::ExportExactOpenGop { .. }));
        assert!(open_gop, "{kind:?}");
        // The offered way out.
        consent_all(&mut req, &plan, Consent::UseKeyframe);
        req.request_id += 1;
        let (plan, report) = rig.run(&req);
        assert_eq!(plan.outputs[0].parts[0].video, VideoMethod::KeyframeSnap);
        holds(&plan, &report, std::slice::from_ref(&(30..100)));
    }
}

#[test]
fn exact_mkv_without_consent_is_blocked() {
    if !x264_or_skip() {
        return;
    }
    let mut rig = Rig::new(Kind::ClosedGop, Cont::Mkv);
    rig.mark(0, 47, 100);
    let req = exact(Container::Mkv);
    let plan = rig.plan(&req);
    assert!(blocked(&plan, BlockerKind::ConsentRequired));
    assert_eq!(plan.consent_needed.len(), 1);
    assert_eq!(plan.consent_needed[0].frames, 13);
    assert_eq!(plan.consent_needed[0].encoder, "libx264");
    let report = rig.export(&req);
    assert!(report.error.is_some() && report.outputs.is_empty());
    assert!(!rig.dir.path().join("ClosedGop-1.mkv").exists());
}

#[test]
fn exact_start_on_every_frame_of_a_gop_sweep() {
    if !x264_or_skip() {
        return;
    }
    for (kind, cont) in [
        (Kind::ClosedGop, Cont::Mp4),
        (Kind::BFrames, Cont::Mp4),
        (Kind::OpenGopH264, Cont::Mp4),
        (Kind::ClosedGop, Cont::Mkv),
        (Kind::BFrames, Cont::Mkv),
    ] {
        let mut rig = Rig::new(kind, cont);
        let asked: Vec<Range<u32>> = (30..60).map(|s| s..75).collect();
        for r in &asked {
            rig.mark(0, r.start, r.end);
        }
        let (plan, report) = consented(&rig, exact(container_of(cont)));
        holds(&plan, &report, &asked);
    }
}

const ENDS: [Range<u32>; 7] = [30..61, 31..62, 32..75, 33..89, 34..90, 35..91, 47..89];

#[test]
fn exact_end_not_on_keyframe_is_frame_exact() {
    if !encoders() {
        return;
    }
    use Kind::*;
    for kind in [ClosedGop, OpenGopH264, OpenGopHevc, BFrames] {
        for cont in [Cont::Mp4, Cont::Mov] {
            let mut rig = Rig::new(kind, cont);
            for r in &ENDS {
                rig.mark(0, r.start, r.end);
            }
            let (plan, report) = rig.run(&exact(container_of(cont)));
            holds(&plan, &report, &ENDS);
        }
    }
}

#[test]
#[ignore = "MKV and TS keep reference frames past the end: no edit list to hide them"]
fn exact_end_is_frame_exact_without_an_edit_list() {
    for cont in [Cont::Mkv, Cont::Ts] {
        let mut rig = Rig::new(Kind::BFrames, cont);
        for r in &ENDS {
            rig.mark(0, r.start, r.end);
        }
        let (_, report) = consented(&rig, exact(container_of(cont)));
        for (output, asked) in report.outputs.iter().zip(&ENDS) {
            assert_parts(
                &counters(&clean(&output.path)),
                std::slice::from_ref(asked),
                true,
            );
        }
    }
}

#[test]
fn open_gop_start_just_after_keyframe_no_leading_garbage() {
    if !encoders() {
        return;
    }
    for kind in [Kind::OpenGopH264, Kind::OpenGopHevc] {
        let mut rig = Rig::new(kind, Cont::Mp4);
        let asked = [31..55, 61..100, 301..360];
        for r in &asked {
            rig.mark(0, r.start, r.end);
        }
        // Keyframe starts drop the leading pictures, exact starts hide them.
        rig.mark(0, 60, 100);
        let (plan, report) = rig.run(&exact(Container::Mp4));
        holds(&plan, &report, &[31..55, 61..100, 301..360, 60..100]);
    }
}

#[test]
fn audio_offset_reported_matches_measured_offset() {
    if !x264_or_skip() {
        return;
    }
    // AudioOffset audio starts at 0.5 s: frame 6 is before it, 47 inside it.
    for start in [6, 47] {
        for cont in [Cont::Mp4, Cont::Mkv] {
            let mut rig = Rig::new(Kind::AudioOffset, cont);
            rig.mark(0, start, 100);
            let (_, report) = consented(&rig, exact(container_of(cont)));
            let PartResult::Done {
                audio_offset_us, ..
            } = report.outputs[0].parts[0].1
            else {
                unreachable!()
            };
            let f = clean(&report.outputs[0].path);
            let measured = f.first_audio_pts_us.unwrap() - f.video_pts_us[0];
            if start == 6 {
                assert!(
                    (audio_offset_us - 300_000).abs() < 30_000,
                    "{audio_offset_us}"
                );
            } else {
                assert!(audio_offset_us.abs() < 30_000, "{audio_offset_us}");
            }
            assert!(
                (measured - audio_offset_us).abs() < 30_000,
                "{cont:?} from {start}: reported {audio_offset_us} us, measured {measured} us"
            );
        }
    }
}

#[test]
fn report_method_matches_plan_method_for_each_segment() {
    if !x264_or_skip() {
        return;
    }
    for cont in [Cont::Mp4, Cont::Mkv] {
        let mut rig = Rig::new(Kind::ClosedGop, cont);
        rig.mark(0, 30, 75);
        rig.mark(0, 47, 100);
        let keyframe = request(ExportMode::Separate, CutMode::Keyframe, container_of(cont));
        let mut snapped = keyframe.clone();
        snapped.request_id = 10;
        snapped.template = "snapped-${SEG_NUM}${EXT}".into();
        for (plan, report) in [
            consented(&rig, exact(container_of(cont))),
            rig.run(&snapped),
        ] {
            for (planned, done) in plan.outputs.iter().zip(&report.outputs) {
                let part = &planned.parts[0];
                let PartResult::Done {
                    ref method,
                    actual_start,
                    ..
                } = done.parts[0].1
                else {
                    unreachable!()
                };
                assert_eq!(done.parts[0].0, part.segment);
                assert_eq!(method, &part.video);
                assert_eq!(actual_start, part.actual_start);
            }
        }
    }
}

#[test]
fn intra_only_exact_is_pure_copy() {
    for cont in [Cont::Mp4, Cont::Mov, Cont::Mkv] {
        let mut rig = Rig::new(Kind::IntraOnly, cont);
        let asked = [47..100, 101..102, 200..359];
        for r in &asked {
            rig.mark(0, r.start, r.end);
        }
        let (plan, report) = rig.run(&exact(container_of(cont)));
        assert!(plan.consent_needed.is_empty());
        assert!(
            plan.outputs
                .iter()
                .all(|o| o.parts[0].video == VideoMethod::Copy)
        );
        for (output, asked) in report.outputs.iter().zip(&asked) {
            let f = clean(&output.path);
            assert_eq!(counters(&f), asked.clone().collect::<Vec<_>>());
        }
    }
}

#[test]
fn merge_with_off_keyframe_second_part_uses_boundary_in_mp4() {
    if !x264_or_skip() {
        return;
    }
    for cont in [Cont::Mp4, Cont::Mov, Cont::Mkv] {
        let mut rig = Rig::new(Kind::ClosedGop, cont);
        rig.mark(0, 47, 100);
        rig.mark(0, 215, 280);
        let req = request(ExportMode::Merge, CutMode::Exact, container_of(cont));
        let (plan, report) = consented(&rig, req);
        let parts = &plan.outputs[0].parts;
        assert_eq!(
            matches!(parts[0].video, VideoMethod::EditList { .. }),
            trims(plan.container)
        );
        assert!(
            matches!(parts[1].video, VideoMethod::BoundaryReencode { .. }),
            "{:?}",
            parts[1].video
        );
        let f = clean(&report.outputs[0].path);
        assert_parts(&counters(&f), &[47..100, 215..280], false);
    }
}

#[test]
fn decline_consent_falls_back_to_keyframe_start_reported() {
    if !x264_or_skip() {
        return;
    }
    let mut rig = Rig::new(Kind::ClosedGop, Cont::Mkv);
    let id = rig.mark(0, 47, 100);
    let mut req = exact(Container::Mkv);
    req.consent.insert(id, Consent::UseKeyframe);
    let (plan, report) = rig.run(&req);
    let PartResult::Done {
        ref method,
        actual_start,
        ..
    } = report.outputs[0].parts[0].1
    else {
        unreachable!()
    };
    assert_eq!(*method, VideoMethod::KeyframeSnap);
    assert_eq!(rig.sources[0].frame_at(actual_start), 30);
    holds(&plan, &report, std::slice::from_ref(&(30..100)));
}

#[test]
fn hevc_exact_cut_splices_after_consent() {
    if !x265_or_skip() {
        return;
    }
    for kind in [Kind::OpenGopHevc, Kind::Hdr10Hevc10] {
        for cont in [Cont::Mkv, Cont::Ts] {
            let mut rig = Rig::new(kind, cont);
            rig.mark(0, 47, 100);
            rig.mark(0, 152, 200);
            let req = exact(container_of(cont));
            let plan = rig.plan(&req);
            assert!(
                blocked(&plan, BlockerKind::ConsentRequired),
                "{:?}",
                plan.blockers
            );
            let (plan, report) = consented(&rig, req);
            holds(&plan, &report, &[47..100, 152..200]);
        }
    }
}

#[test]
fn hevc_exact_merge_into_mp4_is_frame_exact() {
    if !x265_or_skip() {
        return;
    }
    let mut rig = Rig::new(Kind::OpenGopHevc, Cont::Mp4);
    rig.mark(0, 47, 100);
    rig.mark(0, 152, 200);
    let req = request(ExportMode::Merge, CutMode::Exact, Container::Mp4);
    let (plan, report) = consented(&rig, req);
    assert!(
        matches!(
            plan.outputs[0].parts[1].video,
            VideoMethod::BoundaryReencode { .. }
        ),
        "{:?}",
        plan.outputs[0].parts[1].video
    );
    let got = counters(&clean(&report.outputs[0].path));
    assert_parts(&got, &[47..100, 152..200], false);
}

#[test]
fn hevc_10bit_exact_cut_keeps_hdr_tags() {
    if !x265_or_skip() {
        return;
    }
    for cont in [Cont::Mp4, Cont::Mov] {
        let mut rig = Rig::new(Kind::Hdr10Hevc10, cont);
        rig.mark(0, 47, 100);
        let (plan, report) = rig.run(&exact(container_of(cont)));
        holds(&plan, &report, std::slice::from_ref(&(47..100)));
        let want = clean(&rig.sources[0].path)
            .hdr
            .expect("source has HDR data");
        assert_eq!(clean(&report.outputs[0].path).hdr, Some(want));
    }
}
