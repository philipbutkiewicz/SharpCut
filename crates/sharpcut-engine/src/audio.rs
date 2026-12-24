#[cfg(target_os = "macos")]
mod coreaudio;
// Without an exclusive driver only the tests reach all of these two.
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
mod device;
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
mod format;
#[cfg(target_os = "linux")]
mod pulse;
#[cfg(any(target_os = "macos", test))]
mod recovery;
#[cfg(windows)]
mod wasapi;

use std::any::Any;
#[cfg(not(target_os = "linux"))]
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, StreamError};
use serde::{Deserialize, Serialize};
use sharpcut_media::adec::AudioFormat;
use sharpcut_media::{Rational, Timestamp};

use crate::clock::PlaybackClock;
use crate::messages::MessageKey;

use device::{HwDriver, HwError, HwStream, SharedSource, Source};
use format::Dither;

const MICROS: Rational = Rational::new(1, 1_000_000);
const DEFAULT_NULL_RATE: u32 = 48_000;
const NULL_CHANNELS: u16 = 2;
const SCRATCH_FRAMES: usize = 4096;
const GAIN_TIME_CONSTANT_SECS: f32 = 0.01;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum BitDepth {
    I16,
    I24,
    I32,
    F32,
}

impl BitDepth {
    fn bits(self) -> i32 {
        match self {
            BitDepth::I16 => 16,
            BitDepth::I24 => 24,
            BitDepth::I32 | BitDepth::F32 => 32,
        }
    }

    fn from_cpal(f: SampleFormat) -> Option<BitDepth> {
        match f {
            SampleFormat::I16 => Some(BitDepth::I16),
            SampleFormat::I24 => Some(BitDepth::I24),
            SampleFormat::I32 => Some(BitDepth::I32),
            SampleFormat::F32 => Some(BitDepth::F32),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioSettings {
    pub device: Option<String>,
    pub sample_rate: Option<u32>,
    pub bit_depth: Option<BitDepth>,
    /// Take the device for this program alone and set its format. Without it the
    /// system mixer plays and `sample_rate` and `bit_depth` are not used.
    #[serde(default)]
    pub exclusive: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DeviceFormat {
    pub rate: u32,
    pub depth: BitDepth,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    pub name: String,
    pub is_default: bool,
    /// What the system has the device set to.
    pub current: Option<DeviceFormat>,
    /// What the hardware takes in exclusive mode.
    pub formats: Vec<DeviceFormat>,
}

pub fn exclusive_supported() -> bool {
    cfg!(any(target_os = "macos", windows))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenedAudio {
    pub format: AudioFormat,
    pub bit_depth: BitDepth,
    pub rate_fell_back: bool,
    pub depth_fell_back: bool,
    pub exclusive: bool,
    /// Why the system mixer plays although exclusive mode was asked for.
    pub fallback: Option<MessageKey>,
}

impl OpenedAudio {
    fn shared(format: AudioFormat, bit_depth: BitDepth) -> OpenedAudio {
        OpenedAudio {
            format,
            bit_depth,
            rate_fell_back: false,
            depth_fell_back: false,
            exclusive: false,
            fallback: None,
        }
    }
}

pub struct AudioItem {
    media_time: Timestamp,
    generation: u64,
    /// The oldest generation whose sound this one goes on from.
    follows: u64,
    /// Seconds of source per second played.
    speed: f64,
    samples: Vec<f32>,
}

struct Lost {
    callback: Mutex<Box<dyn Fn() + Send>>,
    fired: AtomicBool,
    moved: Mutex<Box<dyn Fn(bool) + Send>>,
    progress: Arc<Progress>,
    /// Taking this output can move the system default without the user.
    moves_itself: AtomicBool,
}

impl Lost {
    fn fire(&self) {
        if self.fired.swap(true, Ordering::SeqCst) {
            return;
        }
        let f = self.callback.lock().unwrap_or_else(|e| e.into_inner());
        f();
    }

    /// The system default is another device now. May be reported more than once.
    fn moved(&self) {
        // Read now: by the time the report is handled the output may have started.
        let unasked = self.moves_itself.load(Ordering::SeqCst)
            && !self.progress.started.load(Ordering::Relaxed);
        let f = self.moved.lock().unwrap_or_else(|e| e.into_inner());
        f(unasked);
    }

    /// The device followed is gone and the system names another: never the output's own doing.
    #[cfg(target_os = "macos")]
    fn successor(&self) {
        let f = self.moved.lock().unwrap_or_else(|e| e.into_inner());
        f(false);
    }

    /// The device is not held any more: a default that moves now is the user's doing.
    fn given_up(&self) {
        self.moves_itself.store(false, Ordering::SeqCst);
    }

    /// From now on a default reported before the device asks for sound may be its own doing.
    fn system_moves_default(&self) {
        self.moves_itself.store(true, Ordering::SeqCst);
    }
}

/// The system default as last seen. Not having one is no output to move to, but the next one is
/// news then, even if it is the one from before.
#[cfg(any(windows, target_os = "linux", test))]
struct Seen<T>(Option<T>);

#[cfg(any(windows, target_os = "linux", test))]
impl<T: PartialEq> Seen<T> {
    fn moves_to(&mut self, now: Option<T>) -> bool {
        let moves = now.is_some() && now != self.0;
        self.0 = now;
        moves
    }
}

pub struct AudioFeed {
    consumer: rtrb::Consumer<AudioItem>,
    recycle: rtrb::Producer<Vec<f32>>,
    generation: Arc<AtomicU64>,
    progress: Arc<Progress>,
    clock: PlaybackClock,
    lost: Arc<Lost>,
}

/// Shared without locks between the writer and the device callback.
struct Progress {
    /// The oldest generation whose sound the current one goes on from.
    follows: AtomicU64,
    /// The generation `played_us` belongs to, `UNSET` while the callback changes them.
    played: AtomicU64,
    /// Source time where the sound given to the device ends.
    played_us: AtomicI64,
    /// The device has asked for sound.
    started: AtomicBool,
}

const UNSET: u64 = u64::MAX;

pub struct AudioWriter {
    producer: rtrb::Producer<AudioItem>,
    recycled: rtrb::Consumer<Vec<f32>>,
    generation: Arc<AtomicU64>,
    progress: Arc<Progress>,
    speed: f64,
}

impl AudioFeed {
    pub fn new(
        clock: PlaybackClock,
        capacity: usize,
        on_lost: Box<dyn Fn() + Send>,
    ) -> (AudioWriter, AudioFeed) {
        let capacity = capacity.max(1);
        let (producer, consumer) = rtrb::RingBuffer::new(capacity);
        // One slot more than the item ring so that returning a buffer never fails.
        let (recycle, recycled) = rtrb::RingBuffer::new(capacity + 1);
        let generation = Arc::new(AtomicU64::new(0));
        let progress = Arc::new(Progress {
            follows: AtomicU64::new(0),
            played: AtomicU64::new(UNSET),
            played_us: AtomicI64::new(0),
            started: AtomicBool::new(false),
        });
        (
            AudioWriter {
                producer,
                recycled,
                generation: generation.clone(),
                progress: progress.clone(),
                speed: 1.0,
            },
            AudioFeed {
                consumer,
                recycle,
                generation,
                progress: progress.clone(),
                clock,
                lost: Arc::new(Lost {
                    progress,
                    moves_itself: AtomicBool::new(false),
                    callback: Mutex::new(on_lost),
                    fired: AtomicBool::new(false),
                    moved: Mutex::new(Box::new(|_| {})),
                }),
            },
        )
    }
}

impl AudioFeed {
    /// For an output on the system default. Called on the backend's or a system thread, with
    /// true when the output itself may have moved the default: the system can do that, and the
    /// device had not asked for sound.
    pub fn on_default_moved(&mut self, moved: Box<dyn Fn(bool) + Send>) {
        *self.lost.moved.lock().unwrap_or_else(|e| e.into_inner()) = moved;
    }
}

impl AudioWriter {
    /// Items older than this are discarded by the device callback without blocking.
    pub fn set_generation(&mut self, generation: u64) {
        // First: the callback reads the generation before this.
        self.progress.follows.store(generation, Ordering::SeqCst);
        self.generation.store(generation, Ordering::Release);
    }

    /// Like `set_generation`, but the new sound goes on from what was played last: the device
    /// is ahead of the clock, so what it had already is skipped and not played twice.
    pub fn continue_generation(&mut self, generation: u64) {
        self.generation.store(generation, Ordering::Release);
    }

    /// Source time in microseconds where the sound given to the device ends, if new sound goes on
    /// from it. A device with a long latency is far ahead of the clock.
    pub fn played_to(&self) -> Option<i64> {
        let of = self.progress.played.load(Ordering::SeqCst);
        let at = self.progress.played_us.load(Ordering::SeqCst);
        let same = of != UNSET && of == self.progress.played.load(Ordering::SeqCst);
        (same && of >= self.progress.follows.load(Ordering::SeqCst)).then_some(at)
    }

    pub fn started(&self) -> bool {
        self.progress.started.load(Ordering::Relaxed)
    }

    /// How fast the sound pushed from now on goes through the source.
    pub fn set_speed(&mut self, speed: f64) {
        self.speed = speed;
    }

    pub fn push(
        &mut self,
        media_time: Timestamp,
        generation: u64,
        samples: Vec<f32>,
    ) -> Result<(), Vec<f32>> {
        self.producer
            .push(AudioItem {
                media_time,
                generation,
                follows: self.progress.follows.load(Ordering::SeqCst),
                speed: self.speed,
                samples,
            })
            .map_err(|rtrb::PushError::Full(item)| item.samples)
    }

    /// An emptied buffer returned by the callback, so it never has to free memory.
    pub fn take_buffer(&mut self) -> Vec<f32> {
        self.recycled.pop().unwrap_or_default()
    }

    pub fn is_full(&self) -> bool {
        self.producer.is_full()
    }
}

pub(crate) struct Shared {
    volume: AtomicU32,
    muted: AtomicBool,
}

impl Shared {
    pub(crate) fn new() -> Arc<Shared> {
        Arc::new(Shared {
            volume: AtomicU32::new(1.0f32.to_bits()),
            muted: AtomicBool::new(false),
        })
    }

    /// NaN is ignored: it would poison the smoothed gain until the next reopen.
    /// Gain above 1.0 is not offered because the output is hard-limited at full scale.
    fn set_volume(&self, v: f32) {
        if !v.is_nan() {
            self.volume
                .store(v.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
        }
    }

    fn target(&self) -> f32 {
        if self.muted.load(Ordering::Relaxed) {
            0.0
        } else {
            f32::from_bits(self.volume.load(Ordering::Relaxed))
        }
    }
}

pub(crate) struct Rendered {
    pub(crate) generation: u64,
    pub(crate) media_time: Timestamp,
    /// What the device held before it.
    queued: Queued,
}

/// The sound given to the device last.
#[derive(Clone, Copy)]
struct Played {
    generation: u64,
    /// Source time where it ends, in samples.
    end: i64,
    queued: Queued,
    /// The clock was told that all of it has been heard.
    heard: bool,
}

const QUEUED_PARTS: usize = 8;

/// What the device was given last, by the speed it goes through the source: silence at zero.
/// The device can still hold several speeds. Oldest first; the sound before the first part is
/// taken to have had its speed.
#[derive(Clone, Copy)]
struct Queued {
    parts: [(f64, usize); QUEUED_PARTS],
    len: usize,
}

impl Queued {
    fn new(speed: f64) -> Queued {
        let mut parts = [(0.0, 0); QUEUED_PARTS];
        parts[0].0 = speed;
        Queued { parts, len: 1 }
    }

    fn add(&mut self, speed: f64, frames: usize) {
        let last = &mut self.parts[self.len - 1];
        if last.0 == speed {
            last.1 = last.1.saturating_add(frames);
            return;
        }
        if self.len == QUEUED_PARTS {
            // The two oldest become one that covers as much source.
            let [(a, n), (b, m)] = [self.parts[0], self.parts[1]];
            let frames = n.saturating_add(m);
            let source = a * n as f64 + b * m as f64;
            self.parts.copy_within(1.., 0);
            self.parts[0] = (source / frames.max(1) as f64, frames);
            self.len -= 1;
        }
        self.parts[self.len] = (speed, frames);
        self.len += 1;
    }

    /// Seconds of source in the last `latency` given to the device.
    fn source_secs(&self, latency: Duration, rate: u32) -> f64 {
        let mut left = latency.as_secs_f64();
        let mut source = 0.0;
        for (speed, frames) in self.parts[..self.len].iter().rev() {
            let secs = left.min(*frames as f64 / rate as f64);
            source += secs * speed;
            left -= secs;
        }
        source + left * self.parts[0].0
    }
}

/// Runs on the device callback: no locks held across calls, no allocation, no blocking.
pub(crate) struct Renderer {
    feed: AudioFeed,
    shared: Arc<Shared>,
    channels: usize,
    rate: u32,
    current: Option<(AudioItem, usize)>,
    played: Option<Played>,
    gain: f32,
    coef: f32,
}

impl Renderer {
    pub(crate) fn new(feed: AudioFeed, shared: Arc<Shared>, format: AudioFormat) -> Renderer {
        let gain = shared.target();
        Renderer {
            feed,
            shared,
            channels: format.channels.max(1) as usize,
            rate: format.sample_rate,
            current: None,
            played: None,
            gain,
            coef: 1.0 - (-1.0 / (format.sample_rate as f32 * GAIN_TIME_CONSTANT_SECS)).exp(),
        }
    }

    fn retire(&mut self, item: AudioItem) {
        let mut samples = item.samples;
        samples.clear();
        let _ = self.feed.recycle.push(samples);
    }

    fn source_ticks(&self, t: Timestamp) -> i64 {
        t.rescale(Rational::new(1, self.rate as i32)).pts
    }

    /// The last sound, if `item` is the first of a newer generation that goes on from it.
    fn followed(&self, item: &AudioItem) -> Option<Played> {
        self.played
            .filter(|p| item.generation > p.generation && item.follows <= p.generation)
    }

    /// Samples at the start of `item` that the device was already given.
    fn overlap(&self, item: &AudioItem) -> usize {
        let Some(last) = self.followed(item) else {
            return 0;
        };
        let twice = last.end - self.source_ticks(item.media_time);
        let frames = (twice.max(0) as f64 / item.speed).ceil() as usize;
        (frames * self.channels).min(item.samples.len())
    }

    fn fill(&mut self, out: &mut [f32]) -> Option<Rendered> {
        self.feed.progress.started.store(true, Ordering::Relaxed);
        let current_gen = self.feed.generation.load(Ordering::Acquire);
        let mut first = None;
        let mut filled = 0;
        while filled < out.len() {
            if let Some((item, _)) = &self.current
                && item.generation < current_gen
                && let Some((item, _)) = self.current.take()
            {
                self.retire(item);
            }
            if self.current.is_none() {
                match self.feed.consumer.pop() {
                    Ok(item) if item.generation < current_gen => {
                        self.retire(item);
                        continue;
                    }
                    Ok(item) => {
                        let start = self.overlap(&item);
                        self.current = Some((item, start));
                    }
                    Err(_) => break,
                }
            }
            let Some((item, pos)) = &self.current else {
                break;
            };
            let (pos, speed) = (*pos, item.speed);
            let n = (out.len() - filled).min(item.samples.len() - pos);
            if n > 0 {
                let base = self.source_ticks(item.media_time);
                let source = |samples: usize| {
                    let offset = ((samples / self.channels) as f64 * speed).round() as i64;
                    base.saturating_add(offset)
                };
                let mut queued = match self.played {
                    Some(p) if p.generation == item.generation => p.queued,
                    _ => self.followed(item).map_or(Queued::new(speed), |p| p.queued),
                };
                first.get_or_insert(Rendered {
                    generation: item.generation,
                    media_time: Timestamp::new(source(pos), Rational::new(1, self.rate as i32)),
                    queued,
                });
                queued.add(speed, n / self.channels);
                self.played = Some(Played {
                    generation: item.generation,
                    end: source(pos + n),
                    queued,
                    heard: false,
                });
            }
            out[filled..filled + n].copy_from_slice(&item.samples[pos..pos + n]);
            filled += n;
            if let Some((item, at)) = self.current.take() {
                if at + n >= item.samples.len() {
                    self.retire(item);
                } else {
                    self.current = Some((item, at + n));
                }
            }
        }
        out[filled..].fill(0.0);
        if let Some(p) = &mut self.played {
            if filled < out.len() {
                p.queued.add(0.0, (out.len() - filled) / self.channels);
            }
            let shared = &self.feed.progress;
            if first.is_some() {
                let end = Timestamp::new(p.end, Rational::new(1, self.rate as i32));
                shared.played.store(UNSET, Ordering::SeqCst);
                shared
                    .played_us
                    .store(end.rescale(MICROS).pts, Ordering::SeqCst);
                shared.played.store(p.generation, Ordering::SeqCst);
            }
        }
        self.apply_gain(out);
        first
    }

    /// Nothing new is played, but the sound before it is still being heard: the clock follows it
    /// to its end, whatever speed is set now.
    fn report_rest(&mut self, before: Played, latency: Duration) {
        let generation = self.feed.generation.load(Ordering::Acquire);
        let goes_on = self.feed.progress.follows.load(Ordering::SeqCst) <= before.generation;
        if before.heard || !goes_on {
            return;
        }
        let behind = before.queued.source_secs(latency, self.rate);
        let ticks = (behind * self.rate as f64).round() as i64;
        let at = Timestamp::new(
            before.end.saturating_sub(ticks),
            Rational::new(1, self.rate as i32),
        );
        self.feed.clock.audio_progress(generation, at);
        if let Some(p) = &mut self.played {
            p.heard = ticks == 0;
        }
    }

    fn apply_gain(&mut self, out: &mut [f32]) {
        let target = self.shared.target();
        for frame in out.chunks_mut(self.channels) {
            self.gain += (target - self.gain) * self.coef;
            for s in frame {
                *s = (*s * self.gain).clamp(-1.0, 1.0);
            }
        }
        if (target - self.gain).abs() < 1e-6 {
            self.gain = target;
        }
    }

    /// `latency` is how long until `out` is heard.
    pub(crate) fn fill_report(&mut self, out: &mut [f32], latency: Duration) -> Option<Rendered> {
        let before = self.played;
        let mut rendered = self.fill(out);
        if let Some(r) = rendered.as_mut() {
            let behind = r.queued.source_secs(latency, self.rate);
            let tb = r.media_time.tb;
            let ticks = (behind * tb.den as f64 / tb.num as f64).round() as i64;
            r.media_time = Timestamp::new(r.media_time.pts.saturating_sub(ticks), tb);
        }
        if let Some(r) = &rendered {
            self.feed.clock.audio_progress(r.generation, r.media_time);
        } else if let Some(before) = before {
            self.report_rest(before, latency);
        }
        rendered
    }
}

pub trait AudioBackend: Send {
    /// On the system default a failed open goes on listening: `AudioFeed::on_default_moved` is
    /// called until the next `open` or `close`.
    fn open(
        &mut self,
        settings: &AudioSettings,
        feed: AudioFeed,
    ) -> Result<OpenedAudio, MessageKey>;
    fn set_volume(&mut self, v: f32);
    fn set_muted(&mut self, muted: bool);
    fn close(&mut self);
    /// Ends an `open` that waits for the system, for good and from any thread.
    fn interrupter(&self) -> Interrupter {
        Box::new(|| {})
    }
}

pub type Interrupter = Box<dyn Fn() + Send + Sync>;

#[derive(Clone, Debug)]
pub struct NullEntry {
    pub media_time: Option<Timestamp>,
    pub samples: Vec<f32>,
}

pub struct NullBackend {
    shared: Arc<Shared>,
    log: Arc<Mutex<Vec<NullEntry>>>,
    lost: Option<Arc<Lost>>,
    stillborn: bool,
    fails: bool,
    moving: bool,
    moves_itself: bool,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Default for NullBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl NullBackend {
    pub fn new() -> NullBackend {
        NullBackend {
            shared: Shared::new(),
            log: Arc::new(Mutex::new(Vec::new())),
            lost: None,
            stillborn: false,
            fails: false,
            moving: false,
            moves_itself: false,
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
        }
    }

    /// Devices opened from now on are gone before they take any sound.
    pub fn lose_on_open(&mut self) {
        self.stillborn = true;
    }

    /// From now on no device opens. `move_default` still reports, as a listener left behind does.
    pub fn fail_on_open(&mut self) {
        self.fails = true;
    }

    /// Devices opened from now on report a moved default before they ask for sound.
    pub fn move_on_open(&mut self) {
        self.moving = true;
    }

    /// Devices opened from now on can move the default by being taken, as a hog on macOS does.
    pub fn moves_default_itself(&mut self) {
        self.moves_itself = true;
    }

    /// The system default changes while the device stays.
    pub fn move_default(&self) {
        if let Some(lost) = &self.lost {
            lost.moved();
        }
    }

    pub fn lose_device(&self) {
        if let Some(lost) = &self.lost {
            lost.fire();
        }
    }

    pub fn log(&self) -> Vec<NullEntry> {
        self.log.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl AudioBackend for NullBackend {
    fn open(
        &mut self,
        settings: &AudioSettings,
        feed: AudioFeed,
    ) -> Result<OpenedAudio, MessageKey> {
        self.close();
        let format = AudioFormat {
            sample_rate: settings.sample_rate.unwrap_or(DEFAULT_NULL_RATE),
            channels: NULL_CHANNELS,
        };
        self.lost = Some(feed.lost.clone());
        self.stop = Arc::new(AtomicBool::new(false));
        let stop = self.stop.clone();
        let log = self.log.clone();
        let lost = feed.lost.clone();
        if self.stillborn {
            lost.fire();
        }
        if self.moves_itself {
            lost.system_moves_default();
        }
        if self.moving {
            lost.moved();
        }
        if self.fails {
            lost.given_up();
            return Err(MessageKey::AudioNoDevice);
        }
        let mut renderer = Renderer::new(feed, self.shared.clone(), format);
        self.thread = Some(thread::spawn(move || {
            let start = Instant::now();
            let mut delivered = 0u64;
            while !stop.load(Ordering::Acquire) && !lost.fired.load(Ordering::SeqCst) {
                let due = (start.elapsed().as_secs_f64() * format.sample_rate as f64) as u64;
                if due > delivered {
                    let frames = (due - delivered) as usize;
                    let mut buf = vec![0.0f32; frames * format.channels as usize];
                    let rendered = renderer.fill_report(&mut buf, Duration::ZERO);
                    log.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(NullEntry {
                            media_time: rendered.map(|r| r.media_time),
                            samples: buf,
                        });
                    delivered = due;
                }
                thread::sleep(Duration::from_millis(5));
            }
        }));
        Ok(OpenedAudio::shared(
            format,
            settings.bit_depth.unwrap_or(BitDepth::F32),
        ))
    }

    fn set_volume(&mut self, v: f32) {
        self.shared.set_volume(v);
    }

    fn set_muted(&mut self, muted: bool) {
        self.shared.muted.store(muted, Ordering::Relaxed);
    }

    fn close(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for NullBackend {
    fn drop(&mut self) {
        self.close();
    }
}

fn device_name(device: &cpal::Device) -> Option<String> {
    device.description().ok().map(|d| d.name().to_string())
}

fn platform_driver() -> Option<Arc<dyn HwDriver>> {
    #[cfg(target_os = "macos")]
    return Some(Arc::new(coreaudio::CoreAudio));
    #[cfg(windows)]
    return Some(Arc::new(wasapi::Wasapi));
    #[cfg(not(any(target_os = "macos", windows)))]
    None
}

/// Call once at startup. macOS keeps a changed device format after a crash, so
/// changes are noted in `journal` and leftovers undone here. Windows needs neither.
pub fn recover_devices(journal: &Path) {
    #[cfg(target_os = "macos")]
    coreaudio::recover(recovery::Journal(journal.to_path_buf()));
    #[cfg(not(target_os = "macos"))]
    let _ = journal;
}

/// Without a sound server ALSA lists every plugin of every card, most of them
/// unusable, so there is only the default.
#[cfg(target_os = "linux")]
pub fn list_devices() -> Vec<DeviceInfo> {
    pulse::list_devices()
}

#[cfg(not(target_os = "linux"))]
pub fn list_devices() -> Vec<DeviceInfo> {
    let host = cpal::default_host();
    let driver = platform_driver();
    let default_name = driver
        .as_ref()
        .and_then(|d| d.default_name())
        .or_else(|| host.default_output_device().and_then(|d| device_name(&d)));
    let Ok(devices) = host.output_devices() else {
        return Vec::new();
    };
    let mut default_taken = false;
    let mut out = Vec::new();
    for device in devices {
        let Some(name) = device_name(&device) else {
            continue;
        };
        let Ok(config) = device.default_output_config() else {
            continue;
        };
        let hw = driver
            .as_ref()
            .and_then(|d| d.device(Some(&name)).ok())
            .unwrap_or_default();
        let choice = |f: &format::HwFormat| DeviceFormat {
            rate: f.rate,
            depth: f.layout.depth(),
        };
        let current = hw.current.as_ref().map(choice).or_else(|| {
            Some(DeviceFormat {
                rate: config.sample_rate(),
                depth: BitDepth::from_cpal(config.sample_format())?,
            })
        });
        let formats: BTreeSet<_> = hw.formats.iter().map(choice).collect();
        let is_default = !default_taken && default_name.as_deref() == Some(name.as_str());
        default_taken |= is_default;
        out.push(DeviceInfo {
            name,
            is_default,
            current,
            formats: formats.into_iter().collect(),
        });
    }
    out
}

fn build_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    mut renderer: Renderer,
    lost: Arc<Lost>,
) -> Result<cpal::Stream, cpal::BuildStreamError>
where
    T: SizedSample + FromSample<f32> + Send + 'static,
{
    let channels = config.channels as usize;
    let mut scratch = vec![0.0f32; SCRATCH_FRAMES * channels];
    device.build_output_stream(
        config,
        move |data: &mut [T], info| {
            let at = info.timestamp();
            let latency = at.playback.duration_since(&at.callback).unwrap_or_default();
            let mut reported = false;
            for chunk in data.chunks_mut(scratch.len()) {
                let buf = &mut scratch[..chunk.len()];
                let rendered = if reported {
                    renderer.fill(buf)
                } else {
                    renderer.fill_report(buf, latency)
                };
                reported |= rendered.is_some();
                for (o, s) in chunk.iter_mut().zip(buf.iter()) {
                    *o = T::from_sample(*s);
                }
            }
        },
        move |err| {
            if matches!(
                err,
                StreamError::DeviceNotAvailable | StreamError::StreamInvalidated
            ) {
                lost.fire();
            }
        },
        None,
    )
}

fn resolve_device<D>(
    requested: Option<&str>,
    default: Option<D>,
    find: impl FnOnce(&str) -> Option<D>,
) -> Result<D, MessageKey> {
    match requested {
        None => default.ok_or(MessageKey::AudioNoDevice),
        Some(name) => find(name).ok_or(MessageKey::AudioDeviceNotFound),
    }
}

/// Why no output opened.
struct Failed {
    key: MessageKey,
    /// Reports a moved default until it is dropped, on the thread that made it.
    listener: Option<Box<dyn Any>>,
}

impl From<MessageKey> for Failed {
    fn from(key: MessageKey) -> Failed {
        Failed {
            key,
            listener: None,
        }
    }
}

/// Plays through the system mixer. The stream is kept on the thread that made it
/// because `cpal::Stream` is not `Send` on every platform.
trait Mixer: Send + Sync {
    fn open(
        &self,
        device: Option<&str>,
        feed: AudioFeed,
        shared: Arc<Shared>,
    ) -> Result<(Box<dyn Any>, OpenedAudio), Failed>;
    fn interrupter(&self) -> Interrupter {
        Box::new(|| {})
    }
}

struct CpalMixer {
    #[cfg(target_os = "linux")]
    line: Arc<pulse::Line>,
}

impl CpalMixer {
    fn new() -> CpalMixer {
        CpalMixer {
            #[cfg(target_os = "linux")]
            line: Arc::new(pulse::Line::new()),
        }
    }
}

/// Through cpal, on the device it calls the default, or on one by name.
fn open_cpal(
    name: Option<&str>,
    feed: AudioFeed,
    shared: Arc<Shared>,
) -> Result<(cpal::Stream, OpenedAudio), MessageKey> {
    let host = cpal::default_host();
    let device = resolve_device(name, host.default_output_device(), |name| {
        host.output_devices()
            .ok()?
            .find(|d| device_name(d).as_deref() == Some(name))
    })?;
    let default = device
        .default_output_config()
        .map_err(|_| MessageKey::AudioOpenFailed)?;
    let depth = BitDepth::from_cpal(default.sample_format()).ok_or(MessageKey::AudioOpenFailed)?;
    let config = default.config();
    let format = AudioFormat {
        sample_rate: config.sample_rate,
        channels: config.channels,
    };
    let lost = feed.lost.clone();
    let renderer = Renderer::new(feed, shared, format);
    let stream = match default.sample_format() {
        SampleFormat::I16 => build_stream::<i16>(&device, &config, renderer, lost),
        SampleFormat::I24 => build_stream::<cpal::I24>(&device, &config, renderer, lost),
        SampleFormat::I32 => build_stream::<i32>(&device, &config, renderer, lost),
        _ => build_stream::<f32>(&device, &config, renderer, lost),
    }
    .map_err(|_| MessageKey::AudioOpenFailed)?;
    stream.play().map_err(|_| MessageKey::AudioOpenFailed)?;
    Ok((stream, OpenedAudio::shared(format, depth)))
}

impl Mixer for CpalMixer {
    #[cfg(target_os = "linux")]
    fn open(
        &self,
        name: Option<&str>,
        feed: AudioFeed,
        shared: Arc<Shared>,
    ) -> Result<(Box<dyn Any>, OpenedAudio), Failed> {
        match self.line.begin() {
            Some(client) => return pulse::open(&self.line, client, name, feed, shared),
            None if !self.line.in_use() => return Err(MessageKey::AudioOpenFailed.into()),
            None => {}
        }
        let (stream, opened) = open_cpal(name, feed, shared)?;
        Ok((Box::new(stream), opened))
    }

    // cpal stops a stream on the default device without a word when that device goes away, and
    // keeps it there when the default moves.
    #[cfg(target_os = "macos")]
    fn open(
        &self,
        name: Option<&str>,
        feed: AudioFeed,
        shared: Arc<Shared>,
    ) -> Result<(Box<dyn Any>, OpenedAudio), Failed> {
        let watch = coreaudio::watch_output(name, feed.lost.clone());
        match open_cpal(name, feed, shared) {
            Ok((stream, opened)) => Ok((Box::new((watch, stream)), opened)),
            Err(key) => Err(Failed {
                key,
                listener: (watch.filter(|_| name.is_none()))
                    .map(|w| -> Box<dyn Any> { Box::new(w.without_stream()) }),
            }),
        }
    }

    // cpal keeps the stream on the device that was the default when it was opened.
    #[cfg(windows)]
    fn open(
        &self,
        name: Option<&str>,
        feed: AudioFeed,
        shared: Arc<Shared>,
    ) -> Result<(Box<dyn Any>, OpenedAudio), Failed> {
        let watch = match name {
            None => wasapi::watch_default(feed.lost.clone()),
            Some(_) => None,
        };
        match open_cpal(name, feed, shared) {
            // The stream goes first: the watch may take COM down with it.
            Ok((stream, opened)) => Ok((Box::new((stream, watch)), opened)),
            Err(key) => Err(Failed {
                key,
                listener: watch.map(|w| -> Box<dyn Any> { Box::new(w) }),
            }),
        }
    }

    #[cfg(target_os = "linux")]
    fn interrupter(&self) -> Interrupter {
        let line = self.line.clone();
        Box::new(move || line.quit())
    }
}

/// Why exclusive mode was refused, and the feed to hand to the mixer instead.
type Refused = Box<(Option<AudioFeed>, MessageKey)>;

fn open_exclusive(
    driver: &dyn HwDriver,
    settings: &AudioSettings,
    mut feed: AudioFeed,
    shared: &Arc<Shared>,
) -> Result<(Box<dyn HwStream>, OpenedAudio), Refused> {
    let name = settings.device.as_deref();
    let message = |e| match e {
        HwError::Busy => MessageKey::AudioExclusiveBusy,
        HwError::NotFound | HwError::Failed => MessageKey::AudioExclusiveFailed,
    };
    let device = match driver.device(name) {
        Ok(d) => d,
        Err(e) => return Err(Box::new((Some(feed), message(e)))),
    };
    let Some(selected) = format::select(
        &device.formats,
        settings.sample_rate,
        settings.bit_depth,
        device.current,
    ) else {
        return Err(Box::new((Some(feed), MessageKey::AudioExclusiveFailed)));
    };
    let mut refused = HwError::Failed;
    for hw in selected.candidates {
        let format = AudioFormat {
            sample_rate: hw.rate,
            channels: hw.channels,
        };
        let depth = hw.layout.depth();
        let source: SharedSource = Arc::new(Mutex::new(Source {
            renderer: Renderer::new(feed, shared.clone(), format),
            dither: (depth == BitDepth::I16).then(Dither::new),
        }));
        match driver.open(name, hw, source.clone()) {
            Ok(stream) => {
                let opened = OpenedAudio {
                    rate_fell_back: selected.rate_fell_back,
                    depth_fell_back: selected.depth_fell_back,
                    exclusive: true,
                    ..OpenedAudio::shared(format, depth)
                };
                return Ok((stream, opened));
            }
            Err(e) => refused = e,
        }
        let Some(source) = Arc::into_inner(source) else {
            return Err(Box::new((None, message(refused))));
        };
        feed = source
            .into_inner()
            .unwrap_or_else(|e| e.into_inner())
            .renderer
            .feed;
        if refused == HwError::Busy {
            break;
        }
    }
    Err(Box::new((Some(feed), message(refused))))
}

/// Exclusive mode when asked for and possible, the system mixer otherwise.
fn open_output(
    mixer: &dyn Mixer,
    driver: Option<&dyn HwDriver>,
    settings: &AudioSettings,
    mut feed: AudioFeed,
    shared: Arc<Shared>,
) -> Result<(Box<dyn Any>, OpenedAudio), Failed> {
    let mut fallback = None;
    // Without a driver the setting is not shown, so a stored one is not worth a notice.
    if settings.exclusive
        && let Some(driver) = driver
    {
        match open_exclusive(driver, settings, feed, &shared) {
            Ok((stream, opened)) => return Ok((Box::new(stream), opened)),
            Err(refused) => {
                let (back, why) = *refused;
                feed = back.ok_or(MessageKey::AudioOpenFailed)?;
                fallback = Some(why);
            }
        }
    }
    let (stream, mut opened) = mixer.open(settings.device.as_deref(), feed, shared)?;
    opened.fallback = fallback;
    Ok((stream, opened))
}

pub struct CpalBackend {
    shared: Arc<Shared>,
    mixer: Arc<dyn Mixer>,
    driver: Option<Arc<dyn HwDriver>>,
    close_tx: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Default for CpalBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl CpalBackend {
    pub fn new() -> CpalBackend {
        CpalBackend::with(Arc::new(CpalMixer::new()), platform_driver())
    }

    fn with(mixer: Arc<dyn Mixer>, driver: Option<Arc<dyn HwDriver>>) -> CpalBackend {
        CpalBackend {
            shared: Shared::new(),
            mixer,
            driver,
            close_tx: None,
            thread: None,
        }
    }
}

impl AudioBackend for CpalBackend {
    /// The stream, or the listener a failed open leaves, is created and dropped on its own thread.
    fn open(
        &mut self,
        settings: &AudioSettings,
        feed: AudioFeed,
    ) -> Result<OpenedAudio, MessageKey> {
        self.close();
        let settings = settings.clone();
        let shared = self.shared.clone();
        let mixer = self.mixer.clone();
        let driver = self.driver.clone();
        let (result_tx, result_rx) = mpsc::channel();
        let (close_tx, close_rx) = mpsc::channel::<()>();
        let thread = thread::spawn(move || {
            match open_output(mixer.as_ref(), driver.as_deref(), &settings, feed, shared) {
                Ok((stream, opened)) => {
                    let _ = result_tx.send(Ok(opened));
                    let _ = close_rx.recv();
                    drop(stream);
                }
                Err(Failed { key, listener }) => {
                    let _ = result_tx.send(Err(key));
                    if let Some(listener) = listener {
                        let _ = close_rx.recv();
                        drop(listener);
                    }
                }
            }
        });
        self.close_tx = Some(close_tx);
        self.thread = Some(thread);
        result_rx.recv().unwrap_or(Err(MessageKey::AudioOpenFailed))
    }

    fn set_volume(&mut self, v: f32) {
        self.shared.set_volume(v);
    }

    fn set_muted(&mut self, muted: bool) {
        self.shared.muted.store(muted, Ordering::Relaxed);
    }

    fn close(&mut self) {
        if let Some(tx) = self.close_tx.take() {
            let _ = tx.send(());
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }

    fn interrupter(&self) -> Interrupter {
        self.mixer.interrupter()
    }
}

impl Drop for CpalBackend {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_default_device_is_no_device_not_device_not_found() {
        let none = || -> Option<u8> { None };
        assert_eq!(
            resolve_device(None, none(), |_| None),
            Err(MessageKey::AudioNoDevice)
        );
    }

    #[test]
    fn a_missing_named_device_is_not_found() {
        assert_eq!(
            resolve_device(Some("gone"), Some(1u8), |_| None),
            Err(MessageKey::AudioDeviceNotFound)
        );
    }

    #[test]
    fn devices_resolve_by_name_or_default() {
        assert_eq!(resolve_device(None, Some(1u8), |_| None), Ok(1));
        assert_eq!(resolve_device(Some("x"), None, |_| Some(2u8)), Ok(2));
    }

    fn renderer(capacity: usize) -> (AudioWriter, Renderer) {
        let (writer, feed) = AudioFeed::new(PlaybackClock::new(), capacity, Box::new(|| {}));
        let format = AudioFormat {
            sample_rate: 48_000,
            channels: 2,
        };
        (writer, Renderer::new(feed, Shared::new(), format))
    }

    fn at_ms(ms: i64) -> Timestamp {
        Timestamp::new(ms, Rational::new(1, 1000))
    }

    #[test]
    fn output_latency_is_taken_off_the_reported_media_time() {
        for (speed, want) in [(1.0, 800), (2.0, 600)] {
            let (mut writer, mut r) = renderer(4);
            writer.set_speed(speed);
            writer.push(at_ms(1000), 0, vec![0.0; 960]).unwrap();
            let got = r
                .fill_report(&mut [0.0; 96], Duration::from_millis(200))
                .unwrap();
            assert_eq!(got.media_time.rescale(Rational::new(1, 1000)).pts, want);
        }
    }

    /// Renders `ms` of sound and returns the source time it starts at.
    fn play_ms(r: &mut Renderer, ms: usize, latency: u64) -> i64 {
        let mut out = vec![0.0; ms * 48 * 2];
        let got = r.fill_report(&mut out, Duration::from_millis(latency));
        got.unwrap().media_time.rescale(Rational::new(1, 1000)).pts
    }

    #[test]
    fn sound_goes_on_where_it_was_after_a_speed_change() {
        let (mut writer, mut r) = renderer(8);
        writer.push(at_ms(1000), 0, vec![0.0; 9600]).unwrap();
        assert_eq!(play_ms(&mut r, 60, 0), 1000);
        // The clock was behind what the device already had: the new sound starts there.
        writer.continue_generation(1);
        writer.set_speed(2.0);
        for start in [1020, 1040, 1060] {
            writer.push(at_ms(start), 1, vec![0.0; 960]).unwrap();
        }
        assert_eq!(play_ms(&mut r, 5, 0), 1060);
        assert_eq!(play_ms(&mut r, 5, 0), 1070);
    }

    #[test]
    fn sound_after_a_seek_or_a_pause_starts_where_it_was_sent() {
        let (mut writer, mut r) = renderer(8);
        writer.push(at_ms(1000), 0, vec![0.0; 9600]).unwrap();
        assert_eq!(play_ms(&mut r, 60, 0), 1000);
        writer.set_generation(1);
        writer.continue_generation(2);
        writer.push(at_ms(500), 2, vec![0.0; 960]).unwrap();
        assert_eq!(play_ms(&mut r, 5, 0), 500);
    }

    #[test]
    fn a_new_speed_does_not_move_the_time_of_sound_made_at_the_old_one() {
        let (mut writer, mut r) = renderer(8);
        writer.push(at_ms(1000), 0, vec![0.0; 9600]).unwrap();
        assert_eq!(play_ms(&mut r, 20, 0), 1000);
        r.feed.clock.set_speed(2.0);
        assert_eq!(play_ms(&mut r, 20, 10), 1010);
        // 30 ms of latency are 10 ms of the new speed and 20 ms of the old.
        writer.continue_generation(1);
        writer.set_speed(2.0);
        writer.push(at_ms(1040), 1, vec![0.0; 9600]).unwrap();
        assert_eq!(play_ms(&mut r, 10, 30), 1010);
        assert_eq!(play_ms(&mut r, 10, 30), 1020);
    }

    /// The clock starts generation `generation` at `ms`, as a speed change does.
    fn restart(writer: &mut AudioWriter, r: &Renderer, generation: u64, ms: i64, speed: f64) {
        r.feed.clock.set_speed(speed);
        r.feed.clock.reset(at_ms(ms), generation);
        r.feed.clock.play();
        writer.continue_generation(generation);
        writer.set_speed(speed);
    }

    fn heard_ms(r: &Renderer) -> Option<i64> {
        let at = r.feed.clock.audio_heard()?;
        Some(at.rescale(Rational::new(1, 1000)).pts)
    }

    #[test]
    fn every_speed_the_device_still_holds_counts() {
        let (mut writer, mut r) = renderer(8);
        let latency = Duration::from_millis(200);
        restart(&mut writer, &r, 0, 0, 4.0);
        writer.push(at_ms(0), 0, vec![0.0; 300 * 96]).unwrap();
        r.fill_report(&mut [0.0; 300 * 96], latency);
        restart(&mut writer, &r, 1, 400, 2.0);
        writer.push(at_ms(1200), 1, vec![0.0; 10 * 96]).unwrap();
        r.fill_report(&mut [0.0; 10 * 96], latency);
        assert_eq!(heard_ms(&r), Some(400));
        restart(&mut writer, &r, 2, 440, 1.0);
        writer.push(at_ms(1220), 2, vec![0.0; 300 * 96]).unwrap();
        r.fill_report(&mut [0.0; 10 * 96], latency);
        // 190 ms at 4x, 10 ms at 2x.
        assert_eq!(heard_ms(&r), Some(1220 - 760 - 20));
        r.fill_report(&mut [0.0; 100 * 96], latency);
        assert_eq!(heard_ms(&r), Some(1230 - 720 - 20 - 10));
    }

    #[test]
    fn more_speeds_than_parts_still_cover_the_same_source() {
        let mut queued = Queued::new(1.0);
        let mut source = 0.0;
        for i in 0..20 {
            let speed = [1.0, 4.0, 0.0, 0.5][i % 4];
            queued.add(speed, 480);
            source += speed * 0.01;
        }
        let got = queued.source_secs(Duration::from_millis(200), 48_000);
        assert!((got - source).abs() < 1e-9, "{got} {source}");
    }

    #[test]
    fn the_clock_follows_the_sound_still_in_the_device_to_its_end() {
        let (mut writer, mut r) = renderer(8);
        let latency = Duration::from_millis(200);
        restart(&mut writer, &r, 0, 0, 4.0);
        writer.push(at_ms(0), 0, vec![0.0; 300 * 96]).unwrap();
        r.fill_report(&mut [0.0; 300 * 96], latency);
        // Slowed down at the end of the file: no sound follows.
        restart(&mut writer, &r, 1, 400, 0.25);
        let mut heard = Vec::new();
        for _ in 0..5 {
            assert!(r.fill_report(&mut [0.0; 50 * 96], latency).is_none());
            heard.push(heard_ms(&r).unwrap());
        }
        assert_eq!(heard, [400, 600, 800, 1000, 1200]);
        // From there it runs on by itself, and a seek is not disturbed by the old sound.
        restart(&mut writer, &r, 2, 1200, 0.25);
        r.fill_report(&mut [0.0; 50 * 96], latency);
        assert_eq!(heard_ms(&r), None);
        writer.push(at_ms(1200), 2, vec![0.0; 50 * 96]).unwrap();
        r.fill_report(&mut [0.0; 50 * 96], latency);
        writer.set_generation(3);
        r.feed.clock.reset(at_ms(100), 3);
        r.feed.clock.play();
        r.fill_report(&mut [0.0; 50 * 96], latency);
        assert_eq!(heard_ms(&r), None);
    }

    #[test]
    fn the_ring_keeps_order_and_recycles_past_its_capacity() {
        let (mut writer, mut r) = renderer(4);
        let mut out = [0.0; 8];
        for i in 0..20 {
            let mut buf = writer.take_buffer();
            buf.extend_from_slice(&[i as f32 / 32.0; 8]);
            writer.push(at_ms(i), 0, buf).unwrap();
            if i % 3 == 2 {
                for j in i - 2..=i {
                    r.fill(&mut out);
                    assert_eq!(out[7], j as f32 / 32.0);
                }
            }
        }
        assert!(writer.take_buffer().capacity() >= 8);
    }

    use std::sync::atomic::AtomicUsize;

    use super::device::{HwDevice, HwError, HwStream, SharedSource};
    use super::format::{HwFormat, SampleLayout};

    type Log = Arc<Mutex<Vec<String>>>;

    fn note(log: &Log, what: impl Into<String>) {
        log.lock().unwrap().push(what.into());
    }

    struct Held(Log);
    impl HwStream for Held {}
    impl Drop for Held {
        fn drop(&mut self) {
            note(&self.0, "release");
        }
    }

    #[derive(Default)]
    struct FakeDriver {
        log: Log,
        refuse: Option<HwError>,
        refuse_layout: Option<SampleLayout>,
        current: Option<HwFormat>,
        source: Arc<Mutex<Option<SharedSource>>>,
    }

    fn hw(rate: u32, layout: SampleLayout) -> HwFormat {
        HwFormat {
            rate,
            channels: 2,
            layout,
        }
    }

    impl HwDriver for FakeDriver {
        fn device(&self, _: Option<&str>) -> Result<HwDevice, HwError> {
            use SampleLayout::*;
            Ok(HwDevice {
                formats: vec![hw(48_000, I16), hw(96_000, I24In32), hw(96_000, I24Packed)],
                current: self.current,
            })
        }

        fn open(
            &self,
            _: Option<&str>,
            format: HwFormat,
            source: SharedSource,
        ) -> Result<Box<dyn HwStream>, HwError> {
            note(
                &self.log,
                format!("hold {} {:?}", format.rate, format.layout),
            );
            if let Some(e) = self.refuse {
                return Err(e);
            }
            if self.refuse_layout == Some(format.layout) {
                return Err(HwError::Failed);
            }
            *self.source.lock().unwrap() = Some(source);
            Ok(Box::new(Held(self.log.clone())))
        }
    }

    struct FakeMixer {
        log: Log,
        feed: Arc<Mutex<Option<AudioFeed>>>,
        /// Fails and leaves a listener.
        fails: bool,
    }

    /// COM and the listeners of a system want to be let go of where they were made.
    struct Listening(Log, thread::ThreadId);

    impl Drop for Listening {
        fn drop(&mut self) {
            assert_eq!(thread::current().id(), self.1);
            note(&self.0, "deaf");
        }
    }

    impl Mixer for FakeMixer {
        fn open(
            &self,
            _: Option<&str>,
            feed: AudioFeed,
            _: Arc<Shared>,
        ) -> Result<(Box<dyn Any>, OpenedAudio), Failed> {
            note(&self.log, "mix");
            *self.feed.lock().unwrap() = Some(feed);
            if self.fails {
                let listener = Listening(self.log.clone(), thread::current().id());
                return Err(Failed {
                    key: MessageKey::AudioNoDevice,
                    listener: Some(Box::new(listener)),
                });
            }
            let format = AudioFormat {
                sample_rate: 44_100,
                channels: 2,
            };
            Ok((Box::new(()), OpenedAudio::shared(format, BitDepth::F32)))
        }
    }

    struct Fake {
        backend: CpalBackend,
        log: Log,
        source: Arc<Mutex<Option<SharedSource>>>,
        mixed: Arc<Mutex<Option<AudioFeed>>>,
    }

    fn fake(driver: FakeDriver) -> Fake {
        fake_with(driver, false)
    }

    fn fake_with(driver: FakeDriver, fails: bool) -> Fake {
        let log = driver.log.clone();
        let source = driver.source.clone();
        let mixed = Arc::new(Mutex::new(None));
        let mixer = FakeMixer {
            log: log.clone(),
            feed: mixed.clone(),
            fails,
        };
        Fake {
            backend: CpalBackend::with(Arc::new(mixer), Some(Arc::new(driver))),
            log,
            source,
            mixed,
        }
    }

    fn feed() -> (AudioWriter, AudioFeed, Arc<AtomicUsize>) {
        let lost = Arc::new(AtomicUsize::new(0));
        let count = lost.clone();
        let (writer, feed) = AudioFeed::new(
            PlaybackClock::new(),
            4,
            Box::new(move || {
                count.fetch_add(1, Ordering::SeqCst);
            }),
        );
        (writer, feed, lost)
    }

    fn exclusive(rate: Option<u32>, depth: Option<BitDepth>) -> AudioSettings {
        AudioSettings {
            device: None,
            sample_rate: rate,
            bit_depth: depth,
            exclusive: true,
        }
    }

    fn log_of(f: &Fake) -> Vec<String> {
        f.log.lock().unwrap().clone()
    }

    #[test]
    fn without_the_override_the_hardware_is_left_alone() {
        let mut f = fake(FakeDriver::default());
        let settings = AudioSettings {
            exclusive: false,
            ..exclusive(Some(96_000), Some(BitDepth::I24))
        };
        let got = f.backend.open(&settings, feed().1).unwrap();
        assert!(!got.exclusive);
        assert_eq!(got.fallback, None);
        assert_eq!(log_of(&f), ["mix"]);
    }

    #[test]
    fn a_failed_open_listens_until_the_next_open_or_close() {
        let mut f = fake_with(FakeDriver::default(), true);
        let settings = AudioSettings::default();
        let got = f.backend.open(&settings, feed().1);
        assert_eq!(got, Err(MessageKey::AudioNoDevice));
        assert_eq!(log_of(&f), ["mix"]);
        assert!(f.backend.open(&settings, feed().1).is_err());
        assert_eq!(log_of(&f), ["mix", "deaf", "mix"]);
        f.backend.close();
        assert_eq!(log_of(&f), ["mix", "deaf", "mix", "deaf"]);
        assert!(f.backend.open(&settings, feed().1).is_err());
        drop(f.backend);
        assert_eq!(f.log.lock().unwrap().last().unwrap(), "deaf");
    }

    #[test]
    fn a_default_is_news_after_there_was_none() {
        let mut seen = Seen(Some(1));
        let news: Vec<bool> = [Some(1), None, None, Some(1), Some(1), Some(2), Some(1)]
            .into_iter()
            .map(|now| seen.moves_to(now))
            .collect();
        assert_eq!(news, [false, false, false, true, false, true, true]);
        assert!(Seen(None).moves_to(Some(1)));
    }

    #[test]
    fn the_override_holds_the_chosen_format_until_close() {
        let mut f = fake(FakeDriver::default());
        let settings = exclusive(Some(96_000), Some(BitDepth::I24));
        let got = f.backend.open(&settings, feed().1).unwrap();
        assert!(got.exclusive);
        assert_eq!(got.fallback, None);
        assert_eq!(
            (got.format.sample_rate, got.bit_depth),
            (96_000, BitDepth::I24)
        );
        assert_eq!(log_of(&f), ["hold 96000 I24In32"]);
        f.source.lock().unwrap().take();
        f.backend.close();
        assert_eq!(log_of(&f), ["hold 96000 I24In32", "release"]);
    }

    #[test]
    fn reopening_releases_the_device_first() {
        let mut f = fake(FakeDriver::default());
        let settings = exclusive(Some(48_000), None);
        f.backend.open(&settings, feed().1).unwrap();
        f.backend.open(&settings, feed().1).unwrap();
        drop(f.backend);
        assert_eq!(
            *f.log.lock().unwrap(),
            ["hold 48000 I16", "release", "hold 48000 I16", "release"]
        );
    }

    #[test]
    fn a_refused_layout_tries_the_other_one_of_the_same_depth() {
        let mut f = fake(FakeDriver {
            refuse_layout: Some(SampleLayout::I24In32),
            ..FakeDriver::default()
        });
        let got = f
            .backend
            .open(&exclusive(Some(96_000), Some(BitDepth::I24)), feed().1)
            .unwrap();
        assert!(got.exclusive);
        assert_eq!(log_of(&f), ["hold 96000 I24In32", "hold 96000 I24Packed"]);
    }

    #[test]
    fn a_busy_device_falls_back_to_the_mixer_with_the_same_feed() {
        let mut f = fake(FakeDriver {
            refuse: Some(HwError::Busy),
            ..FakeDriver::default()
        });
        let (mut writer, feed, _) = feed();
        let got = f
            .backend
            .open(&exclusive(Some(96_000), Some(BitDepth::I24)), feed)
            .unwrap();
        assert!(!got.exclusive);
        assert_eq!(got.fallback, Some(MessageKey::AudioExclusiveBusy));
        assert_eq!(got.format.sample_rate, 44_100);
        assert_eq!(log_of(&f), ["hold 96000 I24In32", "mix"]);
        writer.push(at_ms(0), 0, vec![0.0; 4]).unwrap();
        assert_eq!(
            f.mixed.lock().unwrap().as_mut().unwrap().consumer.slots(),
            1
        );
    }

    #[test]
    fn a_device_that_refuses_every_format_falls_back() {
        let mut f = fake(FakeDriver {
            refuse: Some(HwError::Failed),
            ..FakeDriver::default()
        });
        let got = f.backend.open(&exclusive(None, None), feed().1).unwrap();
        assert_eq!(got.fallback, Some(MessageKey::AudioExclusiveFailed));
        assert_eq!(log_of(&f).last().unwrap(), "mix");
    }

    #[test]
    fn a_stored_override_plays_shared_without_a_notice_where_it_is_unsupported() {
        let log = Log::default();
        let mixer = FakeMixer {
            log: log.clone(),
            feed: Arc::default(),
            fails: false,
        };
        let mut backend = CpalBackend::with(Arc::new(mixer), None);
        let got = backend.open(&exclusive(None, None), feed().1).unwrap();
        assert!(!got.exclusive);
        assert_eq!(got.fallback, None);
        assert_eq!(*log.lock().unwrap(), ["mix"]);
    }

    fn rendered(f: &Fake, value: f32) -> Vec<f32> {
        let (mut writer, feed, _) = feed();
        let mut out = vec![0.0; 64];
        let source = f.source.lock().unwrap().clone().unwrap();
        let mut source = source.lock().unwrap();
        source.renderer.feed = feed;
        writer.push(at_ms(0), 0, vec![value; 64]).unwrap();
        source.render(&mut out, Duration::ZERO);
        out
    }

    #[test]
    fn sixteen_bit_output_is_dithered_and_deeper_output_is_not() {
        let value = 0.3 / 32768.0;
        for (depth, rate, dithered) in [
            (BitDepth::I16, 48_000, true),
            (BitDepth::I24, 96_000, false),
        ] {
            let mut f = fake(FakeDriver::default());
            f.backend
                .open(&exclusive(Some(rate), Some(depth)), feed().1)
                .unwrap();
            let out = rendered(&f, value);
            assert_eq!(out.iter().all(|s| (s * 32768.0).fract() == 0.0), dithered);
            assert_eq!(out.iter().all(|&s| s == value), !dithered);
        }
    }

    #[test]
    fn volume_and_mute_reach_exclusive_output() {
        let mut f = fake(FakeDriver::default());
        f.backend.set_volume(0.5);
        f.backend
            .open(&exclusive(Some(96_000), None), feed().1)
            .unwrap();
        assert!(rendered(&f, 0.5).iter().all(|&s| s == 0.25));
        f.backend.set_muted(true);
        let out = rendered(&f, 0.5);
        assert!(out[63] < 0.25 && out[63] < out[1]);
    }

    #[test]
    fn a_lost_exclusive_device_is_reported_once() {
        let mut f = fake(FakeDriver::default());
        let (_writer, feed, lost) = feed();
        f.backend.open(&exclusive(None, None), feed).unwrap();
        let source = f.source.lock().unwrap().clone().unwrap();
        source.lock().unwrap().lost();
        source.lock().unwrap().lost();
        assert_eq!(lost.load(Ordering::SeqCst), 1);
        f.backend.close();
    }
}
