//! Speed, audio track, device change and loss. Kept apart from `mod.rs` so the
//! seek protocol and these commands do not share hunks.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};

use super::seek::GoalKind;
use crate::audio::OpenedAudio;
use sharpcut_media::adec::AudioFormat;
use sharpcut_media::{Demuxer, Packet, StreamKind, Timestamp};

use super::{
    AUDIO_RING_ITEMS, AudioFeed, AudioSettings, AudioWriter, Control, CountGuard, Event, MICROS,
    MessageKey, Msg, Pipeline, audio,
};

pub(super) const MIN_SPEED: f64 = 0.25;
pub(super) const MAX_SPEED: f64 = 4.0;

/// Audio restarts this far before the playhead: the demuxer can only land on
/// a keyframe, and the audio worker trims what is already behind the clock.
const REWIND_MARGIN_US: i64 = 250_000;

/// The most tracks any clip has: the bound for `SetAudioTrack`.
pub(super) struct AudioPath {
    pub tracks: usize,
    pub thread: Option<JoinHandle<()>>,
}

pub(super) struct Shared {
    /// Bumped when the audio worker must drop everything it decoded.
    flush: AtomicU64,
    /// `u64::MAX` until a track switch names the stream audio must come from:
    /// clip index in the high half, stream index in the low half. Other clips
    /// are not filtered, their demuxers open with the selected track.
    stream: AtomicU64,
    /// The track chosen last, for demuxers opened later (the next clip).
    selected: AtomicUsize,
    rewind: Mutex<Option<RewindRequest>>,
    /// Selected by the last `SetAudioTrack`. Kept apart from the rewind so a
    /// seek that discards the rewind cannot lose the selection.
    track: Mutex<Option<usize>>,
    /// Files and streams already reported as unplayable since the open.
    reported: Mutex<Vec<(PathBuf, usize)>>,
}

impl Default for Shared {
    fn default() -> Self {
        Shared::new(None)
    }
}

impl Shared {
    pub fn new(track: Option<usize>) -> Shared {
        Shared {
            flush: AtomicU64::new(0),
            stream: AtomicU64::new(u64::MAX),
            selected: AtomicUsize::new(track.unwrap_or(usize::MAX)),
            rewind: Mutex::new(None),
            track: Mutex::new(None),
            reported: Mutex::new(Vec::new()),
        }
    }
}

pub(super) struct RewindRequest {
    pub clip: usize,
    /// Container time of that clip.
    pub target: Timestamp,
}

/// Lives in the demux thread. After an audio rewind the demuxer re-reads video
/// that was already sent; those packets are dropped by decode time.
#[derive(Default)]
pub(super) struct Rewinder {
    last_video: Option<Timestamp>,
    skip_until: Option<Timestamp>,
    video_eof_sent: bool,
}

impl Rewinder {
    pub fn cancel(&mut self) {
        self.last_video = None;
        self.skip_until = None;
        self.video_eof_sent = false;
    }

    /// True once per generation: a rewind that re-reads to the end must not
    /// hand the video path a second end of stream.
    pub fn video_eof_pending(&mut self) -> bool {
        !std::mem::replace(&mut self.video_eof_sent, true)
    }

    pub fn apply(&mut self, demuxer: &mut Demuxer, p: &Pipeline, req: RewindRequest) {
        p.audio_q.clear();
        match demuxer.seek_to_keyframe(req.target) {
            Ok(()) => self.skip_until = self.last_video,
            Err(_) => {
                let _ = p.events.send(Event::Error(MessageKey::MediaSeek));
            }
        }
        p.flush_audio();
    }

    pub fn keep(&mut self, packet: &Packet) -> bool {
        if packet.kind != StreamKind::Video {
            return true;
        }
        let Some(t) = packet.dts.or(packet.pts) else {
            return true;
        };
        if let Some(limit) = self.skip_until {
            if t <= limit {
                return false;
            }
            self.skip_until = None;
        }
        self.last_video = Some(t);
        true
    }
}

impl Pipeline {
    pub(super) fn audio_flushes(&self) -> u64 {
        self.audio_ctl.flush.load(Ordering::Acquire)
    }

    pub(super) fn take_audio_rewind(&self) -> Option<RewindRequest> {
        self.audio_ctl
            .rewind
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    pub(super) fn selected_track(&self) -> Option<usize> {
        match self.audio_ctl.selected.load(Ordering::Acquire) {
            usize::MAX => None,
            t => Some(t),
        }
    }

    /// Takes the pending selection; the demux thread applies it to the clips it
    /// holds open, ahead of any seek that would reset audio.
    pub(super) fn take_audio_track(&self) -> Option<usize> {
        self.audio_ctl
            .track
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    pub(super) fn set_wanted_stream(&self, clip: usize, stream: usize) {
        self.audio_ctl
            .stream
            .store((clip as u64) << 32 | stream as u64, Ordering::Release);
    }

    pub(super) fn select_audio_track(&self, track: usize) {
        self.audio_ctl.selected.store(track, Ordering::Release);
        *self
            .audio_ctl
            .track
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(track);
    }

    pub(super) fn report_unplayable(&self, path: &Path, stream: usize, channels: u16) {
        let mut reported = self
            .audio_ctl
            .reported
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !reported.iter().any(|(p, s)| p == path && *s == stream) {
            reported.push((path.to_path_buf(), stream));
            let key = MessageKey::PlayerAudioUnplayable { channels };
            let _ = self.events.send(Event::Notice(key));
        }
    }

    pub(super) fn scrubbing(&self) -> bool {
        let snap = self.gate.snapshot();
        snap.goal
            .is_some_and(|g| g.generation == snap.seek_gen && g.kind == GoalKind::Scrub)
    }

    pub(super) fn request_audio_rewind(&self) {
        let at = super::clamp_time(
            Timestamp::new(
                self.clock.now().rescale(MICROS).pts - REWIND_MARGIN_US,
                MICROS,
            ),
            self.total(),
        );
        let (clip, rt) = self.resolve(at);
        let local = (at.rescale(MICROS).pts - rt.offset.pts).max(0);
        let target = Timestamp::new(local + rt.start.pts, MICROS);
        *self
            .audio_ctl
            .rewind
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(RewindRequest { clip, target });
        self.gate.update(|_| {});
    }

    /// Drops what the device ring holds and tells the audio worker to start
    /// over, without touching video or the clock position.
    pub(super) fn flush_audio(&self) {
        let _guard = self.lock_seek();
        // First, so a worker that sees the new epoch always sees the flush too
        // and cannot push its old history into the fresh ring.
        self.audio_ctl.flush.fetch_add(1, Ordering::AcqRel);
        self.restart_audio_epoch(None);
    }

    /// Clock and epoch change together inside the gate, like a seek, so the
    /// video thread settling a seek cannot interleave.
    fn restart_audio_epoch(&self, speed: Option<f64>) {
        self.gate.update(|g| {
            if let Some(speed) = speed {
                self.clock.set_speed(speed);
            }
            g.epoch += 1;
            let at = self.clock.now();
            self.clock.reset(at, g.epoch);
            if g.playing && !g.hold {
                self.clock.play();
            }
            self.continue_audio_generation(g.epoch);
        });
    }

    /// Packets of any other stream are leftovers of the previous track.
    pub(super) fn wanted_audio_stream(&self, clip: usize, stream: usize) -> bool {
        let wanted = self.audio_ctl.stream.load(Ordering::Acquire);
        wanted == u64::MAX || (wanted >> 32) as usize != clip || wanted as u32 as usize == stream
    }

    /// The audio worker pushes tempo-stretched audio, so what the ring holds
    /// is dropped and pushed again at the new speed.
    pub(super) fn change_speed(&self, speed: f64) {
        let _guard = self.lock_seek();
        self.speed.store(speed.to_bits(), Ordering::Relaxed);
        self.restart_audio_epoch(Some(speed));
    }
}

pub(super) fn spawn_worker(
    ctl: &Control,
    pipeline: &Arc<Pipeline>,
    format: AudioFormat,
) -> JoinHandle<()> {
    let ctx = audio::Context {
        pipeline: pipeline.clone(),
        format,
    };
    let g = CountGuard::new(&ctl.threads);
    thread::spawn(move || {
        let _g = g;
        audio::run(ctx);
    })
}

/// Whether the output in use ever asked for sound; `announced` ends then. `None` when there is
/// none: the pipeline still has the writer of an earlier one.
fn stop_feeding(pipeline: &Pipeline, announced: &mut bool) -> Option<bool> {
    if !pipeline.link.enabled.swap(false, Ordering::AcqRel) {
        return None;
    }
    let writer = pipeline.writer.as_ref();
    let played = writer.is_some_and(|w| w.lock().unwrap_or_else(|e| e.into_inner()).started());
    if played {
        *announced = false;
    }
    Some(played)
}

impl Control {
    pub(super) fn set_speed(&mut self, speed: f64) {
        if !(MIN_SPEED..=MAX_SPEED).contains(&speed) {
            return self.error(MessageKey::PlayerBadSpeed);
        }
        match &self.active {
            Some(a) => a.pipeline.change_speed(speed),
            None => self.clock.set_speed(speed),
        }
    }

    pub(super) fn set_audio_track(&mut self, index: usize) {
        let Some(a) = &self.active else { return };
        match &a.audio {
            Some(audio) if index < audio.tracks => {
                a.pipeline.select_audio_track(index);
                a.pipeline.request_audio_rewind();
            }
            _ => self.error(MessageKey::PlayerBadAudioTrack),
        }
    }

    pub(super) fn announce_fallback(&self, opened: &OpenedAudio) {
        if let Some(key) = opened.fallback.clone() {
            let _ = self.events.send(Event::Notice(key));
        }
    }

    pub(super) fn suspend_audio(&mut self) {
        self.suspended = true;
        let Some(a) = self.active.as_mut() else {
            return;
        };
        let Some(audio) = a.audio.as_mut() else {
            return;
        };
        stop_feeding(&a.pipeline, &mut self.announced);
        if let Some(t) = audio.thread.take() {
            let _ = t.join();
        }
        self.backend.close();
        self.clock.use_system_clock();
    }

    pub(super) fn new_feed(&mut self) -> (AudioWriter, AudioFeed) {
        self.output += 1;
        self.failed_output = None;
        self.unannounced = false;
        self.opened_unasked = false;
        let output = self.output;
        // Only messages: reopening on the thread that reports deadlocks.
        let tx = self.tx.clone();
        let lost = move || {
            let _ = tx.send(Msg::OutputLost(output));
        };
        let tx = self.tx.clone();
        let moved = move |unasked| {
            let _ = tx.send(Msg::DefaultMoved { output, unasked });
        };
        let (writer, mut feed) =
            AudioFeed::new(self.clock.clone(), AUDIO_RING_ITEMS, Box::new(lost));
        feed.on_default_moved(Box::new(moved));
        (writer, feed)
    }

    /// The system default is followed to its successor without a word.
    pub(super) fn output_lost(&mut self, output: u64) {
        let Some(played) = self.give_up_output(output) else {
            return;
        };
        // An output that never asked for sound is none, and reopening could go on for ever.
        if self.audio_settings.device.is_none() {
            if played {
                if self.reopen_audio().is_err() {
                    self.announce_lost_unless_followed();
                }
                return;
            }
            // Its watch is still there: the next default is tried.
            self.failed_output = Some(output);
        }
        self.announce_lost();
    }

    pub(super) fn default_moved(&mut self, output: u64, unasked: bool) {
        if self.audio_settings.device.is_some() || output != self.output {
            return;
        }
        // One such change is followed. Following the next would go on for ever if the
        // outputs move the default themselves.
        if unasked && self.opened_unasked {
            return;
        }
        // It moved while the output was being opened, which failed, or any time since.
        let again = self.failed_output == Some(output) && !self.suspended;
        if !again && self.give_up_output(output).is_none() {
            return;
        }
        let announce = !again || self.unannounced;
        let opened = self.reopen_audio();
        self.opened_unasked = unasked;
        if opened.is_err() && announce {
            self.announce_lost_unless_followed();
        }
    }

    /// Says so only once the reports sent during the failed open have had their turn.
    pub(super) fn announce_lost_unless_followed(&mut self) {
        self.unannounced = true;
        let _ = self.tx.send(Msg::OutputFailed(self.output));
    }

    pub(super) fn output_failed(&mut self, output: u64) {
        if self.failed_output == Some(output) && std::mem::take(&mut self.unannounced) {
            self.announce_lost();
        }
    }

    /// Stops feeding output number `output` and says whether it ever asked for sound.
    /// `None` when it is not the one in use.
    fn give_up_output(&mut self, output: u64) -> Option<bool> {
        if output != self.output {
            return None;
        }
        let a = self.active.as_ref()?;
        let played = stop_feeding(&a.pipeline, &mut self.announced)?;
        self.clock.use_system_clock();
        Some(played)
    }

    fn announce_lost(&mut self) {
        if std::mem::replace(&mut self.announced, true) {
            return;
        }
        let _ = self
            .events
            .send(Event::Notice(MessageKey::PlayerAudioDeviceLost));
    }

    pub(super) fn set_audio_settings(&mut self, settings: AudioSettings) {
        // Retaking a held device interrupts it, and every settings update comes here.
        let playing = self.active.as_ref().is_some_and(|a| {
            a.pipeline.link.enabled() && a.audio.as_ref().is_some_and(|p| p.thread.is_some())
        });
        if playing && settings.exclusive && settings == self.audio_settings {
            return;
        }
        if settings != self.audio_settings {
            self.announced = false;
        }
        self.audio_settings = settings;
        if self.suspended {
            return;
        }
        if let Err(key) = self.reopen_audio() {
            self.announced = true;
            self.error(key);
        }
    }

    /// Opens the output that the settings name and goes on there from the current position.
    fn reopen_audio(&mut self) -> Result<(), MessageKey> {
        let Some(a) = self.active.as_mut() else {
            return Ok(());
        };
        let Some(audio) = a.audio.as_mut() else {
            return Ok(());
        };
        let pipeline = a.pipeline.clone();
        stop_feeding(&pipeline, &mut self.announced);
        if let Some(t) = audio.thread.take() {
            let _ = t.join();
        }
        self.backend.close();
        let (mut writer, feed) = self.new_feed();
        let opened = self
            .backend
            .open(&self.audio_settings, feed)
            .inspect_err(|_| {
                self.failed_output = Some(self.output);
                self.clock.use_system_clock();
            })?;
        self.backend.set_volume(self.volume);
        self.sync_mute();
        self.announce_fallback(&opened);
        writer.set_generation(pipeline.gate.snapshot().epoch);
        if let Some(slot) = &pipeline.writer {
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = writer;
        }
        pipeline.link.enabled.store(true, Ordering::Release);
        self.clock.use_audio_clock();
        let handle = spawn_worker(self, &pipeline, opened.format);
        if let Some(a) = self.active.as_mut()
            && let Some(audio) = a.audio.as_mut()
        {
            audio.thread = Some(handle);
        }
        pipeline.request_audio_rewind();
        Ok(())
    }

    pub(super) fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        self.sync_mute();
    }

    pub(super) fn set_hardware_decode(&mut self, on: bool) {
        self.hardware_override = Some(on);
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use sharpcut_media::Demuxer;

    use super::super::demux;
    use super::super::samples::{Sample, generate};
    use super::*;

    #[test]
    fn a_pending_seek_does_not_swallow_the_selected_track() {
        let s = generate(Sample::TwoAudio);
        let dem = Demuxer::open(&s.path, None).unwrap();
        let wanted = dem.info().audio_tracks[1].index as u64;
        let p = super::super::test_pipeline(&s.path, &dem);
        p.select_audio_track(1);
        p.request_audio_rewind();
        p.seek(Timestamp::new(1_000_000, MICROS), GoalKind::Exact);
        let thread = {
            let p = p.clone();
            thread::spawn(move || demux::run(dem, p))
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while p.audio_ctl.stream.load(Ordering::Acquire) != wanted && Instant::now() < deadline {
            thread::yield_now();
        }
        let got = p.audio_ctl.stream.load(Ordering::Acquire);
        p.stop();
        thread.join().unwrap();
        assert_eq!(got, wanted, "the track selection was lost");
    }

    #[test]
    fn the_video_end_of_stream_is_sent_once_per_generation() {
        let mut r = Rewinder::default();
        assert!(r.video_eof_pending());
        assert!(!r.video_eof_pending());
        r.cancel();
        assert!(r.video_eof_pending());
    }
}
