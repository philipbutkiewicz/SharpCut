use sharpcut_media::remote;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use sharpcut_media::export::containers::{Compat, all_containers, check_stream};
use sharpcut_media::export::cutplan::{VideoCut, plan_audio_cut, plan_video_cut};
use sharpcut_media::export::index::StreamIndex;
use sharpcut_media::export::splice::{join_block, open_gop_join};
use sharpcut_media::export::streams::DisplayParams;
use sharpcut_media::export::streams::SourceStream;
use sharpcut_media::export::{Container, CutMode, StreamType, UnsupportedReason, VideoMethod};
use sharpcut_media::transcode::{AudioTarget, RateControl, VideoTarget};
use sharpcut_media::{CodecParameters, Timestamp};

use super::location::{check_destination, resolve_dir};
use super::names::{NameInputs, NameItem, NamedOutput, name_outputs, resolve_collisions};
use super::types::*;
use super::{ClipInput, PlanInputs, same_source};
use crate::fs_detect::profile_or_strictest;
use crate::fs_profile::FsProfile;
use crate::messages::MessageKey;
use crate::naming::{
    ExportCounters, NamesError, SegNameInfo, TemplateIssue, TemplateIssueKind, validate_template,
};
use crate::segments::{ClipId, Segment};
use crate::tools::estimate::estimate;
use crate::tools::options::conform;
use crate::tools::options::resolve;
use crate::tools::{InputInfo, ToolEnv, TranscodeOptions, transcode};

const AV_OFFSET_WARN_US: i64 = 40_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoParams {
    pub stream: usize,
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub pix_fmt: String,
    pub frame_rate: (i64, i64),
    pub extradata: Vec<u8>,
    pub hdr: bool,
    pub display: DisplayParams,
    pub encoder: Result<String, UnsupportedReason>,
    pub unsupported_in: Vec<Container>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioParams {
    pub stream: usize,
    pub codec: String,
    pub sample_rate: u32,
    pub channels: u32,
    pub unsupported_in: Vec<Container>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OtherParams {
    pub stream: usize,
    pub kind: StreamType,
    pub codec: String,
    pub unsupported_in: Vec<Container>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct StreamParams {
    pub video: Option<VideoParams>,
    pub audio: Vec<AudioParams>,
    pub other: Vec<OtherParams>,
}

pub fn unsupported_containers(kind: StreamType, params: &CodecParameters) -> Vec<Container> {
    all_containers()
        .iter()
        .copied()
        .filter(|&c| check_stream(c, kind, params) == Compat::Unsupported)
        .collect()
}

pub fn merge_compat(a: &StreamParams, b: &StreamParams, clip: &str) -> Vec<MessageKey> {
    let clip = || clip.to_string();
    let mut video = Vec::new();
    let mut audio = Vec::new();
    let mut display = Vec::new();
    let differ = |list: &mut Vec<String>, same: bool, x: String, y: String| {
        if !same {
            list.push(format!("{x} / {y}"));
        }
    };
    let mut streams_differ = a.video.is_some() != b.video.is_some();
    if let (Some(a), Some(b)) = (&a.video, &b.video) {
        let v = &mut video;
        differ(v, a.codec == b.codec, a.codec.clone(), b.codec.clone());
        differ(
            v,
            (a.width, a.height) == (b.width, b.height),
            format!("{}x{}", a.width, a.height),
            format!("{}x{}", b.width, b.height),
        );
        let crop = |v: &VideoParams| {
            let c = v.display.crop;
            format!("crop {}:{}:{}:{}", c.left, c.right, c.top, c.bottom)
        };
        differ(v, a.display.crop == b.display.crop, crop(a), crop(b));
        differ(
            v,
            a.pix_fmt == b.pix_fmt,
            a.pix_fmt.clone(),
            b.pix_fmt.clone(),
        );
        let (an, ad) = a.frame_rate;
        let (bn, bd) = b.frame_rate;
        differ(
            v,
            an as i128 * bd as i128 == bn as i128 * ad as i128,
            format!("{an}/{ad} fps"),
            format!("{bn}/{bd} fps"),
        );
        if a.codec == b.codec && a.extradata != b.extradata {
            video.push("SPS/PPS".into());
        }
        let (a, b) = (&a.display, &b.display);
        if a.rotation != b.rotation {
            display.push(MessageKey::ExportMergeRotation { clip: clip() });
        }
        if a.sar != b.sar {
            display.push(MessageKey::ExportMergeAspect { clip: clip() });
        }
        if a.color != b.color || a.hdr != b.hdr {
            display.push(MessageKey::ExportMergeColor { clip: clip() });
        }
    }
    streams_differ |= a.audio.len() != b.audio.len();
    for (a, b) in a.audio.iter().zip(&b.audio) {
        let list = &mut audio;
        differ(list, a.codec == b.codec, a.codec.clone(), b.codec.clone());
        differ(
            list,
            a.sample_rate == b.sample_rate,
            format!("{} Hz", a.sample_rate),
            format!("{} Hz", b.sample_rate),
        );
        differ(
            list,
            a.channels == b.channels,
            format!("{} ch", a.channels),
            format!("{} ch", b.channels),
        );
    }
    let timed = |p: &StreamParams| {
        p.other
            .iter()
            .filter(|o| matches!(o.kind, StreamType::Subtitle | StreamType::Data))
            .map(|o| (o.stream, o.codec.clone()))
            .collect::<Vec<_>>()
    };
    // Parts are written into the first clip's streams by their numbers.
    let numbers = |p: &StreamParams| {
        let video = p.video.as_ref().map(|v| v.stream);
        let audio: Vec<usize> = p.audio.iter().map(|a| a.stream).collect();
        (video, audio, timed(p))
    };
    streams_differ |= numbers(a) != numbers(b);

    let mut out: Vec<MessageKey> = video
        .into_iter()
        .map(|detail| MessageKey::ExportMergeVideo {
            clip: clip(),
            detail,
        })
        .chain(
            audio
                .into_iter()
                .map(|detail| MessageKey::ExportMergeAudio {
                    clip: clip(),
                    detail,
                }),
        )
        .chain(display)
        .collect();
    if streams_differ {
        out.push(MessageKey::ExportMergeStreams { clip: clip() });
    }
    out
}

/// A crop inside the video stream is not in `display`, and stays.
pub(crate) fn copy_losses(container: Container, video: &VideoParams) -> Vec<MessageKey> {
    let label = || String::from(container.label());
    let mut out = Vec::new();
    if container.loses_crop() && video.display.crop != Default::default() {
        out.push(MessageKey::ExportCropShows { container: label() });
    }
    if container.loses_rotation() && video.display.is_turned() {
        out.push(MessageKey::ExportRotationLost { container: label() });
    }
    out
}

fn file_label(path: &Path) -> String {
    let path = remote::name(path);
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

fn action(req: &ExportRequest, clip: ClipId, index: usize) -> StreamAction {
    let key = StreamKey { clip, index };
    req.streams.get(&key).copied().unwrap_or(StreamAction::Keep)
}

fn kept(req: &ExportRequest, clip: &ClipInput) -> StreamParams {
    let keep = |i: usize| action(req, clip.id, i) != StreamAction::Drop;
    let mut p = clip.params.clone();
    p.audio.retain(|a| keep(a.stream));
    p.other.retain(|o| keep(o.stream));
    p
}

fn stream_plans(
    req: &ExportRequest,
    clip: &ClipInput,
    options: Option<&TranscodeOptions>,
    out: &mut ExportPlan,
) {
    let p = &clip.params;
    let mut all: Vec<(usize, StreamType, &str, &[Container])> = Vec::new();
    if let Some(v) = &p.video {
        all.push((v.stream, StreamType::Video, &v.codec, &v.unsupported_in));
    }
    for a in &p.audio {
        all.push((a.stream, StreamType::Audio, &a.codec, &a.unsupported_in));
    }
    for o in &p.other {
        all.push((o.stream, o.kind, &o.codec, &o.unsupported_in));
    }
    all.sort_by_key(|s| s.0);
    for (index, kind, codec, unsupported_in) in all {
        let action = action(req, clip.id, index);
        let is_video = p.video.as_ref().is_some_and(|v| v.stream == index);
        let encoded = options.is_some_and(|o| match kind {
            StreamType::Video => is_video,
            StreamType::Audio => matches!(o.audio, AudioTarget::Encode { .. }),
            _ => false,
        });
        let compatible = encoded || !unsupported_in.contains(&req.container);
        let blocked = match action {
            // What the re-encode cannot keep is found by the Transcode checks.
            StreamAction::Keep => !compatible && options.is_none(),
            // There is no export without its video stream.
            StreamAction::Drop => is_video,
            StreamAction::Reencode => true,
        };
        if blocked {
            block(
                out,
                BlockerKind::StreamUnsupported,
                MessageKey::ExportStreamUnsupported {
                    stream: format!("#{index}"),
                    codec: codec.to_string(),
                    container: req.container.label().into(),
                },
            );
        }
        out.streams.push(StreamPlan {
            key: StreamKey {
                clip: clip.id,
                index,
            },
            kind,
            codec: codec.to_string(),
            action,
            compatible,
        });
    }
}

fn block(out: &mut ExportPlan, kind: BlockerKind, message: MessageKey) {
    if !out
        .blockers
        .iter()
        .any(|b| b.kind == kind && b.message == message)
    {
        out.blockers.push(Blocker { kind, message });
    }
}

fn warn(out: &mut ExportPlan, message: MessageKey) {
    if !out.warnings.contains(&message) {
        out.warnings.push(message);
    }
}

struct Selected<'a> {
    segment: &'a Segment,
    /// 1-based.
    number: usize,
    end: Timestamp,
    /// The start of the segment that touches this one's end.
    shared_end: Option<Timestamp>,
    joins_before: bool,
    clip: &'a ClipInput,
}

impl Selected<'_> {
    fn name(&self) -> String {
        segment_name(self.segment, self.number)
    }

    fn cut_end(&self) -> Timestamp {
        self.shared_end.unwrap_or(self.end)
    }
}

fn segment_name(s: &Segment, number: usize) -> String {
    match s.name.trim() {
        "" => number.to_string(),
        n => n.to_string(),
    }
}

fn select<'a>(
    req: &ExportRequest,
    inp: &PlanInputs<'a>,
    out: &mut ExportPlan,
) -> Vec<Selected<'a>> {
    let chosen: Vec<(usize, &'a Segment)> = inp
        .segments
        .iter()
        .enumerate()
        .filter(|(_, s)| req.segments.as_ref().is_none_or(|ids| ids.contains(&s.id)))
        .map(|(i, s)| (i + 1, s))
        .collect();
    if chosen.is_empty() {
        block(out, BlockerKind::NoSegments, MessageKey::ExportNoSegments);
        return Vec::new();
    }
    let open: Vec<String> = chosen
        .iter()
        .filter(|(_, s)| s.end.is_none())
        .map(|&(n, s)| segment_name(s, n))
        .collect();
    if !open.is_empty() {
        block(
            out,
            BlockerKind::OpenSegments,
            MessageKey::ExportOpenSegments {
                names: open.join(", "),
                count: open.len(),
            },
        );
        return Vec::new();
    }
    let mut selected = Vec::new();
    for (number, segment) in chosen {
        let Some(end) = segment.end else { continue };
        let Some(clip) = inp.clips.iter().find(|c| c.id == segment.clip) else {
            let path = inp.media.iter().find(|m| m.id == segment.clip);
            block(
                out,
                BlockerKind::SourceChanged,
                MessageKey::ExportSourceChanged {
                    clip: path.map(|m| file_label(&m.path)).unwrap_or_default(),
                },
            );
            continue;
        };
        if end <= segment.start {
            block(
                out,
                BlockerKind::EmptySegment,
                MessageKey::ExportEmptySegment {
                    name: segment_name(segment, number),
                },
            );
            continue;
        }
        selected.push(Selected {
            segment,
            number,
            end,
            shared_end: None,
            joins_before: false,
            clip,
        });
    }
    selected
}

fn video_index(clip: &ClipInput) -> Option<(&StreamIndex, &VideoParams)> {
    let v = clip.params.video.as_ref()?;
    let index = clip.index.streams.iter().find(|s| s.stream == v.stream)?;
    Some((index, v))
}

/// Of two touching segments the first ends at the keyframe the second starts at.
fn share_keyframes(req: &ExportRequest, selected: &mut [Selected]) {
    let start_of = |s: &Selected, end| {
        let (v, _) = video_index(s.clip)?;
        let origin = s.clip.info.start;
        let start = s.segment.start;
        let cut = plan_video_cut(v, origin, start, end, CutMode::Keyframe, req.snap, false);
        (!matches!(cut.method, VideoMethod::Unsupported(_))).then_some(cut.actual_start)
    };
    let starts: Vec<Option<Timestamp>> = selected.iter().map(|s| start_of(s, s.end)).collect();
    for a in 0..selected.len() {
        let (clip, end) = (selected[a].clip.id, selected[a].end);
        for b in 0..selected.len() {
            let touch = selected[b].clip.id == clip && selected[b].segment.start == end;
            let Some(shared) = starts[b].filter(|_| touch) else {
                continue;
            };
            if start_of(&selected[a], shared).is_some() {
                selected[a].shared_end = Some(shared);
                selected[b].joins_before = true;
            }
        }
    }
}

fn choose_method(
    req: &ExportRequest,
    sel: &Selected,
    v: &StreamIndex,
    params: &VideoParams,
    edit_list_ok: bool,
    out: &mut ExportPlan,
) -> VideoCut {
    let plan_cut = |mode, edit_list_ok| {
        plan_video_cut(
            v,
            sel.clip.info.start,
            sel.segment.start,
            sel.cut_end(),
            mode,
            req.snap,
            edit_list_ok,
        )
    };
    let mut cut = plan_cut(req.cut_mode, edit_list_ok);
    let VideoMethod::BoundaryReencode { frames, .. } = cut.method else {
        return cut;
    };
    let id = sel.segment.id;
    let consent = req.consent.get(&id);
    out.consent_needed.push(ConsentItem {
        segment: id,
        codec: params.codec.clone(),
        encoder: params.encoder.clone().unwrap_or_else(|_| "-".into()),
        frames,
    });
    if consent == Some(&Consent::UseKeyframe) {
        return plan_cut(CutMode::Keyframe, false);
    }
    match &params.encoder {
        Ok(encoder) => {
            cut.method = VideoMethod::BoundaryReencode {
                frames,
                codec: params.codec.clone(),
                encoder: encoder.clone(),
            };
            if let Some(reason) = join_block(v, sel.clip.info.start, &cut) {
                cut.method = VideoMethod::Unsupported(reason);
            } else if open_gop_join(v, sel.clip.info.start, &cut) {
                block(
                    out,
                    BlockerKind::SegmentUnsupported,
                    MessageKey::ExportExactOpenGop { name: sel.name() },
                );
            } else if consent.is_none() {
                block(
                    out,
                    BlockerKind::ConsentRequired,
                    MessageKey::ExportConsentRequired,
                );
            }
        }
        Err(reason) => cut.method = VideoMethod::Unsupported(*reason),
    }
    cut
}

fn unsupported_message(reason: UnsupportedReason, name: String) -> MessageKey {
    use UnsupportedReason as R;
    match reason {
        R::NoEncoder => MessageKey::ExportExactNoEncoder { name },
        R::ParamsCannotMatch => MessageKey::ExportExactFormat { name },
        R::DynamicHdr => MessageKey::ExportExactDynamicHdr { name },
        R::Multiview => MessageKey::ExportExactMultiview { name },
        R::NoCleanStart => MessageKey::ExportExactNoCleanStart { name },
        _ => MessageKey::ExportSegmentUnsupported { name },
    }
}

fn span_bytes(clip: &ClipInput, kept: &StreamParams, start: Timestamp, end: Timestamp) -> u64 {
    let secs = |t: Timestamp| t.pts as f64 * t.tb.num as f64 / t.tb.den as f64;
    let duration = clip.info.duration.map(secs).filter(|&d| d > 0.0);
    let length = (secs(end) - secs(start)).max(0.0);
    let fraction = duration.map_or(1.0, |d| (length / d).min(1.0));
    let dropped = |i: usize| {
        let all = &clip.params;
        let listed =
            all.audio.iter().any(|a| a.stream == i) || all.other.iter().any(|o| o.stream == i);
        listed
            && !kept.audio.iter().any(|a| a.stream == i)
            && !kept.other.iter().any(|o| o.stream == i)
    };
    let (mut all, mut left) = (0u64, 0u64);
    for s in &clip.index.streams {
        let bytes = s.bytes_in(0..s.packets.len());
        all += bytes;
        if !dropped(s.stream) {
            left += bytes;
        }
    }
    let share = if all == 0 {
        1.0
    } else {
        left as f64 / all as f64
    };
    (clip.size as f64 * fraction * share) as u64
}

fn plan_part(
    req: &ExportRequest,
    sel: &Selected,
    edit_list_ok: bool,
    out: &mut ExportPlan,
) -> Option<PartPlan> {
    let empty = || MessageKey::ExportEmptySegment { name: sel.name() };
    let Some((v, params)) = video_index(sel.clip) else {
        block(out, BlockerKind::EmptySegment, empty());
        return None;
    };
    let title = match sel.segment.name.trim() {
        "" => format!("Segment {}", sel.number),
        n => n.to_string(),
    };
    let mut cut = choose_method(req, sel, v, params, edit_list_ok, out);
    // The last picture may be shorter than the time up to the next part.
    cut.display_end = sel.shared_end.unwrap_or(cut.display_end);
    match cut.method {
        VideoMethod::Unsupported(UnsupportedReason::NoVideoInRange) => {
            block(out, BlockerKind::EmptySegment, empty());
            return None;
        }
        VideoMethod::Unsupported(reason) => block(
            out,
            BlockerKind::SegmentUnsupported,
            unsupported_message(reason, sel.name()),
        ),
        _ => {}
    }

    let origin = sel.clip.info.start;
    let params = kept(req, sel.clip);
    let stream = |i: usize| sel.clip.index.streams.iter().find(|s| s.stream == i);
    let offset = params
        .audio
        .iter()
        .filter_map(|a| stream(a.stream))
        .map(|a| plan_audio_cut(a, origin, cut.actual_start, sel.cut_end(), sel.joins_before))
        .map(|a| a.offset_us)
        .max_by_key(|o| o.unsigned_abs())
        .unwrap_or(0);
    let mut bytes = span_bytes(sel.clip, &params, cut.actual_start, sel.cut_end());
    if let VideoMethod::BoundaryReencode { frames, .. } = cut.method {
        // Re-encoded frames can be several times the size of the source's.
        bytes += 3 * v.bytes_in(cut.first_pos..cut.first_pos + frames as usize);
    }
    if matches!(cut.method, VideoMethod::Unsupported(_)) {
        bytes = 0;
    }

    Some(PartPlan {
        segment: sel.segment.id,
        clip: sel.clip.id,
        requested_start: sel.segment.start,
        requested_end: sel.end,
        actual_start: cut.actual_start,
        end: sel.cut_end(),
        joins_before: sel.joins_before,
        video: cut.method.clone(),
        cut,
        title,
        audio_offset_us: offset,
        est_bytes: bytes + bytes / 100,
    })
}

fn plan_reencoded_part(
    req: &ExportRequest,
    sel: &Selected,
    encoder: &str,
    bytes: u64,
    out: &mut ExportPlan,
) -> Option<PartPlan> {
    let empty = || MessageKey::ExportEmptySegment { name: sel.name() };
    let in_range = video_index(sel.clip).is_some_and(|(v, _)| {
        let cut = plan_video_cut(
            v,
            sel.clip.info.start,
            sel.segment.start,
            sel.end,
            CutMode::Keyframe,
            req.snap,
            false,
        );
        cut.method != VideoMethod::Unsupported(UnsupportedReason::NoVideoInRange)
    });
    if !in_range {
        block(out, BlockerKind::EmptySegment, empty());
        return None;
    }
    let video = VideoMethod::Reencode {
        encoder: encoder.into(),
    };
    Some(PartPlan {
        segment: sel.segment.id,
        clip: sel.clip.id,
        requested_start: sel.segment.start,
        requested_end: sel.end,
        actual_start: sel.segment.start,
        end: sel.end,
        joins_before: false,
        cut: VideoCut {
            method: video.clone(),
            first_pos: 0,
            end_pos: 0,
            actual_start: sel.segment.start,
            display_end: sel.end,
            drop: Vec::new(),
        },
        video,
        title: match sel.segment.name.trim() {
            "" => format!("Segment {}", sel.number),
            n => n.to_string(),
        },
        audio_offset_us: 0,
        est_bytes: bytes,
    })
}

fn input_info(req: &ExportRequest, clip: &ClipInput) -> InputInfo {
    let mut media = clip.info.clone();
    // Export writes its own chapters.
    media.chapters = 0;
    InputInfo {
        id: clip.id.0,
        path: clip.path.clone(),
        name: file_label(&clip.path),
        size: clip.size,
        mtime_ms: clip.mtime_unix_ms,
        stamp: None,
        media,
        streams: clip
            .streams
            .iter()
            .filter(|s| action(req, clip.id, s.index) != StreamAction::Drop)
            .cloned()
            .collect(),
        params: kept(req, clip),
    }
}

struct Encoding {
    options: TranscodeOptions,
    target: Option<VideoTarget>,
    inputs: Vec<(ClipId, InputInfo)>,
    lost: Vec<StreamKey>,
}

fn plan_encoding(
    req: &ExportRequest,
    inp: &PlanInputs,
    clips: &[&ClipInput],
    out: &mut ExportPlan,
) -> Option<Encoding> {
    let mut options = req.reencode.clone()?;
    options.container = req.container;
    // A join takes the first file's standard.
    let first = clips.first().and_then(|c| c.params.video.as_ref());
    let mut options = conform(&options, first);
    let env = ToolEnv {
        settings: inp.settings,
        probe: inp.probe,
        encoders: inp.encoders,
        now_ms: inp.now_ms,
    };
    let threads = transcode::threads();
    let inputs: Vec<(ClipId, InputInfo)> =
        clips.iter().map(|c| (c.id, input_info(req, c))).collect();
    let mut lost = Vec::new();
    for (id, input) in &inputs {
        let mut checked = transcode::check(input, &options, &env, threads, None);
        for issue in std::mem::take(&mut checked.issues) {
            if issue.blocks {
                block(out, BlockerKind::StreamUnsupported, issue.message);
            } else {
                warn(out, issue.message);
            }
        }
        for d in &checked.dropped {
            lost.push(StreamKey {
                clip: *id,
                index: d.stream,
            });
            // Removed audio is what was asked for.
            if options.audio != AudioTarget::Drop || d.kind != StreamType::Audio {
                warn(out, dropped(&input.name, d.stream, &d.codec));
            }
        }
    }
    let mut target = None;
    if let Some((_, input)) = inputs.first()
        && let Ok((video, _)) = resolve(&options, input, inp.encoders, threads)
    {
        options.size = video.size;
        options.encoder = Some(video.encoder.clone());
        target = Some(video);
    }
    Some(Encoding {
        options,
        target,
        inputs,
        lost,
    })
}

fn dropped(name: &str, stream: usize, codec: &str) -> MessageKey {
    MessageKey::ToolStreamDropped {
        name: name.into(),
        stream: format!("#{stream} {codec}"),
    }
}

fn same_audio_setup(a: &SourceStream, b: &SourceStream) -> bool {
    // SAFETY: both parameters own their structs; extradata holds `extradata_size` bytes.
    unsafe {
        let (a, b) = (&*a.params.as_ptr(), &*b.params.as_ptr());
        let extra = |data: *mut u8, size: i32| {
            if data.is_null() {
                &[][..]
            } else {
                std::slice::from_raw_parts(data, size.max(0) as usize)
            }
        };
        a.profile == b.profile
            && a.frame_size == b.frame_size
            && a.bits_per_raw_sample == b.bits_per_raw_sample
            && extra(a.extradata, a.extradata_size) == extra(b.extradata, b.extradata_size)
    }
}

fn check_join(encoding: &mut Encoding, out: &mut ExportPlan) {
    let Some(((_, first), rest)) = encoding.inputs.split_first() else {
        return;
    };
    let of = |input: &InputInfo, kind: StreamType, lost: &[StreamKey], clip: ClipId| {
        input
            .streams
            .iter()
            .filter(|s| s.kind == kind)
            .filter(|s| !lost.iter().any(|k| k.clip == clip && k.index == s.index))
            .cloned()
            .collect::<Vec<_>>()
    };
    let first_id = encoding.inputs[0].0;
    let audio = of(first, StreamType::Audio, &encoding.lost, first_id);
    let subtitles = of(first, StreamType::Subtitle, &encoding.lost, first_id);
    let mut extra = Vec::new();
    for (id, input) in rest {
        let clip = || input.name.clone();
        let target = encoding.target.as_ref();
        if target.is_some_and(|t| transcode::loses_beside(input, first, t)) {
            warn(out, MessageKey::ToolSecondViewLost { name: clip() });
        }
        if let (Some(a), Some(b)) = (&first.params.video, &input.params.video) {
            let rate = |(n, d): (i64, i64), (on, od): (i64, i64)| {
                n as i128 * od as i128 != on as i128 * d as i128
            };
            // Decoding applies each clip's own crop.
            let display = |v: &VideoParams| DisplayParams {
                crop: Default::default(),
                ..v.display.clone()
            };
            let differs = (a.width, a.height) != (b.width, b.height)
                || a.pix_fmt != b.pix_fmt
                || rate(a.frame_rate, b.frame_rate)
                || display(a) != display(b)
                || a.hdr != b.hdr;
            if differs {
                warn(out, MessageKey::ExportJoinMatched { clip: clip() });
                warn(out, MessageKey::ToolMatchRules);
            }
            if a.hdr != b.hdr {
                warn(out, MessageKey::ToolHdrMix);
            }
        }
        let theirs = of(input, StreamType::Audio, &encoding.lost, *id);
        let their_subtitles = of(input, StreamType::Subtitle, &encoding.lost, *id);
        for (mine, list) in [(&audio, &theirs), (&subtitles, &their_subtitles)] {
            for s in list.iter().skip(mine.len()) {
                warn(out, dropped(&input.name, s.index, &s.codec));
                extra.push(StreamKey {
                    clip: *id,
                    index: s.index,
                });
            }
        }
        for (a, b) in subtitles.iter().zip(&their_subtitles) {
            if a.codec != b.codec {
                let message = MessageKey::ToolTrackIncompatible {
                    name: clip(),
                    stream: format!("#{} {}", b.index, b.codec),
                };
                block(out, BlockerKind::MergeIncompatible, message);
            }
        }
        if input
            .streams
            .iter()
            .any(|s| s.kind == StreamType::Attachment)
        {
            warn(out, MessageKey::ToolNotCarried { name: clip() });
        }
        match encoding.options.audio {
            AudioTarget::Drop => {}
            AudioTarget::Copy => {
                if theirs.len() < audio.len() {
                    let detail = format!("{} / {} audio", audio.len(), theirs.len());
                    let message = MessageKey::ExportMergeAudio {
                        clip: clip(),
                        detail,
                    };
                    block(out, BlockerKind::MergeIncompatible, message);
                }
                for (a, b) in audio.iter().zip(&theirs) {
                    let params = |input: &InputInfo, s: &SourceStream| {
                        input
                            .params
                            .audio
                            .iter()
                            .find(|p| p.stream == s.index)
                            .map(|p| (p.codec.clone(), p.sample_rate, p.channels))
                    };
                    let (Some(x), Some(y)) = (params(first, a), params(input, b)) else {
                        continue;
                    };
                    if x != y || !same_audio_setup(a, b) {
                        let detail = format!(
                            "{} {} Hz {} ch / {} {} Hz {} ch",
                            x.0, x.1, x.2, y.0, y.1, y.2
                        );
                        let message = MessageKey::ExportMergeAudio {
                            clip: clip(),
                            detail,
                        };
                        block(out, BlockerKind::MergeIncompatible, message);
                    }
                }
            }
            AudioTarget::Encode {
                channels,
                sample_rate,
                ..
            } => {
                if theirs.len() < audio.len() {
                    warn(out, MessageKey::ToolMatchRules);
                }
                for (a, b) in audio.iter().zip(&theirs) {
                    let find = |input: &InputInfo, s: &SourceStream| {
                        input
                            .params
                            .audio
                            .iter()
                            .find(|p| p.stream == s.index)
                            .map(|p| (p.sample_rate, p.channels))
                    };
                    let (Some(x), Some(y)) = (find(first, a), find(input, b)) else {
                        continue;
                    };
                    let to = channels.map_or(x.1, u32::from);
                    if y.1 > to {
                        let message = MessageKey::ExportDownmixed {
                            clip: clip(),
                            from: y.1,
                            to,
                        };
                        warn(out, message);
                    }
                    if sample_rate.is_none() && y.0 != x.0 {
                        let message = MessageKey::ToolAudioResampled {
                            name: clip(),
                            rate: x.0,
                        };
                        warn(out, message);
                    }
                }
            }
        }
    }
    encoding.lost.extend(extra);
}

fn profile_of(inp: &PlanInputs, dir: &Path) -> FsProfile {
    profile_or_strictest(inp.probe, dir)
}

fn name_failure(
    req: &ExportRequest,
    error: NamesError,
    source: &Path,
    ext: &str,
    fs: &FsProfile,
    out: &mut ExportPlan,
) {
    let whole = |kind| TemplateIssue {
        kind,
        span: 0..req.template.len(),
    };
    let (kind, message) = match error {
        NamesError::Template(issue) => {
            let mut issues = validate_template(&req.template, &[], source, ext, fs);
            issues.retain(|i| {
                matches!(
                    i.kind,
                    TemplateIssueKind::UnknownVariable(_) | TemplateIssueKind::Unterminated
                )
            });
            if issues.is_empty() {
                issues.push(issue);
            }
            let message = issues[0].clone().into();
            out.template_issues = issues;
            (BlockerKind::TemplateInvalid, message)
        }
        e => {
            match e {
                NamesError::DuplicateNames { .. } => out
                    .template_issues
                    .push(whole(TemplateIssueKind::DuplicateNames)),
                NamesError::SameAsSource => out
                    .template_issues
                    .push(whole(TemplateIssueKind::SameAsSource)),
                _ => {}
            }
            (BlockerKind::NamesInvalid, e.into())
        }
    };
    block(out, kind, message);
}

fn protected_paths(inp: &PlanInputs) -> Vec<PathBuf> {
    inp.media
        .iter()
        .map(|m| m.path.clone())
        .chain(inp.clips.iter().map(|c| c.path.clone()))
        .chain(inp.project_file.map(Path::to_path_buf))
        .collect()
}

fn source_plan(req: &ExportRequest, clip: &ClipInput, lost: &[StreamKey]) -> Option<SourcePlan> {
    let video = clip.params.video.as_ref()?;
    let video_stream = video.stream;
    let p = kept(req, clip);
    let mut streams = vec![(video_stream, StreamType::Video)];
    let mut rest: Vec<(usize, StreamType)> = p
        .audio
        .iter()
        .map(|a| (a.stream, StreamType::Audio))
        .chain(p.other.iter().map(|o| (o.stream, o.kind)))
        .collect();
    rest.sort_by_key(|s| s.0);
    rest.retain(|&(index, _)| !lost.iter().any(|k| k.clip == clip.id && k.index == index));
    streams.extend(rest);
    Some(SourcePlan {
        video: video.clone(),
        clip: clip.id,
        path: clip.path.clone(),
        size: clip.size,
        mtime_unix_ms: clip.mtime_unix_ms,
        origin: clip.info.start,
        index: clip.index.clone(),
        video_stream,
        streams,
    })
}

/// Copying a part that starts on open GOP onto another loses frames; a re-encoded start does not.
fn block_open_gop_joins(parts: &[(Selected, PartPlan)], out: &mut ExportPlan) {
    for (sel, part) in parts.iter().skip(1) {
        let copied = matches!(
            part.video,
            VideoMethod::Copy | VideoMethod::KeyframeSnap | VideoMethod::EditList { .. }
        );
        let open_gop = video_index(sel.clip).is_some_and(|(v, params)| {
            let at = part.cut.first_pos;
            v.packets.get(at).is_some_and(|p| p.non_idr)
                || (params.codec == "hevc" && !v.leading(at).is_empty())
        });
        if copied && open_gop {
            block(
                out,
                BlockerKind::MergeIncompatible,
                MessageKey::ExportMergeOpenGop {
                    clip: file_label(&sel.clip.path),
                },
            );
        }
    }
}

fn name_parts(
    req: &ExportRequest,
    inp: &PlanInputs,
    selected: &[(Selected, PartPlan)],
    dirs: &[PathBuf],
    out: &mut ExportPlan,
) -> Vec<NamedOutput> {
    let items: Vec<NameItem> = selected
        .iter()
        .zip(dirs)
        .enumerate()
        .map(|(i, ((s, _), dir))| NameItem {
            clip_path: remote::name(&s.clip.path),
            info: SegNameInfo {
                from: s.segment.start,
                to: s.end,
                number: s.number,
                total: inp.segments.len(),
                selected_number: i + 1,
                label: s.segment.name.trim().to_string(),
            },
            dir: dir.clone(),
        })
        .collect();
    let Some(first) = items.first() else {
        return Vec::new();
    };
    let protected = protected_paths(inp);
    let ext = format!(".{}", req.container.ext());
    let fs_for = |dir: &Path| profile_of(inp, dir);
    let named = name_outputs(
        &NameInputs {
            mode: req.mode,
            template: &req.template,
            ext: &ext,
            items: &items,
            epoch_ms: inp.now_ms,
            counter: ExportCounters::default(),
            protected: &protected,
        },
        &fs_for,
    );
    let mut outputs = match named {
        Ok(outputs) => outputs,
        Err(e) => {
            let fs = fs_for(&first.dir);
            name_failure(req, e, &first.clip_path, &ext, &fs, out);
            return Vec::new();
        }
    };

    // Collisions are resolved per folder, each with its own volume's rules.
    let mut folders: BTreeMap<PathBuf, Vec<usize>> = BTreeMap::new();
    for (i, o) in outputs.iter().enumerate() {
        let dir = o.path.parent().map(Path::to_path_buf).unwrap_or_default();
        folders.entry(dir).or_default().push(i);
    }
    for (dir, at) in folders {
        let mut group: Vec<NamedOutput> = at.iter().map(|&i| outputs[i].clone()).collect();
        resolve_collisions(&mut group, req.on_exists, &fs_for(&dir), &protected);
        for (i, o) in at.into_iter().zip(group) {
            outputs[i] = o;
        }
    }
    outputs
}

/// Space is checked against everything that lands on the same volume.
fn check_volumes(inp: &PlanInputs, sizes: &[(PathBuf, u64, Option<String>)], out: &mut ExportPlan) {
    let volume = |dir: &Path| inp.probe.probe(dir).ok().map(|v| (v.label, v.free_bytes));
    let volumes: Vec<_> = sizes.iter().map(|(dir, ..)| volume(dir)).collect();
    let mut done: Vec<&PathBuf> = Vec::new();
    for (i, (dir, ..)) in sizes.iter().enumerate() {
        if done.contains(&dir) {
            continue;
        }
        done.push(dir);
        let est: Vec<u64> = sizes
            .iter()
            .zip(&volumes)
            .filter(|((d, ..), v)| d == dir || (v.is_some() && **v == volumes[i]))
            .map(|((_, est, _), _)| *est)
            .collect();
        let names: Vec<String> = sizes
            .iter()
            .filter(|(d, ..)| d == dir)
            .filter_map(|(.., name)| name.clone())
            .collect();
        let (info, blockers) = check_destination(inp.probe, dir, &est, &names);
        if out.dest.is_none() {
            out.dest = info;
        }
        for b in blockers {
            block(out, b.kind, b.message);
        }
    }
}

pub fn plan(req: &ExportRequest, inp: &PlanInputs) -> ExportPlan {
    if !req.same_as_source {
        return plan_with(req, inp);
    }
    let mut clips: Vec<&ClipInput> = Vec::new();
    for s in inp
        .segments
        .iter()
        .filter(|s| req.segments.as_ref().is_none_or(|ids| ids.contains(&s.id)))
    {
        if let Some(c) = inp.clips.iter().find(|c| c.id == s.clip)
            && !clips.iter().any(|k| k.id == c.id)
        {
            clips.push(c);
        }
    }
    if clips.is_empty() {
        clips.extend(inp.clips.first());
    }
    let resolved = same_source::resolve(&clips, req);
    let mut fixed = req.clone();
    fixed.container = resolved.container;
    let mut out = plan_with(&fixed, inp);
    if let Some(wanted) = resolved.changed_from {
        warn(
            &mut out,
            MessageKey::ExportContainerChanged {
                wanted: wanted.label().into(),
                used: resolved.container.label().into(),
            },
        );
    }
    out
}

fn plan_with(req: &ExportRequest, inp: &PlanInputs) -> ExportPlan {
    let mut out = ExportPlan {
        reencode: None,
        request_id: req.request_id,
        mode: req.mode,
        container: req.container,
        on_exists: req.on_exists,
        chapters: req.chapters && req.container.supports_chapters(),
        sources: Vec::new(),
        protected: protected_paths(inp),
        outputs: Vec::new(),
        streams: Vec::new(),
        consent_needed: Vec::new(),
        blockers: Vec::new(),
        warnings: Vec::new(),
        template_issues: Vec::new(),
        dest: None,
        chapters_supported: req.container.supports_chapters(),
        est_total_bytes: 0,
        log: req.write_log.then_some(LogOptions {
            cut_mode: match req.reencode {
                Some(_) => CutMode::Exact,
                None => req.cut_mode,
            },
            snap: req.snap,
        }),
        all_or_none: false,
    };
    if req.chapters && !out.chapters_supported {
        warn(
            &mut out,
            MessageKey::ExportChaptersSkipped {
                container: req.container.label().into(),
            },
        );
    }
    let mut selected = select(req, inp, &mut out);
    if req.shares_keyframes() {
        share_keyframes(req, &mut selected);
    }

    let mut clips: Vec<&ClipInput> = Vec::new();
    for s in &selected {
        if !clips.iter().any(|c| c.id == s.clip.id) {
            clips.push(s.clip);
        }
    }
    for clip in &clips {
        if inp.media.iter().any(|m| {
            m.id == clip.id && (m.size, m.mtime_unix_ms) != (clip.size, clip.mtime_unix_ms)
        }) {
            block(
                &mut out,
                BlockerKind::SourceChanged,
                MessageKey::ExportSourceChanged {
                    clip: file_label(&clip.path),
                },
            );
        }
        stream_plans(req, clip, req.reencode.as_ref(), &mut out);
        let hdr = clip.params.video.as_ref().is_some_and(|v| v.hdr);
        if hdr && req.container.is_ts() {
            warn(&mut out, MessageKey::ExportHdrNotice);
        }
        if let (Some(video), None) = (&clip.params.video, &req.reencode) {
            for loss in copy_losses(req.container, video) {
                warn(&mut out, loss);
            }
        }
    }
    let mut encoding = plan_encoding(req, inp, &clips, &mut out);
    if let Some(encoding) = &mut encoding {
        if req.mode == ExportMode::Merge {
            check_join(encoding, &mut out);
        }
        out.reencode = Some(encoding.options.clone());
        for s in &mut out.streams {
            if encoding.lost.contains(&s.key) {
                s.action = StreamAction::Drop;
            }
        }
    }
    let lost = encoding.as_ref().map_or(&[][..], |e| &e.lost);
    out.sources
        .extend(clips.iter().filter_map(|c| source_plan(req, c, lost)));
    if req.mode == ExportMode::Merge
        && encoding.is_none()
        && let Some((first, rest)) = clips.split_first()
    {
        let base = kept(req, first);
        for clip in rest {
            for message in merge_compat(&base, &kept(req, clip), &file_label(&clip.path)) {
                block(&mut out, BlockerKind::MergeIncompatible, message);
            }
        }
    }

    let mut parts: Vec<(Selected, PartPlan)> = Vec::new();
    for s in selected {
        // Only the head of a file can hide its lead-in.
        let head = req.mode == ExportMode::Separate || parts.is_empty();
        let edit_list_ok = head && req.container.supports_edit_list();
        let part = match &encoding {
            Some(e) => {
                let secs = |t: Timestamp| t.to_seconds();
                let length = ((secs(s.end) - secs(s.segment.start)) * 1e6) as i64;
                let bytes = e
                    .inputs
                    .iter()
                    .find(|(id, _)| *id == s.clip.id)
                    .map_or(0, |(_, i)| estimate(&e.options, i, length).0);
                let encoder = e.options.encoder.as_deref().unwrap_or("-");
                plan_reencoded_part(req, &s, encoder, bytes.max(1), &mut out)
            }
            None => plan_part(req, &s, edit_list_ok, &mut out),
        };
        if let Some(part) = part {
            parts.push((s, part));
        }
    }
    if req.mode == ExportMode::Merge && encoding.is_none() {
        block_open_gop_joins(&parts, &mut out);
    }
    if let Some(worst) = parts
        .iter()
        .map(|(_, p)| p.audio_offset_us)
        .max_by_key(|o| o.unsigned_abs())
        && worst.unsigned_abs() > AV_OFFSET_WARN_US as u64
    {
        let ms = (worst as f64 / 1000.0).round() as i64;
        warn(&mut out, MessageKey::ExportAvOffset { ms });
    }

    let mut dirs = Vec::with_capacity(parts.len());
    for (s, _) in &parts {
        match resolve_dir(req.location, req.working_folder.as_deref(), &s.clip.path) {
            Ok(dir) => dirs.push(dir),
            Err(message) => {
                block(&mut out, BlockerKind::WorkingFolderUnset, message);
                return out;
            }
        }
    }
    let names = name_parts(req, inp, &parts, &dirs, &mut out);

    let sizes: Vec<(PathBuf, u64, Option<String>)> = match req.mode {
        ExportMode::Merge => dirs
            .first()
            .map(|d| {
                let est = parts.iter().map(|(_, p)| p.est_bytes).sum();
                let name = names.first().map(|n| n.file_name.clone());
                (d.clone(), est, name)
            })
            .into_iter()
            .collect(),
        ExportMode::Separate => dirs
            .iter()
            .zip(&parts)
            .enumerate()
            .map(|(i, (d, (_, p)))| {
                let name = names.get(i).map(|n| n.file_name.clone());
                (d.clone(), p.est_bytes, name)
            })
            .collect(),
    };
    check_volumes(inp, &sizes, &mut out);
    let rough = req
        .reencode
        .as_ref()
        .is_some_and(|o| matches!(o.rate, RateControl::Quality(_)));
    if rough {
        // A guess warns about space and file size, it does not block.
        let guessed =
            |k: BlockerKind| matches!(k, BlockerKind::NotEnoughSpace | BlockerKind::FileTooLarge);
        if out.blockers.iter().any(|b| guessed(b.kind)) {
            out.blockers.retain(|b| !guessed(b.kind));
            warn(&mut out, MessageKey::ToolEstimateTooLarge);
        }
    }

    let mut planned = parts.into_iter().map(|(_, p)| p);
    for name in names {
        let parts: Vec<PartPlan> = match req.mode {
            ExportMode::Merge => planned.by_ref().collect(),
            ExportMode::Separate => planned.by_ref().take(1).collect(),
        };
        out.outputs.push(OutputPlan {
            est_bytes: parts.iter().map(|p| p.est_bytes).sum(),
            file_name: name.file_name,
            path: name.path,
            collides: name.collides,
            parts,
        });
    }
    out.est_total_bytes = out.outputs.iter().map(|o| o.est_bytes).sum();
    out
}
