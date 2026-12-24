#![allow(dead_code)]

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use sharpcut_engine::PlaybackClock;
use sharpcut_engine::audio::{
    AudioBackend, AudioFeed, AudioSettings, NullBackend, NullEntry, OpenedAudio,
};
use sharpcut_engine::messages::MessageKey;
use sharpcut_engine::player::{Event, PresentedFrame, VideoSink};
use sharpcut_media::{Rational, Timestamp, VideoPicture};

pub const MICROS: Rational = Rational::new(1, 1_000_000);

/// Polls `cond` until it holds or `timeout` passes; true when it held.
pub fn wait_until(timeout: std::time::Duration, cond: impl Fn() -> bool) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if cond() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

pub fn ms(v: i64) -> Timestamp {
    Timestamp::new(v, Rational::new(1, 1000))
}

pub fn millis(t: Timestamp) -> f64 {
    t.to_seconds() * 1000.0
}

#[derive(Clone, Debug)]
pub struct Presented {
    pub pts: Timestamp,
    pub clock: Timestamp,
    pub at: Instant,
    pub generation: u64,
    pub height: Option<u32>,
}

#[derive(Default)]
pub struct RecordingSink {
    clock: Mutex<Option<PlaybackClock>>,
    frames: Mutex<Vec<Presented>>,
}

impl RecordingSink {
    pub fn new() -> Arc<RecordingSink> {
        Arc::new(RecordingSink::default())
    }

    pub fn attach(&self, clock: PlaybackClock) {
        *self.clock.lock().unwrap() = Some(clock);
    }

    pub fn frames(&self) -> Vec<Presented> {
        self.frames.lock().unwrap().clone()
    }

    pub fn len(&self) -> usize {
        self.frames.lock().unwrap().len()
    }
}

impl VideoSink for RecordingSink {
    fn present(&self, frame: PresentedFrame) {
        let clock = self
            .clock
            .lock()
            .unwrap()
            .as_ref()
            .map(|c| c.now())
            .unwrap_or(Timestamp::new(0, MICROS));
        let height = match &frame.picture {
            VideoPicture::Rgba { height, .. } => Some(*height),
            VideoPicture::Hardware(_) => None,
        };
        self.frames.lock().unwrap().push(Presented {
            pts: frame.pts,
            clock,
            at: Instant::now(),
            generation: frame.generation,
            height,
        });
    }
}

#[derive(Clone, Default)]
pub struct EventLog {
    inner: Arc<(Mutex<Vec<Event>>, Condvar)>,
}

impl EventLog {
    pub fn callback(&self) -> Box<dyn Fn(Event) + Send + Sync> {
        let inner = self.inner.clone();
        Box::new(move |e| {
            inner.0.lock().unwrap().push(e);
            inner.1.notify_all();
        })
    }

    pub fn all(&self) -> Vec<Event> {
        self.inner.0.lock().unwrap().clone()
    }

    pub fn count(&self, pred: impl Fn(&Event) -> bool) -> usize {
        self.all().iter().filter(|e| pred(e)).count()
    }

    pub fn wait_for(&self, n: usize, timeout: Duration, pred: impl Fn(&Event) -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        let mut g = self.inner.0.lock().unwrap();
        loop {
            if g.iter().filter(|e| pred(e)).count() >= n {
                return true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            g = self.inner.1.wait_timeout(g, left).unwrap().0;
        }
    }

    pub fn notices(&self) -> Vec<MessageKey> {
        self.all()
            .into_iter()
            .filter_map(|e| match e {
                Event::Notice(k) => Some(k),
                _ => None,
            })
            .collect()
    }

    pub fn errors(&self) -> Vec<MessageKey> {
        self.all()
            .into_iter()
            .filter_map(|e| match e {
                Event::Error(k) => Some(k),
                _ => None,
            })
            .collect()
    }
}

/// Lets a test inspect and break the device while the player owns the backend.
#[derive(Clone)]
pub struct SharedNull(pub Arc<Mutex<NullBackend>>, Arc<Mutex<Vec<bool>>>);

impl SharedNull {
    pub fn new() -> SharedNull {
        SharedNull(
            Arc::new(Mutex::new(NullBackend::new())),
            Arc::new(Mutex::new(Vec::new())),
        )
    }

    pub fn lose_device(&self) {
        self.0.lock().unwrap().lose_device();
    }

    pub fn log(&self) -> Vec<NullEntry> {
        self.0.lock().unwrap().log()
    }

    /// Every `set_muted` the player issued, in order.
    pub fn mute_calls(&self) -> Vec<bool> {
        self.1.lock().unwrap().clone()
    }
}

impl AudioBackend for SharedNull {
    fn open(
        &mut self,
        settings: &AudioSettings,
        feed: AudioFeed,
    ) -> Result<OpenedAudio, MessageKey> {
        self.0.lock().unwrap().open(settings, feed)
    }

    fn set_volume(&mut self, v: f32) {
        self.0.lock().unwrap().set_volume(v);
    }

    fn set_muted(&mut self, muted: bool) {
        self.1.lock().unwrap().push(muted);
        self.0.lock().unwrap().set_muted(muted);
    }

    fn close(&mut self) {
        self.0.lock().unwrap().close();
    }
}

pub struct FailingBackend;

impl AudioBackend for FailingBackend {
    fn open(&mut self, _: &AudioSettings, _: AudioFeed) -> Result<OpenedAudio, MessageKey> {
        Err(MessageKey::AudioOpenFailed)
    }

    fn set_volume(&mut self, _: f32) {}

    fn set_muted(&mut self, _: bool) {}

    fn close(&mut self) {}
}
