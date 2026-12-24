//! Whole files joined without re-encoding, tracks mapped per input.
//!
//! Every part starts where the video before it ends. Audio is kept contiguous
//! across a join: the packet that mostly overlaps what is already written is
//! left out, and a part is moved as a whole by at most half a packet, so the
//! error never adds up.

mod silence;

use std::path::{Path, PathBuf};

use ff::packet::{Mut as _, Ref as _};
use ffmpeg_next as ff;

use super::chapters::Chapter;
use super::containers::{Compat, check_stream};
use super::mux::{Muxer, OutputStreamSpec};
use super::streams::{SourceStream, probe_metadata, probe_streams};
use super::{CancelCheck, Container, Copied, StreamType};
use crate::error::MediaError;
use crate::keyframes::MAX_CONSECUTIVE_ERRORS;
use crate::probe::{Input, open, read_packet};
use crate::time::{Rational, Timestamp};

pub use silence::silence_encoder;
use silence::{Framing, Silence};

const US: Rational = Rational::new(1, 1_000_000);
/// Video packets after which the first shown frame is certainly known.
const HEAD: u32 = 32;

/// One output audio or subtitle track.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JoinTrack {
    pub kind: StreamType,
    /// Stream index per input; None is silence for audio, nothing for subtitles.
    pub sources: Vec<Option<usize>>,
    /// The input whose language and tags the track takes; None is the first in it.
    pub tags_from: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct JoinJob {
    pub inputs: Vec<PathBuf>,
    pub output: PathBuf,
    pub container: Container,
    pub tracks: Vec<JoinTrack>,
    /// Chapter title per input; empty for none.
    pub chapters: Vec<String>,
}

fn to_us(v: i64, tb: Rational) -> i64 {
    Timestamp::new(v, tb).rescale(US).pts
}

fn from_us(us: i64, tb: Rational) -> i64 {
    Timestamp::new(us, US).rescale(tb).pts
}

fn next(ctx: &mut Input, cancel: CancelCheck) -> Result<Option<ff::Packet>, MediaError> {
    let mut errors = 0;
    let mut packet = ff::Packet::empty();
    loop {
        if cancel() {
            return Err(MediaError::Cancelled);
        }
        match read_packet(&mut packet, ctx) {
            Ok(()) => return Ok(Some(packet)),
            Err(ff::Error::Eof) => return Ok(None),
            Err(ff::Error::InvalidData) => {
                errors += 1;
                if errors >= MAX_CONSECUTIVE_ERRORS {
                    return Err(MediaError::Io);
                }
            }
            Err(_) => return Err(MediaError::Io),
        }
    }
}

/// The video timing of one input, in its own microseconds.
struct Span {
    /// First shown instant.
    origin: i64,
    /// End of the last shown frame.
    end: i64,
    /// How far decoding starts ahead of showing.
    delay: i64,
}

struct Video {
    stream: usize,
    tb: Rational,
    /// Frame duration in ticks, for packets without one.
    frame: i64,
}

impl Video {
    fn duration(&self, p: &ff::Packet) -> i64 {
        if p.duration() > 0 {
            p.duration()
        } else {
            self.frame
        }
    }

    /// Where the packet's picture stops being shown.
    fn shown_until(&self, p: &ff::Packet) -> Option<i64> {
        p.pts().or(p.dts()).map(|t| t + self.duration(p))
    }
}

/// Cut off by an edit list: decoded, never shown.
fn hidden(p: &ff::Packet) -> bool {
    // SAFETY: the packet is valid; only a field is read.
    unsafe { (*p.as_ptr()).flags & ff::ffi::AV_PKT_FLAG_DISCARD != 0 }
}

/// Reads only the head and the tail of the file.
fn scan(path: &Path, input: usize, v: &Video, cancel: CancelCheck) -> Result<Span, MediaError> {
    let mut ctx = open(path)?;
    let (mut origin, mut end, mut dts, mut seen) = (None::<i64>, 0, None::<i64>, 0);
    while seen < HEAD {
        let Some(p) = next(&mut ctx, cancel)? else {
            break;
        };
        if p.stream() != v.stream {
            continue;
        }
        // A copy would show them.
        if hidden(&p) {
            return Err(MediaError::HiddenFrames { input });
        }
        if let Some(pts) = p.pts().or(p.dts()) {
            origin = Some(origin.map_or(pts, |o| o.min(pts)));
            end = end.max(pts + v.duration(&p));
        }
        dts = dts.or(p.dts().map(|d| d - i64::from(seen) * v.duration(&p)));
        seen += 1;
    }
    let origin = origin.ok_or(MediaError::NoVideo)?;

    // SAFETY: the context is open and the stream index was checked.
    let sought = unsafe {
        ff::ffi::av_seek_frame(
            ctx.as_mut_ptr(),
            v.stream as i32,
            i64::MAX / 4,
            ff::ffi::AVSEEK_FLAG_BACKWARD,
        )
    } >= 0;
    let mut tail = false;
    if sought {
        while let Some(p) = next(&mut ctx, cancel)? {
            if p.stream() == v.stream
                && let Some(t) = v.shown_until(&p)
            {
                end = end.max(t);
                // A seek that did not land on a keyframe may have skipped the last frame.
                tail |= p.is_key();
            }
        }
    }
    if !tail {
        ctx = open(path)?;
        while let Some(p) = next(&mut ctx, cancel)? {
            if p.stream() == v.stream
                && let Some(t) = v.shown_until(&p)
            {
                end = end.max(t);
            }
        }
    }
    Ok(Span {
        origin: to_us(origin, v.tb),
        end: to_us(end, v.tb),
        delay: to_us((origin - dts.unwrap_or(origin)).max(0), v.tb),
    })
}

/// Where the part being copied lies on the output, in microseconds.
#[derive(Clone, Copy)]
struct Part {
    input: usize,
    last: bool,
    start: i64,
    end: i64,
    /// Output time minus source time.
    shift: i64,
    /// Taken off dts, so that every part decodes equally far ahead.
    early: i64,
}

struct Track<'a> {
    job: &'a JoinTrack,
    /// Output stream key.
    key: usize,
    tb: Rational,
    /// Audio only: 1 / sample rate.
    samples: Rational,
    frame: i64,
    framing: Framing,
    silence: Option<Silence>,
    /// End of the audio written so far, in samples.
    cursor: Option<i64>,
    /// What moves the current part's audio onto the cursor.
    offset: Option<i64>,
}

impl Track<'_> {
    fn audio(
        &mut self,
        mut p: ff::Packet,
        tb: Rational,
        part: Part,
        out: &mut Muxer,
    ) -> Result<(), MediaError> {
        let Some(time) = p.pts().or(p.dts()) else {
            return Ok(());
        };
        let t = from_us(to_us(time, tb) + part.shift, self.samples);
        // A file's last packet may claim less than it decodes to, and millisecond
        // containers round; the codec's frame size is what counts.
        let d = match from_us(to_us(p.duration(), tb), self.samples) {
            n if self.frame > 0 && n < self.frame * 3 / 2 => self.frame,
            n if n > 0 => n,
            _ => 1024,
        };
        let middle = t + d / 2;
        if self.offset.is_none() {
            let floor = self
                .cursor
                .or_else(|| (part.input > 0).then(|| from_us(part.start, self.samples)));
            if floor.is_some_and(|f| middle < f) {
                return Ok(());
            }
        }
        let cursor = self.cursor;
        let offset = self.offset.unwrap_or_else(|| {
            cursor
                .filter(|c| (t - c).abs() <= d / 2)
                .map_or(0, |c| c - t)
        });
        // Judged where it will land, or the excess would pile up part after part.
        if !part.last && middle + offset >= from_us(part.end, self.samples) {
            return Ok(());
        }
        self.offset = Some(offset);
        self.cursor = Some(t + offset + d);
        self.framing.apply(&mut p);
        if part.input > 0 {
            // Priming and trim marks would cut samples out of the middle.
            // SAFETY: the packet is owned.
            unsafe { ff::ffi::av_packet_free_side_data(p.as_mut_ptr()) };
        }
        self.write(p, t + offset, d, out)
    }

    fn write(&self, mut p: ff::Packet, at: i64, d: i64, out: &mut Muxer) -> Result<(), MediaError> {
        p.set_pts(Some(at));
        p.set_dts(Some(at));
        p.set_duration(d);
        out.write(self.key, p, self.samples)
    }

    /// Silence up to `until`, never past the part's video.
    fn fill(&mut self, until: i64, part: Part, out: &mut Muxer) -> Result<(), MediaError> {
        if self.job.kind != StreamType::Audio || self.job.sources[part.input].is_some() {
            return Ok(());
        }
        let until = from_us(until.min(part.end), self.samples);
        let start = from_us(part.start, self.samples);
        loop {
            let at = self.cursor.unwrap_or(start);
            let silence = self.silence.as_mut().ok_or(MediaError::Unsupported)?;
            let d = silence.samples;
            if at + d / 2 >= until {
                return Ok(());
            }
            let mut p = silence.packet()?;
            self.framing.apply(&mut p);
            self.cursor = Some(at + d);
            self.write(p, at, d, out)?;
        }
    }

    fn subtitle(
        &self,
        mut p: ff::Packet,
        tb: Rational,
        part: Part,
        out: &mut Muxer,
    ) -> Result<(), MediaError> {
        let Some(time) = p.pts().or(p.dts()) else {
            return Ok(());
        };
        let (from, to) = (from_us(part.start, tb), from_us(part.end, tb));
        let t = time + from_us(part.shift, tb);
        if t >= to && !part.last {
            return Ok(());
        }
        let at = if part.input > 0 { t.max(from) } else { t };
        if p.duration() > 0 {
            let end = (t + p.duration()).min(to.max(at));
            if end <= at {
                return Ok(());
            }
            p.set_duration(end - at);
        }
        p.set_pts(Some(at));
        p.set_dts(Some(at));
        out.write(self.key, p, tb)
    }
}

/// Matroska leaves the first reordered frames without a dts, so packets wait
/// for the next known one.
#[derive(Default)]
struct VideoOut {
    held: Vec<ff::Packet>,
    last_dts: Option<i64>,
}

impl VideoOut {
    fn push(
        &mut self,
        p: ff::Packet,
        v: &Video,
        part: Part,
        out: &mut Muxer,
    ) -> Result<(), MediaError> {
        let Some(known) = p.dts() else {
            self.held.push(p);
            return Ok(());
        };
        let n = self.held.len() as i64;
        for (i, mut h) in std::mem::take(&mut self.held).into_iter().enumerate() {
            let dts = known - (n - i as i64) * v.duration(&h);
            h.set_dts(Some(h.pts().map_or(dts, |t| dts.min(t))));
            self.write(h, v, part, out)?;
        }
        self.write(p, v, part, out)
    }

    fn flush(&mut self, v: &Video, part: Part, out: &mut Muxer) -> Result<(), MediaError> {
        for mut h in std::mem::take(&mut self.held) {
            let dts = self.last_dts.map_or(0, |d| d + v.duration(&h));
            h.set_dts(Some(h.pts().map_or(dts, |t| dts.min(t))));
            self.write(h, v, part, out)?;
        }
        Ok(())
    }

    fn write(
        &mut self,
        mut p: ff::Packet,
        v: &Video,
        part: Part,
        out: &mut Muxer,
    ) -> Result<(), MediaError> {
        self.last_dts = p.dts();
        let shift = from_us(part.shift, v.tb);
        p.set_pts(p.pts().map(|t| t + shift));
        p.set_dts(p.dts().map(|t| t + shift - from_us(part.early, v.tb)));
        p.set_duration(v.duration(&p));
        out.write(0, p, v.tb)
    }
}

fn spec(key: usize, s: &SourceStream) -> OutputStreamSpec {
    OutputStreamSpec {
        source_index: key,
        kind: s.kind,
        params: s.params.clone(),
        src_tb: s.time_base,
        metadata: s.metadata.clone(),
        attached_pic: s.attached_pic.clone(),
        disposition: s.disposition,
    }
}

/// `first` with the language and tags of the input the track names.
fn tagged<'s>(
    job: &JoinTrack,
    first: &'s SourceStream,
    streams: &'s [Vec<SourceStream>],
) -> &'s SourceStream {
    job.tags_from
        .and_then(|n| streams.get(n)?.get(job.sources.get(n).copied().flatten()?))
        .unwrap_or(first)
}

fn video_of(streams: &[SourceStream]) -> Result<Video, MediaError> {
    let v = streams
        .iter()
        .find(|s| s.kind == StreamType::Video)
        .ok_or(MediaError::NoVideo)?;
    let rate = v.frame_rate;
    let frame = if rate.num > 0 && rate.den > 0 {
        from_us(to_us(1, Rational::new(rate.den, rate.num)), v.time_base)
    } else {
        0
    };
    Ok(Video {
        stream: v.index,
        tb: v.time_base,
        frame: frame.max(1),
    })
}

/// The output track and, as its stream parameters, its first source.
fn track<'a, 's>(
    job: &'a JoinTrack,
    key: usize,
    streams: &'s [Vec<SourceStream>],
) -> Result<(Track<'a>, &'s SourceStream), MediaError> {
    if job.sources.len() != streams.len()
        || !matches!(job.kind, StreamType::Audio | StreamType::Subtitle)
    {
        return Err(MediaError::Unsupported);
    }
    let mut first = None;
    for (s, index) in streams.iter().zip(&job.sources) {
        if let Some(i) = *index {
            let found = s
                .get(i)
                .filter(|s| s.kind == job.kind)
                .ok_or(MediaError::Unsupported)?;
            first.get_or_insert(found);
        }
    }
    let first = first.ok_or(MediaError::Unsupported)?;
    let silence = if job.kind == StreamType::Audio && job.sources.contains(&None) {
        let name = silence_encoder(&first.params).ok_or(MediaError::Unsupported)?;
        Some(Silence::open(&name, &first.params).ok_or(MediaError::Unsupported)?)
    } else {
        None
    };
    // SAFETY: `params` owns the struct.
    let frame = i64::from(unsafe { (*first.params.as_ptr()).frame_size });
    let track = Track {
        job,
        key,
        tb: first.time_base,
        samples: Rational::new(1, first.sample_rate.max(1) as i32),
        frame: frame.max(0),
        framing: Framing::of(&first.params),
        silence,
        cursor: None,
        offset: None,
    };
    Ok((track, first))
}

fn layout(spans: &[Span]) -> Vec<Part> {
    let delay = spans.iter().map(|s| s.delay).max().unwrap_or(0);
    let mut at = 0;
    spans
        .iter()
        .enumerate()
        .map(|(input, span)| {
            let start = at;
            at += span.end - span.origin;
            Part {
                input,
                last: input + 1 == spans.len(),
                start,
                end: at,
                shift: start - span.origin,
                early: delay - span.delay,
            }
        })
        .collect()
}

/// The caller owns `job.output` as a part file.
pub fn join(
    job: &JoinJob,
    progress: &dyn Fn(f32),
    cancel: CancelCheck,
) -> Result<Copied, MediaError> {
    crate::probe::init();
    let count = job.inputs.len();
    if count == 0 || !(job.chapters.is_empty() || job.chapters.len() == count) {
        return Err(MediaError::Unsupported);
    }
    let mut streams = Vec::with_capacity(count);
    for path in &job.inputs {
        if cancel() {
            return Err(MediaError::Cancelled);
        }
        streams.push(probe_streams(path)?);
    }
    let videos = streams
        .iter()
        .map(|s| video_of(s))
        .collect::<Result<Vec<_>, _>>()?;

    let mut specs = vec![spec(0, &streams[0][videos[0].stream])];
    let mut tracks = Vec::with_capacity(job.tracks.len());
    for (n, t) in job.tracks.iter().enumerate() {
        let (t, first) = track(t, n + 1, &streams)?;
        let tags = tagged(t.job, first, &streams);
        specs.push(OutputStreamSpec {
            metadata: tags.metadata.clone(),
            disposition: tags.disposition,
            ..spec(t.key, first)
        });
        tracks.push(t);
    }
    let covers = streams[0].iter().filter(|s| {
        s.kind == StreamType::AttachedPic
            && check_stream(job.container, s.kind, &s.params) == Compat::Ok
    });
    for (n, cover) in covers.enumerate() {
        specs.push(spec(job.tracks.len() + 1 + n, cover));
    }

    let mut spans = Vec::with_capacity(count);
    for (input, (path, v)) in job.inputs.iter().zip(&videos).enumerate() {
        spans.push(scan(path, input, v, cancel)?);
    }
    let parts = layout(&spans);
    let chapters: Vec<Chapter> = job
        .chapters
        .iter()
        .zip(&parts)
        .map(|(title, p)| Chapter {
            start: Timestamp::new(p.start, US),
            end: Timestamp::new(p.end, US),
            title: title.clone(),
        })
        .collect();

    let metadata = probe_metadata(&job.inputs[0])?;
    let mut out =
        Muxer::create_with_metadata(&job.output, job.container, &specs, &chapters, &metadata)?;

    let sizes: Vec<u64> = job
        .inputs
        .iter()
        .map(|p| std::fs::metadata(p).map_or(1, |m| m.len().max(1)))
        .collect();
    let total: u64 = sizes.iter().sum();
    let (mut done, mut reported) = (0, 0.0);
    let mut video_out = VideoOut::default();
    let mut source_short = false;
    for part in parts {
        let (v, span) = (&videos[part.input], &spans[part.input]);
        let mut ctx = open(&job.inputs[part.input])?;
        let mut read = 0;
        let mut seen = span.origin;
        let mut last_dts = None;
        for t in &mut tracks {
            t.offset = None;
        }
        while let Some(p) = next(&mut ctx, cancel)? {
            let i = p.stream();
            read += p.size() as u64;
            let fraction = (done + read.min(sizes[part.input])) as f32 / total as f32;
            if fraction - reported >= 0.005 {
                reported = fraction;
                progress(fraction);
            }
            if i == v.stream {
                if hidden(&p) {
                    return Err(MediaError::HiddenFrames { input: part.input });
                }
                if let Some(at) = p.dts().map(|d| to_us(d, v.tb)) {
                    // One shift per part cannot carry a restarted clock.
                    if last_dts.is_some_and(|last| at < last - 1_000_000) {
                        return Err(MediaError::ClockRestart { input: part.input });
                    }
                    last_dts = Some(at);
                }
                if let Some(t) = v.shown_until(&p) {
                    seen = seen.max(to_us(t, v.tb));
                }
                if let Some(at) = p.dts() {
                    for t in &mut tracks {
                        t.fill(to_us(at, v.tb) + part.shift, part, &mut out)?;
                    }
                }
                video_out.push(p, v, part, &mut out)?;
                continue;
            }
            for t in &mut tracks {
                if t.job.sources[part.input] != Some(i) {
                    continue;
                }
                let tb = streams[part.input].get(i).map_or(t.tb, |s| s.time_base);
                match t.job.kind {
                    StreamType::Audio => t.audio(p.clone(), tb, part, &mut out)?,
                    _ => t.subtitle(p.clone(), tb, part, &mut out)?,
                }
            }
        }
        video_out.flush(v, part, &mut out)?;
        source_short |= ctx.short(None);
        // A source that reads short must not pass for the whole part.
        if seen + 1_000_000 < span.end {
            return Err(MediaError::Truncated { partial: true });
        }
        for t in &mut tracks {
            t.fill(part.end, part, &mut out)?;
        }
        done += sizes[part.input];
    }
    out.finish()?;
    progress(1.0);
    Ok(Copied { source_short })
}
