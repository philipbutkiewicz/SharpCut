use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Instant;

use sharpcut_media::adec::{AudioChunk, AudioDecoder, AudioFormat};
use sharpcut_media::{Demuxer, Packet, StreamKind, Timestamp};
use sharpcut_previews::{Peak, Waveform};

use super::{Ctx, MICROS, NAP, Opened, SAVE_EVERY, Wave, lock, open_file, order, read, save_as};
use crate::priority;

const PEAKS_PER_SECOND: i64 = 100;
/// Longer files get coarser peaks so the cache stays bounded.
const MAX_BINS: i64 = 1_000_000;
const BLOCK_SECONDS: i64 = 10;
const MAX_BLOCKS: usize = 512;
/// Seek this far before a block: containers store audio away from its video.
const PRE_ROLL_US: i64 = 1_000_000;

pub(super) fn run(ctx: &Ctx) {
    for i in 0..ctx.files.len() {
        if !ctx.yield_to_user(false) {
            return;
        }
        let Some(opened) = open_file(ctx, &ctx.files[i]) else {
            continue;
        };
        if opened.seekable
            && let Some(mut pass) = Pass::new(ctx, i, &opened)
        {
            by_blocks(ctx, &mut pass);
            pass.save(ctx);
        }
    }
    ctx.evict();
}

/// Peaks of one file being filled in.
pub(super) struct Pass {
    file: usize,
    start_us: i64,
    duration_us: i64,
    key: String,
    cache_name: String,
    /// The selected track, or the file's default where it lacks that one.
    pub(super) track: usize,
    /// Index-based layout, where reading only the audio touches little of the file.
    sparse: bool,
    decoder: AudioDecoder,
    saved: Instant,
    dirty: bool,
}

fn decoder_for(demuxer: &Demuxer, track: usize) -> Option<AudioDecoder> {
    decoders_for(demuxer, track)?()
}

/// Makes fresh decoders for the track.
fn decoders_for(
    demuxer: &Demuxer,
    track: usize,
) -> Option<impl Fn() -> Option<AudioDecoder> + use<>> {
    let info = demuxer.info().audio_tracks.get(track)?;
    let format = AudioFormat {
        sample_rate: info.sample_rate,
        channels: info.channels,
    };
    let params = demuxer.audio_track_parameters(track)?.1;
    let time_base = demuxer.audio_time_base()?;
    Some(move || AudioDecoder::new(params.clone(), time_base, format).ok())
}

fn selected(demuxer: &Demuxer, track: Option<usize>) -> Option<usize> {
    let tracks = &demuxer.info().audio_tracks;
    track
        .filter(|&t| t < tracks.len())
        .or_else(|| tracks.iter().position(|t| t.default))
        .or((!tracks.is_empty()).then_some(0))
}

impl Pass {
    /// `None` when there is nothing to do: no audio, or the peaks are complete.
    pub(super) fn new(ctx: &Ctx, file: usize, opened: &Opened) -> Option<Pass> {
        let data = &ctx.files[file];
        let demuxer = Demuxer::open(&data.path, ctx.track).ok()?;
        let Some(track) = selected(&demuxer, ctx.track) else {
            lock(&data.wave).finished = true;
            return None;
        };
        let rate = demuxer.info().audio_tracks[track].sample_rate;
        let decoder = decoder_for(&demuxer, track)?;
        let sparse = demuxer.info().container.starts_with("mov");
        let seconds = (opened.duration_us / 1_000_000).max(1);
        let pps = (MAX_BINS / seconds).clamp(1, PEAKS_PER_SECOND);
        let bins = (opened.duration_us * pps).div_euclid(1_000_000).max(1) as usize;
        // Sound without a layout was saved as silence once: that must not be reused.
        let unstated = if demuxer.states_channel_layout(track) {
            ""
        } else {
            "u"
        };
        let cache_name = format!("{}-a{track}{unstated}.scwave", opened.key);
        let path = ctx.cache.root().join(&cache_name);
        {
            let mut wave = lock(&data.wave);
            // A newer job may already own the peaks.
            if ctx.cancel.is_cancelled() {
                return None;
            }
            if wave.track != Some(track) || wave.peaks.as_ref().is_none_or(|p| p.len() != bins) {
                let saved = Waveform::read(&path)
                    .ok()
                    .filter(|w| w.len() == bins && w.peaks_per_second() == pps as u32);
                if saved.is_some() {
                    ctx.cache.touch(&path);
                }
                *wave = Wave {
                    track: Some(track),
                    finished: false,
                    peaks: Some(saved.unwrap_or_else(|| Waveform::new(rate, pps as u32, bins))),
                };
                ctx.changed();
            }
            let complete = wave
                .peaks
                .as_ref()
                .is_some_and(|p| (0..p.len()).all(|b| p.has(b)));
            wave.finished |= complete;
            if wave.finished {
                return None;
            }
        }
        Some(Pass {
            file,
            start_us: opened.start.rescale(MICROS).pts,
            duration_us: opened.duration_us,
            key: opened.key.clone(),
            cache_name,
            track,
            sparse,
            decoder,
            saved: Instant::now(),
            dirty: false,
        })
    }

    /// Adds the packet's samples; returns the clip-local time reached.
    pub(super) fn packet(&mut self, ctx: &Ctx, packet: Packet) -> Option<i64> {
        // Matroska hands out video packets even when they are marked for discard.
        if packet.kind != StreamKind::Audio || self.decoder.send(packet).is_err() {
            return None;
        }
        let mut reached = None;
        while let Ok(Some(chunk)) = self.decoder.receive() {
            reached = Some(self.add(ctx, &chunk));
        }
        reached
    }

    fn add(&mut self, ctx: &Ctx, chunk: &AudioChunk) -> i64 {
        let (from, end) = span_of(chunk, self.start_us);
        let mut wave = lock(&ctx.files[self.file].wave);
        if wave.track != Some(self.track) {
            return end;
        }
        let Some(peaks) = wave.peaks.as_mut() else {
            return end;
        };
        let pps = peaks.peaks_per_second();
        for_each_bin(chunk, from, pps, |bin, peak| peaks.add(bin, peak));
        self.dirty = true;
        end
    }

    /// Marks what carried no audio in the span as silent.
    fn settle(&mut self, ctx: &Ctx, bins: std::ops::Range<usize>) {
        {
            let mut wave = lock(&ctx.files[self.file].wave);
            if wave.track != Some(self.track) {
                return;
            }
            if let Some(peaks) = wave.peaks.as_mut() {
                for b in bins {
                    if !peaks.has(b) {
                        peaks.add(b, Peak { min: 0, max: 0 });
                    }
                }
            }
        }
        self.dirty = true;
        ctx.changed();
        if self.saved.elapsed() >= SAVE_EVERY {
            self.save(ctx);
        }
    }

    pub(super) fn finish(&mut self, ctx: &Ctx) {
        while let Ok(Some(chunk)) = {
            self.decoder.drain();
            self.decoder.receive()
        } {
            self.add(ctx, &chunk);
        }
        let len = lock(&ctx.files[self.file].wave)
            .peaks
            .as_ref()
            .map_or(0, Waveform::len);
        self.settle(ctx, 0..len);
        self.save(ctx);
        let mut wave = lock(&ctx.files[self.file].wave);
        wave.finished |= wave.track == Some(self.track) && !ctx.cancel.is_cancelled();
    }

    pub(super) fn save(&mut self, ctx: &Ctx) {
        self.saved = Instant::now();
        if std::mem::take(&mut self.dirty) {
            save_peaks(ctx, self.file, self.track, &self.key, &self.cache_name);
        }
    }
}

fn save_peaks(ctx: &Ctx, file: usize, track: usize, key: &str, cache_name: &str) {
    if *lock(&ctx.files[file].key) != key {
        return;
    }
    let peaks = {
        let wave = lock(&ctx.files[file].wave);
        if wave.track != Some(track) {
            return;
        }
        wave.peaks.clone()
    };
    let Some(peaks) = peaks else { return };
    let path = ctx.cache.root().join(cache_name);
    save_as(&ctx.cache, &path, |tmp| peaks.write(tmp).is_ok());
}

/// Clip-local start and end of a chunk, in microseconds.
fn span_of(chunk: &AudioChunk, start_us: i64) -> (i64, i64) {
    let from = chunk.pts.rescale(MICROS).pts - start_us;
    let channels = usize::from(chunk.format.channels.max(1));
    let rate = f64::from(chunk.format.sample_rate.max(1));
    let frames = chunk.samples.len() / channels;
    (from, from + (frames as f64 / rate * 1e6) as i64)
}

/// The envelope of each bin the chunk touches; `from` is its clip-local start.
fn for_each_bin(chunk: &AudioChunk, from: i64, pps: u32, mut f: impl FnMut(usize, Peak)) {
    let channels = usize::from(chunk.format.channels.max(1));
    let rate = f64::from(chunk.format.sample_rate.max(1));
    let frames = chunk.samples.len() / channels;
    let pps = f64::from(pps);
    let t0 = from as f64 / 1e6;
    let mut i = 0;
    while i < frames {
        let at = (t0 + i as f64 / rate) * pps;
        let bin = at.floor();
        let stop = (((bin + 1.0) / pps - t0) * rate).ceil().max(0.0) as usize;
        let stop = stop.clamp(i + 1, frames);
        let (mut lo, mut hi) = (0f32, 0f32);
        for &s in &chunk.samples[i * channels..stop * channels] {
            lo = lo.min(s);
            hi = hi.max(s);
        }
        if bin >= 0.0 {
            f(
                bin as usize,
                Peak {
                    min: (lo.clamp(-1.0, 0.0) * 127.0).floor() as i8,
                    max: (hi.clamp(0.0, 1.0) * 127.0).ceil() as i8,
                },
            );
        }
        i = stop;
    }
}

pub(super) const TODO: u8 = 0;
pub(super) const BUSY: u8 = 1;
pub(super) const DONE: u8 = 2;
/// Runs shorter than this are taken from their start, not split.
const SPLIT_MIN: usize = 4;
const MAX_WORKERS: usize = 8;
/// Packets waiting to be decoded; raw multichannel audio would otherwise fill the memory.
const MAX_INFLIGHT: u64 = 128 << 20;

struct Geo {
    file: usize,
    track: usize,
    bins: usize,
    pps: i64,
    block_bins: usize,
    blocks: usize,
    duration_us: i64,
    start_us: i64,
    key: String,
    cache_name: String,
}

impl Geo {
    fn span(&self, b: usize) -> std::ops::Range<usize> {
        b * self.block_bins..((b + 1) * self.block_bins).min(self.bins)
    }

    fn us(&self, bin: usize) -> i64 {
        (bin as i64 * 1_000_000 / self.pps).min(self.duration_us)
    }

    fn block_of(&self, at_us: i64) -> usize {
        (at_us.max(0) * self.pps / 1_000_000) as usize / self.block_bins
    }
}

/// Which blocks are made, being made, or wanted; shared by the workers of a file.
struct Plan {
    state: Mutex<Vec<u8>>,
    failed: AtomicBool,
    saved: Mutex<Instant>,
    /// Bytes of packets read and not yet decoded.
    inflight: AtomicU64,
    /// One thread reads and others decode.
    fan_out: bool,
}

impl Plan {
    /// The next block for a worker: where the user looks, else the block it
    /// reads on to, else the middle of the largest stretch nobody has started.
    fn claim(&self, ctx: &Ctx, geo: &Geo, hint: Option<usize>, spread: bool) -> Option<usize> {
        let view = ctx.view_of(geo.file);
        let playhead = {
            let f = lock(&ctx.shared.focus);
            (f.playhead.0 == geo.file).then_some(f.playhead.1)
        };
        let range = view.map_or(0..0, |(a, b)| geo.block_of(a)..geo.block_of(b) + 1);
        let from = geo.block_of(playhead.or(view.map(|v| v.0)).unwrap_or(0));
        let mut st = lock(&self.state);
        let pick = order::next_block(geo.blocks, from, &range, |b| {
            st[b] == TODO && range.contains(&b)
        })
        .filter(|b| range.contains(b))
        .or_else(|| hint.filter(|&h| st.get(h) == Some(&TODO)))
        .or_else(|| largest_run(&st, from, spread))?;
        st[pick] = BUSY;
        Some(pick)
    }

    fn set(&self, block: usize, to: u8) {
        lock(&self.state)[block] = to;
    }
}

/// A block to start on: inside the longest run of `TODO` (its middle when `spread`, so that
/// workers part ways), else the first one after `from`.
pub(super) fn largest_run(st: &[u8], from: usize, spread: bool) -> Option<usize> {
    if !spread {
        let at = |r: std::ops::Range<usize>| r.clone().find(|&b| st[b] == TODO);
        return at(from.min(st.len())..st.len()).or_else(|| at(0..from.min(st.len())));
    }
    let mut best: Option<(usize, usize)> = None;
    let mut i = 0;
    while i < st.len() {
        if st[i] != TODO {
            i += 1;
            continue;
        }
        let start = i;
        while i < st.len() && st[i] == TODO {
            i += 1;
        }
        let len = i - start;
        let better = best
            .is_none_or(|(s, l)| len > l || (len == l && start.abs_diff(from) < s.abs_diff(from)));
        if better {
            best = Some((start, len));
        }
    }
    best.map(|(s, l)| if l >= SPLIT_MIN { s + l / 2 } else { s })
}

fn worker_count(ctx: &Ctx) -> usize {
    let set = ctx.shared.max_workers.load(Ordering::Relaxed);
    if set > 0 {
        return set;
    }
    #[cfg(test)]
    if super::FAIL_AFTER.get().is_some() {
        return 1;
    }
    thread::available_parallelism()
        .map_or(2, |n| n.get().saturating_sub(2))
        .clamp(1, MAX_WORKERS)
}

/// Peaks of the bins from `base` on that the reader has produced, not yet handed over.
struct Pending {
    base: usize,
    peaks: Vec<Option<Peak>>,
}

impl Pending {
    fn add(&mut self, bin: usize, peak: Peak, limit: usize) {
        if bin < self.base || bin >= limit {
            return;
        }
        let at = bin - self.base;
        if self.peaks.len() <= at {
            self.peaks.resize(at + 1, None);
        }
        let slot = &mut self.peaks[at];
        *slot = Some(match *slot {
            Some(old) => Peak {
                min: old.min.min(peak.min),
                max: old.max.max(peak.max),
            },
            None => peak,
        });
    }

    /// Takes the peaks of `span`, leaving what lies beyond it.
    fn take(&mut self, span: &std::ops::Range<usize>) -> Vec<Option<Peak>> {
        let n = span.len().min(self.peaks.len());
        let mut head: Vec<Option<Peak>> = self.peaks.drain(..n).collect();
        head.resize(span.len(), None);
        self.base = span.end;
        head
    }
}

/// The audio packets of a block, with a second before it for the decoder to settle on.
struct Job {
    block: usize,
    bytes: u64,
    packets: Vec<Packet>,
    /// False when the file could not be read to the end of the block.
    complete: bool,
}

enum Next {
    Job(Job),
    Done,
    Stop,
}

/// Reads the audio of the file block by block.
struct Reader<'a> {
    ctx: &'a Ctx,
    geo: &'a Geo,
    plan: &'a Plan,
    demuxer: Demuxer,
    /// Nothing was read or sought yet.
    at_start: bool,
    /// The block whose first packet is read next, so that it needs no seek.
    reached: Option<usize>,
    /// The last second before `reached`, and the packet that ended the block.
    tail: Vec<(i64, Packet)>,
    carry: Option<(i64, Packet)>,
    paced: u64,
    count: u32,
    last: i64,
}

fn open_audio(geo: &Geo, ctx: &Ctx) -> Option<Demuxer> {
    #[cfg(test)]
    super::OPENS.set(super::OPENS.get() + 1);
    let mut d = Demuxer::open(&ctx.files[geo.file].path, Some(geo.track)).ok()?;
    d.keep_only(StreamKind::Audio);
    Some(d)
}

impl<'a> Reader<'a> {
    fn new(ctx: &'a Ctx, geo: &'a Geo, plan: &'a Plan) -> Option<Reader<'a>> {
        let demuxer = open_audio(geo, ctx)?;
        Some(Reader {
            ctx,
            geo,
            plan,
            paced: demuxer.position(),
            demuxer,
            at_start: true,
            reached: None,
            tail: Vec::new(),
            carry: None,
            count: 0,
            last: 0,
        })
    }

    fn pace(&mut self) {
        self.ctx
            .pace(self.demuxer.position().saturating_sub(self.paced));
        self.paced = self.demuxer.position();
    }

    /// `None` where the path no longer holds the file as it was when the pass began: it may be
    /// another one, or this one still being written.
    fn reopen(&self) -> Option<Demuxer> {
        let fresh = open_audio(self.geo, self.ctx)?;
        let path = &self.ctx.files[self.geo.file].path;
        (super::file_key(path, fresh.info())? == self.geo.key).then_some(fresh)
    }

    fn seek(&mut self, to_us: i64) -> bool {
        let at = to_us - PRE_ROLL_US;
        let target = Timestamp::new(at.max(0) + self.geo.start_us, MICROS);
        let at_start = std::mem::take(&mut self.at_start);
        let there = if at <= 0 {
            at_start
        } else {
            self.demuxer.seek_to_keyframe(target).is_ok()
        };
        // MPEG-TS refuses seeks near its start: read from the beginning instead.
        if !there && self.demuxer.seek_to_audio_start().is_err() {
            match self.reopen() {
                Some(fresh) => self.demuxer = fresh,
                None if self.demuxer.seek_to_keyframe(target).is_ok() => {}
                None => return false,
            }
        }
        self.paced = self.demuxer.position();
        true
    }

    fn next_job(&mut self, id: usize, low: &mut bool, spread: bool) -> Next {
        let (ctx, geo, plan) = (self.ctx, self.geo, self.plan);
        if plan.failed.load(Ordering::Relaxed) || !gate(ctx, plan, id, low) {
            return Next::Stop;
        }
        let Some(block) = plan.claim(ctx, geo, self.reached, spread) else {
            return Next::Done;
        };
        let span = geo.span(block);
        let (from_us, end_us) = (geo.us(span.start), geo.us(span.end));
        let mut all: Vec<(i64, Packet)> = Vec::new();
        if self.reached == Some(block) {
            all.append(&mut self.tail);
        } else {
            self.tail.clear();
            self.carry = None;
            if !self.seek(from_us) {
                plan.failed.store(true, Ordering::Relaxed);
                plan.set(block, TODO);
                return Next::Stop;
            }
        }
        let (mut complete, mut ended) = (true, false);
        loop {
            self.count = self.count.wrapping_add(1);
            if self.count.is_multiple_of(16) {
                self.pace();
                if plan.failed.load(Ordering::Relaxed) || !gate(ctx, plan, id, low) {
                    plan.set(block, TODO);
                    return Next::Stop;
                }
            }
            let next = match self.carry.take() {
                Some(c) => c,
                None => match read(&mut self.demuxer) {
                    Ok(Some(p)) if p.kind == StreamKind::Audio => {
                        let t = p
                            .pts
                            .or(p.dts)
                            .map_or(self.last, |t| t.rescale(MICROS).pts - geo.start_us);
                        self.last = t;
                        (t, p)
                    }
                    Ok(Some(_)) => continue,
                    Ok(None) => {
                        ended = true;
                        break;
                    }
                    Err(_) => {
                        plan.failed.store(true, Ordering::Relaxed);
                        (complete, ended) = (false, true);
                        break;
                    }
                },
            };
            if next.0 >= end_us {
                self.carry = Some(next);
                break;
            }
            all.push(next);
        }
        self.pace();
        self.tail = all
            .iter()
            .filter(|(t, _)| *t >= end_us - PRE_ROLL_US)
            .cloned()
            .collect();
        self.reached = (!ended).then_some(block + 1);
        let bytes: u64 = all.iter().map(|(_, p)| p.size() as u64).sum();
        plan.inflight.fetch_add(bytes, Ordering::Relaxed);
        Next::Job(Job {
            block,
            bytes,
            packets: all.into_iter().map(|(_, p)| p).collect(),
            complete,
        })
    }
}

/// The peaks of the block's own bins.
fn decode_job(mut decoder: AudioDecoder, geo: &Geo, job: Job) -> Vec<Option<Peak>> {
    let span = geo.span(job.block);
    let mut pending = Pending {
        base: span.start,
        peaks: Vec::new(),
    };
    let mut take = |decoder: &mut AudioDecoder| {
        while let Ok(Some(chunk)) = decoder.receive() {
            let (from, _) = span_of(&chunk, geo.start_us);
            for_each_bin(&chunk, from, geo.pps as u32, |bin, peak| {
                pending.add(bin, peak, geo.bins);
            });
        }
    };
    for packet in job.packets {
        if decoder.send(packet).is_ok() {
            take(&mut decoder);
        }
    }
    decoder.drain();
    take(&mut decoder);
    pending.take(&span)
}

/// Decodes a block, hands it over and marks it.
fn run_job(ctx: &Ctx, geo: &Geo, plan: &Plan, job: Job, fresh: &impl Fn() -> Option<AudioDecoder>) {
    let (block, complete, bytes) = (job.block, job.complete, job.bytes);
    // Never a flushed one: AAC keeps its noise generator and window shape across a flush, so
    // the peaks would depend on the blocks decoded before.
    let head = fresh().map(|decoder| decode_job(decoder, geo, job));
    plan.inflight.fetch_sub(bytes, Ordering::Relaxed);
    let Some(head) = head else {
        plan.failed.store(true, Ordering::Relaxed);
        plan.set(block, TODO);
        return;
    };
    if !publish(ctx, geo, plan, &geo.span(block), head, complete) {
        plan.failed.store(true, Ordering::Relaxed);
    }
    plan.set(
        block,
        if complete && !plan.failed.load(Ordering::Relaxed) {
            DONE
        } else {
            TODO
        },
    );
}

/// Fills the peaks block by block, starting where the user looks, on as many threads as the
/// machine can spare. Files that must be read through are read by one thread and decoded by many.
pub(super) fn by_blocks(ctx: &Ctx, pass: &mut Pass) {
    let data = ctx.files[pass.file].clone();
    let (bins, pps) = match &lock(&data.wave).peaks {
        Some(p) => (p.len(), i64::from(p.peaks_per_second())),
        None => return,
    };
    let block_bins = ((BLOCK_SECONDS * pps) as usize).max(bins.div_ceil(MAX_BLOCKS));
    let blocks = bins.div_ceil(block_bins);
    let geo = Geo {
        file: pass.file,
        track: pass.track,
        bins,
        pps,
        block_bins,
        blocks,
        duration_us: pass.duration_us,
        start_us: pass.start_us,
        key: pass.key.clone(),
        cache_name: pass.cache_name.clone(),
    };
    let state: Vec<u8> = {
        let w = lock(&data.wave);
        let Some(p) = &w.peaks else { return };
        (0..blocks)
            .map(|b| {
                if geo.span(b).all(|i| p.has(i)) {
                    DONE
                } else {
                    TODO
                }
            })
            .collect()
    };
    let n = worker_count(ctx).min(blocks.max(1));
    let plan = Plan {
        state: Mutex::new(state),
        failed: AtomicBool::new(false),
        saved: Mutex::new(Instant::now()),
        inflight: AtomicU64::new(0),
        fan_out: !(pass.sparse || n == 1),
    };
    if pass.sparse || n == 1 {
        thread::scope(|scope| {
            for id in 1..n {
                let (geo, plan) = (&geo, &plan);
                let _ = thread::Builder::new()
                    .name("sharpcut-wave-pool".into())
                    .spawn_scoped(scope, move || read_and_decode(ctx, geo, plan, id, n, false));
            }
            read_and_decode(ctx, &geo, &plan, 0, n, true);
        });
    } else {
        read_then_decode(ctx, &geo, &plan, n);
    }
    pass.dirty = true;
    if plan.failed.load(Ordering::Relaxed) || ctx.cancel.is_cancelled() {
        return;
    }
    if lock(&plan.state).iter().all(|&s| s == DONE) {
        pass.save(ctx);
        let mut wave = lock(&data.wave);
        wave.finished |= wave.track == Some(geo.track) && !ctx.cancel.is_cancelled();
    }
    ctx.changed();
}

/// Waits while the user needs the machine; only the first worker goes on while playing.
/// Returns false once cancelled.
fn gate(ctx: &Ctx, plan: &Plan, id: usize, low: &mut bool) -> bool {
    loop {
        if !ctx.yield_to_user(false) {
            return false;
        }
        let playing = ctx.shared.playing.load(Ordering::Relaxed);
        if playing && id > 0 {
            if plan.failed.load(Ordering::Relaxed) || !lock(&plan.state).contains(&TODO) {
                return false;
            }
            thread::sleep(NAP * 5);
            continue;
        }
        if plan.inflight.load(Ordering::Relaxed) > MAX_INFLIGHT && (id > 0 || plan.fan_out) {
            thread::sleep(NAP);
            continue;
        }
        if playing != *low {
            priority::set(playing);
            *low = playing;
        }
        return true;
    }
}

/// One worker that reads and decodes its own blocks, for files that are cheap to seek in.
fn read_and_decode(ctx: &Ctx, geo: &Geo, plan: &Plan, id: usize, n: usize, lowered: bool) {
    let mut low = lowered;
    let ready = Reader::new(ctx, geo, plan).and_then(|r| {
        let fresh = decoders_for(&r.demuxer, geo.track)?;
        Some((r, fresh))
    });
    if let Some((mut reader, fresh)) = ready {
        loop {
            let spread = n > 1 && !ctx.shared.playing.load(Ordering::Relaxed);
            match reader.next_job(id, &mut low, spread) {
                Next::Job(job) => run_job(ctx, geo, plan, job, &fresh),
                Next::Done | Next::Stop => break,
            }
        }
    } else {
        plan.failed.store(true, Ordering::Relaxed);
    }
    if id == 0 && !low {
        priority::set(true);
    }
}

/// One thread reads the file in order while `n` decode what it hands over.
fn read_then_decode(ctx: &Ctx, geo: &Geo, plan: &Plan, n: usize) {
    let (tx, rx) = mpsc::sync_channel::<Job>(n * 2);
    let rx = Mutex::new(rx);
    thread::scope(|scope| {
        for _ in 0..n {
            let (rx, ctx, geo, plan) = (&rx, ctx, geo, plan);
            let _ = thread::Builder::new()
                .name("sharpcut-wave-pool".into())
                .spawn_scoped(scope, move || {
                    let Some(fresh) =
                        open_audio(geo, ctx).and_then(|d| decoders_for(&d, geo.track))
                    else {
                        plan.failed.store(true, Ordering::Relaxed);
                        return;
                    };
                    let mut low = false;
                    loop {
                        let job = lock(rx).recv();
                        let Ok(job) = job else { return };
                        let playing = ctx.shared.playing.load(Ordering::Relaxed);
                        if playing != low {
                            priority::set(playing);
                            low = playing;
                        }
                        run_job(ctx, geo, plan, job, &fresh);
                    }
                });
        }
        let mut low = true;
        if let Some(mut reader) = Reader::new(ctx, geo, plan) {
            while let Next::Job(job) = reader.next_job(0, &mut low, false) {
                if tx.send(job).is_err() {
                    break;
                }
            }
        } else {
            plan.failed.store(true, Ordering::Relaxed);
        }
        drop(tx);
        if !low {
            priority::set(true);
        }
    });
}

/// Hands one block's peaks over, silence included only when it is whole; false when the peaks now belong to something else.
fn publish(
    ctx: &Ctx,
    geo: &Geo,
    plan: &Plan,
    span: &std::ops::Range<usize>,
    head: Vec<Option<Peak>>,
    complete: bool,
) -> bool {
    {
        let mut wave = lock(&ctx.files[geo.file].wave);
        if wave.track != Some(geo.track) {
            return false;
        }
        let Some(peaks) = wave.peaks.as_mut() else {
            return false;
        };
        for (bin, peak) in span.clone().zip(head) {
            match peak {
                Some(p) => peaks.add(bin, p),
                None if complete && !peaks.has(bin) => peaks.add(bin, Peak { min: 0, max: 0 }),
                None => {}
            }
        }
    }
    ctx.changed();
    if let Ok(mut saved) = plan.saved.try_lock()
        && saved.elapsed() >= SAVE_EVERY
    {
        *saved = Instant::now();
        save_peaks(ctx, geo.file, geo.track, &geo.key, &geo.cache_name);
    }
    true
}
