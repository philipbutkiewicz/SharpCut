//! Merge planner and the merge job, lossless or re-encoded to match.

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;

use sharpcut_media::export::chapters::Chapter;
use sharpcut_media::export::containers::{Compat, check_stream};
use sharpcut_media::export::index::{StreamIndex, index_segment};
use sharpcut_media::export::join::{JoinJob, JoinTrack, join, silence_encoder};
use sharpcut_media::export::streams::SourceStream;
use sharpcut_media::export::{Container, StreamType};
use sharpcut_media::remote::{self, RemoteError, RemoteHold};
use sharpcut_media::transcode::{
    AudioTarget, HdrMode, InputSpec, RateControl, TranscodeError, TranscodeJob, VideoCodec,
    VideoTarget, can_tone_map, editing_format, transcode,
};
use sharpcut_media::{MediaError, Rational, Timestamp};

use super::common::{Writer, check_listed, check_space, check_unchanged, plan_names};
use super::estimate::estimate;
use super::options::{
    audio_limits, codec_label, codecs_for, conform, on_its_side, resolve, shown_size, target_size,
};
use super::transcode::{loses_beside, no_interlaced_coding};
use super::{
    DroppedStream, InputInfo, OutputTrack, Planned, PlannedTrack, ToolEnv, ToolIssue, ToolPreview,
    ToolRequest, ToolSpec, TrackCell, TrackLayout, TranscodeOptions,
};
use crate::export::outputs::OutputSet;
use crate::export::planner::merge_compat;
use crate::export::types::OnExists;
use crate::job::JobCtx;
use crate::jobs::{After, JobKind, JobSpec, Protected, Stage, TaskProgress, TaskReport, Work};
use crate::messages::{MessageKey, SOURCE_SHORT};

const LOG_MARKER: &str = "SharpCut merge log\n";

/// An output track: one stream index per input.
struct Track {
    kind: StreamType,
    sources: Vec<Option<usize>>,
    /// The followed input, whose language and tags the track takes.
    tags_from: Option<usize>,
}

impl Track {
    fn new(kind: StreamType, inputs: usize) -> Track {
        Track {
            kind,
            sources: vec![None; inputs],
            tags_from: None,
        }
    }

    /// The input and stream the output's parameters come from.
    fn first<'a>(&self, inputs: &[&'a InputInfo]) -> Option<(usize, &'a SourceStream)> {
        let (n, index) = self
            .sources
            .iter()
            .enumerate()
            .find_map(|(n, s)| Some((n, (*s)?)))?;
        Some((n, stream(inputs[n], index)?))
    }
}

fn stream(input: &InputInfo, index: usize) -> Option<&SourceStream> {
    input.streams.iter().find(|s| s.index == index)
}

fn of_kind(input: &InputInfo, kind: StreamType) -> impl Iterator<Item = &SourceStream> {
    input.streams.iter().filter(move |s| s.kind == kind)
}

fn language(s: &SourceStream) -> Option<&str> {
    s.metadata
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("language"))
        .map(|(_, v)| v.as_str())
        .filter(|v| !v.is_empty() && *v != "und")
}

/// The parts of extradata a decoder is set up from.
fn config(s: &SourceStream) -> Vec<u8> {
    let mut data = s.extradata.clone();
    match s.codec.as_str() {
        // STREAMINFO: block sizes, then rate, channels and depth. Frame sizes,
        // length and checksum differ from file to file.
        "flac" if data.len() >= 14 => {
            let mut out = data[..4].to_vec();
            out.extend_from_slice(&data[10..13]);
            out.push(data[13] & 0xf0);
            out
        }
        // Largest frame and average bit rate differ from file to file.
        "alac" if data.len() >= 36 => {
            data.drain(24..32);
            data
        }
        _ => data,
    }
}

fn compatible(a: &SourceStream, b: &SourceStream) -> bool {
    if a.kind != b.kind || a.codec != b.codec {
        return false;
    }
    if a.kind != StreamType::Audio {
        return true;
    }
    // SAFETY: the parameters own a valid AVCodecParameters for their whole life.
    let profile = |s: &SourceStream| unsafe { (*s.params.as_ptr()).profile };
    // AAC-LC comes with a config (MP4, MKV) or as ADTS without one; the join
    // converts between the two.
    let adts =
        a.codec == "aac" && profile(a) == 1 && (a.extradata.is_empty() || b.extradata.is_empty());
    profile(a) == profile(b)
        && (a.sample_rate, a.channels) == (b.sample_rate, b.channels)
        && (adts || config(a) == config(b))
}

/// The lines of an ASS or VobSub header that change how events look.
fn style_header(s: &SourceStream) -> Vec<String> {
    let wanted: &[&str] = match s.codec.as_str() {
        "ass" | "ssa" => &["Style:", "PlayRes", "ScaledBorderAndShadow", "WrapStyle"],
        "dvd_subtitle" => &["size:", "palette:"],
        _ => return Vec::new(),
    };
    String::from_utf8_lossy(&s.extradata)
        .lines()
        .map(str::trim)
        .filter(|l| wanted.iter().any(|w| l.starts_with(w)))
        .map(str::to_string)
        .collect()
}

const KINDS: [StreamType; 2] = [StreamType::Audio, StreamType::Subtitle];

/// Whether two streams may share an output track.
type Matches = fn(&SourceStream, &SourceStream) -> bool;

/// Re-encoded audio takes any audio; subtitles are still copied.
fn same_kind(a: &SourceStream, b: &SourceStream) -> bool {
    a.kind == b.kind && (a.kind == StreamType::Audio || a.codec == b.codec)
}

fn follow(inputs: &[&InputInfo], reference: usize, matches: Matches) -> Vec<Track> {
    let mut tracks = Vec::new();
    let mut wanted = Vec::new();
    for kind in KINDS {
        for s in of_kind(inputs[reference], kind) {
            let mut t = Track::new(kind, inputs.len());
            t.sources[reference] = Some(s.index);
            t.tags_from = Some(reference);
            tracks.push(t);
            wanted.push(s);
        }
    }
    for (n, input) in inputs.iter().enumerate() {
        if n == reference {
            continue;
        }
        let mut used = HashSet::new();
        // Every language match first, so that order cannot take another track's.
        for by_language in [true, false] {
            for (t, want) in tracks.iter_mut().zip(&wanted) {
                if t.sources[n].is_some() {
                    continue;
                }
                let found = of_kind(input, t.kind).find(|s| {
                    !used.contains(&s.index)
                        && matches(want, s)
                        && (!by_language || language(want) == language(s))
                });
                if let Some(s) = found {
                    used.insert(s.index);
                    t.sources[n] = Some(s.index);
                }
            }
        }
    }
    tracks
}

fn keep_all(inputs: &[&InputInfo], matches: Matches) -> Vec<Track> {
    let mut tracks: Vec<Track> = Vec::new();
    for (n, input) in inputs.iter().enumerate() {
        for kind in KINDS {
            for s in of_kind(input, kind) {
                let free = tracks.iter_mut().find(|t| {
                    t.sources[n].is_none()
                        && t.first(inputs).is_some_and(|(_, first)| {
                            matches(first, s) && language(first) == language(s)
                        })
                });
                match free {
                    Some(t) => t.sources[n] = Some(s.index),
                    None => {
                        let mut t = Track::new(kind, inputs.len());
                        t.sources[n] = Some(s.index);
                        tracks.push(t);
                    }
                }
            }
        }
    }
    tracks.sort_by_key(|t| t.kind != StreamType::Audio);
    tracks
}

fn custom(
    inputs: &[&InputInfo],
    given: &[OutputTrack],
    matches: Matches,
    issues: &mut Vec<ToolIssue>,
) -> Vec<Track> {
    let mut tracks = Vec::new();
    for g in given {
        let mut t = Track::new(g.kind, inputs.len());
        let mut first: Option<&SourceStream> = None;
        let mut bad = false;
        for (n, input) in inputs.iter().enumerate() {
            let Some(&index) = g.sources.get(&input.id) else {
                continue;
            };
            let found = stream(input, index).filter(|s| {
                s.kind == g.kind && KINDS.contains(&g.kind) && first.is_none_or(|f| matches(f, s))
            });
            match found {
                Some(s) => {
                    first.get_or_insert(s);
                    t.sources[n] = Some(index);
                }
                None => {
                    bad = true;
                    issues.push(block(
                        Some(input.id),
                        MessageKey::ToolTrackIncompatible {
                            name: input.name.clone(),
                            stream: format!("#{index}"),
                        },
                    ));
                }
            }
        }
        if first.is_some() {
            tracks.push(t);
        } else if !bad {
            issues.push(block(None, MessageKey::ToolTrackEmpty));
        }
    }
    tracks
}

fn lay_out(
    inputs: &[&InputInfo],
    layout: &TrackLayout,
    matches: Matches,
    issues: &mut Vec<ToolIssue>,
) -> Vec<Track> {
    match layout {
        TrackLayout::Follow(id) => {
            let reference = inputs.iter().position(|i| i.id == *id).unwrap_or(0);
            follow(inputs, reference, matches)
        }
        TrackLayout::KeepAll => keep_all(inputs, matches),
        TrackLayout::Custom(given) => custom(inputs, given, matches, issues),
    }
}

fn block(input: Option<u64>, message: MessageKey) -> ToolIssue {
    ToolIssue {
        input,
        message,
        blocks: true,
    }
}

fn warn(input: Option<u64>, message: MessageKey) -> ToolIssue {
    ToolIssue {
        input,
        message,
        blocks: false,
    }
}

/// An MP4 or MOV chapter list shows up as a text track too.
fn is_chapter_track(input: &InputInfo, s: &SourceStream) -> bool {
    s.kind == StreamType::Data && s.codec == "bin_data" && input.media.container.contains("mov")
}

/// False when the video cannot be joined as it is. A warning does not count.
fn video_checks(inputs: &[&InputInfo], container: Container, issues: &mut Vec<ToolIssue>) -> bool {
    let before = issues.len();
    for input in inputs {
        let Some(v) = &input.params.video else {
            let name = input.name.clone();
            issues.push(block(Some(input.id), MessageKey::ToolNoVideo { name }));
            continue;
        };
        // The join takes the first video stream.
        if of_kind(input, StreamType::Video).next().map(|s| s.index) != Some(v.stream) {
            issues.push(block(Some(input.id), MessageKey::ExportUnsupportedMedia));
        }
    }
    let Some(base) = inputs.first().filter(|i| i.params.video.is_some()) else {
        return false;
    };
    if let Some(s) = of_kind(base, StreamType::Video).next() {
        // The others have the same crop, or the merge is blocked.
        if container.loses_crop() && s.display.crop != Default::default() {
            let container = container.label().into();
            issues.push(warn(None, MessageKey::ExportCropShows { container }));
        }
        if container.loses_rotation() && s.display.is_turned() {
            issues.push(block(
                Some(base.id),
                MessageKey::ToolShapeUnsupported {
                    name: base.name.clone(),
                    container: container.label().into(),
                },
            ));
        }
        if check_stream(container, s.kind, &s.params) != Compat::Ok {
            issues.push(block(
                Some(base.id),
                MessageKey::ToolStreamUnsupported {
                    name: base.name.clone(),
                    stream: format!("#{}", s.index),
                    container: container.label().into(),
                },
            ));
        }
    }
    let video_only = |i: &InputInfo| {
        let mut p = i.params.clone();
        p.audio.clear();
        p.other.clear();
        if let Some(v) = &mut p.video {
            v.stream = 0;
        }
        p
    };
    let reference = video_only(base);
    for input in inputs[1..].iter().filter(|i| i.params.video.is_some()) {
        for message in merge_compat(&reference, &video_only(input), &input.name) {
            issues.push(block(Some(input.id), message));
        }
        // A later part must not start on a keyframe that needs pictures before it.
        if starts_open(input) {
            let clip = input.name.clone();
            issues.push(block(
                Some(input.id),
                MessageKey::ExportMergeOpenGop { clip },
            ));
        }
    }
    for input in inputs.iter().filter(|i| hides_frames(i)) {
        let name = input.name.clone();
        issues.push(block(Some(input.id), MessageKey::ToolHiddenFrames { name }));
    }
    !issues[before..].iter().any(|i| i.blocks)
}

/// Reads the head of the file. A file that cannot be read fails in the job.
fn head(input: &InputInfo) -> Option<(usize, StreamIndex)> {
    let v = input.params.video.as_ref()?;
    let zero = Timestamp::new(0, input.media.start.tb);
    let w = index_segment(&input.path, input.media.start, zero, zero, &|| false).ok()?;
    Some((v.stream, w.index.streams.get(v.stream)?.clone()))
}

fn starts_open(input: &InputInfo) -> bool {
    let video = input.params.video.as_ref();
    let Some(v) = video.filter(|v| matches!(v.codec.as_str(), "h264" | "hevc")) else {
        return false;
    };
    head(input).is_some_and(|(_, s)| {
        // HEVC CRA is not told apart from IDR; its leading pictures are the harm.
        match v.codec.as_str() {
            "hevc" => !s.leading(0).is_empty(),
            _ => s.packets.first().is_some_and(|p| p.non_idr),
        }
    })
}

/// An edit list cuts pictures off, which a copy would show.
fn hides_frames(input: &InputInfo) -> bool {
    head(input).is_some_and(|(_, s)| s.packets.iter().any(|p| p.discard))
}

pub fn plan(req: &ToolRequest, inputs: &[InputInfo], env: &ToolEnv) -> Planned {
    let mut preview = ToolPreview {
        request_id: req.request_id,
        ..Default::default()
    };
    let ToolSpec::Merge {
        container,
        reencode,
        chapters,
        layout,
    } = &req.spec
    else {
        return Planned {
            preview,
            jobs: Vec::new(),
        };
    };
    let listed: Vec<&InputInfo> = req
        .inputs
        .iter()
        .filter_map(|id| inputs.iter().find(|i| i.id == *id))
        .collect();
    if let Some(issue) = check_listed(req, &listed) {
        preview.issues.push(issue);
    } else if listed.len() < 2 {
        preview
            .issues
            .push(block(None, MessageKey::ToolMergeNeedsTwo));
    }
    let jobs = if !preview.issues.is_empty() {
        Vec::new()
    } else if let Some(options) = reencode {
        let options = TranscodeOptions {
            container: *container,
            ..options.clone()
        };
        matched(req, &listed, env, &options, *chapters, layout, &mut preview)
    } else {
        lossless(
            req,
            &listed,
            env,
            *container,
            *chapters,
            layout,
            &mut preview,
        )
    };
    Planned { preview, jobs }
}

fn lossless(
    req: &ToolRequest,
    inputs: &[&InputInfo],
    env: &ToolEnv,
    container: Container,
    chapters: bool,
    layout: &TrackLayout,
    preview: &mut ToolPreview,
) -> Vec<JobSpec> {
    let mut issues = Vec::new();
    let video_ok = video_checks(inputs, container, &mut issues);
    let mut tracks = lay_out(inputs, layout, compatible, &mut issues);

    // (input position, stream) that reaches the output.
    let mut used: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut unheld = false;
    tracks.retain(|t| {
        let Some((n, first)) = t.first(inputs) else {
            return false;
        };
        let holds = check_stream(container, t.kind, &first.params) == Compat::Ok;
        if holds {
            let sources = t.sources.iter().enumerate();
            used.extend(sources.filter_map(|(n, s)| Some((n, (*s)?))));
        } else {
            unheld = true;
            issues.push(warn(
                Some(inputs[n].id),
                MessageKey::ToolStreamDropped {
                    name: inputs[n].name.clone(),
                    stream: format!("#{}", first.index),
                },
            ));
        }
        holds
    });

    list_dropped(inputs, container, &used, false, preview, &mut issues);

    let mut can_reencode = !video_ok || unheld;
    let mut no_silence = BTreeSet::new();
    for t in &tracks {
        let Some((_, first)) = t.first(inputs) else {
            continue;
        };
        let cells = t.cells();
        for (n, cell) in cells.iter().enumerate() {
            if *cell == TrackCell::Silence {
                // Filled although the file has audio that did not fit.
                can_reencode |= of_kind(inputs[n], t.kind)
                    .any(|s| !used.contains(&(n, s.index)) && !compatible(first, s));
            }
        }
        if cells.contains(&TrackCell::Silence) && silence_encoder(&first.params).is_none() {
            no_silence.insert(first.codec.clone());
        }
        preview.tracks.push(planned_track(inputs, t, first));
    }
    can_reencode |= !no_silence.is_empty();
    issues.extend(
        no_silence
            .into_iter()
            .map(|codec| block(None, MessageKey::ToolNoSilenceEncoder { codec })),
    );
    subtitle_styles(inputs, &tracks, &mut issues);
    preview.tracks_differ = keep_all(inputs, compatible)
        .iter()
        .any(|t| t.sources.contains(&None));
    preview.can_reencode = can_reencode;

    let titles = titles(inputs, container, chapters, &mut issues);

    preview.est_bytes = inputs.iter().map(|i| i.size).sum();
    let Some((output, warnings)) = finish(req, inputs, env, container, issues, preview) else {
        return Vec::new();
    };
    let paths: Vec<PathBuf> = inputs.iter().map(|i| i.path.clone()).collect();
    let job = JoinJob {
        inputs: paths,
        output,
        container,
        tracks: join_tracks(tracks),
        chapters: titles,
    };
    vec![job_spec(req, inputs, job, None, preview, warnings)]
}

/// Re-encode to match: size and frame rate of the first file unless set.
fn matched(
    req: &ToolRequest,
    inputs: &[&InputInfo],
    env: &ToolEnv,
    options: &TranscodeOptions,
    chapters: bool,
    layout: &TrackLayout,
    preview: &mut ToolPreview,
) -> Vec<JobSpec> {
    let container = options.container;
    // Room for the player; on Windows the low priority does not reach encoder threads.
    let threads = thread::available_parallelism()
        .map_or(1, |n| n.get())
        .saturating_sub(2)
        .max(1);
    preview.can_reencode = true;
    let mut issues = Vec::new();
    for input in inputs.iter().filter(|i| i.params.video.is_none()) {
        let name = input.name.clone();
        issues.push(block(Some(input.id), MessageKey::ToolNoVideo { name }));
    }
    let Some(first) = inputs[0].params.video.as_ref() else {
        preview.issues = issues;
        return Vec::new();
    };

    let (num, den) = first.frame_rate;
    // r_frame_rate is the finest step between frames: 50 for 25i, 1000 for some VFR.
    let real = inputs[0].media.video.as_ref().map(|v| v.avg_frame_rate);
    let fps = options.fps.or_else(|| {
        real.filter(|r| r.num > 0 && r.den > 0).or_else(|| {
            let rate = Rational::new(i32::try_from(num).ok()?, i32::try_from(den).ok()?);
            (rate.num > 0 && rate.den > 0).then_some(rate)
        })
    });
    let own = || shown_size(inputs[0]).map(|s| options.filters.shape(s));
    let size = target_size(options, inputs[0]).or_else(own);
    let target = TranscodeOptions {
        size,
        short_side: None,
        fps,
        ..options.clone()
    };
    let target = conform(&target, Some(first));
    let (size, fps) = (target.size, target.fps);
    issues.push(warn(None, MessageKey::ToolMatchRules));
    if let (Some((w, h)), Some(fps)) = (size, fps) {
        let message = MessageKey::ToolMatchTarget {
            size: format!("{w}×{h}"),
            fps: rate_text(fps),
        };
        issues.push(warn(None, message));
    }

    let mut tracks = lay_out(inputs, layout, same_kind, &mut issues);
    if target.audio == AudioTarget::Drop {
        tracks.retain(|t| t.kind != StreamType::Audio);
    }
    let copies = target.audio == AudioTarget::Copy;
    let mut used: BTreeSet<(usize, usize)> = BTreeSet::new();
    tracks.retain(|t| {
        let Some((n, first)) = t.first(inputs) else {
            return false;
        };
        let holds = |s: &SourceStream| check_stream(container, t.kind, &s.params) == Compat::Ok;
        if t.kind == StreamType::Subtitle && !holds(first) {
            issues.push(warn(
                Some(inputs[n].id),
                MessageKey::ToolStreamDropped {
                    name: inputs[n].name.clone(),
                    stream: format!("#{}", first.index),
                },
            ));
            return false;
        }
        if t.kind == StreamType::Audio && copies {
            if !holds(first) {
                issues.push(unsupported(
                    inputs[n],
                    &format!("#{}", first.index),
                    container,
                ));
            }
            for (input, source) in inputs.iter().zip(&t.sources) {
                if !source
                    .and_then(|i| stream(input, i))
                    .is_some_and(|s| copyable(first, s))
                {
                    let name = input.name.clone();
                    let issue = block(Some(input.id), MessageKey::ToolCopyMismatch { name });
                    if !issues.contains(&issue) {
                        issues.push(issue);
                    }
                }
            }
        }
        let sources = t.sources.iter().enumerate();
        used.extend(sources.filter_map(|(n, s)| Some((n, (*s)?))));
        true
    });
    list_dropped(inputs, container, &used, true, preview, &mut issues);
    for t in &tracks {
        let Some((n, first)) = t.first(inputs) else {
            continue;
        };
        preview.tracks.push(planned_track(inputs, t, first));
        if t.kind == StreamType::Audio {
            audio_checks(inputs, t, n, first, &target.audio, container, &mut issues);
        }
    }
    subtitle_styles(inputs, &tracks, &mut issues);
    preview.tracks_differ = keep_all(inputs, same_kind)
        .iter()
        .any(|t| t.sources.contains(&None));

    let video = video_target(inputs, env, &target, threads, &mut issues);
    let titles = titles(inputs, container, chapters, &mut issues);

    let audio_tracks = tracks
        .iter()
        .filter(|t| t.kind == StreamType::Audio)
        .count();
    let silent = TranscodeOptions {
        audio: AudioTarget::Drop,
        ..target.clone()
    };
    let audio_bps = match &target.audio {
        AudioTarget::Encode { kbps, .. } => u64::from(*kbps) * 1000 * audio_tracks as u64,
        AudioTarget::Copy => 192_000 * audio_tracks as u64,
        AudioTarget::Drop => 0,
    };
    for input in inputs {
        let duration_us = input
            .media
            .duration
            .map_or(0, |d| (d.to_seconds() * 1e6) as i64);
        let (bytes, rough) = estimate(&silent, input, duration_us);
        preview.est_bytes += bytes + audio_bps * duration_us.max(0) as u64 / 8_000_000;
        preview.rough |= rough;
    }

    let Some((output, warnings)) = finish(req, inputs, env, container, issues, preview) else {
        return Vec::new();
    };
    let Some((video, software)) = video else {
        return Vec::new();
    };
    let tracks = join_tracks(tracks);
    let paths: Vec<PathBuf> = inputs.iter().map(|i| i.path.clone()).collect();
    let zero = Timestamp::new(0, Rational::new(1, 1_000_000));
    let encode = TranscodeJob {
        inputs: paths
            .iter()
            .map(|p| InputSpec {
                path: p.clone(),
                range: None,
            })
            .collect(),
        output: PathBuf::new(),
        container,
        video,
        audio: target.audio.clone(),
        subtitles: true,
        // One empty chapter per input: media times them at the joins.
        chapters: titles
            .iter()
            .map(|title| Chapter {
                start: zero,
                end: zero,
                title: title.clone(),
            })
            .collect(),
        threads,
        tracks: Some(tracks.clone()),
        extras: None,
        planned: None,
    };
    let job = JoinJob {
        inputs: paths,
        output,
        container,
        tracks,
        chapters: titles,
    };
    let encode = Encode {
        job: encode,
        software,
    };
    vec![job_spec(req, inputs, job, Some(encode), preview, warnings)]
}

fn rate_text(r: Rational) -> String {
    let text = format!("{:.3}", f64::from(r.num) / f64::from(r.den));
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

fn unsupported(input: &InputInfo, stream: &str, container: Container) -> ToolIssue {
    block(
        Some(input.id),
        MessageKey::ToolStreamUnsupported {
            name: input.name.clone(),
            stream: stream.into(),
            container: container.ext().to_uppercase(),
        },
    )
}

/// As media's join takes copied audio: one set of parameters decodes both.
fn copyable(a: &SourceStream, b: &SourceStream) -> bool {
    // SAFETY: the parameters own a valid AVCodecParameters for their whole life.
    let shape = |s: &SourceStream| unsafe {
        let p = &*s.params.as_ptr();
        (p.profile, p.frame_size, p.bits_per_raw_sample)
    };
    a.codec == b.codec
        && shape(a) == shape(b)
        && (a.sample_rate, a.channels) == (b.sample_rate, b.channels)
        && a.extradata == b.extradata
}

/// What the encoder of one output track cannot take, and what it changes.
fn audio_checks(
    inputs: &[&InputInfo],
    track: &Track,
    model: usize,
    first: &SourceStream,
    audio: &AudioTarget,
    container: Container,
    issues: &mut Vec<ToolIssue>,
) {
    let &AudioTarget::Encode {
        codec,
        channels,
        sample_rate,
        ..
    } = audio
    else {
        return;
    };
    let mut add = |issue: ToolIssue| {
        if !issues.contains(&issue) {
            issues.push(issue);
        }
    };
    let (label, most, rates) = audio_limits(codec);
    if !codecs_for(container).1.contains(&codec) {
        add(unsupported(inputs[model], label, container));
    }
    let out = channels.map_or(first.channels, u32::from);
    if out > most {
        let message = MessageKey::ToolTooManyChannels {
            name: inputs[model].name.clone(),
            codec: label.into(),
        };
        add(block(Some(inputs[model].id), message));
    }
    let wanted = sample_rate.unwrap_or(first.sample_rate);
    if !rates.is_empty() && !rates.contains(&wanted) {
        let message = MessageKey::ToolAudioResampled {
            name: inputs[model].name.clone(),
            rate: 48_000,
        };
        add(warn(Some(inputs[model].id), message));
    }
    for (input, source) in inputs.iter().zip(&track.sources) {
        if source
            .and_then(|i| stream(input, i))
            .is_some_and(|s| s.channels > out)
        {
            let message = MessageKey::ToolDownmixed {
                name: input.name.clone(),
                channels: out,
            };
            add(warn(Some(input.id), message));
        }
    }
}

/// The encoder settings and the software encoder to retry with.
fn video_target(
    inputs: &[&InputInfo],
    env: &ToolEnv,
    target: &TranscodeOptions,
    threads: usize,
    issues: &mut Vec<ToolIssue>,
) -> Option<(VideoTarget, Option<String>)> {
    let container = target.container;
    if !codecs_for(container).0.contains(&target.codec) {
        let label = codec_label(target.codec);
        issues.push(unsupported(inputs[0], label, container));
    }
    let hdr = |i: &InputInfo| i.params.video.as_ref().is_some_and(|v| v.hdr);
    let any_hdr = inputs.iter().any(|i| hdr(i));
    let transfers: BTreeSet<String> = inputs.iter().filter_map(|i| transfer(i)).collect();
    let mixed = any_hdr && transfers.len() > 1;
    let keep = target.hdr == HdrMode::Keep;
    if mixed && inputs.iter().any(|i| !hdr(i)) {
        issues.push(warn(None, MessageKey::ToolHdrMix));
        if keep {
            issues.push(warn(None, MessageKey::ToolSdrToHdr));
        }
    }
    if any_hdr && (!keep || mixed) && !can_tone_map() {
        issues.push(block(None, MessageKey::ToolToneMapUnavailable));
    }
    if any_hdr && keep && container == Container::MpegTs {
        issues.push(warn(None, MessageKey::ExportHdrNotice));
    }
    for input in inputs {
        let name = || input.name.clone();
        if !keep && hdr(input) {
            let message = MessageKey::ToolToneMapped { name: name() };
            issues.push(warn(Some(input.id), message));
        }
        let Some(source) = &input.params.video else {
            continue;
        };
        let Some(s) = stream(input, source.stream) else {
            continue;
        };
        if has_dolby_vision(s) {
            let message = MessageKey::ToolDolbyVisionLost { name: name() };
            issues.push(warn(Some(input.id), message));
        }
        // Turned fields would be columns, whoever turns them.
        let quarter = target.filters.quarter_turn() || on_its_side(source.display.rotation);
        let kept = container == Container::MpegPs
            && target.size == Some((source.width, source.height))
            && !quarter;
        let refit = quarter || shown_size(input).map(|s| target.filters.shape(s)) != target.size;
        let as_is = !target.deinterlaces() && !target.auto_deinterlace;
        if as_is && !kept && is_interlaced(s) && refit {
            let message = MessageKey::ToolInterlaced { name: name() };
            issues.push(block(Some(input.id), message));
        }
    }

    // An HDR input needs an encoder that keeps it, wherever it is in the list.
    let needs = inputs.iter().find(|i| hdr(i)).unwrap_or(&inputs[0]);
    let (video, _) = match resolve(target, needs, env.encoders, threads) {
        Ok(targets) => targets,
        Err(issue) => {
            issues.push(issue);
            return None;
        }
    };
    let encoder = env.encoders.iter().find(|e| e.name == video.encoder)?;
    let as_is = !target.deinterlaces() && !target.auto_deinterlace;
    if as_is && no_interlaced_coding(&encoder.name) {
        for input in inputs {
            let source = input.params.video.as_ref();
            let s = source.and_then(|v| stream(input, v.stream));
            let message = MessageKey::ToolInterlaced {
                name: input.name.clone(),
            };
            let listed = issues.iter().any(|i| i.message == message);
            if s.is_some_and(is_interlaced) && !listed {
                issues.push(block(Some(input.id), message));
            }
        }
    }
    if matches!(video.rate, RateControl::Bitrate { two_pass: true, .. }) && !encoder.two_pass {
        let message = MessageKey::ToolNoTwoPass {
            encoder: encoder.name.clone(),
        };
        issues.push(block(None, message));
    }

    for input in inputs {
        if loses_beside(input, inputs[0], &video) {
            let name = input.name.clone();
            let message = MessageKey::ToolSecondViewLost { name };
            issues.push(warn(Some(input.id), message));
        }
    }

    // The first picture sets the output's format.
    let deep = |f: &str| f.ends_with("le") || f.ends_with("be");
    let format = |i: &InputInfo| i.params.video.as_ref().map(|v| v.pix_fmt.clone());
    // Tone-mapped H.264 is 8-bit.
    let sdr_h264 = any_hdr && !keep && encoder.codec == VideoCodec::H264;
    let ten = encoder.ten_bit
        && !sdr_h264
        && (format(inputs[0]).is_some_and(|f| deep(&f)) || (keep && mixed));
    let first = format(inputs[0]).unwrap_or_default();
    let own = editing_format(&encoder.name, &video.rate, &first);
    let (to, same): (_, &[&str]) = if let Some(own) = own {
        (own, &[own])
    } else if ten {
        ("yuv420p10le", &["yuv420p10le", "p010le"])
    } else {
        ("yuv420p", &["yuv420p", "yuvj420p", "nv12"])
    };
    for input in inputs {
        // Full range has names of its own.
        let kept = |f: &str| same.contains(&f) || same.contains(&f.replace("yuvj", "yuv").as_str());
        let Some(from) = format(input).filter(|f| !f.is_empty() && !kept(f)) else {
            continue;
        };
        let message = MessageKey::ToolPixelFormat {
            name: input.name.clone(),
            from,
            to: to.into(),
        };
        issues.push(warn(Some(input.id), message));
    }

    let software = encoder.hardware.then(|| {
        env.encoders
            .iter()
            .find(|e| !e.hardware && e.codec == encoder.codec && (e.ten_bit || !(any_hdr && keep)))
    });
    let software = software.flatten().map(|e| e.name.clone());
    Some((video, software))
}

fn is_interlaced(s: &SourceStream) -> bool {
    // SAFETY: only a field of the owned parameters is read.
    let order = format!("{:?}", unsafe { (*s.params.as_ptr()).field_order });
    ["_TT", "_BB", "_TB", "_BT"]
        .iter()
        .any(|o| order.ends_with(o))
}

fn has_dolby_vision(s: &SourceStream) -> bool {
    // SAFETY: the parameters own their side data array.
    unsafe {
        let p = &*s.params.as_ptr();
        (0..p.nb_coded_side_data.max(0) as usize)
            .any(|i| format!("{:?}", (*p.coded_side_data.add(i)).type_).ends_with("DOVI_CONF"))
    }
}

// The engine has no FFmpeg bindings of its own, so the enum is compared by name.
fn transfer(input: &InputInfo) -> Option<String> {
    let v = input.params.video.as_ref()?;
    let s = stream(input, v.stream)?;
    // SAFETY: only a field of the owned parameters is read.
    let trc = unsafe { (*s.params.as_ptr()).color_trc };
    Some(if v.hdr {
        format!("{trc:?}")
    } else {
        "SDR".into()
    })
}

impl Track {
    fn cells(&self) -> Vec<TrackCell> {
        self.sources
            .iter()
            .map(|s| match s {
                Some(i) => TrackCell::Stream(*i),
                None if self.kind == StreamType::Audio => TrackCell::Silence,
                None => TrackCell::Nothing,
            })
            .collect()
    }
}

fn planned_track(inputs: &[&InputInfo], t: &Track, first: &SourceStream) -> PlannedTrack {
    let tagged = t
        .tags_from
        .and_then(|n| stream(inputs[n], t.sources[n]?))
        .unwrap_or(first);
    PlannedTrack {
        kind: t.kind,
        codec: first.codec.clone(),
        language: language(tagged).map(str::to_string),
        channels: first.channels,
        cells: t.cells(),
    }
}

fn join_tracks(tracks: Vec<Track>) -> Vec<JoinTrack> {
    tracks
        .into_iter()
        .map(|t| JoinTrack {
            kind: t.kind,
            sources: t.sources,
            tags_from: t.tags_from,
        })
        .collect()
}

/// `used`: the (input position, stream) pairs of the output's tracks.
fn list_dropped(
    inputs: &[&InputInfo],
    container: Container,
    used: &BTreeSet<(usize, usize)>,
    reencoded: bool,
    preview: &mut ToolPreview,
    issues: &mut Vec<ToolIssue>,
) {
    for (n, input) in inputs.iter().enumerate() {
        let (mut not_carried, mut chapters_lost) = (false, input.media.chapters > 0);
        for s in &input.streams {
            let fits = || n == 0 && check_stream(container, s.kind, &s.params) == Compat::Ok;
            let carried = match s.kind {
                StreamType::Video => input
                    .params
                    .video
                    .as_ref()
                    .is_some_and(|v| v.stream == s.index),
                StreamType::Audio | StreamType::Subtitle => used.contains(&(n, s.index)),
                // Covers come from the first file.
                StreamType::AttachedPic => fits(),
                StreamType::Data if is_chapter_track(input, s) => {
                    chapters_lost = true;
                    continue;
                }
                // Only a re-encode takes attachments along.
                StreamType::Attachment if reencoded && fits() => true,
                StreamType::Data | StreamType::Attachment => {
                    not_carried = true;
                    false
                }
            };
            if !carried {
                preview.dropped.push(DroppedStream {
                    input: input.id,
                    stream: s.index,
                    kind: s.kind,
                    codec: s.codec.clone(),
                });
            }
        }
        let name = || input.name.clone();
        if not_carried {
            issues.push(warn(
                Some(input.id),
                MessageKey::ToolNotCarried { name: name() },
            ));
        }
        if chapters_lost {
            issues.push(warn(
                Some(input.id),
                MessageKey::ToolChaptersNotCarried { name: name() },
            ));
        }
    }
}

fn subtitle_styles(inputs: &[&InputInfo], tracks: &[Track], issues: &mut Vec<ToolIssue>) {
    for t in tracks.iter().filter(|t| t.kind == StreamType::Subtitle) {
        let Some((_, first)) = t.first(inputs) else {
            continue;
        };
        let header = style_header(first);
        for (input, source) in inputs.iter().zip(&t.sources) {
            let differs = source
                .and_then(|i| stream(input, i))
                .is_some_and(|s| style_header(s) != header);
            let issue = warn(
                Some(input.id),
                MessageKey::ToolSubtitleStyles {
                    name: input.name.clone(),
                },
            );
            if differs && !issues.contains(&issue) {
                issues.push(issue);
            }
        }
    }
}

/// Chapter titles, one per input.
fn titles(
    inputs: &[&InputInfo],
    container: Container,
    chapters: bool,
    issues: &mut Vec<ToolIssue>,
) -> Vec<String> {
    if chapters && container.supports_chapters() {
        return inputs
            .iter()
            .map(|i| {
                remote::name(&i.path)
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
    }
    if chapters {
        let container = container.label().into();
        issues.push(warn(None, MessageKey::ExportChaptersSkipped { container }));
    }
    Vec::new()
}

/// Names the output and checks its space. None if anything blocks; else the
/// output and the job's warnings.
fn finish(
    req: &ToolRequest,
    inputs: &[&InputInfo],
    env: &ToolEnv,
    container: Container,
    mut issues: Vec<ToolIssue>,
    preview: &mut ToolPreview,
) -> Option<(PathBuf, Vec<MessageKey>)> {
    let output = match plan_names(inputs, inputs, req, container.ext(), env) {
        Ok(mut names) => names.pop(),
        Err(issue) => {
            issues.push(issue);
            None
        }
    };
    if let Some(output) = &output {
        preview.outputs = vec![output.clone()];
        let size = (output.clone(), preview.est_bytes);
        issues.extend(check_space(env, &[size], preview.rough));
    }
    let blocked = issues.iter().any(|i| i.blocks);
    let warnings = issues
        .iter()
        .filter(|i| !i.blocks)
        .map(|i| i.message.clone())
        .collect();
    preview.issues = issues;
    Some((output.filter(|_| !blocked)?, warnings))
}

fn job_spec(
    req: &ToolRequest,
    inputs: &[&InputInfo],
    job: JoinJob,
    encode: Option<Encode>,
    preview: &ToolPreview,
    warnings: Vec<MessageKey>,
) -> JobSpec {
    let title = job
        .output
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let paths = job.inputs.clone();
    let holds = paths
        .iter()
        .filter(|p| remote::is_remote(p))
        .map(|p| Arc::new(remote::retain(p)))
        .collect();
    JobSpec {
        kind: JobKind::Merge,
        title,
        after: After::new(req.after, paths.clone()),
        inputs: paths,
        work: Box::new(MergeWork {
            holds,
            job,
            encode,
            inputs: inputs.iter().map(|&i| i.clone()).collect(),
            dropped: preview.dropped.clone(),
            warnings,
            on_exists: req.on_exists,
            write_log: req.write_log,
        }),
    }
}

#[derive(Clone)]
struct Encode {
    /// `output` is set to the part file when the job runs.
    job: TranscodeJob,
    /// Set for a hardware encoder that has a software one to fall back on.
    software: Option<String>,
}

#[derive(Clone)]
struct MergeWork {
    inputs: Vec<InputInfo>,
    /// `output` is the planned name; the join or encode writes its part file.
    job: JoinJob,
    /// Set for a re-encode; `job` then only describes it.
    encode: Option<Encode>,
    holds: Vec<Arc<RemoteHold>>,
    dropped: Vec<DroppedStream>,
    warnings: Vec<MessageKey>,
    on_exists: OnExists,
    write_log: bool,
}

enum Stop {
    Cancelled,
    Failed(MessageKey),
    Encoder { name: String, hardware: bool },
}

impl From<MessageKey> for Stop {
    fn from(key: MessageKey) -> Stop {
        Stop::Failed(key)
    }
}

impl MergeWork {
    /// The output, and whether a source is damaged or cut off.
    fn merge(
        &self,
        ctx: &JobCtx<TaskProgress>,
        protected: &Protected,
    ) -> Result<(PathBuf, bool), Stop> {
        let report = |fraction, stage, item, items| {
            ctx.progress(TaskProgress {
                transfer: None,
                fraction,
                stage,
                item,
                items,
            });
        };
        let cancel = || ctx.cancel_check();
        let remote = self.job.inputs.iter().filter(|p| remote::is_remote(p));
        let count = self
            .job
            .inputs
            .iter()
            .filter(|p| remote::is_remote(p))
            .count();
        for (n, path) in remote.enumerate() {
            let progress = |done: u64, total: u64| {
                let fraction = done as f32 / total.max(done).max(1) as f32;
                report(fraction, Stage::Downloading, n + 1, count);
            };
            remote::fetch_all(path, &progress, &cancel).map_err(|e| match e {
                RemoteError::Cancelled => Stop::Cancelled,
                e => Stop::Failed(e.into()),
            })?;
        }
        let unchanged = || self.inputs.iter().try_for_each(check_unchanged);
        unchanged()?;
        let mut writer = Writer::default();
        let planned = &self.job.output;
        let part = writer.part(planned).map_err(|e| {
            Stop::Failed(match e.kind() {
                io::ErrorKind::StorageFull => MessageKey::ExportDiskFull,
                _ => MessageKey::ExportMuxFailed,
            })
        })?;
        let short = match &self.encode {
            Some(encode) => {
                let job = TranscodeJob {
                    output: part,
                    ..encode.job.clone()
                };
                let progress = |f| report(f, Stage::Encoding, 1, 1);
                let stats = transcode(&job, &progress, &cancel).map_err(|e| match e {
                    TranscodeError::Media(e) => self.join_error(e),
                    TranscodeError::Encoder { name, hardware } => Stop::Encoder { name, hardware },
                    TranscodeError::ToneMapUnavailable => {
                        Stop::Failed(MessageKey::ToolToneMapUnavailable)
                    }
                })?;
                stats.source_short
            }
            None => {
                let job = JoinJob {
                    output: part,
                    ..self.job.clone()
                };
                let progress = |f| report(f, Stage::Copying, 1, 1);
                let done = join(&job, &progress, &cancel).map_err(|e| self.join_error(e))?;
                done.source_short
            }
        };
        unchanged()?;
        report(1.0, Stage::Finalizing, 1, 1);
        let path = writer.commit(planned, self.on_exists, protected)?;
        Ok((path, short))
    }

    fn join_error(&self, e: MediaError) -> Stop {
        let name = |n: usize| {
            self.inputs
                .get(n)
                .map_or_else(String::new, |i| i.name.clone())
        };
        Stop::Failed(match e {
            MediaError::Cancelled => return Stop::Cancelled,
            MediaError::HiddenFrames { input } => {
                MessageKey::ToolHiddenFrames { name: name(input) }
            }
            MediaError::ClockRestart { input } => {
                MessageKey::ToolClockRestart { name: name(input) }
            }
            e => remote::take_error().map_or_else(|| e.into(), MessageKey::from),
        })
    }

    fn log(&self, output: &Path, protected: &Protected) -> io::Result<()> {
        let shown = |p: &Path| {
            if remote::is_remote(p) {
                remote::display_url(p)
            } else {
                p.display().to_string()
            }
        };
        let file = output.file_name().unwrap_or_default().to_string_lossy();
        let mut text = format!("{LOG_MARKER}SharpCut {}\n", env!("CARGO_PKG_VERSION"));
        text += &format!(
            "Output: {file}\nContainer: {}\n",
            self.job.container.label()
        );
        if let Some(encode) = &self.encode {
            text += &format!("Encoder: {}\n", encode.job.video.encoder);
        }
        for (n, path) in self.job.inputs.iter().enumerate() {
            text += &format!("Source {}: {}\n", n + 1, shown(path));
        }
        for (n, t) in self.job.tracks.iter().enumerate() {
            let fill = if t.kind == StreamType::Audio {
                "silence"
            } else {
                "nothing"
            };
            let cells: Vec<String> = t
                .sources
                .iter()
                .map(|s| s.map_or_else(|| fill.into(), |i| format!("#{i}")))
                .collect();
            text += &format!("Track {} ({:?}): {}\n", n + 1, t.kind, cells.join(", "));
        }
        for d in &self.dropped {
            let source = self.inputs.iter().find(|i| i.id == d.input);
            let name = source.map_or("", |i| i.name.as_str());
            text += &format!("Dropped: {name} #{} ({})\n", d.stream, d.codec);
        }

        let planned = output.with_file_name(format!("{file}.log"));
        let mut files = OutputSet::new();
        fs::write(files.part_path(&planned)?, text)?;
        for n in 0..1000 {
            let path = match n {
                0 => planned.clone(),
                _ => output.with_file_name(format!("{file} ({n}).log")),
            };
            if protected.contains(&path) {
                continue;
            }
            // Only an earlier log of ours is replaced; links are not followed.
            let ours = fs::symlink_metadata(&path).is_ok_and(|m| m.is_file())
                && fs::read(&path).is_ok_and(|t| t.starts_with(LOG_MARKER.as_bytes()));
            match files.commit_to(&planned, &path, ours) {
                Ok(()) => return Ok(()),
                Err(e) if !ours && e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::from(io::ErrorKind::AlreadyExists))
    }
}

impl Work for MergeWork {
    fn run(self: Box<Self>, ctx: &JobCtx<TaskProgress>, protected: &Protected) -> TaskReport {
        let mut report = TaskReport {
            warnings: self.warnings.clone(),
            ..TaskReport::default()
        };
        match self.merge(ctx, protected) {
            Ok((path, short)) => {
                report.warnings.extend(short.then_some(SOURCE_SHORT));
                if self.write_log && self.log(&path, protected).is_err() {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    report
                        .warnings
                        .push(MessageKey::ExportLogFailed { name: name.into() });
                }
                report.outputs.push(path);
            }
            Err(Stop::Cancelled) => report.cancelled = true,
            Err(Stop::Failed(key)) => report.error = Some(key),
            Err(Stop::Encoder { name, hardware }) => {
                report.error = Some(MessageKey::ToolEncoderFailed { encoder: name });
                report.retry_software =
                    hardware && self.encode.as_ref().is_some_and(|e| e.software.is_some());
            }
        }
        report
    }

    fn software_retry(&self) -> Option<Box<dyn Work>> {
        let mut retry = self.clone();
        // No holds: a retry that is never asked for must not keep a source open.
        retry.holds.clear();
        let encode = retry.encode.as_mut()?;
        encode.job.video.encoder = encode.software.take()?;
        Some(Box::new(retry))
    }
}
