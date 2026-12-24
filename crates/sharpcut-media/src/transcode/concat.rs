//! Several inputs, one after another, into one output.
//!
//! Every input starts where the encoded video before it ends, and its audio is
//! padded or cut to its own video, both computed from the output's start, so
//! nothing adds up over many joins. Audio and subtitle packets wait until the
//! video has passed them, so that none is written past a part's still unknown end.

use std::collections::VecDeque;

use ff::ffi;
use ff::ffi::AVColorTransferCharacteristic as Transfer;
use ff::packet::{Mut as _, Ref as _};
use ffmpeg_next as ff;

use super::audio::AudioChain;
use super::run::{
    Reader, Window, clock_may_jump, decode_video, file_start, open_at, place_subtitle,
    range_subtitles, tags, video_source,
};
use super::video::{Pass, VideoChain, is_hdr_transfer};
use super::{AudioTarget, HdrMode, TranscodeError, TranscodeJob, TranscodeStats, can_tone_map};
use crate::error::MediaError;
use crate::export::chapters::Chapter;
use crate::export::containers::{Compat, check_stream};
use crate::export::join::JoinTrack;
use crate::export::mux::{Muxer, OutputStreamSpec};
use crate::export::streams::{SourceStream, probe_metadata, probe_streams};
use crate::export::{CancelCheck, StreamType};
use crate::keyframes::MAX_CONSECUTIVE_ERRORS;
use crate::probe::{open, read_packet};
use crate::time::{Rational, Timestamp};

const US: Rational = Rational::new(1, 1_000_000);
/// For inputs whose video time bases differ: exact for 1 ms and the usual rates.
const COMMON: Rational = Rational::new(1, 90_000);

struct Part {
    streams: Vec<SourceStream>,
    video: usize,
    /// Source clock, in the video's time base.
    window: Window,
    /// Expected length, for progress and chapter times.
    length_us: i64,
    jumps: bool,
}

impl Part {
    fn video(&self) -> &SourceStream {
        &self.streams[self.video]
    }

    fn stream(&self, index: usize) -> &SourceStream {
        self.streams
            .iter()
            .find(|s| s.index == index)
            .expect("checked by probe")
    }

    fn transfer(&self) -> Transfer {
        // SAFETY: `params` owns the struct.
        unsafe { (*self.video().params.as_ptr()).color_trc }
    }
}

pub(super) struct Joined {
    parts: Vec<Part>,
    tracks: Vec<JoinTrack>,
    /// The HDR transfer of the output when some input has another one.
    convert: Option<Transfer>,
    /// Mastering display and content light of the first HDR input.
    hdr: [Option<Vec<u8>>; 2],
    extras: Vec<SourceStream>,
    metadata: Vec<(String, String)>,
}

/// Whether packets of both decode with one set of parameters.
fn same_audio(a: &SourceStream, b: &SourceStream) -> bool {
    // SAFETY: both `params` own their structs; extradata holds `extradata_size` bytes.
    unsafe {
        let (a, b) = (&*a.params.as_ptr(), &*b.params.as_ptr());
        let extra = |p: &ffi::AVCodecParameters| {
            if p.extradata.is_null() {
                Vec::new()
            } else {
                std::slice::from_raw_parts(p.extradata, p.extradata_size.max(0) as usize).to_vec()
            }
        };
        a.codec_id == b.codec_id
            && a.profile == b.profile
            && a.sample_rate == b.sample_rate
            && a.ch_layout.nb_channels == b.ch_layout.nb_channels
            && a.bits_per_raw_sample == b.bits_per_raw_sample
            && a.frame_size == b.frame_size
            && extra(a) == extra(b)
    }
}

/// The first input's audio and subtitles, matched in the others by position.
fn by_position(parts: &[Part]) -> Vec<JoinTrack> {
    let mut tracks = Vec::new();
    for kind in [StreamType::Audio, StreamType::Subtitle] {
        let of: Vec<Vec<usize>> = parts
            .iter()
            .map(|p| {
                p.streams
                    .iter()
                    .filter(|s| s.kind == kind)
                    .map(|s| s.index)
                    .collect()
            })
            .collect();
        tracks.extend((0..of[0].len()).map(|n| JoinTrack {
            kind,
            sources: of.iter().map(|p| p.get(n).copied()).collect(),
            tags_from: None,
        }));
    }
    tracks
}

impl Joined {
    pub fn probe(job: &TranscodeJob, cancel: CancelCheck) -> Result<Joined, TranscodeError> {
        let mut parts = Vec::with_capacity(job.inputs.len());
        for input in &job.inputs {
            if cancel() {
                return Err(MediaError::Cancelled.into());
            }
            let streams = probe_streams(&input.path)?;
            let video = streams
                .iter()
                .position(|s| s.kind == StreamType::Video)
                .ok_or(MediaError::NoVideo)?;
            let tb = streams[video].time_base;
            let probe = open(&input.path)?;
            let origin = Timestamp::new(file_start(&probe), US).rescale(tb).pts;
            let range = input
                .range
                .map(|(a, b)| (origin + a.rescale(tb).pts, origin + b.rescale(tb).pts));
            let length_us = match input.range {
                Some((a, b)) => b.rescale(US).pts - a.rescale(US).pts,
                None => probe.duration().max(0),
            };
            parts.push(Part {
                streams,
                video,
                window: Window { origin, range },
                length_us,
                jumps: clock_may_jump(&probe),
            });
        }
        let first = parts.first().ok_or(MediaError::NoVideo)?;

        let mut tracks = job.tracks.clone().unwrap_or_else(|| by_position(&parts));
        tracks.retain(|t| match t.kind {
            StreamType::Audio => job.audio != AudioTarget::Drop,
            _ => job.subtitles,
        });
        for t in &tracks {
            if t.sources.len() != parts.len()
                || !matches!(t.kind, StreamType::Audio | StreamType::Subtitle)
            {
                return Err(MediaError::Unsupported.into());
            }
            let copied = t.kind != StreamType::Audio || job.audio == AudioTarget::Copy;
            let mut model: Option<&SourceStream> = None;
            for (part, source) in parts.iter().zip(&t.sources) {
                let found = match source {
                    Some(i) => Some(
                        part.streams
                            .iter()
                            .find(|s| s.index == *i && s.kind == t.kind)
                            .ok_or(MediaError::Unsupported)?,
                    ),
                    // Copied audio has nothing to fill a gap with.
                    None if copied && t.kind == StreamType::Audio => {
                        return Err(MediaError::Unsupported.into());
                    }
                    None => None,
                };
                let Some(s) = found else { continue };
                let model = *model.get_or_insert(s);
                if copied
                    && (check_stream(job.container, s.kind, &s.params) != Compat::Ok
                        || (t.kind == StreamType::Audio && !same_audio(model, s))
                        || s.codec != model.codec)
                {
                    return Err(MediaError::Unsupported.into());
                }
            }
            if model.is_none() {
                return Err(MediaError::Unsupported.into());
            }
        }

        let hdr_part = parts.iter().find(|p| is_hdr_transfer(p.transfer()));
        let mut convert = None;
        if let Some(hdr_part) = hdr_part {
            let to = hdr_part.transfer();
            let needed = match job.video.hdr {
                HdrMode::ToneMap => true,
                HdrMode::Keep => {
                    let mixed = parts.iter().any(|p| p.transfer() != to);
                    convert = mixed.then_some(to);
                    mixed
                }
            };
            if needed && !can_tone_map() {
                return Err(TranscodeError::ToneMapUnavailable);
            }
        }
        let hdr = hdr_part.map_or([None, None], |p| video_source(p.video()).hdr);
        let extras = first
            .streams
            .iter()
            .filter(|s| matches!(s.kind, StreamType::Attachment | StreamType::AttachedPic))
            .filter(|s| job.extras.as_ref().is_none_or(|e| e.contains(&s.index)))
            .filter(|s| check_stream(job.container, s.kind, &s.params) == Compat::Ok)
            .cloned()
            .collect();
        let metadata = probe_metadata(&job.inputs[0].path)?;
        Ok(Joined {
            parts,
            tracks,
            convert,
            hdr,
            extras,
            metadata,
        })
    }

    /// The job's chapters. Empty ones, one per input, are titles: each then
    /// spans its input. Their times are needed before anything is encoded, so
    /// they come from a read of the video packets.
    fn chapters(
        &self,
        job: &TranscodeJob,
        cancel: CancelCheck,
    ) -> Result<Vec<Chapter>, MediaError> {
        let titles = job.chapters.len() == self.parts.len()
            && job
                .chapters
                .iter()
                .all(|c| c.start.rescale(US).pts == c.end.rescale(US).pts);
        if !titles {
            return Ok(job.chapters.clone());
        }
        let mut at = 0;
        let mut out = Vec::new();
        for ((part, input), chapter) in self.parts.iter().zip(&job.inputs).zip(&job.chapters) {
            let mut length = video_length(part, &input.path, cancel)?;
            if let Some(fps) = job.video.fps {
                let frame = Rational::new(fps.den, fps.num);
                length = Timestamp::new(length, US).rescale(frame).rescale(US).pts;
            }
            out.push(Chapter {
                start: Timestamp::new(at, US),
                end: Timestamp::new(at + length, US),
                title: chapter.title.clone(),
            });
            at += length;
        }
        Ok(out)
    }

    pub fn encode(
        &self,
        job: &TranscodeJob,
        pass: Pass,
        progress: &dyn Fn(f32),
        cancel: CancelCheck,
    ) -> Result<TranscodeStats, TranscodeError> {
        let writes = !matches!(pass, Pass::First(_));
        let tb = self.parts[0].video().time_base;
        let tb = if self.parts.iter().all(|p| {
            let own = p.video().time_base;
            (own.num, own.den) == (tb.num, tb.den)
        }) {
            tb
        } else {
            COMMON
        };
        let source = |part: &Part| {
            let mut source = video_source(part.video());
            source.tb = tb;
            if source.hdr.iter().all(Option::is_none) {
                source.hdr = self.hdr.clone();
            }
            source
        };
        let mut video = VideoChain::new(
            &job.video,
            job.container,
            job.threads,
            source(&self.parts[0]),
            pass,
            cancel,
        )?;
        if let Some(transfer) = self.convert {
            video.convert_to_hdr(transfer);
        }
        if self.parts.iter().any(|p| is_hdr_transfer(p.transfer())) {
            video.has_hdr_input();
        }
        let mut sink = None;
        if writes {
            sink = Some(Sink::new(job, self, self.chapters(job, cancel)?, cancel)?);
        }

        let total: i64 = self.parts.iter().map(|p| p.length_us).sum();
        let mut before = 0;
        let mut source_short = false;
        let mut reported = 0.0;
        for (n, (part, input)) in self.parts.iter().zip(&job.inputs).enumerate() {
            video.set_source(source(part));
            let start = Timestamp::new(video.end(), video.time_base());
            if let Some(sink) = sink.as_mut() {
                sink.start_part(n, start)?;
            }
            let own = part.video().time_base;
            let ctx = match part.window.range {
                Some((from, _)) => open_at(&input.path, part.video().index, own, from)?,
                None => open(&input.path)?,
            };
            let mut reader = PartReader {
                part,
                path: &input.path,
                video: &mut video,
                sink: sink.as_mut(),
                tb,
                start: start.rescale(tb).pts,
                zero: None,
                before,
                total,
                reported: &mut reported,
                progress,
                cancel,
            };
            source_short |= decode_video(
                ctx,
                part.video(),
                job.threads,
                part.window,
                n,
                &mut reader,
                cancel,
            )?;
            if reader.zero.is_none() {
                return Err(MediaError::Decode.into());
            }
            let mut out = Vec::new();
            video.end_part(&mut out)?;
            if let Some(sink) = sink.as_mut() {
                sink.video(&video, out)?;
                sink.end_part(Timestamp::new(video.end(), video.time_base()))?;
            }
            before += part.length_us;
        }

        let mut out = Vec::new();
        video.finish(&mut out)?;
        let stats = TranscodeStats {
            frames: video.frames(),
            duration_us: video.duration_us(),
            source_short,
        };
        if let Some(mut sink) = sink {
            sink.video(&video, out)?;
            sink.finish()?;
        }
        Ok(stats)
    }
}

/// How long the part's pictures last, without decoding them.
fn video_length(
    part: &Part,
    path: &std::path::Path,
    cancel: CancelCheck,
) -> Result<i64, MediaError> {
    let v = part.video();
    let mut ctx = match part.window.range {
        Some((from, _)) => open_at(path, v.index, v.time_base, from)?,
        None => open(path)?,
    };
    let rate = v.frame_rate;
    let frame = if rate.num > 0 && rate.den > 0 {
        Timestamp::new(1, Rational::new(rate.den, rate.num))
            .rescale(v.time_base)
            .pts
    } else {
        0
    };
    let (mut first, mut end) = (None::<i64>, 0);
    let mut errors = 0;
    let mut packet = ff::Packet::empty();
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
        // SAFETY: the packet is valid; only a field is read.
        let hidden = unsafe { (*packet.as_ptr()).flags & ffi::AV_PKT_FLAG_DISCARD != 0 };
        if packet.stream() != v.index || hidden {
            continue;
        }
        let Some(at) = packet.pts().or(packet.dts()) else {
            continue;
        };
        let (from, to) = part.window.range.unwrap_or((i64::MIN, i64::MAX));
        if at >= from && at < to {
            let length = if packet.duration() > 0 {
                packet.duration()
            } else {
                frame
            };
            first = Some(first.map_or(at, |f| f.min(at)));
            end = end.max(at + length);
        }
        if packet.dts().is_some_and(|d| d >= to) {
            break;
        }
    }
    let first = first.ok_or(MediaError::NoVideo)?;
    Ok(Timestamp::new(end - first, v.time_base).rescale(US).pts)
}

struct PartReader<'r, 'j> {
    part: &'r Part,
    path: &'r std::path::Path,
    video: &'r mut VideoChain<'j>,
    sink: Option<&'r mut Sink<'j>>,
    /// The graph's input time base.
    tb: Rational,
    /// The part's start on the output, in `tb`.
    start: i64,
    /// The first picture, on the source's clock.
    zero: Option<i64>,
    before: i64,
    total: i64,
    reported: &'r mut f32,
    progress: &'r dyn Fn(f32),
    cancel: CancelCheck<'r>,
}

impl Reader for PartReader<'_, '_> {
    fn other(&mut self, packet: ff::Packet) -> Result<(), TranscodeError> {
        if let Some(sink) = self.sink.as_mut() {
            sink.hold(self.part, packet);
        }
        Ok(())
    }

    fn frame(
        &mut self,
        mut frame: ff::frame::Video,
        at: i64,
        duration: i64,
    ) -> Result<(), TranscodeError> {
        let own = self.part.video().time_base;
        let zero = match self.zero {
            Some(z) => z,
            None => {
                self.zero = Some(at);
                if let Some(sink) = self.sink.as_mut() {
                    sink.set_zero(self.part, self.path, Timestamp::new(at, own), self.cancel)?;
                }
                at
            }
        };
        let on_common = |t: i64| Timestamp::new(t, own).rescale(self.tb).pts;
        let since = on_common(at - zero);
        frame.set_pts(Some(self.start + since));
        let mut out = Vec::new();
        self.video
            .push(frame, on_common(duration).max(1), &mut out)?;
        if let Some(sink) = self.sink.as_mut() {
            sink.video(self.video, out)?;
            sink.release(self.part, Timestamp::new(at - zero, own).rescale(US).pts)?;
        }
        if self.total > 0 {
            let in_part = Timestamp::new(at - zero, own).rescale(US).pts;
            let done = self.before + in_part.clamp(0, self.part.length_us);
            let done = (done as f64 / self.total as f64).min(0.999) as f32;
            if done >= *self.reported + 0.001 {
                *self.reported = done;
                (self.progress)(done);
            }
        }
        Ok(())
    }

    fn done(&self) -> bool {
        // Audio past the range is cut anyway; the read stops 5 s later.
        false
    }
}

enum Sound<'j> {
    Copy {
        /// 1 / sample rate.
        samples: Rational,
        frame: i64,
        /// End of the audio written so far, in samples.
        cursor: Option<i64>,
        /// What moves the current input's audio onto the cursor.
        offset: Option<i64>,
    },
    Encode(Box<AudioChain<'j>>),
    Subtitle {
        tb: Rational,
    },
}

struct Track<'j> {
    job: &'j JoinTrack,
    sound: Sound<'j>,
    /// Packets the video has not passed yet.
    held: VecDeque<ff::Packet>,
}

struct Sink<'j> {
    job: &'j TranscodeJob,
    joined: &'j Joined,
    chapters: Vec<Chapter>,
    tracks: Vec<Track<'j>>,
    /// Created with the first encoded picture; nothing is written before.
    muxer: Option<Muxer>,
    part: usize,
    /// The part's start on the output.
    start: Timestamp,
    /// The part's first picture on the source's clock.
    zero: Option<Timestamp>,
}

impl<'j> Sink<'j> {
    fn new(
        job: &'j TranscodeJob,
        joined: &'j Joined,
        chapters: Vec<Chapter>,
        cancel: CancelCheck<'j>,
    ) -> Result<Sink<'j>, TranscodeError> {
        let mut tracks = Vec::with_capacity(joined.tracks.len());
        for t in &joined.tracks {
            let first = first_source(joined, t);
            let sound = match (t.kind, &job.audio) {
                (
                    StreamType::Audio,
                    &AudioTarget::Encode {
                        codec,
                        kbps,
                        channels,
                        sample_rate,
                    },
                ) => {
                    let chain = AudioChain::new(
                        first.params.clone(),
                        first.time_base,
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
                    Sound::Encode(Box::new(chain))
                }
                (StreamType::Audio, _) => {
                    // SAFETY: `params` owns the struct.
                    let frame = unsafe { (*first.params.as_ptr()).frame_size };
                    Sound::Copy {
                        samples: Rational::new(1, first.sample_rate.max(1) as i32),
                        frame: i64::from(frame.max(0)),
                        cursor: None,
                        offset: None,
                    }
                }
                _ => Sound::Subtitle {
                    tb: first.time_base,
                },
            };
            tracks.push(Track {
                job: t,
                sound,
                held: VecDeque::new(),
            });
        }
        Ok(Sink {
            job,
            joined,
            chapters,
            tracks,
            muxer: None,
            part: 0,
            start: Timestamp::new(0, US),
            zero: None,
        })
    }

    fn create(&mut self, video: &VideoChain) -> Result<(), TranscodeError> {
        let params = video.parameters()?;
        let container = self.job.container;
        if check_stream(container, StreamType::Video, &params) != Compat::Ok {
            return Err(MediaError::Unsupported.into());
        }
        let v = self.joined.parts[0].video();
        let spec = |key, s: &SourceStream, params, src_tb| OutputStreamSpec {
            source_index: key,
            kind: s.kind,
            params,
            src_tb,
            metadata: tags(&s.metadata),
            attached_pic: s.attached_pic.clone(),
            disposition: s.disposition,
        };
        let mut specs = vec![spec(0, v, params, video.time_base())];
        for (n, t) in self.tracks.iter().enumerate() {
            let first = first_source(self.joined, t.job);
            specs.push(match &t.sound {
                Sound::Encode(chain) => spec(n + 1, first, chain.parameters()?, chain.time_base()),
                _ => spec(n + 1, first, first.params.clone(), first.time_base),
            });
            let tagged = t
                .job
                .tags_from
                .and_then(|p| Some(self.joined.parts.get(p)?.stream((*t.job.sources.get(p)?)?)));
            if let Some((spec, s)) = specs.last_mut().zip(tagged) {
                spec.metadata = tags(&s.metadata);
                spec.disposition = s.disposition;
            }
        }
        for (n, s) in self.joined.extras.iter().enumerate() {
            specs.push(spec(
                self.tracks.len() + 1 + n,
                s,
                s.params.clone(),
                s.time_base,
            ));
        }
        self.muxer = Some(Muxer::create_with_metadata(
            &self.job.output,
            container,
            &specs,
            &self.chapters,
            &self.joined.metadata,
        )?);
        Ok(())
    }

    fn video(
        &mut self,
        video: &VideoChain,
        packets: Vec<ff::Packet>,
    ) -> Result<(), TranscodeError> {
        if self.muxer.is_none() && video.is_open() {
            self.create(video)?;
        }
        if let Some(muxer) = self.muxer.as_mut() {
            for p in packets {
                muxer.write(0, p, video.time_base())?;
            }
        }
        Ok(())
    }

    fn start_part(&mut self, part: usize, start: Timestamp) -> Result<(), TranscodeError> {
        self.part = part;
        self.start = start;
        self.zero = None;
        for t in &mut self.tracks {
            t.held.clear();
            if let Sound::Copy { offset, .. } = &mut t.sound {
                *offset = None;
            }
        }
        Ok(())
    }

    /// The part's first picture is known: its audio can be placed.
    fn set_zero(
        &mut self,
        part: &Part,
        path: &std::path::Path,
        zero: Timestamp,
        cancel: CancelCheck,
    ) -> Result<(), TranscodeError> {
        self.zero = Some(zero);
        for t in &mut self.tracks {
            let source = t.job.sources[self.part].map(|i| part.stream(i));
            match &mut t.sound {
                Sound::Encode(chain) => {
                    let base = self.start.rescale(chain.time_base()).pts;
                    let source = source
                        .map(|s| (s.params.clone(), s.time_base, zero.rescale(s.time_base).pts));
                    chain.start_part(base, source)?;
                    chain.refuse_jumps(part.jumps.then_some(self.part));
                }
                // A range's cues are read on their own.
                Sound::Subtitle { .. } => {
                    if let (Some((_, end)), Some(s)) = (part.window.range, source) {
                        let end = Timestamp::new(end, part.video().time_base);
                        let placed = range_subtitles(
                            path,
                            part.video(),
                            std::slice::from_ref(s),
                            zero,
                            end,
                            cancel,
                        )?;
                        t.held = placed
                            .into_iter()
                            .map(|(_, _, mut p)| {
                                // Back on the source's clock, like the rest.
                                let shift = zero.rescale(s.time_base).pts;
                                p.set_pts(p.pts().map(|v| v + shift));
                                p.set_dts(p.dts().map(|v| v + shift));
                                p
                            })
                            .collect();
                    }
                }
                Sound::Copy { .. } => {}
            }
        }
        Ok(())
    }

    fn hold(&mut self, part: &Part, packet: ff::Packet) {
        let i = packet.stream();
        for t in &mut self.tracks {
            let ranged_cue = t.job.kind == StreamType::Subtitle && part.window.range.is_some();
            if t.job.sources[self.part] == Some(i) && !ranged_cue {
                t.held.push_back(packet.clone());
            }
        }
    }

    /// Writes what ends before `video_us`, counted from the part's start, and
    /// keeps silent tracks up with the picture.
    fn release(&mut self, part: &Part, video_us: i64) -> Result<(), TranscodeError> {
        // With a set frame rate the encoder opens a few frames in.
        let (Some(zero), true) = (self.zero, self.muxer.is_some()) else {
            return Ok(());
        };
        for n in 0..self.tracks.len() {
            let Some(index) = self.tracks[n].job.sources[self.part] else {
                let start = self.start.rescale(US).pts;
                if let Sound::Encode(chain) = &mut self.tracks[n].sound {
                    let until = Timestamp::new(start + video_us, US).rescale(chain.time_base());
                    let mut out = Vec::new();
                    chain.silence_to(until.pts, &mut out)?;
                    self.write_audio(n, out)?;
                }
                continue;
            };
            let tb = part.stream(index).time_base;
            let limit = zero.rescale(US).pts + video_us;
            while let Some(p) = self.tracks[n].held.front() {
                let end = p.pts().or(p.dts()).map(|t| t + p.duration());
                if end.is_some_and(|e| Timestamp::new(e, tb).rescale(US).pts > limit) {
                    break;
                }
                let p = self.tracks[n].held.pop_front().expect("just seen");
                self.put(n, p, tb, None)?;
            }
        }
        Ok(())
    }

    fn end_part(&mut self, end: Timestamp) -> Result<(), TranscodeError> {
        let part = &self.joined.parts[self.part];
        for n in 0..self.tracks.len() {
            let source = self.tracks[n].job.sources[self.part];
            if let Sound::Encode(chain) = &mut self.tracks[n].sound {
                chain.set_end(end.rescale(chain.time_base()).pts);
            }
            if let Some(index) = source {
                let tb = part.stream(index).time_base;
                for p in std::mem::take(&mut self.tracks[n].held) {
                    self.put(n, p, tb, Some(end))?;
                }
            }
            if let Sound::Encode(chain) = &mut self.tracks[n].sound {
                let mut out = Vec::new();
                let until = end.rescale(chain.time_base()).pts;
                chain.end_part(source.is_some(), until, &mut out)?;
                self.write_audio(n, out)?;
            }
        }
        Ok(())
    }

    fn write_audio(&mut self, n: usize, packets: Vec<ff::Packet>) -> Result<(), MediaError> {
        let Sound::Encode(chain) = &self.tracks[n].sound else {
            return Ok(());
        };
        let tb = chain.time_base();
        let muxer = self.muxer.as_mut().ok_or(MediaError::Mux)?;
        for p in packets {
            muxer.write(n + 1, p, tb)?;
        }
        Ok(())
    }

    /// One source packet of the current part, on a time base of `tb`.
    fn put(
        &mut self,
        n: usize,
        mut p: ff::Packet,
        tb: Rational,
        end: Option<Timestamp>,
    ) -> Result<(), TranscodeError> {
        let zero = self.zero.ok_or(MediaError::Decode)?;
        let start = self.start;
        let first = self.part == 0;
        let ranged = self.joined.parts[self.part].window.range.is_some();
        match &mut self.tracks[n].sound {
            Sound::Encode(chain) => {
                let mut out = Vec::new();
                chain.push(Some(&p), &mut out)?;
                self.write_audio(n, out)?;
            }
            Sound::Copy {
                samples,
                frame,
                cursor,
                offset,
            } => {
                let Some(time) = p.pts().or(p.dts()) else {
                    return Ok(());
                };
                let on = |v: i64| Timestamp::new(v, tb).rescale(*samples).pts;
                let t = on(time - zero.rescale(tb).pts) + start.rescale(*samples).pts;
                let d = match on(p.duration()) {
                    // Millisecond containers round; the codec's frame size counts.
                    d if *frame > 0 && d < *frame * 3 / 2 => *frame,
                    d if d > 0 => d,
                    _ => 1024,
                };
                let middle = t + d / 2;
                // The first input's priming is kept; a cut or a join starts clean.
                if offset.is_none() && (ranged || !first) {
                    let floor = cursor.unwrap_or(start.rescale(*samples).pts);
                    if middle < floor {
                        return Ok(());
                    }
                }
                let moved = offset.unwrap_or_else(|| {
                    cursor
                        .filter(|c| (t - *c).abs() <= d / 2)
                        .map_or(0, |c| c - t)
                });
                if end.is_some_and(|e| middle + moved >= e.rescale(*samples).pts) {
                    return Ok(());
                }
                *offset = Some(moved);
                *cursor = Some(t + moved + d);
                if !first {
                    // Priming and trim marks would cut samples out of the middle.
                    // SAFETY: the packet is owned.
                    unsafe { ffi::av_packet_free_side_data(p.as_mut_ptr()) };
                }
                p.set_pts(Some(t + moved));
                p.set_dts(Some(t + moved));
                p.set_duration(d);
                let samples = *samples;
                let muxer = self.muxer.as_mut().ok_or(MediaError::Mux)?;
                muxer.write(n + 1, p, samples)?;
            }
            Sound::Subtitle { tb: out } => {
                let out = *out;
                let Some(mut p) = place_subtitle(p, tb, zero, None) else {
                    return Ok(());
                };
                p.rescale_ts(
                    ff::Rational::new(tb.num, tb.den),
                    ff::Rational::new(out.num, out.den),
                );
                let at = p.pts().unwrap_or(0) + start.rescale(out).pts;
                if let Some(end) = end.map(|e| e.rescale(out).pts) {
                    if at >= end {
                        return Ok(());
                    }
                    p.set_duration(p.duration().min(end - at));
                }
                p.set_pts(Some(at));
                p.set_dts(Some(at));
                let muxer = self.muxer.as_mut().ok_or(MediaError::Mux)?;
                muxer.write(n + 1, p, out)?;
            }
        }
        Ok(())
    }

    fn finish(mut self) -> Result<(), TranscodeError> {
        for n in 0..self.tracks.len() {
            if let Sound::Encode(chain) = &mut self.tracks[n].sound {
                let mut out = Vec::new();
                chain.finish(&mut out)?;
                self.write_audio(n, out)?;
            }
        }
        self.muxer.take().ok_or(MediaError::NoVideo)?.finish()?;
        Ok(())
    }
}

fn first_source<'a>(joined: &'a Joined, track: &JoinTrack) -> &'a SourceStream {
    joined
        .parts
        .iter()
        .zip(&track.sources)
        .find_map(|(p, s)| s.map(|i| p.stream(i)))
        .expect("checked by probe")
}
