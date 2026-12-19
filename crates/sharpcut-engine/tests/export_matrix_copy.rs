//! Stream copy matrix: fixtures and containers through a real Session and the verifier.

mod export_rig;
mod support;

use std::ops::Range;
use std::time::{Duration, Instant};

use export_rig::*;
use sharpcut_engine::export::types::*;
use sharpcut_engine::messages::MessageKey;
use sharpcut_engine::session::{SessionEvent, UiCommand};
use sharpcut_media::export::{Container, CutMode, StreamType};
use sharpcut_testmedia::{
    Cont, Facts, Kind, StreamKind, assert_duration, x264_or_skip, x265_or_skip,
};

const CONTS: [Cont; 4] = [Cont::Mp4, Cont::Mov, Cont::Mkv, Cont::Ts];

fn encoders() -> bool {
    x264_or_skip() && x265_or_skip()
}

fn fixtures() -> Vec<(Kind, Cont)> {
    use Kind::*;
    let mut out = Vec::new();
    for kind in [
        ClosedGop,
        OpenGopH264,
        OpenGopHevc,
        BFrames,
        Ntsc2997,
        Vfr,
        AudioOffset,
        Hdr10Hevc10,
        TwoAudio,
        SubtitleTrack,
        AttachedPicture,
        Interlaced,
        IntraOnly,
    ] {
        for cont in CONTS {
            let invalid =
                cont == Cont::Ts && matches!(kind, SubtitleTrack | AttachedPicture | IntraOnly);
            if !invalid {
                out.push((kind, cont));
            }
        }
    }
    out.push((Hd1080, Cont::Mp4));
    out
}

/// Collects the failure of every case instead of stopping at the first.
fn for_each<T: std::fmt::Debug + Copy>(cases: &[T], run: impl Fn(T)) {
    let failed: Vec<String> = cases
        .iter()
        .filter_map(|&c| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(c)))
                .err()
                .map(|e| {
                    let msg = e
                        .downcast_ref::<String>()
                        .cloned()
                        .or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string()))
                        .unwrap_or_default();
                    format!("{c:?}: {}", msg.chars().take(600).collect::<String>())
                })
        })
        .collect();
    assert!(
        failed.is_empty(),
        "{} of {} cases failed:\n{}",
        failed.len(),
        cases.len(),
        failed.join("\n")
    );
}

/// Keeps every stream the container takes; returns the plan once nothing blocks.
fn drop_unsupported(rig: &Rig, req: &mut ExportRequest) -> ExportPlan {
    let plan = rig.plan(req);
    if plan.can_start() {
        return plan;
    }
    assert!(
        plan.blockers
            .iter()
            .all(|b| b.kind == BlockerKind::StreamUnsupported),
        "{:?}",
        plan.blockers
    );
    for s in plan.streams.iter().filter(|s| !s.compatible) {
        assert_ne!(s.kind, StreamType::Video);
        req.streams.insert(s.key, StreamAction::Drop);
    }
    req.request_id += 1;
    let plan = rig.plan(req);
    assert!(plan.can_start(), "{:?}", plan.blockers);
    plan
}

fn has_audio(kind: Kind) -> bool {
    kind != Kind::LongSparse
}

#[test]
fn keyframe_separate_every_fixture_decodes_clean() {
    if !encoders() {
        return;
    }
    for_each(&fixtures(), |(kind, cont)| {
        let mut rig = Rig::new(kind, cont);
        let len = rig.sources[0].len();
        // Off a keyframe, on one, and ending on a leading picture.
        rig.mark(0, 45, 100);
        rig.mark(0, 150, 209);
        rig.mark(0, 210, len);
        let container = container_of(cont);
        let mut req = request(ExportMode::Separate, CutMode::Keyframe, container);
        drop_unsupported(&rig, &mut req);
        let (plan, report) = rig.run(&req);
        for (planned, done) in plan.outputs.iter().zip(&report.outputs) {
            let f = clean(&done.path);
            assert_parts(
                &counters(&f),
                &[rig.frames(&planned.parts[0])],
                trims(container),
            );
            assert!(!has_audio(kind) || f.audio_samples > 0, "no audio");
        }
    });
}

#[test]
fn keyframe_merge_every_fixture_counters_follow_segment_order() {
    if !encoders() {
        return;
    }
    for_each(&fixtures(), |(kind, cont)| {
        let mut rig = Rig::new(kind, cont);
        rig.mark(0, 45, 100);
        let later = rig.mark(0, 220, 280);
        // Output order differs from source order.
        rig.move_to(later, 0);
        let container = container_of(cont);
        let mut req = request(ExportMode::Merge, CutMode::Keyframe, container);
        if matches!(kind, Kind::OpenGopH264 | Kind::OpenGopHevc) {
            let plan = rig.plan(&req);
            assert!(
                plan.blockers
                    .iter()
                    .any(|b| matches!(b.message, MessageKey::ExportMergeOpenGop { .. })),
                "{:?}",
                plan.blockers
            );
            return;
        }
        drop_unsupported(&rig, &mut req);
        let (plan, report) = rig.run(&req);
        let want: Vec<Range<u32>> = plan.outputs[0]
            .parts
            .iter()
            .map(|p| rig.frames(p))
            .collect();
        assert!(want[0].start > want[1].start);
        let f = clean(&report.outputs[0].path);
        assert_parts(&counters(&f), &want, false);
        assert!(f.audio_samples > 0, "no audio");
    });
}

fn count(f: &Facts, kind: StreamKind) -> usize {
    f.streams.iter().filter(|s| s.kind == kind).count()
}

#[test]
fn remux_matrix_mp4_mov_mkv_ts_keeps_stream_counts_or_reports_drop() {
    if !encoders() {
        return;
    }
    use Kind::*;
    let mut cases = Vec::new();
    for kind in [
        ClosedGop,
        TwoAudio,
        SubtitleTrack,
        AttachedPicture,
        OpenGopHevc,
    ] {
        for from in CONTS {
            if from == Cont::Ts && matches!(kind, SubtitleTrack | AttachedPicture) {
                continue;
            }
            for to in CONTS {
                if from != to {
                    cases.push((kind, from, to));
                }
            }
        }
    }
    for_each(&cases, |(kind, from, to)| {
        let mut rig = Rig::new(kind, from);
        rig.mark(0, 30, 120);
        let container = container_of(to);
        let mut req = request(ExportMode::Separate, CutMode::Keyframe, container);
        let plan = drop_unsupported(&rig, &mut req);
        let (_, report) = rig.run(&req);
        let out = clean(&report.outputs[0].path);
        assert_parts(
            &counters(&out),
            &[rig.frames(&plan.outputs[0].parts[0])],
            trims(container),
        );
        let src = sharpcut_testmedia::inspect(&rig.sources[0].path);
        for (stream_kind, plan_kind) in [
            (StreamKind::Audio, StreamType::Audio),
            (StreamKind::Subtitle, StreamType::Subtitle),
            (StreamKind::AttachedPic, StreamType::AttachedPic),
        ] {
            let dropped = plan
                .streams
                .iter()
                .filter(|s| s.kind == plan_kind && s.action == StreamAction::Drop)
                .count();
            assert_eq!(
                count(&out, stream_kind),
                count(&src, stream_kind) - dropped,
                "{stream_kind:?} streams; {:?}",
                plan.streams
            );
        }
    });
}

#[test]
fn ntsc_durations_within_one_frame_after_merge_of_20_segments() {
    if !x264_or_skip() {
        return;
    }
    for_each(&[Cont::Mp4, Cont::Mkv], |cont| {
        let mut rig = Rig::new(Kind::Ntsc2997, cont);
        for i in 0..20 {
            let from = 30 * (i % 11) + 15 * (i / 11);
            rig.mark(0, from, from + 7 + i % 5);
        }
        let req = request(ExportMode::Merge, CutMode::Keyframe, container_of(cont));
        let (plan, report) = rig.run(&req);
        let want: Vec<Range<u32>> = plan.outputs[0]
            .parts
            .iter()
            .map(|p| rig.frames(p))
            .collect();
        assert_eq!(want.len(), 20);
        // Not `clean`: each join may leave out one overlapping audio packet, and
        // over 20 joins that adds up past the verifier's whole-file allowance.
        let f = sharpcut_testmedia::inspect(&report.outputs[0].path);
        assert_eq!((f.decode_errors, f.dts_errors, f.truncated), (0, 0, false));
        let audio_us = f.audio_samples as i64 * 1_000_000 / 48_000;
        let holes = f.audio_end_us.unwrap() - f.first_audio_pts_us.unwrap() - audio_us;
        assert!(holes < 19 * 21_400, "{holes} us of audio missing");
        assert_parts(&counters(&f), &want, false);
        let frames: i64 = want.iter().map(|r| r.len() as i64).sum();
        let expected = frames * 1001 * 1_000_000 / 30000;
        let got = f.video_end_us.unwrap() - f.video_pts_us[0];
        assert!(
            (got - expected).abs() <= 33_367,
            "video lasts {got} us, expected {expected} us"
        );
        assert!(
            (f.audio_end_us.unwrap() - f.video_end_us.unwrap()).abs() < 100_000,
            "audio drifted"
        );
    });
}

#[test]
fn vfr_source_pts_spacing_preserved() {
    if !x264_or_skip() {
        return;
    }
    for_each(&CONTS, |cont| {
        let mut rig = Rig::new(Kind::Vfr, cont);
        rig.mark(0, 45, 130);
        let req = request(ExportMode::Separate, CutMode::Keyframe, container_of(cont));
        let (_, report) = rig.run(&req);
        let out = clean(&report.outputs[0].path);
        let src = clean(&rig.sources[0].path);
        let got = counters(&out);
        let first = got[0] as usize;
        let spacing = |pts: &[i64]| -> Vec<i64> { pts.windows(2).map(|w| w[1] - w[0]).collect() };
        // The edit list's last frame and a squeezed reference frame have no natural spacing.
        let n = got.len() - 2;
        let a = spacing(&out.video_pts_us[..n]);
        let b = spacing(&src.video_pts_us[first..first + n]);
        for (i, (a, b)) in a.iter().zip(&b).enumerate() {
            assert!((a - b).abs() <= 1100, "frame {i}: {a} us, source {b} us");
        }
    });
}

#[test]
fn hdr10_fixture_keeps_tags_and_side_data_in_mp4_and_mkv() {
    if !x265_or_skip() {
        return;
    }
    let mut cases = Vec::new();
    for from in [Cont::Mp4, Cont::Mkv] {
        for to in [Cont::Mp4, Cont::Mov, Cont::Mkv] {
            cases.push((from, to));
        }
    }
    for_each(&cases, |(from, to)| {
        let mut rig = Rig::new(Kind::Hdr10Hevc10, from);
        rig.mark(0, 30, 120);
        let req = request(ExportMode::Separate, CutMode::Keyframe, container_of(to));
        let (_, report) = rig.run(&req);
        let want = clean(&rig.sources[0].path)
            .hdr
            .expect("source has HDR data");
        let got = clean(&report.outputs[0].path).hdr;
        assert_eq!(got, Some(want));
    });
}

#[test]
fn two_audio_tracks_kept_and_each_decodes() {
    if !x264_or_skip() {
        return;
    }
    for_each(&CONTS, |cont| {
        let mut rig = Rig::new(Kind::TwoAudio, cont);
        rig.mark(0, 30, 150);
        let req = request(ExportMode::Separate, CutMode::Keyframe, container_of(cont));
        let (_, report) = rig.run(&req);
        // `inspect` decodes every stream, so a bad second track counts as an error.
        let f = clean(&report.outputs[0].path);
        let audio: Vec<_> = f
            .streams
            .iter()
            .filter(|s| s.kind == StreamKind::Audio)
            .collect();
        assert_eq!(audio.len(), 2);
        for a in audio {
            let us = a.packets as i64 * 1024 * 1_000_000 / 48_000;
            assert!((us - 4_000_000).abs() < 100_000, "track lasts {us} us");
        }
    });
}

#[test]
fn subtitle_track_kept_in_mkv_dropped_with_report_for_mp4() {
    if !x264_or_skip() {
        return;
    }
    let mut rig = Rig::new(Kind::SubtitleTrack, Cont::Mkv);
    rig.mark(0, 30, 120);
    let req = request(ExportMode::Separate, CutMode::Keyframe, Container::Mkv);
    let (_, report) = rig.run(&req);
    let f = clean(&report.outputs[0].path);
    let subs: Vec<_> = f
        .streams
        .iter()
        .filter(|s| s.kind == StreamKind::Subtitle)
        .collect();
    assert_eq!(subs.len(), 1);
    assert_eq!(subs[0].packets, 1);

    let mut req = request(ExportMode::Separate, CutMode::Keyframe, Container::Mp4);
    req.request_id = 2;
    let plan = rig.plan(&req);
    assert!(
        plan.blockers
            .iter()
            .any(|b| b.kind == BlockerKind::StreamUnsupported),
        "{:?}",
        plan.blockers
    );
    let plan = drop_unsupported(&rig, &mut req);
    assert!(
        plan.streams
            .iter()
            .any(|s| s.kind == StreamType::Subtitle && s.action == StreamAction::Drop)
    );
    let (_, report) = rig.run(&req);
    let f = clean(&report.outputs[0].path);
    assert_eq!(count(&f, StreamKind::Subtitle), 0);
}

#[test]
fn attached_picture_kept() {
    if !x264_or_skip() {
        return;
    }
    // MOV cannot hold a cover: the remux matrix covers the reported drop.
    for_each(&[Cont::Mp4, Cont::Mkv], |cont| {
        for mode in [ExportMode::Separate, ExportMode::Merge] {
            let mut rig = Rig::new(Kind::AttachedPicture, cont);
            rig.mark(0, 30, 90);
            rig.mark(0, 150, 210);
            let req = request(mode, CutMode::Keyframe, container_of(cont));
            let (_, report) = rig.run(&req);
            let source = sharpcut_testmedia::inspect(&rig.sources[0].path);
            assert_eq!(count(&source, StreamKind::AttachedPic), 1);
            for o in &report.outputs {
                let f = clean(&o.path);
                assert_eq!(count(&f, StreamKind::AttachedPic), 1, "{:?}", f.streams);
            }
        }
    });
}

#[test]
fn interlaced_field_order_preserved() {
    if !x264_or_skip() {
        return;
    }
    for_each(&CONTS, |cont| {
        let mut rig = Rig::new(Kind::Interlaced, cont);
        rig.mark(0, 30, 120);
        let req = request(ExportMode::Separate, CutMode::Keyframe, container_of(cont));
        let (_, report) = rig.run(&req);
        let video = |f: &Facts| {
            f.streams
                .iter()
                .find(|s| s.kind == StreamKind::Video)
                .unwrap()
                .field_order
                .clone()
        };
        let want = video(&clean(&rig.sources[0].path));
        assert_ne!(want, "progressive");
        assert_eq!(video(&clean(&report.outputs[0].path)), want);
    });
}

#[test]
fn chapters_merge_mp4_mov_mkv_relative_times() {
    if !x264_or_skip() {
        return;
    }
    for_each(&[Cont::Mp4, Cont::Mov, Cont::Mkv], |cont| {
        let mut rig = Rig::new(Kind::ClosedGop, cont);
        rig.mark(0, 30, 90);
        let second = rig.mark(0, 150, 195);
        rig.mark(0, 270, 330);
        rig.rename(second, "Middle");
        let req = request(ExportMode::Merge, CutMode::Keyframe, container_of(cont));
        let (_, report) = rig.run(&req);
        let f = clean(&report.outputs[0].path);
        let titles: Vec<_> = f.chapters.iter().map(|c| c.2.as_str()).collect();
        assert_eq!(titles, ["Segment 1", "Middle", "Segment 3"]);
        let want = [
            (0, 2_000_000),
            (2_000_000, 3_500_000),
            (3_500_000, 5_500_000),
        ];
        for (got, want) in f.chapters.iter().zip(want) {
            assert!(
                (got.0 - want.0).abs() <= 2000 && (got.1 - want.1).abs() <= 2000,
                "{:?}",
                f.chapters
            );
        }
    });
}

#[test]
fn chapter_single_in_separate_named_after_segment() {
    if !x264_or_skip() {
        return;
    }
    for_each(&[Cont::Mp4, Cont::Mov, Cont::Mkv], |cont| {
        let mut rig = Rig::new(Kind::ClosedGop, cont);
        let id = rig.mark(0, 30, 90);
        rig.mark(0, 150, 195);
        rig.rename(id, "Opening");
        let mut req = request(ExportMode::Separate, CutMode::Keyframe, container_of(cont));
        req.chapters = true;
        let (_, report) = rig.run(&req);
        for (o, (title, len)) in report
            .outputs
            .iter()
            .zip([("Opening", 2_000_000), ("Segment 2", 1_500_000)])
        {
            let f = clean(&o.path);
            assert_eq!(f.chapters.len(), 1, "{:?}", f.chapters);
            assert_eq!(f.chapters[0].2, title);
            assert!(f.chapters[0].0.abs() <= 2000, "{:?}", f.chapters);
            assert!((f.chapters[0].1 - len).abs() <= 2000, "{:?}", f.chapters);
        }
    });
}

#[test]
fn multi_clip_merge_compatible_clips_joins() {
    if !x264_or_skip() {
        return;
    }
    for_each(&CONTS, |cont| {
        let mut rig = Rig::of(&[(Kind::ClosedGop, cont), (Kind::ClosedGop, cont)]);
        rig.mark(0, 30, 90);
        rig.mark(1, 150, 210);
        assert_ne!(rig.segments[0].clip, rig.segments[1].clip);
        let req = request(ExportMode::Merge, CutMode::Keyframe, container_of(cont));
        let (plan, report) = rig.run(&req);
        let want: Vec<Range<u32>> = plan.outputs[0]
            .parts
            .iter()
            .map(|p| rig.frames(p))
            .collect();
        let f = clean(&report.outputs[0].path);
        assert_parts(&counters(&f), &want, false);
        assert!((want[1].start as i64 - 150).abs() <= 30, "{want:?}");
    });
}

#[test]
fn multi_clip_merge_incompatible_is_blocked_by_plan() {
    if !encoders() {
        return;
    }
    use Kind::*;
    for_each(
        &[
            Hd1080,
            OpenGopHevc,
            Hdr10Hevc10,
            TwoAudio,
            Ntsc2997,
            Interlaced,
        ],
        |other| {
            let mut rig = Rig::of(&[(ClosedGop, Cont::Mp4), (other, Cont::Mp4)]);
            rig.mark(0, 30, 90);
            rig.mark(1, 30, 90);
            let req = request(ExportMode::Merge, CutMode::Keyframe, Container::Mp4);
            let plan = rig.plan(&req);
            assert!(
                plan.blockers
                    .iter()
                    .any(|b| b.kind == BlockerKind::MergeIncompatible),
                "{:?}",
                plan.blockers
            );
            let report = rig.export(&req);
            assert!(report.error.is_some() && report.outputs.is_empty());
            let written = std::fs::read_dir(rig.dir.path())
                .unwrap()
                .filter(|e| {
                    let name = e.as_ref().unwrap().file_name();
                    name.to_string_lossy().contains("merged")
                })
                .count();
            assert_eq!(written, 0);
        },
    );
}

#[test]
fn long_sparse_30min_export_under_20s_and_cancel_under_1s() {
    if !x264_or_skip() {
        return;
    }
    let mut rig = Rig::new(Kind::LongSparse, Cont::Mp4);
    let len = rig.sources[0].len();
    rig.mark(0, 0, len);
    let req = request(ExportMode::Separate, CutMode::Keyframe, Container::Mp4);
    let started = Instant::now();
    let (_, report) = rig.run(&req);
    assert!(started.elapsed() < Duration::from_secs(20));
    let f = clean(&report.outputs[0].path);
    assert_eq!(f.frame_counters.len(), len as usize);
    assert_duration(&f, 1_800_000_000);

    let mut req = req.clone();
    req.template = "again-${SEG_NUM}${EXT}".into();
    rig.start(&req);
    rig.until(|e| matches!(e, SessionEvent::ExportProgress(..)).then_some(()));
    let asked = Instant::now();
    rig.session.send(UiCommand::ExportCancel);
    rig.done();
    assert!(asked.elapsed() < Duration::from_secs(1));
}
