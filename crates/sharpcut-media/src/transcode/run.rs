use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use ff::ffi;
use ffmpeg_next as ff;

use super::audio::AudioChain;
use super::concat::Joined;
use super::video::{Pass, VideoChain, VideoSource, encoder_error, is_hdr_transfer};
use super::{
    AudioTarget, HdrMode, RateControl, TranscodeError, TranscodeJob, TranscodeStats, can_tone_map,
};
use crate::crop::PictureDecoder;
use crate::error::MediaError;
use crate::export::chapters::Chapter;
use crate::export::containers::{Compat, check_stream};
use crate::export::mux::{Muxer, OutputStreamSpec};
use crate::export::streams::{SourceStream, probe_metadata, probe_streams};
use crate::export::{CancelCheck, StreamType};
use crate::keyframes::MAX_CONSECUTIVE_ERRORS;
use crate::probe::{Input, open, rational, read_packet};
use crate::time::{Rational, Timestamp};

const US: Rational = Rational::new(1, 1_000_000);
const UPRIGHT: [i32; 9] = [1 << 16, 0, 0, 0, 1 << 16, 0, 0, 0, 1 << 30];

pub fn transcode(
    job: &TranscodeJob,
    progress: &dyn Fn(f32),
    cancel: CancelCheck,
) -> Result<TranscodeStats, TranscodeError> {
    if cancel() {
        return Err(MediaError::Cancelled.into());
    }
    let fills = job
        .tracks
        .iter()
        .flatten()
        .any(|t| t.sources.contains(&None));
    let plan = if job.inputs.len() == 1 && !fills {
        Plan::One(Box::new(Source::probe(job, &job.inputs[0].path)?))
    } else {
        Plan::Joined(Box::new(Joined::probe(job, cancel)?))
    };
    let encode = |pass: Pass, progress: &dyn Fn(f32)| match &plan {
        Plan::One(source) => encode(job, source, pass, progress, cancel),
        Plan::Joined(joined) => joined.encode(job, pass, progress, cancel),
    };
    let stats = if matches!(job.video.rate, RateControl::Bitrate { two_pass: true, .. }) {
        let dir = StatsDir::new()?;
        let stats = dir.0.join("stats");
        let half = |base: f32| move |p: f32| progress(base + p * 0.5);
        encode(Pass::First(stats.clone()), &half(0.0))?;
        keep_temp_stats(&dir.0)?;
        encode(Pass::Second(stats), &half(0.5))?
    } else {
        encode(Pass::Only, progress)?
    };
    progress(1.0);
    Ok(stats)
}

/// Windows: a child process started during the first pass inherits the encoder's
/// stats handles, and the encoder then cannot rename its temporary files.
fn keep_temp_stats(dir: &Path) -> Result<(), MediaError> {
    for entry in std::fs::read_dir(dir).map_err(|_| MediaError::Io)? {
        let temp = entry.map_err(|_| MediaError::Io)?.path();
        let done = temp.with_extension("");
        if temp.extension().is_some_and(|e| e == "temp") && !done.exists() {
            std::fs::copy(&temp, &done).map_err(|_| MediaError::Io)?;
        }
    }
    Ok(())
}

enum Plan {
    One(Box<Source>),
    Joined(Box<Joined>),
}

/// Then the process and a number.
pub const STATS_PREFIX: &str = "sharpcut-pass-";

/// Removed with whatever the encoder left in it, however the job ends.
struct StatsDir(PathBuf);

impl StatsDir {
    fn new() -> Result<StatsDir, MediaError> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let dir = std::env::temp_dir().join(format!(
                "{STATS_PREFIX}{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match std::fs::create_dir(&dir) {
                Ok(()) => return Ok(StatsDir(dir)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(_) => return Err(MediaError::Io),
            }
        }
    }
}

impl Drop for StatsDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// What the output takes from the input.
struct Source {
    path: PathBuf,
    video: SourceStream,
    audio: Vec<SourceStream>,
    subtitles: Vec<SourceStream>,
    /// Attachments and cover art the container can hold.
    extras: Vec<SourceStream>,
    metadata: Vec<(String, String)>,
}

impl Source {
    fn probe(job: &TranscodeJob, path: &Path) -> Result<Source, TranscodeError> {
        let streams = probe_streams(path)?;
        let video = streams
            .iter()
            .find(|s| s.kind == StreamType::Video && job.planned.is_none_or(|i| i == s.index))
            .cloned()
            .ok_or(MediaError::NoVideo)?;
        // SAFETY: `params` is valid while `video` lives.
        let transfer = unsafe { (*video.params.as_ptr()).color_trc };
        if job.video.hdr == HdrMode::ToneMap && is_hdr_transfer(transfer) && !can_tone_map() {
            return Err(TranscodeError::ToneMapUnavailable);
        }
        let of = |kind: StreamType| -> Vec<SourceStream> {
            match &job.tracks {
                Some(tracks) => tracks
                    .iter()
                    .filter(|t| t.kind == kind)
                    .filter_map(|t| t.sources.first().copied().flatten())
                    .filter_map(|i| streams.iter().find(|s| s.index == i && s.kind == kind))
                    .cloned()
                    .collect(),
                None => streams.iter().filter(|s| s.kind == kind).cloned().collect(),
            }
        };
        let audio = match job.audio {
            AudioTarget::Drop => Vec::new(),
            _ => of(StreamType::Audio),
        };
        let subtitles = if job.subtitles {
            of(StreamType::Subtitle)
        } else {
            Vec::new()
        };
        let copied_audio = if job.audio == AudioTarget::Copy {
            audio.as_slice()
        } else {
            &[]
        };
        if copied_audio
            .iter()
            .chain(&subtitles)
            .any(|s| check_stream(job.container, s.kind, &s.params) != Compat::Ok)
        {
            return Err(MediaError::Unsupported.into());
        }
        let extras = streams
            .iter()
            .filter(|s| matches!(s.kind, StreamType::Attachment | StreamType::AttachedPic))
            .filter(|s| job.extras.as_ref().is_none_or(|e| e.contains(&s.index)))
            .filter(|s| check_stream(job.container, s.kind, &s.params) == Compat::Ok)
            .cloned()
            .collect();
        let metadata = probe_metadata(path)?;
        Ok(Source {
            path: path.to_path_buf(),
            video,
            audio,
            subtitles,
            extras,
            metadata,
        })
    }
}

pub(super) fn video_source(video: &SourceStream) -> VideoSource {
    use ffi::AVPacketSideDataType as Kind;
    // SAFETY: `params` is valid while `video` lives; side data holds `size` bytes.
    let side = |kind: Kind| unsafe {
        let p = &*video.params.as_ptr();
        (0..p.nb_coded_side_data.max(0) as usize).find_map(|i| {
            let d = &*p.coded_side_data.add(i);
            (d.type_ == kind).then(|| std::slice::from_raw_parts(d.data, d.size).to_vec())
        })
    };
    let matrix = side(Kind::AV_PKT_DATA_DISPLAYMATRIX)
        .filter(|m| m.len() >= 36)
        // SAFETY: the length was just checked.
        .map(|m| unsafe { std::ptr::read_unaligned(m.as_ptr() as *const [i32; 9]) });
    VideoSource {
        tb: video.time_base,
        frame_rate: video.frame_rate,
        matrix,
        hdr: [
            side(Kind::AV_PKT_DATA_MASTERING_DISPLAY_METADATA),
            side(Kind::AV_PKT_DATA_CONTENT_LIGHT_LEVEL),
        ],
    }
}

/// Times in the video's time base, on the source's clock.
#[derive(Clone, Copy)]
pub(super) struct Window {
    /// The input's first timestamp.
    pub origin: i64,
    pub range: Option<(i64, i64)>,
}

/// A forward step this large on such a clock is not a pause in the recording.
pub(super) const MAX_JUMP_S: f64 = 30.0;

/// Containers whose timestamps may jump, such as MPEG-TS.
pub(super) fn clock_may_jump(ctx: &Input) -> bool {
    // SAFETY: the context is open, so its format is set.
    unsafe { (*(*ctx.as_ptr()).iformat).flags & ffi::AVFMT_TS_DISCONT != 0 }
}

pub(super) fn file_start(ctx: &Input) -> i64 {
    // SAFETY: the context is open; only a field is read.
    let start = unsafe { (*ctx.as_ptr()).start_time };
    if start == ff::ffi::AV_NOPTS_VALUE {
        0
    } else {
        start
    }
}

/// Opens the input a little ahead of `start` (video ticks), on a keyframe
/// that is not past it.
pub(super) fn open_at(
    path: &Path,
    video: usize,
    tb: Rational,
    start: i64,
) -> Result<Input, MediaError> {
    let ticks = |seconds: i64| Timestamp::new(seconds * 1_000_000, US).rescale(tb).pts;
    let half = ticks(1) / 2;
    for back in [half, ticks(5), ticks(30)] {
        let mut ctx = open(path)?;
        let target = start.saturating_sub(back);
        let seek = |ctx: &mut Input| {
            ctx.seen.forget();
            // SAFETY: the context is open and the stream exists.
            unsafe {
                ff::ffi::av_seek_frame(
                    ctx.as_mut_ptr(),
                    video as i32,
                    target,
                    ff::ffi::AVSEEK_FLAG_BACKWARD,
                ) >= 0
            }
        };
        if !seek(&mut ctx) {
            continue;
        }
        let mut packet = ff::Packet::empty();
        let landed = (0..2000).find_map(|_| match read_packet(&mut packet, &mut ctx) {
            Ok(()) if packet.stream() == video && packet.is_key() => {
                Some(packet.pts().or(packet.dts()))
            }
            Ok(()) | Err(ff::Error::InvalidData) => None,
            Err(_) => Some(None),
        });
        if landed.flatten().is_some_and(|at| at <= start) && seek(&mut ctx) {
            return Ok(ctx);
        }
    }
    open(path)
}

pub(super) fn decoder(s: &SourceStream, threads: usize) -> Result<PictureDecoder, MediaError> {
    let mut ctx = ff::codec::context::Context::from_parameters(s.params.clone())
        .map_err(|_| MediaError::Decode)?;
    ctx.set_threading(ff::threading::Config {
        kind: ff::threading::Type::Frame,
        count: threads,
    });
    // SAFETY: the context is valid and not open.
    unsafe {
        (*ctx.as_mut_ptr()).pkt_timebase = ffi::AVRational {
            num: s.time_base.num,
            den: s.time_base.den,
        };
    }
    let decoder = ctx.decoder().video().map_err(|_| MediaError::Decode)?;
    Ok(PictureDecoder::new(decoder, &s.params))
}

/// A subtitle packet on the output timeline, in its own time base. None
/// outside the window.
pub(super) fn place_subtitle(
    mut p: ff::Packet,
    tb: Rational,
    zero: Timestamp,
    end: Option<Timestamp>,
) -> Option<ff::Packet> {
    let shift = zero.rescale(tb).pts;
    let at = p.pts().or(p.dts())? - shift;
    let length = p.duration().max(0);
    let end = end.map(|e| e.rescale(tb).pts - shift);
    let outside = if length > 0 { at + length <= 0 } else { at < 0 };
    if end.is_some_and(|e| at >= e) || (end.is_some() && outside) {
        return None;
    }
    let start = at.max(0);
    let stop = end.map_or(at + length, |e| (at + length).min(e));
    p.set_pts(Some(start));
    p.set_dts(Some(start));
    p.set_duration((stop - start).max(0));
    Some(p)
}

/// The range's subtitles, read on their own: a cue shown at the start can
/// lie well before the video's keyframe.
pub(super) fn range_subtitles(
    path: &Path,
    video: &SourceStream,
    subtitles: &[SourceStream],
    zero: Timestamp,
    end: Timestamp,
    cancel: CancelCheck,
) -> Result<VecDeque<(Timestamp, usize, ff::Packet)>, MediaError> {
    let mut out = Vec::new();
    if subtitles.is_empty() {
        return Ok(VecDeque::new());
    }
    let tb = video.time_base;
    let back = Timestamp::new(60_000_000, US).rescale(tb).pts;
    let start = zero.rescale(tb).pts.saturating_sub(back);
    let mut ctx = open_at(path, video.index, tb, start)?;
    let mut packet = ff::Packet::empty();
    let mut errors = 0;
    loop {
        if cancel() {
            return Err(MediaError::Cancelled);
        }
        match read_packet(&mut packet, &mut ctx) {
            Ok(()) => errors = 0,
            Err(ff::Error::Eof) => break,
            Err(ff::Error::InvalidData) if errors < MAX_CONSECUTIVE_ERRORS => {
                errors += 1;
                continue;
            }
            Err(_) => return Err(MediaError::Io),
        }
        let i = packet.stream();
        if i == video.index
            && let Some(dts) = packet.dts()
            // Cues are interleaved near their time; this is well past the last one.
            && Timestamp::new(dts, tb).to_seconds() > end.to_seconds() + 10.0
        {
            break;
        }
        let Some(s) = subtitles.iter().find(|s| s.index == i) else {
            continue;
        };
        let p = std::mem::replace(&mut packet, ff::Packet::empty());
        if let Some(p) = place_subtitle(p, s.time_base, zero, Some(end)) {
            let at = Timestamp::new(p.pts().unwrap_or(0), s.time_base);
            out.push((at, i, p));
        }
    }
    out.sort_by_key(|(at, _, _)| *at);
    Ok(out.into())
}

enum Sound<'a> {
    Copy,
    Encode(Box<AudioChain<'a>>, &'a SourceStream),
}

/// The muxer and everything that waits for the output's zero.
struct Sink<'a> {
    job: &'a TranscodeJob,
    source: &'a Source,
    chapters: Vec<(Timestamp, Timestamp, String)>,
    /// Source clock.
    zero: Option<Timestamp>,
    end: Option<Timestamp>,
    audio: Vec<(usize, Sound<'a>, bool)>,
    cues: VecDeque<(Timestamp, usize, ff::Packet)>,
    /// Audio and subtitle packets read before the muxer existed.
    waiting: Vec<ff::Packet>,
    muxer: Option<Muxer>,
}

impl<'a> Sink<'a> {
    fn new(
        job: &'a TranscodeJob,
        source: &'a Source,
        cancel: CancelCheck<'a>,
    ) -> Result<Sink<'a>, TranscodeError> {
        let mut audio = Vec::new();
        for s in &source.audio {
            let sound = match job.audio {
                AudioTarget::Encode {
                    codec,
                    kbps,
                    channels,
                    sample_rate,
                } => {
                    let chain = AudioChain::new(
                        s.params.clone(),
                        s.time_base,
                        codec,
                        kbps,
                        channels,
                        sample_rate,
                        job.container,
                        cancel,
                    )?;
                    if check_stream(job.container, StreamType::Audio, &chain.parameters()?)
                        != Compat::Ok
                    {
                        return Err(MediaError::Unsupported.into());
                    }
                    Sound::Encode(Box::new(chain), s)
                }
                _ => Sound::Copy,
            };
            audio.push((s.index, sound, false));
        }
        Ok(Sink {
            job,
            source,
            chapters: Vec::new(),
            zero: None,
            end: None,
            audio,
            cues: VecDeque::new(),
            waiting: Vec::new(),
            muxer: None,
        })
    }

    fn create(&mut self, video: &VideoChain) -> Result<(), TranscodeError> {
        let params = video.parameters()?;
        let container = self.job.container;
        if check_stream(container, StreamType::Video, &params) != Compat::Ok {
            return Err(MediaError::Unsupported.into());
        }
        let v = &self.source.video;
        let mut specs = vec![OutputStreamSpec {
            source_index: v.index,
            kind: StreamType::Video,
            params,
            src_tb: video.time_base(),
            metadata: tags(&v.metadata),
            attached_pic: None,
            disposition: v.disposition,
        }];
        let spec = |s: &SourceStream, params, src_tb| OutputStreamSpec {
            source_index: s.index,
            kind: s.kind,
            params,
            src_tb,
            metadata: tags(&s.metadata),
            attached_pic: s.attached_pic.clone(),
            disposition: s.disposition,
        };
        for (s, (_, sound, _)) in self.source.audio.iter().zip(&self.audio) {
            specs.push(match sound {
                Sound::Copy => spec(s, s.params.clone(), s.time_base),
                Sound::Encode(chain, _) => spec(s, chain.parameters()?, chain.time_base()),
            });
        }
        for s in self.source.subtitles.iter().chain(&self.source.extras) {
            specs.push(spec(s, s.params.clone(), s.time_base));
        }
        let chapters: Vec<Chapter> = if self.job.chapters.is_empty() {
            self.chapters
                .iter()
                .map(|(start, end, title)| {
                    let zero = self.zero.expect("set with the first frame");
                    let zero = zero.rescale(start.tb).pts;
                    let at = |t: i64| Timestamp::new(t.saturating_sub(zero).max(0), start.tb);
                    Chapter {
                        start: at(start.pts),
                        end: at(end.pts),
                        title: title.clone(),
                    }
                })
                .collect()
        } else {
            self.job.chapters.clone()
        };
        self.muxer = Some(Muxer::create_with_metadata(
            &self.job.output,
            container,
            &specs,
            &chapters,
            &self.source.metadata,
        )?);
        for p in std::mem::take(&mut self.waiting) {
            self.other(p)?;
        }
        Ok(())
    }

    fn set_zero(&mut self, zero: Timestamp, end: Option<Timestamp>) {
        self.zero = Some(zero);
        self.end = end;
        for (_, sound, _) in &mut self.audio {
            if let Sound::Encode(chain, s) = sound {
                let zero = zero.rescale(s.time_base).pts;
                let end = end.map(|e| e.rescale(s.time_base).pts - zero);
                chain.set_window(zero, end);
            }
        }
    }

    /// True once every audio stream has passed the end of the range.
    fn audio_done(&self) -> bool {
        self.audio.iter().all(|(_, _, done)| *done)
    }

    /// An audio or subtitle packet as read.
    fn other(&mut self, mut p: ff::Packet) -> Result<(), TranscodeError> {
        let (Some(zero), Some(muxer)) = (self.zero, self.muxer.as_mut()) else {
            self.waiting.push(p);
            return Ok(());
        };
        let i = p.stream();
        if let Some((_, sound, done)) = self.audio.iter_mut().find(|(s, _, _)| *s == i) {
            let s = self.source.audio.iter().find(|s| s.index == i);
            let tb = s.ok_or(MediaError::Mux)?.time_base;
            let at = p.pts().or(p.dts());
            // Measured at the packet's middle, so a cut is at most half a packet off.
            let middle = at.map(|t| Timestamp::new(t + p.duration() / 2, tb));
            let late = self.end.zip(middle).is_some_and(|(end, m)| m >= end);
            *done |= late;
            match sound {
                Sound::Copy => {
                    let early = self.end.is_some() && middle.is_some_and(|m| m < zero);
                    if !late && !early {
                        let shift = zero.rescale(tb).pts;
                        p.set_pts(p.pts().map(|t| t - shift));
                        p.set_dts(p.dts().map(|t| t - shift));
                        muxer.write(i, p, tb)?;
                    }
                }
                Sound::Encode(chain, _) => {
                    let mut out = Vec::new();
                    chain.push(Some(&p), &mut out)?;
                    let tb = chain.time_base();
                    for packet in out {
                        muxer.write(i, packet, tb)?;
                    }
                }
            }
        } else if self.end.is_none()
            && let Some(s) = self.source.subtitles.iter().find(|s| s.index == i)
            && let Some(p) = place_subtitle(p, s.time_base, zero, None)
        {
            muxer.write(i, p, s.time_base)?;
        }
        Ok(())
    }

    fn video(&mut self, packets: Vec<ff::Packet>, tb: Rational) -> Result<(), MediaError> {
        let Some(muxer) = self.muxer.as_mut() else {
            return Ok(());
        };
        for p in packets {
            let now = Timestamp::new(p.dts().unwrap_or(0), tb);
            while self.cues.front().is_some_and(|c| c.0 <= now) {
                let (at, i, cue) = self.cues.pop_front().expect("just seen");
                muxer.write(i, cue, at.tb)?;
            }
            muxer.write(self.source.video.index, p, tb)?;
        }
        Ok(())
    }

    fn finish(mut self) -> Result<(), TranscodeError> {
        let mut muxer = self.muxer.take().ok_or(MediaError::NoVideo)?;
        for (i, sound, _) in &mut self.audio {
            if let Sound::Encode(chain, _) = sound {
                let mut out = Vec::new();
                chain.push(None, &mut out)?;
                let tb = chain.time_base();
                for packet in out {
                    muxer.write(*i, packet, tb)?;
                }
            }
        }
        for (at, i, cue) in std::mem::take(&mut self.cues) {
            muxer.write(i, cue, at.tb)?;
        }
        muxer.finish()?;
        Ok(())
    }
}

/// Stream tags without the statistics that describe the old encoding.
pub(super) fn tags(source: &[(String, String)]) -> Vec<(String, String)> {
    const STALE: [&str; 6] = [
        "BPS",
        "DURATION",
        "NUMBER_OF",
        "_STATISTICS",
        "ENCODER",
        "VENDOR_ID",
    ];
    source
        .iter()
        .filter(|(k, _)| {
            let k = k.to_ascii_uppercase();
            !STALE.iter().any(|s| k.starts_with(s))
        })
        .cloned()
        .collect()
}

/// One pass over the input. The first of two passes writes no file.
fn encode(
    job: &TranscodeJob,
    source: &Source,
    pass: Pass,
    progress: &dyn Fn(f32),
    cancel: CancelCheck,
) -> Result<TranscodeStats, TranscodeError> {
    let writes = !matches!(pass, Pass::First(_));
    let tb = source.video.time_base;
    let mut shown = video_source(&source.video);
    if job.planned.is_some() {
        shown.matrix.get_or_insert(UPRIGHT);
    }
    let video = VideoChain::new(&job.video, job.container, job.threads, shown, pass, cancel)?;
    let mut sink = if writes {
        Some(Sink::new(job, source, cancel)?)
    } else {
        None
    };

    let probe = open(&source.path)?;
    let origin = Timestamp::new(file_start(&probe), US).rescale(tb).pts;
    let range = job.inputs[0]
        .range
        .map(|(start, end)| (origin + start.rescale(tb).pts, origin + end.rescale(tb).pts));
    let window = Window { origin, range };
    let total = match window.range {
        Some((start, end)) => end - start,
        None => Timestamp::new(probe.duration().max(0), US).rescale(tb).pts,
    };
    if let (Some(sink), None) = (sink.as_mut(), window.range) {
        sink.chapters = probe
            .chapters()
            .map(|c| {
                let tb = rational(c.time_base());
                let title = c.metadata().get("title").unwrap_or_default().to_string();
                (
                    Timestamp::new(c.start(), tb),
                    Timestamp::new(c.end(), tb),
                    title,
                )
            })
            .collect();
    }
    if let Some(sink) = sink.as_mut() {
        let input = clock_may_jump(&probe).then_some(0);
        for (_, sound, _) in &mut sink.audio {
            if let Sound::Encode(chain, _) = sound {
                chain.refuse_jumps(input);
            }
        }
    }
    drop(probe);
    let ctx = match window.range {
        Some((start, _)) => open_at(&source.path, source.video.index, tb, start)?,
        None => open(&source.path)?,
    };
    let mut one = One {
        source,
        window,
        total,
        video,
        sink,
        zero: None,
        reported: 0.0,
        progress,
        cancel,
    };
    let source_short = decode_video(
        ctx,
        &source.video,
        job.threads,
        one.window,
        0,
        &mut one,
        cancel,
    )?;
    let One {
        mut video, sink, ..
    } = one;

    let mut out = Vec::new();
    video.finish(&mut out)?;
    let stats = TranscodeStats {
        frames: video.frames(),
        duration_us: video.duration_us(),
        source_short,
    };
    if let Some(mut sink) = sink {
        if stats.frames == 0 {
            return Err(encoder_error(&job.video.encoder));
        }
        if sink.muxer.is_none() {
            sink.create(&video)?;
        }
        sink.video(out, video.time_base())?;
        sink.finish()?;
    }
    Ok(stats)
}

/// One input's pictures, and whatever else it holds.
pub(super) trait Reader {
    /// A packet of any stream but the video.
    fn other(&mut self, packet: ff::Packet) -> Result<(), TranscodeError>;
    /// A picture inside the window, at `at` on the source's clock.
    fn frame(
        &mut self,
        frame: ff::frame::Video,
        at: i64,
        duration: i64,
    ) -> Result<(), TranscodeError>;
    /// Nothing more is wanted once the video is past the range.
    fn done(&self) -> bool;
}

struct One<'a> {
    source: &'a Source,
    window: Window,
    total: i64,
    video: VideoChain<'a>,
    sink: Option<Sink<'a>>,
    zero: Option<i64>,
    reported: f32,
    progress: &'a dyn Fn(f32),
    cancel: CancelCheck<'a>,
}

impl Reader for One<'_> {
    fn other(&mut self, packet: ff::Packet) -> Result<(), TranscodeError> {
        match self.sink.as_mut() {
            Some(sink) => sink.other(packet),
            None => Ok(()),
        }
    }

    fn frame(
        &mut self,
        mut frame: ff::frame::Video,
        at: i64,
        duration: i64,
    ) -> Result<(), TranscodeError> {
        let tb = self.source.video.time_base;
        if self.zero.is_none() {
            let z = match self.window.range {
                Some(_) => at,
                None => at.min(self.window.origin),
            };
            self.zero = Some(z);
            if let Some(sink) = self.sink.as_mut() {
                let zero = Timestamp::new(z, tb);
                let end = self.window.range.map(|(_, e)| Timestamp::new(e, tb));
                sink.set_zero(zero, end);
                if let Some(end) = end {
                    let s = self.source;
                    sink.cues =
                        range_subtitles(&s.path, &s.video, &s.subtitles, zero, end, self.cancel)?;
                }
            }
        }
        frame.set_pts(Some(at - self.zero.expect("just set")));
        let mut out = Vec::new();
        self.video.push(frame, duration, &mut out)?;
        if let Some(sink) = self.sink.as_mut() {
            if sink.muxer.is_none() && self.video.is_open() {
                sink.create(&self.video)?;
            }
            sink.video(out, self.video.time_base())?;
        }
        if self.total > 0 {
            let from = self.window.range.map_or(self.window.origin, |r| r.0);
            let done = ((at - from) as f64 / self.total as f64).clamp(0.0, 0.999) as f32;
            if done >= self.reported + 0.001 {
                self.reported = done;
                (self.progress)(done);
            }
        }
        Ok(())
    }

    fn done(&self) -> bool {
        self.sink.as_ref().is_none_or(Sink::audio_done)
    }
}

/// Reads and decodes one input, handing over what lies in the window. True when the file is
/// damaged or cut off there.
pub(super) fn decode_video(
    mut ctx: Input,
    video: &SourceStream,
    threads: usize,
    window: Window,
    input: usize,
    reader: &mut dyn Reader,
    cancel: CancelCheck,
) -> Result<bool, TranscodeError> {
    let index = video.index;
    let tb = video.time_base;
    let mut decoder = decoder(video, threads)?;
    let frame_length = {
        let r = video.frame_rate;
        let rate = if r.num > 0 && r.den > 0 {
            Rational::new(r.den, r.num)
        } else {
            Rational::new(1, 25)
        };
        Timestamp::new(1, rate).rescale(tb).pts.max(1)
    };
    let one_second = Timestamp::new(1_000_000, US).rescale(tb).pts;
    let jumps = clock_may_jump(&ctx);
    let mut previous: Option<i64> = None;
    let mut video_done = false;
    let mut errors = 0;
    let mut bad = 0;
    let mut eof = false;
    let mut packet = ff::Packet::empty();
    while !eof && !(video_done && reader.done()) {
        if cancel() {
            return Err(MediaError::Cancelled.into());
        }
        let read = match read_packet(&mut packet, &mut ctx) {
            Ok(()) => {
                errors = 0;
                true
            }
            Err(ff::Error::Eof) => {
                eof = true;
                false
            }
            Err(ff::Error::InvalidData) => {
                errors += 1;
                if errors >= MAX_CONSECUTIVE_ERRORS {
                    return Err(MediaError::Io.into());
                }
                continue;
            }
            Err(_) => return Err(MediaError::Io.into()),
        };
        if read && packet.stream() != index {
            let p = std::mem::replace(&mut packet, ff::Packet::empty());
            reader.other(p)?;
            continue;
        }
        if video_done {
            // Audio that stopped early must not make us read to the end.
            if let (Some((_, end)), Some(dts)) = (window.range, packet.dts())
                && dts > end + 5 * one_second
            {
                break;
            }
            continue;
        }
        let sent = if read {
            decoder.send_packet(&packet)
        } else {
            decoder.send_eof()
        };
        match sent {
            Ok(()) => {}
            Err(ff::Error::InvalidData) => {
                bad += 1;
                if bad >= MAX_CONSECUTIVE_ERRORS {
                    return Err(MediaError::Decode.into());
                }
            }
            Err(_) => return Err(MediaError::Decode.into()),
        }
        loop {
            if cancel() {
                return Err(MediaError::Cancelled.into());
            }
            let mut frame = ff::frame::Video::empty();
            match decoder.receive_frame(&mut frame) {
                Ok(()) => bad = 0,
                Err(ff::Error::Eof) => break,
                Err(ff::Error::Other { errno }) if errno == ff::util::error::EAGAIN => break,
                Err(ff::Error::InvalidData) => {
                    bad += 1;
                    if bad >= MAX_CONSECUTIVE_ERRORS {
                        return Err(MediaError::Decode.into());
                    }
                    continue;
                }
                Err(_) => return Err(MediaError::Decode.into()),
            }
            // SAFETY: the frame is valid.
            let own = unsafe { (*frame.as_ptr()).duration };
            let duration = if own > 0 { own } else { frame_length };
            let at = frame
                .timestamp()
                .or_else(|| previous.map(|p| p + frame_length))
                .unwrap_or(window.origin);
            if previous.is_some_and(|p| {
                at < p - one_second
                    || (jumps && Timestamp::new(at - p, tb).to_seconds() > MAX_JUMP_S)
            }) {
                // Carrying on would squash everything after it together.
                return Err(MediaError::ClockRestart { input }.into());
            }
            previous = Some(at);
            if let Some((start, end)) = window.range {
                if at < start {
                    continue;
                }
                if at >= end {
                    video_done = true;
                    break;
                }
            }
            reader.frame(frame, at, duration)?;
        }
    }
    // SAFETY: the context is open; `pb` is checked for null.
    let failed = unsafe {
        let pb = (*ctx.as_ptr()).pb;
        !pb.is_null() && (*pb).error < 0 && (*pb).error != ff::ffi::AVERROR_EOF
    };
    if failed {
        return Err(MediaError::Io.into());
    }

    let us = |t: i64| Timestamp::new(t, tb).rescale(US).pts;
    Ok(ctx.short(window.range.map(|(start, end)| (us(start), us(end)))))
}
