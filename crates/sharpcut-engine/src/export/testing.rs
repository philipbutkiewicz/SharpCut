use std::path::PathBuf;

use sharpcut_media::export::cutplan::VideoCut;
use sharpcut_media::export::{Container, StreamType, VideoMethod};
use sharpcut_media::{Rational, Timestamp};

use super::types::*;
use crate::segments::{ClipId, SegmentId};

fn secs(s: i64) -> Timestamp {
    Timestamp::new(s, Rational::new(1, 1))
}

fn part(segment: u64, start: i64, actual: i64, video: VideoMethod) -> PartPlan {
    PartPlan {
        segment: SegmentId(segment),
        clip: ClipId(1),
        requested_start: secs(start),
        actual_start: secs(actual),
        requested_end: secs(start + 5),
        end: secs(start + 5),
        joins_before: false,
        cut: VideoCut {
            method: video.clone(),
            first_pos: 0,
            end_pos: 0,
            actual_start: secs(actual),
            display_end: secs(start + 5),
            drop: Vec::new(),
        },
        title: format!("Segment {segment}"),
        video,
        audio_offset_us: 12_000,
        est_bytes: 1_000_000,
    }
}

fn output(name: &str, part: PartPlan) -> OutputPlan {
    OutputPlan {
        file_name: name.into(),
        path: PathBuf::from("/out").join(name),
        est_bytes: part.est_bytes,
        parts: vec![part],
        collides: false,
    }
}

impl ExportPlan {
    pub fn sample() -> ExportPlan {
        let stream = |index, kind, codec: &str| StreamPlan {
            key: StreamKey {
                clip: ClipId(1),
                index,
            },
            kind,
            codec: codec.into(),
            action: StreamAction::Keep,
            compatible: true,
        };
        ExportPlan {
            request_id: 1,
            mode: ExportMode::Separate,
            container: Container::Mp4,
            on_exists: OnExists::AutoNumber,
            chapters: false,
            sources: Vec::new(),
            protected: Vec::new(),
            outputs: vec![
                output("clip-1.mp4", part(1, 10, 8, VideoMethod::KeyframeSnap)),
                output("clip-2.mp4", part(2, 20, 20, VideoMethod::Copy)),
            ],
            streams: vec![
                stream(0, StreamType::Video, "h264"),
                stream(1, StreamType::Audio, "aac"),
            ],
            consent_needed: Vec::new(),
            blockers: Vec::new(),
            warnings: Vec::new(),
            template_issues: Vec::new(),
            dest: Some(DestInfo {
                dir: PathBuf::from("/out"),
                fs_label: "APFS".into(),
                free_bytes: 1 << 40,
                read_only: false,
                max_file_bytes: None,
            }),
            chapters_supported: true,
            log: None,
            all_or_none: false,
            reencode: None,
            est_total_bytes: 2_000_000,
        }
    }
}

impl ExportReport {
    pub fn sample() -> ExportReport {
        let plan = ExportPlan::sample();
        ExportReport {
            outputs: plan
                .outputs
                .into_iter()
                .map(|o| OutputResult {
                    path: o.path,
                    bytes: o.est_bytes,
                    modified: None,
                    taken: Vec::new(),
                    parts: o
                        .parts
                        .into_iter()
                        .map(|p| {
                            let done = PartResult::Done {
                                method: p.video,
                                actual_start: p.actual_start,
                                audio_offset_us: p.audio_offset_us,
                            };
                            (p.segment, done)
                        })
                        .collect(),
                })
                .collect(),
            cancelled: false,
            error: None,
            warnings: Vec::new(),
        }
    }
}
