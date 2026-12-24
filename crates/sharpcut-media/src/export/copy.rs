//! Stream copy of one part into a muxer, rebased onto the output timeline and
//! appended after earlier parts. `Timestamp`s are segment time (raw minus the
//! source's origin).
//!
//! An H.264 part that follows another and starts on a non-IDR keyframe (open
//! GOP) decodes out of order at the join: libavcodec carries the picture order
//! count over. Copying cannot fix that.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};

use ffmpeg_next as ff;

use super::cutplan::{AudioCut, VideoCut};
use super::index::{PacketIndex, PacketMeta, StreamIndex, seek_targets};
use super::mux::Muxer;
use super::{CancelCheck, StreamType};
use crate::error::MediaError;
use crate::keyframes::MAX_CONSECUTIVE_ERRORS;
use crate::probe::{Input, open, read_packet};
use crate::time::{Rational, Timestamp};

const US: Rational = Rational::new(1, 1_000_000);

pub struct SourceReader {
    path: PathBuf,
    ctx: Input,
    streams: Vec<usize>,
    origin: Timestamp,
}

impl SourceReader {
    pub fn open(path: &Path, streams: &[usize]) -> Result<SourceReader, MediaError> {
        crate::probe::init();
        let ctx = open(path)?;
        if streams.iter().any(|&s| ctx.stream(s).is_none()) {
            return Err(MediaError::Unsupported);
        }
        // SAFETY: the context is open; only a field is read.
        let start = unsafe { (*ctx.as_ptr()).start_time };
        let start = if start == ff::ffi::AV_NOPTS_VALUE {
            0
        } else {
            start
        };
        Ok(SourceReader {
            path: path.to_path_buf(),
            ctx,
            streams: streams.to_vec(),
            origin: Timestamp::new(start, US),
        })
    }

    /// Seeks backward to `target` (video ticks), or reopens at the start.
    fn rewind(&mut self, video: usize, target: Option<i64>) -> Result<bool, MediaError> {
        let Some(ts) = target else {
            self.ctx = open(&self.path)?;
            return Ok(true);
        };
        self.ctx.seen.forget();
        // SAFETY: the context is open and the stream index was checked.
        let r = unsafe {
            ff::ffi::av_seek_frame(
                self.ctx.as_mut_ptr(),
                video as i32,
                ts,
                ff::ffi::AVSEEK_FLAG_BACKWARD,
            )
        };
        Ok(r >= 0)
    }

    /// Reads on until the file is known to reach `to` (raw, in microseconds) or ends. False when
    /// it cannot be read that far.
    fn look_ahead(&mut self, to: i64, cancel: CancelCheck) -> Result<bool, MediaError> {
        let mut errors = 0;
        let mut packet = ff::Packet::empty();
        while self.ctx.seen.wants_more(to) {
            if cancel() {
                return Err(MediaError::Cancelled);
            }
            match read_packet(&mut packet, &mut self.ctx) {
                Ok(()) => errors = 0,
                Err(ff::Error::Eof) => {}
                Err(ff::Error::InvalidData) if errors < MAX_CONSECUTIVE_ERRORS => errors += 1,
                Err(_) => return Ok(false),
            }
        }
        Ok(true)
    }

    /// Next packet of a selected stream.
    fn read(&mut self, cancel: CancelCheck) -> Result<Option<ff::Packet>, MediaError> {
        let mut errors = 0u32;
        let mut packet = ff::Packet::empty();
        loop {
            if cancel() {
                return Err(MediaError::Cancelled);
            }
            match read_packet(&mut packet, &mut self.ctx) {
                Ok(()) if self.streams.contains(&packet.stream()) => return Ok(Some(packet)),
                Ok(()) => errors = 0,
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
}

/// Exact seconds as `n / d`, `d > 0`, so that joins never accumulate rounding.
#[derive(Clone, Copy)]
struct Secs {
    n: i128,
    d: i128,
}

impl Default for Secs {
    fn default() -> Secs {
        Secs { n: 0, d: 1 }
    }
}

impl Secs {
    fn new(n: i128, d: i128) -> Secs {
        if d == 0 {
            return Secs::default();
        }
        let (mut a, mut b) = (n.unsigned_abs(), d.unsigned_abs());
        while b != 0 {
            (a, b) = (b, a % b);
        }
        let g = a.max(1) as i128 * d.signum();
        Secs { n: n / g, d: d / g }
    }

    fn of(pts: i64, tb: Rational) -> Secs {
        Secs::new(pts as i128 * tb.num as i128, tb.den as i128)
    }

    fn add(self, o: Secs) -> Secs {
        Secs::new(self.n * o.d + o.n * self.d, self.d * o.d)
    }

    fn sub(self, o: Secs) -> Secs {
        self.add(Secs { n: -o.n, d: o.d })
    }

    fn lt(self, o: Secs) -> bool {
        self.n * o.d < o.n * self.d
    }

    /// Nearest tick of `tb`, ties away from zero.
    fn ticks(self, tb: Rational) -> i64 {
        let n = self.n * tb.den as i128;
        let d = self.d * tb.num as i128;
        if d == 0 {
            return 0;
        }
        let (n, d) = if d < 0 { (-n, -d) } else { (n, d) };
        let q = (n.abs() * 2 + d) / (d * 2);
        (if n < 0 { -q } else { q }) as i64
    }
}

#[derive(Clone, Copy)]
struct AudioTail {
    dts: Secs,
    end: Secs,
}

/// Where the next part goes on the output timeline.
#[derive(Default)]
pub struct StreamClock {
    position: Secs,
    audio: HashMap<usize, AudioTail>,
}

impl StreamClock {
    /// Output time at which the next part starts, in microseconds.
    pub fn position(&self) -> Timestamp {
        Timestamp::new(self.position.ticks(US), US)
    }
}

pub struct PartCopy<'a> {
    pub video_stream: usize,
    pub video: &'a VideoCut,
    pub audio: Vec<(usize, AudioCut)>,
    /// Subtitle and data streams: packets overlapping `[start, end)`.
    pub passthrough: Vec<usize>,
    pub index: &'a PacketIndex,
    pub start: Timestamp,
    pub end: Timestamp,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PartStats {
    pub bytes: u64,
    pub video_packets: u32,
    /// Per audio stream: first kept packet minus the part's start.
    pub audio_offset_us: Vec<(usize, i64)>,
    /// The source is damaged or cut off within the part.
    pub source_short: bool,
}

/// A run of consecutive packets of a video or audio stream, found by identity.
struct Run<'a> {
    index: &'a StreamIndex,
    first: usize,
    next: usize,
    end: usize,
    started: bool,
}

/// Position of a packet between two indexed windows.
const UNINDEXED: usize = usize::MAX;

enum Found {
    Take(usize),
    Skip,
    /// The reader is already past the run's first packet.
    Late,
}

impl Run<'_> {
    fn accept(&mut self, p: &ff::Packet) -> Found {
        if self.next >= self.end {
            return Found::Skip;
        }
        if !self.started {
            let first = &self.index.packets[self.next];
            let same = p.pts() == first.pts
                && p.size() == first.size as usize
                && (first.pts.is_some() || p.dts() == first.dts);
            if !same {
                let at = p.dts().or(p.pts());
                return match at.zip(first.dts.or(first.pts)) {
                    Some((a, b)) if a > b => Found::Late,
                    _ => Found::Skip,
                };
            }
            self.started = true;
        } else if self.index.gaps.contains(&self.next) {
            let resume = self.index.packets[self.next].time();
            let at = p.pts().or(p.dts());
            let video = self.index.kind == StreamType::Video;
            if (video && !p.is_key()) || at.zip(resume).is_none_or(|(a, b)| a < b) {
                return Found::Take(UNINDEXED);
            }
        }
        let pos = self.next;
        self.next += 1;
        Found::Take(pos)
    }
}

struct Writer<'a, 'm> {
    part: &'a PartCopy<'a>,
    out: &'m mut Muxer,
    clock: &'m mut StreamClock,
    on_bytes: &'m mut dyn FnMut(u64),
    /// Added to source time to get output time.
    shift: Secs,
    /// Raw source time of the part's first and past-the-last shown instant.
    window: (Secs, Secs),
    display_end: Secs,
    /// Reference-only video frames at or past the end, in display order.
    tail: Vec<usize>,
    joined: HashMap<usize, bool>,
    stats: PartStats,
}

impl Writer<'_, '_> {
    fn write(
        &mut self,
        mut p: ff::Packet,
        tb: Rational,
        stream: usize,
        pts: Option<i64>,
        dts: Option<i64>,
    ) -> Result<(), MediaError> {
        let shift = self.shift.ticks(tb);
        p.set_pts(pts.map(|t| t.saturating_add(shift)));
        p.set_dts(dts.map(|t| t.saturating_add(shift)));
        let size = p.size() as u64;
        self.out.write(stream, p, tb)?;
        self.stats.bytes += size;
        (self.on_bytes)(size);
        Ok(())
    }

    fn video(&mut self, p: ff::Packet, v: &StreamIndex, pos: usize) -> Result<(), MediaError> {
        if self.part.video.drop.contains(&pos) {
            return Ok(());
        }
        let tb = v.time_base;
        let (mut pts, mut dts) = (p.pts(), p.dts());
        // Matroska gives no dts for the first reordered frames of a file; after
        // another part the muxer's own guess goes backwards and it fails.
        if dts.is_none() && pos < v.packets.len() {
            dts = v.packets[pos..]
                .iter()
                .enumerate()
                .find_map(|(n, m)| Some(m.dts? - n as i64 * v.packets[pos].duration.max(1)))
                .map(|d| pts.map_or(d, |t| d.min(t)));
        }
        let mut p = p;
        // A frame needed only as a reference would land on the next part's first
        // frame, so it is squeezed into the last milliseconds before the end.
        if let Some(rank) = self.tail.iter().position(|&i| i == pos) {
            let ms = (tb.den as u64).div_ceil(1000 * tb.num as u64).max(1) as i64;
            let back = (self.tail.len() - rank) as i64 * ms;
            // `end` may fall inside the last shown frame.
            pts = Some(self.display_end.ticks(tb) - back);
            p.set_duration(ms);
        }
        self.stats.video_packets += 1;
        self.write(p, tb, v.stream, pts, dts)
    }

    fn audio(&mut self, p: ff::Packet, a: &StreamIndex) -> Result<(), MediaError> {
        let tb = a.time_base;
        let (pts, dts) = (p.pts(), p.dts());
        let Some(time) = pts.or(dts) else {
            return self.write(p, tb, a.stream, pts, dts);
        };
        let start = Secs::of(time, tb).add(self.shift);
        let decode = Secs::of(dts.unwrap_or(time), tb).add(self.shift);
        if let Some(last) = self.clock.audio.get(&a.stream) {
            let joining = !self.joined.contains_key(&a.stream);
            // 1 ms of slack for containers with millisecond timestamps.
            let overlaps = joining && start.add(Secs::new(1, 1000)).lt(last.end);
            if overlaps || !last.dts.lt(decode) {
                return Ok(());
            }
        }
        self.joined.insert(a.stream, true);
        let end = start.add(Secs::of(p.duration(), tb));
        self.clock
            .audio
            .insert(a.stream, AudioTail { dts: decode, end });
        if !self.stats.audio_offset_us.iter().any(|o| o.0 == a.stream) {
            let offset = start.sub(self.clock.position).ticks(US);
            self.stats.audio_offset_us.push((a.stream, offset));
        }
        self.write(p, tb, a.stream, pts, dts)
    }

    /// Cues are clipped to the part, so they cannot spill into its neighbours.
    fn passthrough(&mut self, mut p: ff::Packet, s: &StreamIndex) -> Result<(), MediaError> {
        let tb = s.time_base;
        let (mut pts, mut dts) = (p.pts(), p.dts());
        let Some(time) = pts.or(dts) else {
            return Ok(());
        };
        let (from, to) = (self.window.0.ticks(tb), self.window.1.ticks(tb));
        let dur = p.duration();
        let head = (from - time).max(0);
        if head > 0 {
            pts = Some(from);
            dts = Some(from);
        }
        if dur > 0 {
            p.set_duration((time + dur).min(to) - (time + head));
        }
        self.write(p, tb, s.stream, pts, dts)
    }
}

fn overlaps(p: &PacketMeta, tb: Rational, (from, to): (Secs, Secs)) -> bool {
    p.time().is_some_and(|t| {
        let end = t.saturating_add(p.duration.max(1));
        Secs::of(t, tb).lt(to) && from.lt(Secs::of(end, tb))
    })
}

pub fn copy_part(
    src: &mut SourceReader,
    part: &PartCopy,
    out: &mut Muxer,
    clock: &mut StreamClock,
    cancel: CancelCheck,
    on_bytes: &mut dyn FnMut(u64),
) -> Result<PartStats, MediaError> {
    let cut = part.video;
    let stream = |i: usize| {
        part.index
            .streams
            .iter()
            .find(|s| s.stream == i && src.streams.contains(&i))
            .ok_or(MediaError::Unsupported)
    };
    let v = stream(part.video_stream)?;
    if cut.first_pos >= cut.end_pos || cut.end_pos > v.packets.len() {
        return Err(MediaError::Unsupported);
    }
    let tb = v.time_base;
    // The same per-stream rounding of the origin as the cut planner.
    let origin = Secs::of(src.origin.rescale(tb).pts, tb);
    let raw = |t: Timestamp| Secs::of(t.pts, t.tb).add(origin);
    let from = raw(cut.actual_start);
    let display_end = raw(cut.display_end);
    let end = if raw(part.end).lt(display_end) {
        raw(part.end)
    } else {
        display_end
    };

    let mut runs = vec![Run {
        index: v,
        first: cut.first_pos,
        next: cut.first_pos,
        end: cut.end_pos,
        started: false,
    }];
    for (i, a) in &part.audio {
        let index = stream(*i)?;
        if a.first_pos < a.end_pos && a.end_pos <= index.packets.len() {
            runs.push(Run {
                index,
                first: a.first_pos,
                next: a.first_pos,
                end: a.end_pos,
                started: false,
            });
        }
    }
    let mut cues = Vec::new();
    for &i in &part.passthrough {
        cues.push(stream(i)?);
    }
    // Cues are not all indexed: read until the interleaving is past the end.
    let cues_until = end.add(Secs::new(1, 1));
    let mut cues_done = cues.is_empty();

    let mut tail: Vec<(i64, usize)> = (cut.first_pos..cut.end_pos)
        .filter(|i| !cut.drop.contains(i))
        .filter_map(|i| v.packets[i].time().map(|t| (t, i)))
        .filter(|&(t, _)| !Secs::of(t, tb).lt(display_end))
        .collect();
    tail.sort_unstable();

    // Seek targets: keyframes ever further before the earliest wanted packet.
    let earliest = runs
        .iter()
        .map(|r| (r.index, r.next))
        .filter_map(|(s, i)| s.packets[i].time().map(|t| Secs::of(t, s.time_base)))
        .chain(cues.iter().filter_map(|s| {
            s.packets
                .iter()
                .find(|p| overlaps(p, s.time_base, (from, end)))
                .and_then(|p| p.time())
                .map(|t| Secs::of(t, s.time_base))
        }))
        .fold(from, |a, b| if b.lt(a) { b } else { a })
        .ticks(tb);
    let targets = seek_targets(earliest, tb);

    // Read ahead until every run has started, so that a seek that landed too
    // late can be retried before anything is written.
    let mut pending = VecDeque::new();
    let mut located = false;
    for target in targets {
        pending.clear();
        for r in &mut runs {
            (r.next, r.started) = (r.first, false);
        }
        if !src.rewind(v.stream, target)? {
            continue;
        }
        let mut late = false;
        while !late && runs.iter().any(|r| !r.started) {
            let Some(p) = src.read(cancel)? else {
                break;
            };
            match runs.iter_mut().find(|r| r.index.stream == p.stream()) {
                Some(r) => match r.accept(&p) {
                    Found::Take(pos) => pending.push_back((p, Some(pos))),
                    Found::Skip => {}
                    // The last attempt reads from the start: a timestamp reset is not a late seek.
                    Found::Late => late = target.is_some(),
                },
                None => pending.push_back((p, None)),
            }
        }
        if !late && runs.iter().all(|r| r.started) {
            located = true;
            break;
        }
    }
    if !located {
        return Err(MediaError::Seek);
    }

    let mut w = Writer {
        part,
        out,
        clock,
        on_bytes,
        shift: Secs::default(),
        window: (from, end),
        display_end,
        tail: tail.into_iter().map(|t| t.1).collect(),
        joined: HashMap::new(),
        stats: PartStats::default(),
    };
    w.shift = w.clock.position.sub(from);
    loop {
        if cancel() {
            return Err(MediaError::Cancelled);
        }
        let done = pending.is_empty() && runs.iter().all(|r| r.next >= r.end) && cues_done;
        if done {
            break;
        }
        let (p, pos) = match pending.pop_front() {
            Some(x) => x,
            None => {
                let Some(p) = src.read(cancel)? else {
                    break;
                };
                match runs.iter_mut().find(|r| r.index.stream == p.stream()) {
                    Some(r) => match r.accept(&p) {
                        Found::Take(pos) => (p, Some(pos)),
                        _ => continue,
                    },
                    None => (p, None),
                }
            }
        };
        let i = p.stream();
        if !cues_done {
            let at = p.dts().or(p.pts());
            let tb = part.index.streams.iter().find(|s| s.stream == i);
            cues_done = at
                .zip(tb)
                .is_some_and(|(t, s)| !Secs::of(t, s.time_base).lt(cues_until));
        }
        if let Some(pos) = pos {
            if i == v.stream {
                w.video(p, v, pos)?;
            } else if let Some(r) = runs.iter().find(|r| r.index.stream == i) {
                w.audio(p, r.index)?;
            }
        } else if let Some(s) = cues.iter().find(|s| s.stream == i)
            && p.pts().or(p.dts()).is_some_and(|t| {
                let meta = PacketMeta {
                    pts: Some(t),
                    dts: None,
                    duration: p.duration(),
                    size: 0,
                    key: false,
                    discard: false,
                    non_idr: false,
                    block: None,
                };
                overlaps(&meta, s.time_base, w.window)
            })
        {
            w.passthrough(p, s)?;
        }
    }
    // A source that ends early or reads short must not pass for the whole part.
    if runs.iter().any(|r| r.next < r.end) {
        return Err(MediaError::Truncated { partial: true });
    }
    w.clock.position = w.clock.position.add(display_end.sub(from));
    let asked = (from.ticks(US), raw(part.end).ticks(US));
    let mut stats = w.stats;
    stats.source_short = !src.look_ahead(asked.1, cancel)? || src.ctx.short(Some(asked));
    Ok(stats)
}
