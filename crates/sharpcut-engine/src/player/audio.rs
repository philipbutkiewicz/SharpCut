use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use sharpcut_media::Timestamp;
use sharpcut_media::adec::{AudioChunk, AudioDecoder, AudioFormat};
use sharpcut_media::tempo::TempoFilter;

use super::seek::GoalKind;
use super::sync::Pop;
use super::{ClipRt, Item, MICROS, Pipeline};

/// Played audio kept so a pause can resume at the exact position: the device
/// ring is discarded on pause.
const HISTORY_US: i64 = 300_000;
const RING_AHEAD_US: i64 = 500_000;
const DECODE_AHEAD_US: i64 = 900_000;
const IDLE: Duration = Duration::from_millis(10);
const POP_WAIT: Duration = Duration::from_millis(5);
const SECOND_US: i64 = 1_000_000;
/// Between clips, a gap this small is not worth silence: the next clip's audio
/// follows the previous tail directly, and the clock steps over the gap.
const JOIN_SLACK_US: i64 = 40_000;
/// The device plays what it is given at once, so a chunk that does not follow
/// the previous one waits until its time is near.
const PUSH_LEAD_US: i64 = 10_000;

pub(super) struct Context {
    pub pipeline: Arc<Pipeline>,
    pub format: AudioFormat,
}

struct Chunk {
    start_us: i64,
    samples: Vec<f32>,
}

struct Worker {
    p: Arc<Pipeline>,
    format: AudioFormat,
    /// The clip and stream the decoder belongs to. A packet of another clip
    /// replaces it with a fresh decoder resampling to the same output format;
    /// the tempo filter below stays, so speed carries across the boundary.
    dec: Option<(usize, AudioDecoder)>,
    dec_rt: Option<Arc<ClipRt>>,
    stream: Option<usize>,
    tempo: Option<TempoFilter>,
    speed: f64,
    /// Decoded at source speed and kept for pause history; only what is pushed
    /// goes through the tempo filter, so a speed change can re-push from here.
    ahead: VecDeque<Chunk>,
    out: VecDeque<Chunk>,
    tempo_drained: bool,
    flushes: u64,
    pushed: usize,
    /// Where the last chunk handed to the device ends, since the last epoch change.
    pushed_end_us: Option<i64>,
    need_trim: bool,
    generation: u64,
    epoch: u64,
    /// The clip whose end was reached; later clips may still follow.
    eof_clip: Option<usize>,
    tail_us: Option<i64>,
    /// The first chunk of a new clip is stitched to this tail.
    join_us: Option<i64>,
    /// Scrubbing shows pictures only: its audio is never decoded.
    scrub: bool,
}

impl Chunk {
    fn frames(&self, channels: usize) -> usize {
        self.samples.len() / channels
    }

    fn end_us(&self, format: AudioFormat) -> i64 {
        self.start_us
            + self.frames(format.channels as usize) as i64 * SECOND_US / format.sample_rate as i64
    }
}

/// The queue is not closed on exit: the audio path can be reopened, and the
/// demuxer drops audio packets while the link is disabled.
pub(super) fn run(ctx: Context) {
    Worker::new(ctx).run();
}

impl Worker {
    fn new(ctx: Context) -> Worker {
        let state = ctx.pipeline.gate.snapshot();
        let speed = ctx.pipeline.speed();
        let tempo = TempoFilter::new(ctx.format, speed).ok();
        let flushes = ctx.pipeline.audio_flushes();
        Worker {
            p: ctx.pipeline,
            format: ctx.format,
            dec: None,
            dec_rt: None,
            stream: None,
            tempo,
            speed,
            ahead: VecDeque::new(),
            out: VecDeque::new(),
            tempo_drained: false,
            flushes,
            pushed: 0,
            pushed_end_us: None,
            need_trim: true,
            generation: state.seek_gen,
            epoch: state.epoch,
            eof_clip: None,
            tail_us: None,
            join_us: None,
            scrub: false,
        }
    }

    fn run(mut self) {
        loop {
            let state = self.p.gate.snapshot();
            if state.stop || !self.p.link.enabled() {
                return;
            }
            if state.seek_gen != self.generation {
                self.reset(state.seek_gen, state.epoch);
            }
            let flushes = self.p.audio_flushes();
            if flushes != self.flushes {
                self.flushes = flushes;
                self.discard_all();
            }
            if state.epoch != self.epoch {
                self.epoch = state.epoch;
                self.restart_push();
            }
            let now = self.p.clock.now().rescale(MICROS).pts;
            let mut worked = self.trim_history(now);
            let from = self.push_from(now);
            if state.playing && !state.hold {
                worked |= self.push_ready(from);
            }
            let want_more = !self.at_end()
                && self
                    .ahead
                    .back()
                    .is_none_or(|c| c.end_us(self.format) < from + self.lead(DECODE_AHEAD_US));
            if want_more {
                let wait = if worked { Duration::ZERO } else { POP_WAIT };
                match self.p.audio_q.pop_timeout(wait) {
                    Pop::Closed => return,
                    Pop::Empty => {}
                    Pop::Item(_) if self.p.audio_flushes() != self.flushes => {}
                    Pop::Item(item) => {
                        if !self.consume(item) {
                            return;
                        }
                    }
                }
            } else if !worked {
                self.p.gate.wait(state.version(), IDLE);
            }
        }
    }

    fn at_end(&self) -> bool {
        self.eof_clip.is_some_and(|c| !self.p.has_clip_after(c))
    }

    fn reset(&mut self, generation: u64, epoch: u64) {
        if let Some((_, d)) = self.dec.as_mut() {
            d.flush();
        }
        self.generation = generation;
        self.epoch = epoch;
        self.discard_buffers();
        self.scrub = self
            .p
            .gate
            .snapshot()
            .goal
            .is_some_and(|g| g.generation == generation && g.kind == GoalKind::Scrub);
    }

    fn discard_buffers(&mut self) {
        self.ahead.clear();
        self.eof_clip = None;
        self.tail_us = None;
        self.join_us = None;
        self.restart_push();
    }

    /// Source time spans `speed` times more than real time once sped up.
    fn lead(&self, us: i64) -> i64 {
        (us as f64 * self.p.speed().max(1.0)) as i64
    }

    /// Everything pushed so far was dropped by the ring, so push again from the
    /// decoded history, at the current speed.
    fn restart_push(&mut self) {
        self.pushed = 0;
        self.pushed_end_us = None;
        self.need_trim = true;
        self.out.clear();
        self.tempo_drained = false;
        self.speed = self.p.speed();
        match self.tempo.as_mut() {
            Some(t) => {
                if t.set_speed(self.speed).is_err() || t.flush().is_err() {
                    self.rebuild_tempo();
                }
            }
            None => self.rebuild_tempo(),
        }
    }

    fn rebuild_tempo(&mut self) {
        self.tempo = TempoFilter::new(self.format, self.speed).ok();
    }

    /// The audio track or the device changed: nothing decoded so far is valid.
    fn discard_all(&mut self) {
        if let Some((_, d)) = self.dec.as_mut() {
            d.flush();
        }
        self.dec = None;
        self.stream = None;
        self.discard_buffers();
    }

    fn trim_history(&mut self, now: i64) -> bool {
        let mut any = false;
        while let Some(c) = self.ahead.front()
            && c.end_us(self.format) <= now - HISTORY_US
        {
            self.ahead.pop_front();
            self.pushed = self.pushed.saturating_sub(1);
            any = true;
        }
        any
    }

    /// Where the sound to push starts: the clock, or the end of what the device already has when
    /// that goes on. Counting the lead from the clock alone would leave a device with a long
    /// latency without sound after slowing down.
    fn push_from(&self, now: i64) -> i64 {
        let played = self
            .p
            .writer
            .as_ref()
            .and_then(|w| w.lock().unwrap_or_else(|e| e.into_inner()).played_to());
        played.map_or(now, |at| at.max(now))
    }

    fn push_ready(&mut self, now: i64) -> bool {
        let Some(writer) = self.p.writer.clone() else {
            return false;
        };
        let mut writer = writer.lock().unwrap_or_else(|e| e.into_inner());
        writer.set_speed(self.speed);
        let channels = self.format.channels as usize;
        let rate = self.format.sample_rate as i64;
        let mut any = false;
        let lead = self.lead(RING_AHEAD_US);
        loop {
            while let Some(chunk) = self.out.front() {
                if writer.is_full() {
                    return any;
                }
                let mut buf = writer.take_buffer();
                buf.extend_from_slice(&chunk.samples);
                let at = Timestamp::new(chunk.start_us, MICROS);
                if writer.push(at, self.epoch, buf).is_err() {
                    return any;
                }
                self.out.pop_front();
                any = true;
            }
            if self.pushed >= self.ahead.len() {
                if self.at_end() && !self.tempo_drained {
                    self.tempo_drained = true;
                    self.drain_tempo();
                    continue;
                }
                break;
            }
            let chunk = &self.ahead[self.pushed];
            if chunk.start_us >= now + lead {
                break;
            }
            let follows = self
                .pushed_end_us
                .is_some_and(|end| (chunk.start_us - end).abs() <= JOIN_SLACK_US);
            if !follows && chunk.start_us > now + PUSH_LEAD_US {
                break;
            }
            let (mut start_us, mut samples) = (chunk.start_us, &chunk.samples[..]);
            if self.need_trim {
                if chunk.end_us(self.format) <= now {
                    self.pushed += 1;
                    any = true;
                    continue;
                }
                // The chunk itself stays whole: a pause can go back to before `now`.
                if start_us < now {
                    let skip = ((now - start_us) * rate / SECOND_US) as usize;
                    samples = &samples[(skip * channels).min(samples.len())..];
                    start_us += skip as i64 * SECOND_US / rate;
                }
                self.need_trim = false;
            }
            let input = AudioChunk {
                pts: Timestamp::new(start_us, MICROS),
                format: self.format,
                samples: samples.to_vec(),
            };
            let end = chunk.end_us(self.format);
            self.pushed_end_us = Some(end);
            self.pushed += 1;
            any = true;
            self.through_tempo(input);
        }
        any
    }

    fn through_tempo(&mut self, input: AudioChunk) {
        let Some(tempo) = self.tempo.as_mut() else {
            self.out.push_back(Chunk {
                start_us: input.pts.rescale(MICROS).pts,
                samples: input.samples,
            });
            return;
        };
        match tempo.process(input) {
            Ok(chunks) => self.queue_out(chunks),
            Err(_) => self.rebuild_tempo(),
        }
    }

    fn drain_tempo(&mut self) {
        if let Some(tempo) = self.tempo.as_mut()
            && let Ok(chunks) = tempo.drain()
        {
            self.queue_out(chunks);
        }
    }

    fn queue_out(&mut self, chunks: Vec<AudioChunk>) {
        for c in chunks {
            self.out.push_back(Chunk {
                start_us: c.pts.rescale(MICROS).pts,
                samples: c.samples,
            });
        }
    }

    /// A seek can land while blocked on the queue, before the loop top saw it.
    fn adopt(&mut self, generation: u64) {
        if generation > self.generation {
            let state = self.p.gate.snapshot();
            self.reset(generation, state.epoch);
        }
    }

    fn consume(&mut self, item: Item) -> bool {
        match item {
            Item::Packet {
                generation,
                clip,
                packet,
                ..
            } => {
                self.adopt(generation);
                if generation != self.generation || self.scrub {
                    return true;
                }
                if !self.p.wanted_audio_stream(clip, packet.stream) {
                    return true;
                }
                let same = self.same_clip(clip) && self.stream == Some(packet.stream);
                if !same {
                    let Some(tb) = packet.pts.or(packet.dts).map(|t| t.tb) else {
                        return true;
                    };
                    if !self.start_stream(clip, packet.stream, tb) {
                        return false;
                    }
                }
                if let Some((_, dec)) = self.dec.as_mut() {
                    let _ = dec.send(packet);
                }
                self.collect();
            }
            Item::Eof { generation, clip } => {
                self.adopt(generation);
                if generation == self.generation {
                    if let Some((c, dec)) = self.dec.as_mut()
                        && *c == clip
                    {
                        dec.drain();
                    }
                    self.collect();
                    self.eof_clip = Some(clip);
                    self.p
                        .set_audio_end(self.generation, clip, self.tail_us.unwrap_or(0));
                }
            }
        }
        true
    }

    /// The decoder is for this clip, not another file that took its index
    /// after an undo and a new append.
    fn same_clip(&self, clip: usize) -> bool {
        self.dec.as_ref().is_some_and(|(c, _)| *c == clip)
            && self
                .dec_rt
                .as_ref()
                .is_some_and(|rt| self.p.is_current(clip, rt))
    }

    /// A packet of a clip or stream the decoder is not for: another clip
    /// continues after the previous one's tail, another stream of the same clip
    /// (a track switch) invalidates everything decoded. False when no decoder
    /// can be opened: the device is given up.
    fn start_stream(&mut self, clip: usize, stream: usize, tb: sharpcut_media::Rational) -> bool {
        if self.same_clip(clip) {
            self.flushes = self.p.audio_flushes();
            self.discard_all();
        } else {
            if let Some((_, old)) = self.dec.as_mut() {
                old.drain();
                self.collect();
            }
            self.join_us = self.tail_us;
            if self.tempo_drained {
                self.tempo_drained = false;
                if let Some(t) = self.tempo.as_mut()
                    && t.flush().is_err()
                {
                    self.rebuild_tempo();
                }
            }
        }
        let format = self.format;
        let rt = self.p.clip(clip);
        let open = rt
            .as_ref()
            .and_then(|c| c.decoders())
            .and_then(|d| d.audio.as_ref().and_then(|open| open(stream, tb, format)));
        match open {
            Some(d) => {
                self.dec = Some((clip, d));
                self.dec_rt = rt;
                self.stream = Some(stream);
                true
            }
            None => {
                self.p.link.give_up();
                false
            }
        }
    }

    fn collect(&mut self) {
        let (Some((_, dec)), Some(rt)) = (self.dec.as_mut(), self.dec_rt.clone()) else {
            return;
        };
        let channels = self.format.channels as usize;
        let rate = self.format.sample_rate as i64;
        while let Ok(Some(c)) = dec.receive() {
            let AudioChunk { pts, samples, .. } = c;
            let mut chunk = Chunk {
                start_us: rt.timeline(pts).rescale(MICROS).pts,
                samples,
            };
            // Encoder padding past the clip's end is silence that would
            // otherwise sit between this clip and the next.
            let end = rt.end().rescale(MICROS).pts;
            if rt.duration.pts > 0 && chunk.end_us(self.format) > end {
                let keep = ((end - chunk.start_us).max(0) * rate / SECOND_US) as usize;
                chunk.samples.truncate(keep * channels);
                if chunk.samples.is_empty() {
                    continue;
                }
            }
            if let Some(tail) = self.join_us {
                let gap = chunk.start_us - tail;
                let frames = (gap.abs() * rate / SECOND_US) as usize;
                if gap > JOIN_SLACK_US && frames > 0 {
                    self.ahead.push_back(Chunk {
                        start_us: tail,
                        samples: vec![0.0; frames * channels],
                    });
                } else if gap < 0 && frames > 0 {
                    chunk
                        .samples
                        .drain(..(frames * channels).min(chunk.samples.len()));
                    chunk.start_us = tail;
                    if chunk.samples.is_empty() {
                        continue;
                    }
                }
                self.join_us = None;
            }
            self.tail_us = Some(chunk.end_us(self.format));
            self.ahead.push_back(chunk);
        }
        if let (Some(channels), Some(stream)) = (dec.unplayable_channels(), self.stream) {
            self.p.report_unplayable(&rt.path, stream, channels);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use sharpcut_media::Demuxer;

    use super::super::samples::{Sample, generate};
    use super::*;
    use crate::audio::{AudioFeed, Renderer, Shared};

    /// A worker with `chunks` of 20 ms decoded from the start, and the device it feeds.
    fn rig(path: &std::path::Path, chunks: i64) -> (Arc<Pipeline>, Renderer, Worker) {
        let mut p = super::super::test_pipeline(path, &Demuxer::open(path, None).unwrap());
        let format = AudioFormat {
            sample_rate: 48_000,
            channels: 2,
        };
        let (writer, feed) = AudioFeed::new(p.clock.clone(), 64, Box::new(|| {}));
        Arc::get_mut(&mut p).unwrap().writer = Some(Arc::new(Mutex::new(writer)));
        let device = Renderer::new(feed, Shared::new(), format);
        let mut w = Worker::new(Context {
            pipeline: p.clone(),
            format,
        });
        w.ahead = (0..chunks)
            .map(|i| Chunk {
                start_us: i * 20_000,
                samples: vec![0.1; 960 * 2],
            })
            .collect();
        (p, device, w)
    }

    #[test]
    fn a_speed_change_goes_on_after_the_last_sound_and_a_pause_goes_back() {
        let s = generate(Sample::AvH264);
        let (p, mut device, mut w) = rig(&s.path, 40);
        // The clock stands at zero throughout, behind what the device was given.
        let mut play = |w: &mut Worker| {
            w.epoch = w.p.gate.snapshot().epoch;
            w.restart_push();
            w.push_ready(w.push_from(0));
            let got = device.fill_report(&mut [0.0; 4800 * 2], Duration::ZERO);
            got.unwrap().media_time.rescale(MICROS).pts
        };
        assert_eq!(play(&mut w), 0);
        p.change_speed(2.0);
        assert_eq!(play(&mut w), 100_000);
        p.change_speed(1.0);
        assert_eq!(play(&mut w), 300_000);
        p.pause();
        assert_eq!(play(&mut w), 0);
    }

    #[test]
    fn slowing_down_is_not_silent_on_a_device_far_ahead_of_the_clock() {
        let s = generate(Sample::AvH264);
        let (p, mut device, mut w) = rig(&s.path, 250);
        // The clock stands at zero while the device takes 300 ms at 4x.
        let mut play = |w: &mut Worker, ms: usize| {
            w.epoch = w.p.gate.snapshot().epoch;
            w.restart_push();
            w.push_ready(w.push_from(0));
            let mut out = vec![0.0; ms * 96];
            let got = device.fill_report(&mut out, Duration::ZERO);
            let silent = out.iter().filter(|s| s.abs() < 0.01).count() / 96;
            (got.map(|r| r.media_time.rescale(MICROS).pts / 1000), silent)
        };
        p.change_speed(4.0);
        assert_eq!(play(&mut w, 300), (Some(0), 0));
        p.change_speed(0.25);
        assert_eq!(play(&mut w, 100), (Some(1200), 0));
        p.change_speed(4.0);
        assert_eq!(play(&mut w, 100), (Some(1225), 0));
    }

    #[test]
    fn a_pause_after_a_speed_change_goes_back_to_whole_sound() {
        let s = generate(Sample::AvH264);
        let (p, mut device, mut w) = rig(&s.path, 40);
        // Every sample tells its time.
        let tone = |frame: usize| 0.1 + frame as f32 / 100_000.0;
        for (i, chunk) in w.ahead.iter_mut().enumerate() {
            for (k, s) in chunk.samples.iter_mut().enumerate() {
                *s = tone(i * 960 + k / 2);
            }
        }
        // The clock stands at zero while the device goes on to the middle of a chunk.
        let mut play = |w: &mut Worker, ms: usize| {
            w.epoch = w.p.gate.snapshot().epoch;
            w.restart_push();
            w.push_ready(w.push_from(0));
            let mut out = vec![0.0; ms * 96];
            device.fill_report(&mut out, Duration::ZERO);
            out
        };
        play(&mut w, 30);
        p.change_speed(0.5);
        play(&mut w, 10);
        p.pause();
        p.change_speed(1.0);
        let out = play(&mut w, 100);
        let wrong = (0..4800).find(|&f| (out[f * 2] - tone(f)).abs() > 1e-4);
        assert_eq!(wrong, None);
    }

    #[test]
    fn a_failed_tempo_filter_is_built_again() {
        let s = generate(Sample::AvH264);
        let p = super::super::test_pipeline(&s.path, &Demuxer::open(&s.path, None).unwrap());
        let format = AudioFormat {
            sample_rate: 48_000,
            channels: 2,
        };
        let mut w = Worker::new(Context {
            pipeline: p,
            format,
        });
        w.tempo = None;
        w.restart_push();
        assert!(w.tempo.is_some());
    }
}
