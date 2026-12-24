use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use sharpcut_engine::export::planner::*;
use sharpcut_engine::export::types::*;
use sharpcut_engine::export::{ClipInput, PlanInputs, plan};
use sharpcut_engine::fs_detect::{VolumeInfo, VolumeProbe};
use sharpcut_engine::fs_profile::FsProfile;
use sharpcut_engine::messages::MessageKey;
use sharpcut_engine::naming::TemplateIssueKind;
use sharpcut_engine::project::MediaRef;
use sharpcut_engine::settings::Settings;
use sharpcut_engine::{ClipId, Rgb, Segment, SegmentId};
use sharpcut_media::export::containers::all_containers;
use sharpcut_media::export::index::{PacketIndex, PacketMeta, StreamIndex};
use sharpcut_media::export::{
    Container, CutMode, SnapMode, StreamType, UnsupportedReason, VideoMethod,
};
use sharpcut_media::{MediaInfo, Rational, Timestamp};

const TB: Rational = Rational::new(1, 1000);
/// Container start time of every test clip, in ms.
const ORIGIN: i64 = 1400;

fn ms(v: i64) -> Timestamp {
    Timestamp::new(v, TB)
}

fn packets(count: i64, gop: i64, size: u32) -> Vec<PacketMeta> {
    (0..count)
        .map(|i| PacketMeta {
            pts: Some(ORIGIN + i * 100),
            dts: Some(ORIGIN + i * 100),
            duration: 100,
            size,
            key: i % gop == 0,
            discard: false,
            non_idr: false,
            block: None,
        })
        .collect()
}

fn stream(stream: usize, kind: StreamType, packets: Vec<PacketMeta>) -> StreamIndex {
    StreamIndex {
        stream,
        kind,
        time_base: TB,
        packets,
        gaps: Vec::new(),
    }
}

/// 10 s, 10 fps, a keyframe every second, one audio track.
fn clip(id: u64, name: &str) -> ClipInput {
    ClipInput {
        id: ClipId(id),
        path: PathBuf::from("/nonexistent-sharpcut/src").join(name),
        info: MediaInfo {
            container: "mov,mp4,m4a,3gp,3g2,mj2".into(),
            duration: Some(ms(10_000)),
            start: ms(ORIGIN),
            video: None,
            audio_streams: 1,
            audio_tracks: Vec::new(),
            subtitle_streams: 0,
            chapters: 0,
        },
        index: Arc::new(PacketIndex {
            streams: vec![
                stream(0, StreamType::Video, packets(100, 10, 1000)),
                stream(1, StreamType::Audio, packets(100, 1, 100)),
            ],
        }),
        params: StreamParams {
            video: Some(VideoParams {
                stream: 0,
                codec: "h264".into(),
                width: 1920,
                height: 1080,
                pix_fmt: "yuv420p".into(),
                frame_rate: (10, 1),
                extradata: vec![1, 2, 3],
                hdr: false,
                display: Default::default(),
                encoder: Ok("libx264".into()),
                unsupported_in: vec![Container::WebM],
            }),
            audio: vec![AudioParams {
                stream: 1,
                codec: "aac".into(),
                sample_rate: 48_000,
                channels: 2,
                unsupported_in: Vec::new(),
            }],
            other: Vec::new(),
        },
        streams: Vec::new(),
        size: 110_000,
        mtime_unix_ms: 5,
    }
}

fn with_srt(mut c: ClipInput) -> ClipInput {
    let mut index = (*c.index).clone();
    index
        .streams
        .push(stream(2, StreamType::Subtitle, packets(100, 1, 10)));
    c.index = Arc::new(index);
    c.params.other.push(OtherParams {
        stream: 2,
        kind: StreamType::Subtitle,
        codec: "subrip".into(),
        unsupported_in: vec![Container::Mp4, Container::Mov],
    });
    c
}

fn seg(id: u64, clip: u64, start: i64, end: i64) -> Segment {
    Segment {
        id: SegmentId(id),
        clip: ClipId(clip),
        start: ms(start),
        end: Some(ms(end)),
        name: String::new(),
        color: Rgb(0, 0, 0),
    }
}

struct Probe(FsProfile);

impl VolumeProbe for Probe {
    fn probe(&self, _: &Path) -> io::Result<VolumeInfo> {
        Ok(VolumeInfo {
            profile: self.0.clone(),
            label: "Test".into(),
            read_only: false,
            free_bytes: 1 << 40,
            total_bytes: 0,
            long_paths: false,
        })
    }
}

fn media(clips: &[ClipInput]) -> Vec<MediaRef> {
    clips
        .iter()
        .map(|c| MediaRef {
            id: c.id,
            path: c.path.clone(),
            size: c.size,
            mtime_unix_ms: c.mtime_unix_ms,
            duration: None,
        })
        .collect()
}

fn request() -> ExportRequest {
    ExportRequest {
        request_id: 7,
        mode: ExportMode::Separate,
        cut_mode: CutMode::Keyframe,
        snap: SnapMode::Before,
        container: Container::Mp4,
        same_as_source: false,
        chapters: false,
        template: "${FILENAME}-${SEG_NUM}${EXT}".into(),
        location: OutputLocation::NextToSource,
        working_folder: None,
        on_exists: OnExists::AutoNumber,
        consent: BTreeMap::new(),
        streams: BTreeMap::new(),
        segments: None,
        write_log: false,
        after: sharpcut_engine::settings::AfterMode::Keep,
        reencode: None,
    }
}

fn exact(container: Container) -> ExportRequest {
    ExportRequest {
        cut_mode: CutMode::Exact,
        container,
        same_as_source: false,
        ..request()
    }
}

fn run_with(
    req: &ExportRequest,
    clips: &[ClipInput],
    segments: &[Segment],
    media: &[MediaRef],
    project_file: Option<&Path>,
) -> ExportPlan {
    plan(
        req,
        &PlanInputs {
            clips,
            segments,
            settings: &Settings::default(),
            probe: &Probe(FsProfile::apfs(true)),
            now_ms: 1234,
            media,
            project_file,
            encoders: &[],
        },
    )
}

fn run(req: &ExportRequest, clips: &[ClipInput], segments: &[Segment]) -> ExportPlan {
    run_with(req, clips, segments, &media(clips), None)
}

fn kinds(p: &ExportPlan) -> Vec<BlockerKind> {
    p.blockers.iter().map(|b| b.kind).collect()
}

fn parts(p: &ExportPlan) -> Vec<&PartPlan> {
    p.outputs.iter().flat_map(|o| &o.parts).collect()
}

#[test]
fn open_ended_segment_blocks_and_names_it() {
    let mut s = seg(2, 1, 3000, 4000);
    s.end = None;
    s.name = "intro".into();
    let p = run(&request(), &[clip(1, "a.mp4")], &[seg(1, 1, 0, 1000), s]);
    assert_eq!(kinds(&p), [BlockerKind::OpenSegments]);
    assert_eq!(
        p.blockers[0].message,
        MessageKey::ExportOpenSegments {
            names: "intro".into(),
            count: 1
        }
    );
    assert!(!p.can_start());
}

#[test]
fn no_segments_blocks() {
    let p = run(&request(), &[clip(1, "a.mp4")], &[]);
    assert_eq!(kinds(&p), [BlockerKind::NoSegments]);
    assert_eq!(p.request_id, 7);
}

#[test]
fn segment_without_video_blocks_as_empty() {
    let p = run(
        &request(),
        &[clip(1, "a.mp4")],
        &[seg(1, 1, 20_000, 21_000)],
    );
    assert_eq!(kinds(&p), [BlockerKind::EmptySegment]);
}

#[test]
fn keyframe_mode_lists_actual_start_per_part() {
    let p = run(
        &request(),
        &[clip(1, "a.mp4")],
        &[seg(1, 1, 1500, 3000), seg(2, 1, 4000, 5000)],
    );
    assert_eq!(kinds(&p), []);
    let got: Vec<_> = parts(&p)
        .iter()
        .map(|x| (x.requested_start, x.actual_start, x.video.clone()))
        .collect();
    assert_eq!(got[0].1, ms(1000));
    assert_eq!(got[0].2, VideoMethod::KeyframeSnap);
    assert_eq!(got[1].1, ms(4000));
    assert_eq!(got[1].2, VideoMethod::Copy);
    let names: Vec<_> = p.outputs.iter().map(|o| o.file_name.as_str()).collect();
    assert_eq!(names, ["a-01.mp4", "a-02.mp4"]);
}

#[test]
fn exact_mp4_uses_edit_list_no_consent() {
    let p = run(
        &exact(Container::Mp4),
        &[clip(1, "a.mp4")],
        &[seg(1, 1, 1500, 3000)],
    );
    assert_eq!(kinds(&p), []);
    assert!(p.consent_needed.is_empty());
    assert_eq!(
        parts(&p)[0].video,
        VideoMethod::EditList { lead_in_frames: 5 }
    );
}

#[test]
fn exact_mkv_off_keyframe_needs_consent_with_codec_encoder_frames() {
    let p = run(
        &exact(Container::Mkv),
        &[clip(1, "a.mp4")],
        &[seg(1, 1, 1500, 3000)],
    );
    assert_eq!(kinds(&p), [BlockerKind::ConsentRequired]);
    let c = &p.consent_needed[0];
    assert_eq!(
        (c.segment, c.codec.as_str(), c.encoder.as_str(), c.frames),
        (SegmentId(1), "h264", "libx264", 5)
    );
    assert_eq!(
        parts(&p)[0].video,
        VideoMethod::BoundaryReencode {
            frames: 5,
            codec: "h264".into(),
            encoder: "libx264".into()
        }
    );
}

#[test]
fn agreed_reencode_stays_listed_and_unblocks() {
    let mut req = exact(Container::Mkv);
    req.consent.insert(SegmentId(1), Consent::Reencode);
    let p = run(&req, &[clip(1, "a.mp4")], &[seg(1, 1, 1500, 3000)]);
    assert_eq!(kinds(&p), []);
    assert_eq!(p.consent_needed.len(), 1);
}

#[test]
fn declining_consent_replans_segment_as_keyframe() {
    let mut req = exact(Container::Mkv);
    req.consent.insert(SegmentId(1), Consent::UseKeyframe);
    let p = run(&req, &[clip(1, "a.mp4")], &[seg(1, 1, 1500, 3000)]);
    assert_eq!(kinds(&p), []);
    assert_eq!(parts(&p)[0].video, VideoMethod::KeyframeSnap);
    assert_eq!(parts(&p)[0].actual_start, ms(1000));
    assert_eq!(p.consent_needed[0].frames, 5);
}

#[test]
fn unsupported_codec_blocks_until_keyframe_consent() {
    let mut c = clip(1, "a.mp4");
    let v = c.params.video.as_mut().unwrap();
    v.codec = "vp9".into();
    v.encoder = Err(UnsupportedReason::CodecNotSupported);
    let clips = [c];
    let segs = [seg(1, 1, 1500, 3000)];
    let mut req = exact(Container::Mkv);
    let p = run(&req, &clips, &segs);
    assert_eq!(kinds(&p), [BlockerKind::SegmentUnsupported]);
    assert_eq!(
        parts(&p)[0].video,
        VideoMethod::Unsupported(UnsupportedReason::CodecNotSupported)
    );
    assert_eq!(p.consent_needed[0].encoder, "-");

    req.consent.insert(SegmentId(1), Consent::Reencode);
    assert_eq!(
        kinds(&run(&req, &clips, &segs)),
        [BlockerKind::SegmentUnsupported]
    );

    req.consent.insert(SegmentId(1), Consent::UseKeyframe);
    let p = run(&req, &clips, &segs);
    assert_eq!(kinds(&p), []);
    assert_eq!(parts(&p)[0].video, VideoMethod::KeyframeSnap);
}

#[test]
fn merge_second_part_off_keyframe_needs_consent_even_in_mp4() {
    let mut req = exact(Container::Mp4);
    req.mode = ExportMode::Merge;
    let p = run(
        &req,
        &[clip(1, "a.mp4")],
        &[seg(1, 1, 1500, 3000), seg(2, 1, 5500, 7000)],
    );
    assert_eq!(p.outputs.len(), 1);
    assert!(matches!(parts(&p)[0].video, VideoMethod::EditList { .. }));
    assert!(matches!(
        parts(&p)[1].video,
        VideoMethod::BoundaryReencode { .. }
    ));
    assert_eq!(kinds(&p), [BlockerKind::ConsentRequired]);
    assert_eq!(p.consent_needed[0].segment, SegmentId(2));
}

fn merge_two(b: ClipInput) -> ExportPlan {
    let mut req = request();
    req.mode = ExportMode::Merge;
    run(
        &req,
        &[clip(1, "a.mp4"), b],
        &[seg(1, 1, 0, 1000), seg(2, 2, 0, 1000)],
    )
}

#[test]
fn merge_across_clips_with_different_sps_blocks_naming_reason() {
    let mut b = clip(2, "b.mp4");
    b.params.video.as_mut().unwrap().extradata = vec![9];
    let p = merge_two(b);
    assert_eq!(kinds(&p), [BlockerKind::MergeIncompatible]);
    assert_eq!(
        p.blockers[0].message,
        MessageKey::ExportMergeVideo {
            clip: "b.mp4".into(),
            detail: "SPS/PPS".into()
        }
    );
}

#[test]
fn merge_across_clips_compatible_is_ok() {
    let p = merge_two(clip(2, "b.mp4"));
    assert_eq!(kinds(&p), []);
    assert_eq!(parts(&p).len(), 2);
}

#[test]
fn merge_compat_names_each_mismatch() {
    let a = clip(1, "a.mp4").params;
    assert!(merge_compat(&a, &a, "b").is_empty());
    let mut b = a.clone();
    b.audio[0].sample_rate = 44_100;
    b.video.as_mut().unwrap().width = 1280;
    b.video.as_mut().unwrap().frame_rate = (20, 2);
    assert_eq!(
        merge_compat(&a, &b, "b"),
        [
            MessageKey::ExportMergeVideo {
                clip: "b".into(),
                detail: "1920x1080 / 1280x1080".into()
            },
            MessageKey::ExportMergeAudio {
                clip: "b".into(),
                detail: "48000 Hz / 44100 Hz".into()
            },
        ]
    );
    assert_eq!(
        merge_compat(&a, &with_srt(clip(2, "b.mp4")).params, "b"),
        [MessageKey::ExportMergeStreams { clip: "b".into() }]
    );
}

#[test]
fn srt_to_mp4_blocks_until_dropped() {
    let clips = [with_srt(clip(1, "a.mp4"))];
    let p = run(&request(), &clips, &[seg(1, 1, 0, 1000)]);
    assert_eq!(kinds(&p), [BlockerKind::StreamUnsupported]);
    let s = p.streams.iter().find(|s| s.key.index == 2).unwrap();
    assert!(!s.compatible);
}

#[test]
fn dropping_stream_clears_blocker() {
    let clips = [with_srt(clip(1, "a.mp4"))];
    let segs = [seg(1, 1, 0, 1000)];
    let kept = run(&request(), &clips, &segs);
    let mut req = request();
    req.streams.insert(
        StreamKey {
            clip: ClipId(1),
            index: 2,
        },
        StreamAction::Drop,
    );
    let p = run(&req, &clips, &segs);
    assert_eq!(kinds(&p), []);
    assert_eq!(p.streams.len(), 3);
    assert!(p.est_total_bytes < kept.est_total_bytes);
}

#[test]
fn reencoding_one_stream_is_unavailable() {
    let mut req = request();
    req.streams.insert(
        StreamKey {
            clip: ClipId(1),
            index: 1,
        },
        StreamAction::Reencode,
    );
    let p = run(&req, &[clip(1, "a.mp4")], &[seg(1, 1, 0, 1000)]);
    assert_eq!(kinds(&p), [BlockerKind::StreamUnsupported]);
}

#[test]
fn chapters_flag_unsupported_container_warns() {
    let mut req = request();
    req.container = Container::MpegTs;
    req.chapters = true;
    let p = run(&req, &[clip(1, "a.mp4")], &[seg(1, 1, 0, 1000)]);
    assert!(!p.chapters_supported);
    assert_eq!(
        p.warnings,
        [MessageKey::ExportChaptersSkipped {
            container: "MPEG-TS".into()
        }]
    );
    assert!(p.can_start());
}

#[test]
fn hdr_into_ts_warns() {
    let mut c = clip(1, "a.mp4");
    c.params.video.as_mut().unwrap().hdr = true;
    let mut req = request();
    req.container = Container::MpegTs;
    let p = run(&req, &[c], &[seg(1, 1, 0, 1000)]);
    assert_eq!(p.warnings, [MessageKey::ExportHdrNotice]);
    assert!(p.warnings[0].msgid().contains("may be lost in MPEG-TS"));
}

#[test]
fn a_container_crop_warns_in_a_copy_that_loses_it() {
    let cropped = || {
        let mut c = clip(1, "a.mp4");
        c.params.video.as_mut().unwrap().display.crop.top = 2;
        c
    };
    let warned = |req: &ExportRequest, c: ClipInput| {
        run(req, &[c], &[seg(1, 1, 0, 1000)])
            .warnings
            .contains(&MessageKey::ExportCropShows {
                container: req.container.label().into(),
            })
    };
    for container in [
        Container::MpegTs,
        Container::M2ts,
        Container::Flv,
        Container::Asf,
        Container::MpegPs,
        Container::Avi,
        Container::Ogg,
    ] {
        let mut req = request();
        req.container = container;
        assert!(warned(&req, cropped()), "{container:?}");
        assert!(!warned(&req, clip(1, "a.mp4")), "{container:?}");
        assert!(warned(&exact(container), cropped()), "{container:?}");
        req.reencode = Some(Default::default());
        assert!(!warned(&req, cropped()), "{container:?}");
    }
    for container in [Container::Mp4, Container::Mov, Container::Mkv] {
        let mut req = request();
        req.container = container;
        assert!(!warned(&req, cropped()), "{container:?}");
    }
    let mut req = request();
    req.container = Container::MpegTs;
    let p = run(&req, &[cropped()], &[seg(1, 1, 0, 1000)]);
    assert!(p.can_start());
}

#[test]
fn a_rotation_warns_in_a_copy_that_loses_it() {
    let turned = |matrix| {
        let mut c = clip(1, "a.mp4");
        c.params.video.as_mut().unwrap().display.rotation = matrix;
        c
    };
    const ONE: i32 = 1 << 16;
    let quarter = [0, ONE, -ONE, 0];
    let mirrored = [-ONE, 0, 0, ONE];
    let warned = |req: &ExportRequest, c: ClipInput| {
        run(req, &[c], &[seg(1, 1, 0, 1000)])
            .warnings
            .contains(&MessageKey::ExportRotationLost {
                container: req.container.label().into(),
            })
    };
    for &container in all_containers() {
        let mut req = request();
        req.container = container;
        let lost = container.loses_rotation();
        assert_eq!(warned(&req, turned(quarter)), lost, "{container:?}");
        assert_eq!(warned(&req, turned(mirrored)), lost, "{container:?}");
        assert_eq!(
            warned(&exact(container), turned(quarter)),
            lost,
            "{container:?}"
        );
        assert!(!warned(&req, clip(1, "a.mp4")), "{container:?}");
        assert_eq!(warned(&req, turned([1, ONE, -ONE, -1])), lost);
        // Only scaled, rounded or empty.
        for matrix in [
            [2 * ONE, 0, 0, 2 * ONE],
            [ONE, 1, -1, ONE],
            [ONE - 1, 0, 1, ONE + 1],
            [0; 4],
        ] {
            assert!(!warned(&req, turned(matrix)), "{container:?} {matrix:?}");
        }
        req.reencode = Some(Default::default());
        assert!(!warned(&req, turned(quarter)), "{container:?}");
    }
}

#[test]
fn audio_offset_above_40ms_warns() {
    let mut c = clip(1, "a.mp4");
    let mut index = (*c.index).clone();
    for a in &mut index.streams[1].packets {
        a.pts = a.pts.map(|t| t + 60);
    }
    c.index = Arc::new(index);
    let p = run(&request(), &[c], &[seg(1, 1, 0, 1000)]);
    assert_eq!(parts(&p)[0].audio_offset_us, 60_000);
    assert_eq!(p.warnings, [MessageKey::ExportAvOffset { ms: 60 }]);
}

#[test]
fn invalid_template_blocks_with_issue_spans() {
    let mut req = request();
    req.template = "x-${NOPE}${EXT}".into();
    let p = run(&req, &[clip(1, "a.mp4")], &[seg(1, 1, 0, 1000)]);
    assert_eq!(kinds(&p), [BlockerKind::TemplateInvalid]);
    assert_eq!(p.template_issues[0].span, 2..9);
    assert!(p.outputs.is_empty());
}

#[test]
fn duplicate_names_block() {
    let mut req = request();
    req.template = "same${EXT}".into();
    let p = run(
        &req,
        &[clip(1, "a.mp4")],
        &[seg(1, 1, 0, 1000), seg(2, 1, 2000, 3000)],
    );
    assert_eq!(kinds(&p), [BlockerKind::NamesInvalid]);
    assert_eq!(p.template_issues[0].kind, TemplateIssueKind::DuplicateNames);
}

#[test]
fn output_may_not_name_another_project_clip_or_the_project_file() {
    let clips = [clip(1, "a.mp4")];
    let segs = [seg(1, 1, 0, 1000)];
    let mut all = media(&clips);
    all.extend(media(&[clip(2, "b.mp4")]));
    let mut req = request();
    req.template = "b${EXT}".into();
    req.on_exists = OnExists::Overwrite;
    let p = run_with(&req, &clips, &segs, &all, None);
    assert_eq!(kinds(&p), [BlockerKind::NamesInvalid]);

    req.template = "proj${EXT}".into();
    let project = Path::new("/nonexistent-sharpcut/src/proj.mp4");
    let p = run_with(&req, &clips, &segs, &media(&clips), Some(project));
    assert_eq!(kinds(&p), [BlockerKind::NamesInvalid]);
}

#[test]
fn existing_file_gets_a_number_unless_overwriting() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a-01.mp4"), b"x").unwrap();
    let mut req = request();
    req.location = OutputLocation::WorkingFolder;
    req.working_folder = Some(dir.path().into());
    let clips = [clip(1, "a.mp4")];
    let segs = [seg(1, 1, 0, 1000)];
    let p = run(&req, &clips, &segs);
    assert_eq!(p.outputs[0].file_name, "a-01 (1).mp4");
    req.on_exists = OnExists::Overwrite;
    let p = run(&req, &clips, &segs);
    assert_eq!(p.outputs[0].file_name, "a-01.mp4");
    assert!(p.outputs[0].collides);
}

#[test]
fn unset_working_folder_blocks() {
    let mut req = request();
    req.location = OutputLocation::WorkingFolder;
    let p = run(&req, &[clip(1, "a.mp4")], &[seg(1, 1, 0, 1000)]);
    assert_eq!(kinds(&p), [BlockerKind::WorkingFolderUnset]);
}

#[test]
fn plan_is_deterministic_for_same_request() {
    let mut req = exact(Container::Mkv);
    req.mode = ExportMode::Merge;
    let clips = [with_srt(clip(1, "a.mp4")), clip(2, "b.mp4")];
    let segs = [seg(1, 1, 1500, 3000), seg(2, 2, 1500, 3000)];
    assert_eq!(
        format!("{:?}", run(&req, &clips, &segs)),
        format!("{:?}", run(&req, &clips, &segs))
    );
}

#[test]
fn est_bytes_sum_matches_parts() {
    let p = run(
        &request(),
        &[clip(1, "a.mp4")],
        &[seg(1, 1, 0, 1000), seg(2, 1, 2000, 3000)],
    );
    // 10 video packets of 1000 and 10 audio packets of 100, plus 1 percent.
    assert_eq!(parts(&p)[0].est_bytes, 11_110);
    for o in &p.outputs {
        assert_eq!(
            o.est_bytes,
            o.parts.iter().map(|x| x.est_bytes).sum::<u64>()
        );
    }
    assert_eq!(
        p.est_total_bytes,
        p.outputs.iter().map(|o| o.est_bytes).sum::<u64>()
    );
}

#[test]
fn source_changed_blocks() {
    let clips = [clip(1, "a.mp4")];
    let mut recorded = media(&clips);
    recorded[0].mtime_unix_ms += 1;
    let p = run_with(&request(), &clips, &[seg(1, 1, 0, 1000)], &recorded, None);
    assert_eq!(kinds(&p), [BlockerKind::SourceChanged]);
    assert_eq!(
        p.blockers[0].message,
        MessageKey::ExportSourceChanged {
            clip: "a.mp4".into()
        }
    );
}

#[test]
fn selection_limits_the_export_and_keeps_list_numbers() {
    let mut req = request();
    req.segments = Some(vec![SegmentId(2)]);
    let p = run(
        &req,
        &[clip(1, "a.mp4")],
        &[seg(1, 1, 0, 1000), seg(2, 1, 2000, 3000)],
    );
    assert_eq!(p.outputs.len(), 1);
    assert_eq!(p.outputs[0].file_name, "a-02.mp4");
}

#[test]
fn file_too_large_for_the_volume_blocks() {
    let clips = [clip(1, "a.mp4")];
    let mut small = FsProfile::fat32();
    small.max_file_size = Some(100);
    let p = plan(
        &request(),
        &PlanInputs {
            clips: &clips,
            segments: &[seg(1, 1, 0, 1000)],
            settings: &Settings::default(),
            probe: &Probe(small),
            now_ms: 0,
            media: &media(&clips),
            project_file: None,
            encoders: &[],
        },
    );
    assert_eq!(kinds(&p), [BlockerKind::FileTooLarge]);
    assert_eq!(p.dest.unwrap().max_file_bytes, Some(100));
}

/// Every keyframe after the first is a non-IDR one.
fn open_gop(mut c: ClipInput) -> ClipInput {
    let mut index = (*c.index).clone();
    for (i, p) in index.streams[0].packets.iter_mut().enumerate() {
        p.non_idr = p.key && i > 0;
    }
    c.index = Arc::new(index);
    c
}

fn open_gop_reason(p: &ExportPlan) -> bool {
    p.blockers.iter().any(|b| {
        b.kind == BlockerKind::MergeIncompatible
            && b.message
                == MessageKey::ExportMergeOpenGop {
                    clip: "a.mp4".into(),
                }
    })
}

#[test]
fn merge_of_a_later_part_copied_from_a_non_idr_keyframe_is_blocked() {
    let clips = [open_gop(clip(1, "a.mp4"))];
    let segs = [seg(1, 1, 0, 1000), seg(2, 1, 3000, 4000)];
    let mut req = request();
    req.mode = ExportMode::Merge;
    assert!(open_gop_reason(&run(&req, &clips, &segs)));

    req.mode = ExportMode::Separate;
    assert!(!open_gop_reason(&run(&req, &clips, &segs)));

    // Exact mode on a keyframe, and a declined re-encode, copy from it too.
    req.mode = ExportMode::Merge;
    req.cut_mode = CutMode::Exact;
    assert!(open_gop_reason(&run(&req, &clips, &segs)));
    req.consent.insert(SegmentId(2), Consent::UseKeyframe);
    let off_key = [seg(1, 1, 0, 1000), seg(2, 1, 3200, 5000)];
    assert!(open_gop_reason(&run(&req, &clips, &off_key)));
}

#[test]
fn open_gop_merge_is_allowed_where_the_part_is_first_or_re_encoded() {
    let clips = [open_gop(clip(1, "a.mp4"))];
    let mut req = request();
    req.mode = ExportMode::Merge;
    let first_only = [seg(1, 1, 3000, 4000), seg(2, 1, 0, 1000)];
    assert!(run(&req, &clips, &first_only).can_start());

    req.cut_mode = CutMode::Exact;
    req.consent.insert(SegmentId(2), Consent::Reencode);
    // Ends before the next keyframe, so nothing is copied after our frames.
    let off_key = [seg(1, 1, 0, 1000), seg(2, 1, 3200, 3900)];
    assert!(run(&req, &clips, &off_key).can_start());
}

#[test]
fn merge_needs_the_same_stream_numbers() {
    let mut b = clip(2, "b.mp4");
    let mut index = (*b.index).clone();
    index.streams[1].stream = 2;
    b.index = Arc::new(index);
    b.params.audio[0].stream = 2;
    let p = merge_two(b);
    let streams = MessageKey::ExportMergeStreams {
        clip: "b.mp4".into(),
    };
    assert!(
        p.blockers.iter().any(|b| b.message == streams),
        "{:?}",
        p.blockers
    );
}

#[test]
fn merge_needs_the_same_stream_order() {
    let mut b = clip(2, "b.mp4");
    let mut index = (*b.index).clone();
    index.streams[0].stream = 1;
    index.streams[1].stream = 0;
    b.index = Arc::new(index);
    b.params.video.as_mut().unwrap().stream = 1;
    b.params.audio[0].stream = 0;
    let p = merge_two(b);
    let streams = MessageKey::ExportMergeStreams {
        clip: "b.mp4".into(),
    };
    assert_eq!(kinds(&p), [BlockerKind::MergeIncompatible]);
    assert_eq!(p.blockers[0].message, streams);
}

#[test]
fn merge_compares_the_display_metadata() {
    type Change = fn(&mut VideoParams);
    let clip_b = || "b.mp4".to_string();
    let cases: [(Change, MessageKey); 4] = [
        (
            |v| v.display.rotation = [0, 1, -1, 0],
            MessageKey::ExportMergeRotation { clip: clip_b() },
        ),
        (
            |v| v.display.sar = (4, 3),
            MessageKey::ExportMergeAspect { clip: clip_b() },
        ),
        (
            |v| v.display.color = [0, 9, 16, 9],
            MessageKey::ExportMergeColor { clip: clip_b() },
        ),
        (
            |v| v.display.hdr = vec![1],
            MessageKey::ExportMergeColor { clip: clip_b() },
        ),
    ];
    for (change, want) in cases {
        let mut b = clip(2, "b.mp4");
        change(b.params.video.as_mut().unwrap());
        let p = merge_two(b);
        assert_eq!(kinds(&p), [BlockerKind::MergeIncompatible], "{want:?}");
        assert_eq!(p.blockers[0].message, want);
    }
}

/// Pictures of one size can be cut out of different places.
#[test]
fn merge_compares_the_crop() {
    let mut b = clip(2, "b.mp4");
    b.params.video.as_mut().unwrap().display.crop.top = 2;
    let p = merge_two(b);
    assert_eq!(kinds(&p), [BlockerKind::MergeIncompatible]);
    assert_eq!(
        p.blockers[0].message,
        MessageKey::ExportMergeVideo {
            clip: "b.mp4".into(),
            detail: "crop 0:0:0:0 / crop 0:0:2:0".into()
        }
    );
}

fn exact_open_gop(p: &ExportPlan) -> bool {
    p.blockers.iter().any(|b| {
        b.kind == BlockerKind::SegmentUnsupported
            && matches!(b.message, MessageKey::ExportExactOpenGop { .. })
    })
}

#[test]
fn exact_cut_that_would_copy_an_open_gop_keyframe_is_blocked() {
    let clips = [open_gop(clip(1, "a.mp4"))];
    let segs = [seg(1, 1, 1500, 3500)];
    let mut req = exact(Container::Mkv);
    for consent in [None, Some(Consent::Reencode)] {
        if let Some(c) = consent {
            req.consent.insert(SegmentId(1), c);
        }
        let p = run(&req, &clips, &segs);
        assert_eq!(kinds(&p), [BlockerKind::SegmentUnsupported], "{consent:?}");
        assert!(exact_open_gop(&p));
        // The row stays, so that the keyframe cut can still be chosen.
        assert_eq!(p.consent_needed.len(), 1);
    }

    req.consent.insert(SegmentId(1), Consent::UseKeyframe);
    let p = run(&req, &clips, &segs);
    assert!(p.can_start(), "{:?}", p.blockers);
    assert_eq!(parts(&p)[0].video, VideoMethod::KeyframeSnap);

    let p = run(&exact(Container::Mp4), &clips, &segs);
    assert!(p.can_start(), "{:?}", p.blockers);
    assert!(matches!(parts(&p)[0].video, VideoMethod::EditList { .. }));

    let p = run(&exact(Container::Mkv), &clips, &[seg(1, 1, 1500, 1900)]);
    assert_eq!(kinds(&p), [BlockerKind::ConsentRequired]);

    // Only the head of a merged file can use an edit list.
    let mut req = exact(Container::Mp4);
    req.mode = ExportMode::Merge;
    let p = run(&req, &clips, &[seg(1, 1, 0, 1000), seg(2, 1, 3500, 5500)]);
    assert!(exact_open_gop(&p), "{:?}", p.blockers);
}

#[test]
fn dropping_the_video_stream_is_refused() {
    let clips = [clip(1, "a.mp4")];
    let mut req = request();
    req.streams.insert(
        StreamKey {
            clip: ClipId(1),
            index: 0,
        },
        StreamAction::Drop,
    );
    let p = run(&req, &clips, &[seg(1, 1, 0, 1000)]);
    assert!(
        p.blockers
            .iter()
            .any(|b| b.kind == BlockerKind::StreamUnsupported)
    );
}
