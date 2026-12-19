use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use sharpcut_media::{Rational, Timestamp};

const MICROS: Rational = Rational::new(1, 1_000_000);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockMode {
    Audio,
    System,
}

struct State {
    base: Timestamp,
    /// The clock waits here while audio reports less than was already shown.
    floor: Option<Timestamp>,
    anchor: Instant,
    playing: bool,
    speed: f64,
    generation: u64,
    mode: ClockMode,
    /// Media time of the last audio played since the last reset.
    heard: Option<Timestamp>,
}

impl State {
    fn now(&self) -> Timestamp {
        if !self.playing {
            return self.base;
        }
        let micros = self.anchor.elapsed().as_nanos() as f64 * self.speed / 1000.0;
        let base = self.base.rescale(MICROS);
        let at = Timestamp::new(base.pts.saturating_add(micros as i64), MICROS);
        match self.floor {
            Some(floor) if at < floor => floor,
            _ => at,
        }
    }

    fn rebase(&mut self, at: Timestamp) {
        self.base = at;
        self.floor = None;
        self.anchor = Instant::now();
    }
}

/// Audio callbacks and the render thread share one clock. A stale generation
/// from a callback that was mid-flight during a seek must never move it.
#[derive(Clone)]
pub struct PlaybackClock {
    state: Arc<Mutex<State>>,
}

impl Default for PlaybackClock {
    fn default() -> Self {
        Self::new()
    }
}

impl PlaybackClock {
    pub fn new() -> Self {
        PlaybackClock {
            state: Arc::new(Mutex::new(State {
                base: Timestamp::new(0, MICROS),
                floor: None,
                anchor: Instant::now(),
                playing: false,
                speed: 1.0,
                generation: 0,
                mode: ClockMode::Audio,
                heard: None,
            })),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn reset(&self, media_time: Timestamp, generation: u64) {
        let mut s = self.lock();
        s.rebase(media_time);
        s.playing = false;
        s.generation = generation;
        s.heard = None;
    }

    pub fn play(&self) {
        let mut s = self.lock();
        if !s.playing {
            s.anchor = Instant::now();
            s.playing = true;
        }
    }

    pub fn pause(&self) {
        let mut s = self.lock();
        if s.playing {
            let at = s.now();
            s.rebase(at);
            s.playing = false;
        }
    }

    /// Re-anchors first so the change applies only to time from now on.
    pub fn set_speed(&self, speed: f64) {
        let mut s = self.lock();
        let at = s.now();
        s.rebase(at);
        s.speed = speed;
    }

    pub fn audio_progress(&self, generation: u64, media_time: Timestamp) {
        let mut s = self.lock();
        if generation != s.generation || s.mode != ClockMode::Audio || !s.playing {
            return;
        }
        let shown = s.now();
        s.rebase(media_time);
        s.floor = Some(shown);
        s.heard = Some(media_time);
    }

    pub fn audio_heard(&self) -> Option<Timestamp> {
        self.lock().heard
    }

    pub fn use_system_clock(&self) {
        let mut s = self.lock();
        let at = s.now();
        s.rebase(at);
        s.mode = ClockMode::System;
    }

    /// Audio is flowing again: the next `audio_progress` takes over, with no
    /// jump in the meantime.
    pub fn use_audio_clock(&self) {
        let mut s = self.lock();
        let at = s.now();
        s.rebase(at);
        s.mode = ClockMode::Audio;
    }

    pub fn speed(&self) -> f64 {
        self.lock().speed
    }

    pub fn now(&self) -> Timestamp {
        self.lock().now()
    }

    pub fn generation(&self) -> u64 {
        self.lock().generation
    }

    pub fn mode(&self) -> ClockMode {
        self.lock().mode
    }
}
