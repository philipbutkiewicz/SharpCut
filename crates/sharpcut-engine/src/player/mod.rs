//! Audio-clocked player: a control thread owns the state and spawns, per opened
//! file, a demux thread, a video thread and an audio thread joined by bounded
//! queues. A seek bumps a generation in the shared `Gate`; every stage drops
//! work tagged with an older one. `Event`s are queued to a separate thread, so
//! a slow callback never stalls decoding.

mod audio;
mod audio_ctl;
mod demux;
mod seek;
mod sync;
mod video;

#[cfg(test)]
#[path = "../../../sharpcut-media/tests/support/mod.rs"]
mod samples;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use sharpcut_media::adec::{AudioDecoder, AudioFormat};
use sharpcut_media::{
    Demuxer, HwPreference, IndexEntry, KeyframeIndex, MediaError, MediaInfo, Packet, Rational,
    Timestamp, VideoDecoder, VideoPicture,
};

use crate::audio::{AudioBackend, AudioFeed, AudioSettings, AudioWriter, Interrupter};
use crate::clock::PlaybackClock;
use crate::messages::MessageKey;
use crate::segments::{FrameIndex, next_clip_offset};
use seek::{Goal, GoalKind, StepPlan};
use sync::{Gate, GateState, Queue, SeekReq};

const MICROS: Rational = Rational::new(1, 1_000_000);

const VIDEO_QUEUE: usize = 64;
const AUDIO_QUEUE: usize = 128;
const AUDIO_RING_ITEMS: usize = 64;
const EVENT_POLL: Duration = Duration::from_millis(20);
const CLOCK_EVENT_INTERVAL: Duration = Duration::from_millis(100);

pub struct PresentedFrame {
    pub pts: Timestamp,
    pub picture: VideoPicture,
    pub generation: u64,
    /// Clockwise degrees to turn the picture for display.
    pub rotation: u16,
}

/// The frame the sink was last given.
#[derive(Clone, Copy, Debug)]
pub struct OnScreen {
    /// Timeline time.
    pub pts: Timestamp,
    /// Playback ended, or the last seek aimed at the very end.
    pub at_end: bool,
}

const SETTLE_LIMIT: Duration = Duration::from_secs(2);
/// A pause leaves the clock on the shown frame unless it is further off than this.
const PAUSE_SNAP_US: i64 = 500_000;

#[derive(Clone, Copy, Default)]
struct Screen {
    pts: Option<Timestamp>,
    /// Seek generation and goal serial of the last frame presented.
    answered: (u64, u64),
    presenting: bool,
    /// The frames either side of `pts`, when the video thread still holds them.
    prev: Option<Timestamp>,
    next: Option<Timestamp>,
}

/// `present` runs on the video thread and should return quickly.
pub trait VideoSink: Send + Sync {
    fn present(&self, frame: PresentedFrame);

    /// `present` for a sink that may be unable to take a frame just now: `Some` hands it back,
    /// and a frame that has to be seen is offered again.
    fn try_present(&self, frame: PresentedFrame) -> Option<PresentedFrame> {
        self.present(frame);
        None
    }
}

#[derive(Clone, Debug)]
pub struct PlayerSettings {
    pub hardware_decode: bool,
    pub audio: AudioSettings,
    pub audio_track: Option<usize>,
    /// Bounds the back-step history of large software pictures.
    pub history_bytes: usize,
    /// Tests only: the frame scan waits while this is set, to step before the list is ready.
    #[doc(hidden)]
    pub hold_scan: Option<Arc<AtomicBool>>,
}

impl Default for PlayerSettings {
    fn default() -> Self {
        PlayerSettings {
            hardware_decode: true,
            audio: AudioSettings::default(),
            audio_track: None,
            history_bytes: 512 << 20,
            hold_scan: None,
        }
    }
}

/// `SetAudioTrack`, `SetAudioSettings`, `Step` and `SetSpeed` take effect
/// immediately. `SetHardwareDecode` is a one-shot override that applies to the
/// next `Open` only.
#[derive(Clone, Debug)]
pub enum Command {
    Open {
        clips: Vec<PathBuf>,
        settings: PlayerSettings,
    },
    /// Appends clips to, or removes clips from the end of, the loaded list
    /// without interrupting playback; answered by `PlaylistChanged`. The new
    /// list must be non-empty and start with the loaded clips, or be a prefix of
    /// them. Anything else is rejected with `Error(PlayerBadPlaylist)` and the
    /// player stays as it was. A list identical to the loaded one changes nothing but
    /// is still answered by `PlaylistChanged`. Never emits `OpenStarted` or `Opened`.
    SetPlaylist {
        clips: Vec<PathBuf>,
    },
    Close,
    Play,
    Pause,
    Seek {
        target: Timestamp,
        scrub: bool,
    },
    Step {
        forward: bool,
    },
    SetSpeed(f64),
    SetVolume(f32),
    SetMuted(bool),
    SetAudioTrack(usize),
    SetAudioSettings(AudioSettings),
    /// Gives the output device up until `ResumeAudio`, for another stream to use it.
    SuspendAudio,
    ResumeAudio,
    SetHardwareDecode(bool),
}

#[derive(Clone, Debug)]
pub struct ClipSpan {
    pub index: usize,
    pub info: MediaInfo,
    /// Timeline base of the clip, in 1/1_000_000.
    pub offset: Timestamp,
    pub duration: Timestamp,
}

/// Keyframe and frame times in `KeyframesReady` and `FrameIndexReady` are
/// clip-local: container time minus the clip's start.
#[derive(Clone, Debug)]
pub enum Event {
    /// Sent once per `Open` command, after the previous open is torn down and before any event of the new one.
    OpenStarted,
    Opened(Vec<ClipSpan>),
    /// The playlist grew or shrank through `SetPlaylist`: every clip's span,
    /// offsets computed as for `Opened`. Sent after the change took effect and
    /// after the index scans of removed clips were stopped, so no
    /// `KeyframesReady` or `FrameIndexReady` of a removed clip can follow it.
    PlaylistChanged(Vec<ClipSpan>),
    KeyframesReady {
        clip: usize,
        index: KeyframeIndex,
    },
    Clock {
        position: Timestamp,
        playing: bool,
    },
    Notice(MessageKey),
    Error(MessageKey),
    Ended,
    FrameIndexReady {
        clip: usize,
        frames: FrameIndex,
    },
    /// Sent only for files that cannot seek until they have been read: whole
    /// percent while reading, then `None` once seeking is instant.
    Indexing {
        /// The clips being read are those below this index.
        end: usize,
        percent: Option<u8>,
    },
}

type EventTx = Sender<Event>;

/// Shared by everything that feeds the output, which is given up exactly once.
struct AudioLink {
    enabled: AtomicBool,
    clock: PlaybackClock,
    events: EventTx,
}

impl AudioLink {
    fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    fn give_up(&self) {
        if self.enabled.swap(false, Ordering::AcqRel) {
            self.clock.use_system_clock();
            let _ = self
                .events
                .send(Event::Notice(MessageKey::PlayerAudioDeviceLost));
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenKind {
    Demuxer,
    VideoDecoder,
}

/// One demuxer or video decoder opened by the pipeline, with the playback
/// position at that moment.
#[derive(Clone, Debug)]
pub struct OpenRecord {
    pub kind: OpenKind,
    pub clip: usize,
    pub position: Timestamp,
}

/// What the pipeline opened and dropped since the last `Open`. The index scan reads its
/// own demuxers and is not counted.
#[derive(Clone, Debug, Default)]
pub struct ClipStats {
    /// Packets read by whole-file scans, which only files without a seek index get.
    pub scan_packets: u64,
    pub max_demuxers: usize,
    pub opens: Vec<OpenRecord>,
    /// Frames playback passed over because their time was over already.
    pub late_frames: u64,
}

#[derive(Default)]
struct Probe {
    alive: AtomicUsize,
    max_alive: AtomicUsize,
    opens: Mutex<Vec<OpenRecord>>,
    scan_packets: AtomicU64,
    late_frames: AtomicU64,
}

struct Alive(Arc<Probe>);

impl Drop for Alive {
    fn drop(&mut self) {
        self.0.alive.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Probe {
    fn reset(&self) {
        self.max_alive.store(0, Ordering::SeqCst);
        self.scan_packets.store(0, Ordering::SeqCst);
        self.late_frames.store(0, Ordering::SeqCst);
        self.opens.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    fn record(&self, kind: OpenKind, clip: usize, position: Timestamp) {
        self.opens
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(OpenRecord {
                kind,
                clip,
                position,
            });
    }

    fn demuxer_opened(self: &Arc<Self>, clip: usize, position: Timestamp) -> Alive {
        let now = self.alive.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_alive.fetch_max(now, Ordering::SeqCst);
        self.record(OpenKind::Demuxer, clip, position);
        Alive(self.clone())
    }

    fn stats(&self) -> ClipStats {
        ClipStats {
            scan_packets: self.scan_packets.load(Ordering::SeqCst),
            max_demuxers: self.max_alive.load(Ordering::SeqCst),
            opens: self.opens.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            late_frames: self.late_frames.load(Ordering::SeqCst),
        }
    }
}

type VideoOpen = Box<dyn Fn(HwPreference) -> Result<VideoDecoder, MediaError> + Send + Sync>;
type AudioOpen = Box<dyn Fn(usize, Rational, AudioFormat) -> Option<AudioDecoder> + Send + Sync>;

struct ClipDecoders {
    video: VideoOpen,
    audio: Option<AudioOpen>,
}

impl ClipDecoders {
    fn new(demuxer: &Demuxer) -> Option<ClipDecoders> {
        let video = demuxer.info().video.clone()?;
        let params = Mutex::new(demuxer.video_parameters());
        let tb = video.time_base;
        let streams: Vec<_> = (0..demuxer.info().audio_tracks.len())
            .filter_map(|i| demuxer.audio_track_parameters(i))
            .collect();
        let audio = (!streams.is_empty()).then(|| {
            let streams = Mutex::new(streams);
            Box::new(move |stream, tb, format| {
                let streams = streams.lock().unwrap_or_else(|e| e.into_inner());
                let (_, params) = streams.iter().find(|(i, _)| *i == stream)?;
                AudioDecoder::new(params.clone(), tb, format).ok()
            }) as AudioOpen
        });
        Some(ClipDecoders {
            video: Box::new(move |hw| {
                let params = params.lock().unwrap_or_else(|e| e.into_inner()).clone();
                VideoDecoder::new(params, tb, hw)
            }),
            audio,
        })
    }
}

struct ClipRt {
    path: PathBuf,
    info: MediaInfo,
    /// Container start, in 1/1_000_000.
    start: Timestamp,
    offset: Timestamp,
    duration: Timestamp,
    has_audio: bool,
    decoders: OnceLock<Arc<ClipDecoders>>,
    /// Filled by the scan for a file that has no seek index of its own.
    seek_index: OnceLock<Vec<IndexEntry>>,
    needs_index: AtomicBool,
    /// Hardware decoding failed on this clip: it is opened in software from then on.
    software: AtomicBool,
    /// Timeline time of the last frame once read from the packets, and the reads tried.
    last_frame: Mutex<(Option<Timestamp>, u8)>,
}

impl ClipRt {
    fn new(path: PathBuf, info: MediaInfo, offset: Timestamp) -> ClipRt {
        ClipRt {
            path,
            start: info.start.rescale(MICROS),
            duration: info
                .duration
                .map(|d| d.rescale(MICROS))
                .unwrap_or(Timestamp::new(0, MICROS)),
            has_audio: !info.audio_tracks.is_empty(),
            info,
            offset,
            decoders: OnceLock::new(),
            seek_index: OnceLock::new(),
            needs_index: AtomicBool::new(false),
            software: AtomicBool::new(false),
            last_frame: Mutex::new((None, 0)),
        }
    }

    fn end(&self) -> Timestamp {
        next_clip_offset(self.offset, self.duration)
    }

    fn span(&self, index: usize) -> ClipSpan {
        ClipSpan {
            index,
            info: self.info.clone(),
            offset: self.offset,
            duration: self.duration,
        }
    }

    /// Container time to clip-local time, exact in the packet's own time base.
    fn local(&self, t: Timestamp) -> Timestamp {
        Timestamp::new(t.pts - self.start.rescale(t.tb).pts, t.tb)
    }

    /// Offset zero keeps the stream time base, so a single clip stays exact.
    fn timeline(&self, t: Timestamp) -> Timestamp {
        self.on_timeline(self.local(t))
    }

    fn on_timeline(&self, local: Timestamp) -> Timestamp {
        if self.offset.pts == 0 {
            local
        } else {
            Timestamp::new(self.offset.pts + local.rescale(MICROS).pts, MICROS)
        }
    }

    fn decoders(&self) -> Option<Arc<ClipDecoders>> {
        self.decoders.get().cloned()
    }

    /// The last frame, from the packets read to the end of the file without decoding anything.
    /// Only a verified time is kept; a failed read is tried again, a few times at most. A file
    /// that has to be scanned first is not read here.
    fn last_frame(&self) -> Option<Timestamp> {
        const TRIES: u8 = 2;
        let mut known = self.last_frame.lock().unwrap_or_else(|e| e.into_inner());
        if known.0.is_some() || known.1 >= TRIES {
            return known.0;
        }
        let tb = self.info.video.as_ref()?.time_base;
        if self.needs_index.load(Ordering::Acquire) || self.duration.pts <= 0 {
            return None;
        }
        known.1 += 1;
        known.0 = crate::frames::last_frame(&self.path, self.info.start, tb, self.duration.pts)
            .map(|p| self.on_timeline(Timestamp::new(p, tb)));
        known.0
    }
}

struct Pipeline {
    gate: Gate,
    video_q: Queue<Item>,
    audio_q: Queue<Item>,
    clock: PlaybackClock,
    events: EventTx,
    link: Arc<AudioLink>,
    writer: Option<Arc<Mutex<AudioWriter>>>,
    clips: Mutex<Vec<Arc<ClipRt>>>,
    probe: Arc<Probe>,
    /// One past the highest clip index any stage has opened.
    touched: AtomicUsize,
    speed: AtomicU64,
    ended: AtomicBool,
    /// The scan reports only after `Opened`.
    opened: AtomicBool,
    /// Where the audio of a clip ends in one generation, once its decoder is drained.
    audio_end: Mutex<Option<(u64, usize, i64)>>,
    audio_ctl: audio_ctl::Shared,
    seek_lock: Mutex<()>,
    frames: Mutex<Vec<Option<Frames>>>,
    /// Clips whose index events were sent.
    reported: Mutex<Vec<bool>>,
    screen: Mutex<Screen>,
    /// Steps not issued yet, negative for back; they wait for the frame of the one before.
    steps: Mutex<i64>,
    scan_hold: Option<Arc<AtomicBool>>,
}

#[derive(Clone)]
enum Frames {
    /// Timeline time of every frame, from a scan of the whole file.
    All(Arc<Vec<Timestamp>>),
    Lazy(FrameIndex),
}

/// A seek this far ahead of the playhead waits for a missing seek index.
const LONG_SEEK_US: i64 = 5_000_000;

/// `clip` is the index in the playlist the packet was read from; the packet
/// times are that clip's container times.
enum Item {
    Packet {
        generation: u64,
        clip: usize,
        /// Counts the video packets of a generation. A gap means that a seek threw some away:
        /// it clears the queue before the generation changes.
        number: u64,
        packet: Packet,
    },
    Eof {
        generation: u64,
        clip: usize,
    },
}

impl Pipeline {
    fn speed(&self) -> f64 {
        f64::from_bits(self.speed.load(Ordering::Relaxed))
    }

    fn lock_clips(&self) -> std::sync::MutexGuard<'_, Vec<Arc<ClipRt>>> {
        self.clips.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn clip(&self, index: usize) -> Option<Arc<ClipRt>> {
        self.lock_clips().get(index).cloned()
    }

    fn clip_count(&self) -> usize {
        self.lock_clips().len()
    }

    /// `rt` is still the clip at `index`, not one appended after an undo.
    fn is_current(&self, index: usize, rt: &Arc<ClipRt>) -> bool {
        self.clip(index).is_some_and(|c| Arc::ptr_eq(&c, rt))
    }

    fn has_clip_after(&self, index: usize) -> bool {
        index + 1 < self.clip_count()
    }

    fn clip_paths(&self) -> Vec<PathBuf> {
        self.lock_clips().iter().map(|c| c.path.clone()).collect()
    }

    fn total(&self) -> Timestamp {
        self.lock_clips()
            .last()
            .map_or(Timestamp::new(0, MICROS), |c| c.end())
    }

    /// The clip a timeline time falls in: the last one starting at or before it.
    fn resolve(&self, t: Timestamp) -> (usize, Arc<ClipRt>) {
        let us = t.rescale(MICROS).pts;
        let clips = self.lock_clips();
        let i = clips
            .partition_point(|c| c.offset.pts <= us)
            .saturating_sub(1);
        (i, clips[i].clone())
    }

    fn append(&self, new: Vec<Arc<ClipRt>>) {
        self.lock_clips().extend(new);
    }

    fn truncate(&self, len: usize) {
        self.lock_clips().truncate(len.max(1));
        self.frames
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .truncate(len.max(1));
        self.reported
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .truncate(len.max(1));
    }

    fn touch(&self, clip: usize) {
        self.touched.fetch_max(clip + 1, Ordering::SeqCst);
    }

    fn spans(&self) -> Vec<ClipSpan> {
        self.lock_clips()
            .iter()
            .enumerate()
            .map(|(i, c)| c.span(i))
            .collect()
    }

    fn scan_reported(&self, clip: usize) -> bool {
        let r = self.reported.lock().unwrap_or_else(|e| e.into_inner());
        r.get(clip).copied().unwrap_or(false)
    }

    fn mark_reported(&self, clip: usize) {
        let mut r = self.reported.lock().unwrap_or_else(|e| e.into_inner());
        if r.len() <= clip {
            r.resize(clip + 1, false);
        }
        r[clip] = true;
    }

    fn set_frames(&self, clip: usize, list: Frames) {
        let mut frames = self.frames.lock().unwrap_or_else(|e| e.into_inner());
        if frames.len() <= clip {
            frames.resize(clip + 1, None);
        }
        frames[clip] = Some(list);
    }

    fn set_audio_generation(&self, epoch: u64) {
        if let Some(w) = &self.writer {
            w.lock()
                .unwrap_or_else(|e| e.into_inner())
                .set_generation(epoch);
        }
    }

    /// As `set_audio_generation`, for sound that goes on from what was played last.
    fn continue_audio_generation(&self, epoch: u64) {
        if let Some(w) = &self.writer {
            w.lock()
                .unwrap_or_else(|e| e.into_inner())
                .continue_generation(epoch);
        }
    }

    fn lock_seek(&self) -> std::sync::MutexGuard<'_, ()> {
        self.seek_lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn frame_list(&self, clip: usize) -> Option<Arc<Vec<Timestamp>>> {
        match self.frames_of(clip)? {
            Frames::All(list) => Some(list),
            Frames::Lazy(_) => None,
        }
    }

    /// Timeline times including the frames on either side of `at`.
    fn frames_near(&self, clip: usize, at: Timestamp) -> Option<Arc<Vec<Timestamp>>> {
        match self.frames_of(clip)? {
            Frames::All(list) => Some(list),
            Frames::Lazy(frames) => {
                let rt = self.clip(clip)?;
                let local = if rt.offset.pts == 0 {
                    at
                } else {
                    Timestamp::new(at.rescale(MICROS).pts - rt.offset.pts, MICROS)
                };
                let near = frames.around(local);
                Some(Arc::new(near.times().map(|t| rt.on_timeline(t)).collect()))
            }
        }
    }

    /// Seeking there now would read the file up to the target.
    fn must_wait(&self, target: Timestamp) -> bool {
        let target = clamp_time(target, self.total());
        let (_, clip) = self.resolve(target);
        clip.needs_index.load(Ordering::Acquire)
            && clip.seek_index.get().is_none()
            && target.rescale(MICROS).pts > self.position().pts + LONG_SEEK_US
    }

    fn frames_of(&self, clip: usize) -> Option<Frames> {
        self.frames
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(clip)
            .cloned()
            .flatten()
    }

    fn screen(&self) -> std::sync::MutexGuard<'_, Screen> {
        self.screen.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn pending_steps(&self) -> std::sync::MutexGuard<'_, i64> {
        self.steps.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The frame of the current seek or step is up.
    fn settled(&self, snap: &GateState, screen: &Screen) -> bool {
        screen.answered.0 == snap.seek_gen
            && snap
                .goal
                .filter(|g| g.generation == snap.seek_gen)
                .is_none_or(|g| g.serial == screen.answered.1)
    }

    /// Waits for seeks and steps in flight. While playing it is whatever is up now.
    fn frame_on_screen(&self) -> Option<OnScreen> {
        let deadline = Instant::now() + SETTLE_LIMIT;
        loop {
            // Read before the goal: see `issue_steps`.
            let stepped = *self.pending_steps() == 0;
            let snap = self.gate.snapshot();
            let screen = *self.screen();
            let still = stepped && self.settled(&snap, &screen) && !screen.presenting;
            if snap.playing || still {
                let past_end = snap
                    .goal
                    .is_some_and(|g| g.generation == snap.seek_gen && g.target >= self.total());
                return screen.pts.map(|pts| OnScreen {
                    pts,
                    at_end: self.ended.load(Ordering::Acquire) || (past_end && !snap.playing),
                });
            }
            if snap.stop || Instant::now() >= deadline {
                return None;
            }
            self.gate.wait(snap.version(), Duration::from_millis(5));
        }
    }

    /// Keeps playing if it was playing, once the first frame is up. Safe to
    /// call from any thread.
    fn seek(&self, target: Timestamp, kind: GoalKind) {
        let _guard = self.lock_seek();
        *self.pending_steps() = 0;
        self.seek_locked(target, kind);
    }

    fn seek_locked(&self, target: Timestamp, kind: GoalKind) {
        self.seek_from(target, kind, 0, None);
    }

    /// The decoder of `generation` was replaced: decoding starts over where that generation was
    /// going, or at the playhead once it got there. `reached` is the goal whose picture is up. A
    /// seek that came in meanwhile stands as it is.
    fn restart(&self, generation: u64, reached: Option<u64>) {
        let _guard = self.lock_seek();
        let snap = self.gate.snapshot();
        if snap.seek_gen != generation {
            return;
        }
        let goal = snap.goal.filter(|g| {
            g.generation == generation && (reached != Some(g.serial) || g.kind == GoalKind::Scrub)
        });
        match goal {
            Some(g) => self.seek_from(g.target, g.kind, g.back, g.step),
            None => {
                *self.pending_steps() = 0;
                self.seek_locked(self.clock.now(), GoalKind::Exact);
            }
        }
    }

    /// MPEG-TS can land after the target: tries again from further back.
    /// False when the demuxer was already sent to the start of the clip.
    fn seek_earlier(&self, generation: u64) -> bool {
        let _guard = self.lock_seek();
        let snap = self.gate.snapshot();
        let Some(goal) = snap.goal.filter(|g| g.generation == snap.seek_gen) else {
            return false;
        };
        let (_, clip) = self.resolve(goal.target);
        if snap.seek_gen != generation
            || goal.target.rescale(MICROS).pts - clip.offset.pts + 1_000_000 <= goal.back
        {
            return false;
        }
        let back = (goal.back * 4).max(1_000_000);
        self.seek_from(goal.target, goal.kind, back, goal.step);
        true
    }

    fn seek_from(&self, target: Timestamp, kind: GoalKind, back: i64, step: Option<bool>) {
        let target = clamp_time(target, self.total());
        let (index, clip) = self.resolve(target);
        // The frame before the target may be a key frame away from it.
        let before = if kind == GoalKind::Before { 2 } else { 0 };
        let local = target.rescale(MICROS).pts - clip.offset.pts - before;
        // MPEG-TS seeks by decode time, which starts before the first picture.
        let local = if back > 0 {
            (local - back).max(-1_000_000)
        } else {
            local
        };
        let raw = Timestamp::new(clip.start.pts + local, MICROS);
        self.ended.store(false, Ordering::Release);
        seek::publish_seek(&self.video_q, &self.audio_q, &self.gate, |g| {
            g.seek_gen += 1;
            g.epoch += 1;
            g.seek = Some(SeekReq {
                generation: g.seek_gen,
                clip: index,
                target: raw,
            });
            let serial = g.goal.map_or(0, |old| old.serial + 1);
            g.goal = Some(Goal {
                generation: g.seek_gen,
                target,
                kind,
                serial,
                back,
                cached: false,
                step,
            });
            g.detached = false;
            g.hold = true;
            g.contiguous = kind != GoalKind::Scrub;
            self.clock.reset(target, g.epoch);
            self.set_audio_generation(g.epoch);
        });
    }

    /// The first frame of a generation is on screen. An exact goal moves the
    /// clock onto that frame and lets it run again if playback was wanted; a
    /// scrub keeps the clock held at the scrub position. `at` is absent when
    /// the generation produced no frame at all.
    fn settle(&self, generation: u64, kind: GoalKind, at: Option<Timestamp>) {
        let total = self.total();
        // Read outside the gate: a step queued behind this frame holds the clock back.
        let steps_left = *self.pending_steps() != 0;
        self.gate.update(|g| {
            if g.seek_gen != generation {
                return;
            }
            if kind == GoalKind::Scrub {
                return;
            }
            // A seek to the end stays there, past the start of the last frame.
            let to_end = g.goal.is_some_and(|goal| goal.target >= total);
            if let Some(at) = at {
                self.clock.reset(if to_end { total } else { at }, g.epoch);
            }
            if steps_left {
                return;
            }
            g.hold = false;
            if g.playing {
                self.clock.play();
            }
        });
        if kind != GoalKind::Scrub {
            let _ = self.events.send(Event::Clock {
                position: self.position(),
                playing: self.gate.snapshot().playing,
            });
        }
    }

    /// A frame was lost: the decoder no longer follows the index.
    fn note_gap(&self, generation: u64) {
        self.gate.update(|g| {
            if g.seek_gen == generation {
                g.contiguous = false;
            }
        });
    }

    /// `note_gap` for a late frame about to be dropped. False when the goal has moved on.
    fn drop_frame(&self, generation: u64, serial: Option<u64>) -> bool {
        self.gate.update(|g| {
            let same = g.seek_gen == generation && g.goal.map(|goal| goal.serial) == serial;
            if same {
                g.contiguous = false;
            }
            same
        })
    }

    fn step(&self, forward: bool) {
        let _guard = self.lock_seek();
        if self.gate.snapshot().playing {
            self.pause_locked();
        }
        // A scrub shows the keyframe before its position; step from the position.
        if self.scrubbing() {
            self.seek_locked(self.clock.now(), GoalKind::Exact);
        }
        *self.pending_steps() += if forward { 1 } else { -1 };
        self.issue_steps();
    }

    fn continue_steps(&self) {
        let _guard = self.lock_seek();
        self.issue_steps();
    }

    /// With a frame list the steps that piled up are taken in one jump.
    fn issue_steps(&self) {
        let pending = *self.pending_steps();
        let snap = self.gate.snapshot();
        let screen = *self.screen();
        // The sink may still refuse the frame going up, and the step starts from the one before.
        if pending == 0 || !self.settled(&snap, &screen) || screen.presenting {
            return;
        }
        let Some(at) = screen.pts else {
            *self.pending_steps() = 0;
            self.release_after_steps();
            return;
        };
        let forward = pending > 0;
        // Exact without the frame list: these are what the decoder put out.
        if let Some(t) = if forward { screen.next } else { screen.prev } {
            let left = pending - pending.signum();
            if left != 0 {
                *self.pending_steps() = left;
            }
            self.replay(snap.seek_gen, t);
            if left == 0 {
                self.finish_steps();
            }
            return;
        }
        let (index, _) = self.resolve(at);
        let list = self.frames_near(index, at);
        let list = list.as_deref().map(|l| l.as_slice());
        let mut taken = 1;
        let mut crossed = false;
        let planned = if list.is_none() && self.ends_step(index, at, forward) {
            crossed = true;
            self.step_across(index, forward)
        } else {
            seek::plan_step(list, at, forward)
        };
        let plan = match planned {
            StepPlan::Nothing => {
                crossed = true;
                self.step_across(index, forward)
            }
            StepPlan::To(mut t) if list.is_some() => {
                while taken < pending.unsigned_abs() {
                    let StepPlan::To(next) = seek::plan_step(list, t, forward) else {
                        break;
                    };
                    t = next;
                    taken += 1;
                }
                StepPlan::To(t)
            }
            plan => plan,
        };
        let left = match plan {
            StepPlan::Nothing => 0,
            _ => pending - pending.signum() * taken as i64,
        };
        // Zero only once the new goal is out, or `frame_on_screen` takes the old frame as final.
        if left != 0 {
            *self.pending_steps() = left;
        }
        match plan {
            StepPlan::Nothing if forward => self.hold_at_end(),
            StepPlan::Nothing => {}
            StepPlan::To(t) => {
                let step = seek::step_flag(list.is_some(), crossed, forward);
                let goal = snap.goal.filter(|g| {
                    g.generation == snap.seek_gen
                        && g.kind == GoalKind::Exact
                        && g.target < t
                        && self.resolve(g.target).0 == self.resolve(t).0
                });
                if !(forward && goal.is_some() && self.retarget(snap.seek_gen, t, step)) {
                    self.seek_from(t, GoalKind::Exact, 0, step);
                }
            }
            StepPlan::Before(t) => self.seek_from(
                t,
                GoalKind::Before,
                0,
                seek::step_flag(list.is_some(), crossed, forward),
            ),
        }
        if left == 0 {
            self.finish_steps();
        }
    }

    /// Whether the step from the frame at `at` is known to leave clip `index` without decoding.
    fn ends_step(&self, index: usize, at: Timestamp, forward: bool) -> bool {
        let Some(c) = self.clip(index) else {
            return false;
        };
        let at = at.rescale(MICROS).pts;
        if forward {
            c.last_frame()
                .is_some_and(|last| at >= last.rescale(MICROS).pts)
        } else {
            seek::starts_clip(at, c.offset.rescale(MICROS).pts)
        }
    }

    /// A step found no frame in clip `index`: the decoder reached its end or its start. False
    /// when there is nowhere to go and the step is over.
    fn step_over(&self, generation: u64, index: usize, forward: bool) -> bool {
        let _guard = self.lock_seek();
        let snap = self.gate.snapshot();
        if snap.seek_gen != generation
            || !snap
                .goal
                .is_some_and(|g| g.generation == generation && g.step.is_some())
        {
            return true;
        }
        match self.step_across(index, forward) {
            StepPlan::To(t) => self.seek_locked(t, GoalKind::Exact),
            StepPlan::Before(t) => self.seek_locked(t, GoalKind::Before),
            StepPlan::Nothing => {
                if forward {
                    self.hold_at_end();
                }
                return false;
            }
        }
        true
    }

    /// The step left clip `index`: the first frame of the next clip, or the
    /// last frame of the previous one.
    fn step_across(&self, index: usize, forward: bool) -> StepPlan {
        if forward {
            return match self.clip(index + 1) {
                Some(next) => StepPlan::To(next.offset),
                None => StepPlan::Nothing,
            };
        }
        let Some(prev) = index.checked_sub(1) else {
            return StepPlan::Nothing;
        };
        match self.frame_list(prev).and_then(|l| l.last().copied()) {
            Some(last) => StepPlan::To(last),
            None => {
                let here = self.clip(index).map_or(0, |c| c.offset.pts);
                StepPlan::Before(Timestamp::new(here - 1, MICROS))
            }
        }
    }

    /// Moves the goal of the running generation forward: the decoder is
    /// already part-way there, so nothing is flushed. False when a frame was lost since.
    fn retarget(&self, generation: u64, target: Timestamp, step: Option<bool>) -> bool {
        self.gate.update(|g| {
            if g.seek_gen == generation
                && g.contiguous
                && let Some(goal) = g.goal.as_mut()
            {
                goal.target = target;
                goal.serial += 1;
                goal.cached = false;
                goal.step = step;
                self.clock.reset(target, g.epoch);
                return true;
            }
            false
        })
    }

    /// Asks the video thread for a frame it still holds: nothing is decoded.
    fn replay(&self, generation: u64, target: Timestamp) {
        self.ended.store(false, Ordering::Release);
        self.gate.update(|g| {
            if g.seek_gen == generation
                && let Some(goal) = g.goal.as_mut()
            {
                goal.target = target;
                goal.kind = GoalKind::Exact;
                goal.serial += 1;
                goal.cached = true;
                goal.step = None;
                g.detached = true;
                // Before the frame is up, as after a seek: a `play` in between reads it.
                self.clock.reset(target, g.epoch);
            }
        });
    }

    /// The video thread no longer holds the frame it was asked to replay. Queued steps still
    /// apply to that frame.
    fn seek_replayed(&self, generation: u64, goal: Goal) {
        let _guard = self.lock_seek();
        let snap = self.gate.snapshot();
        if snap.seek_gen == generation && snap.goal.is_some_and(|g| g.serial == goal.serial) {
            self.seek_locked(goal.target, GoalKind::Exact);
        }
    }

    fn play(&self) {
        let _guard = self.lock_seek();
        // A step still queued behind the seek's frame goes out when that frame is answered;
        // playback starts from the stepped frame.
        self.issue_steps();
        let queued = *self.pending_steps() != 0;
        let snap = self.gate.snapshot();
        let scrubbing = snap
            .goal
            .is_some_and(|g| g.generation == snap.seek_gen && g.kind == GoalKind::Scrub);
        let at_end = !snap.playing && self.clock.now() >= self.total();
        if !queued && (self.ended.load(Ordering::Acquire) || at_end) {
            self.seek_locked(Timestamp::new(0, MICROS), GoalKind::Exact);
        } else if !queued && (scrubbing || snap.detached) {
            self.seek_locked(self.clock.now(), GoalKind::Exact);
        }
        let screen = *self.screen();
        self.gate.update(|g| {
            g.playing = true;
            if queued {
                // Clock and audio wait for the step's frame, as after a seek.
                g.hold = true;
            } else {
                // A hold whose frame is already answered has nothing left to wait for.
                if g.hold && self.settled(g, &screen) {
                    g.hold = false;
                }
                if !g.hold {
                    self.clock.play();
                }
            }
        });
    }

    /// The last queued step is out. A `play` that came before it was issued left the decoder and
    /// the audio where the step found them: playing from the stepped frame is the seek `play`
    /// does for a step that was already out. That seek shows the frame a second time when the
    /// step was a replay, which the first seek's frame had already shown.
    fn finish_steps(&self) {
        *self.pending_steps() = 0;
        let snap = self.gate.snapshot();
        if snap.playing && self.ended.load(Ordering::Acquire) {
            self.seek_locked(Timestamp::new(0, MICROS), GoalKind::Exact);
        } else if snap.playing && snap.detached {
            self.seek_locked(self.clock.now(), GoalKind::Exact);
        } else {
            self.release_after_steps();
        }
    }

    /// The last step is out and no seek follows. `settle` held the clock back for it, and nothing
    /// else starts it when the step leads to no frame: nothing is on screen, or the video ends
    /// there. A step that is not answered yet, or a clock that was never held, is left alone.
    fn release_after_steps(&self) {
        let screen = *self.screen();
        self.gate.update(|g| {
            if g.hold && self.settled(g, &screen) {
                g.hold = false;
                if g.playing {
                    self.clock.play();
                }
            }
        });
    }

    fn pause(&self) {
        let _guard = self.lock_seek();
        self.pause_locked();
    }

    /// The clock is left on the frame on screen.
    fn pause_locked(&self) {
        self.pause_clock();
        let snap = self.gate.snapshot();
        let screen = *self.screen();
        if let Some(pts) = screen.pts
            && self.settled(&snap, &screen)
            && self.clock.now() < self.total()
            && (self.clock.now().rescale(MICROS).pts - pts.rescale(MICROS).pts).abs()
                < PAUSE_SNAP_US
        {
            self.clock.reset(pts, snap.epoch);
        }
    }

    /// A frame refused during playback went up after the pause had settled on an older one.
    fn clock_to_picture(&self, generation: u64, pts: Timestamp) {
        let _guard = self.lock_seek();
        let snap = self.gate.snapshot();
        let screen = *self.screen();
        // A step already on its way has set the clock to its own frame.
        if snap.playing
            || snap.seek_gen != generation
            || !self.settled(&snap, &screen)
            || self.clock.now() >= self.total()
        {
            return;
        }
        self.clock.reset(pts, snap.epoch);
        let _ = self.events.send(Event::Clock {
            position: self.position(),
            playing: false,
        });
    }

    fn pause_clock(&self) {
        self.clock.pause();
        let at = self.clock.now();
        let epoch = self.gate.update(|g| {
            g.playing = false;
            g.epoch += 1;
            g.epoch
        });
        self.clock.reset(at, epoch);
        self.set_audio_generation(epoch);
    }

    /// Playback stopped by itself at the end of the video. A seek that got in
    /// first wins: `generation` is the one the caller saw the end of.
    fn finish(&self, generation: u64, clip: usize) {
        let _guard = self.lock_seek();
        if self.gate.snapshot().seek_gen != generation || self.has_clip_after(clip) {
            return;
        }
        self.pause_clock();
        self.hold_at_end();
        let _ = self.events.send(Event::Ended);
    }

    /// The clock moves past the last frame to the duration.
    fn hold_at_end(&self) {
        self.clock.reset(self.total(), self.gate.snapshot().epoch);
        self.ended.store(true, Ordering::Release);
        let _ = self.events.send(Event::Clock {
            position: self.position(),
            playing: false,
        });
    }

    fn set_audio_end(&self, generation: u64, clip: usize, end_us: i64) {
        *self.audio_end.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((generation, clip, end_us));
    }

    fn audio_end(&self, generation: u64, clip: usize) -> Option<i64> {
        match *self.audio_end.lock().unwrap_or_else(|e| e.into_inner()) {
            Some((g, c, end)) if g == generation && c == clip => Some(end),
            _ => None,
        }
    }

    fn position(&self) -> Timestamp {
        clamp_time(self.clock.now(), self.total()).rescale(MICROS)
    }

    /// Under the seek lock, or a state read before the end could be sent after it.
    fn emit_clock(&self) {
        let _guard = self.lock_seek();
        let _ = self.events.send(Event::Clock {
            position: self.position(),
            playing: self.gate.snapshot().playing,
        });
    }

    fn stop(&self) {
        self.gate.update(|g| g.stop = true);
        self.video_q.close();
        self.audio_q.close();
    }
}

fn clamp_time(t: Timestamp, duration: Timestamp) -> Timestamp {
    let zero = Timestamp::new(0, MICROS);
    if t < zero {
        zero
    } else if t > duration {
        duration
    } else {
        t
    }
}

#[cfg(test)]
fn test_pipeline(path: &std::path::Path, dem: &Demuxer) -> Arc<Pipeline> {
    test_pipeline_events(path, dem).0
}

#[cfg(test)]
fn test_pipeline_events(path: &std::path::Path, dem: &Demuxer) -> (Arc<Pipeline>, Receiver<Event>) {
    let clock = PlaybackClock::new();
    let (events, rx) = mpsc::channel();
    let link = Arc::new(AudioLink {
        enabled: AtomicBool::new(false),
        clock: clock.clone(),
        events: events.clone(),
    });
    let rt = ClipRt::new(
        path.to_path_buf(),
        dem.info().clone(),
        Timestamp::new(0, MICROS),
    );
    let _ = rt.decoders.set(Arc::new(ClipDecoders::new(dem).unwrap()));
    let pipeline = Arc::new(Pipeline {
        gate: Gate::new(1, 1),
        video_q: Queue::new(64),
        audio_q: Queue::new(128),
        clock,
        events,
        link,
        writer: None,
        clips: Mutex::new(vec![Arc::new(rt)]),
        probe: Arc::new(Probe::default()),
        touched: AtomicUsize::new(0),
        speed: AtomicU64::new(1.0f64.to_bits()),
        ended: AtomicBool::new(false),
        opened: AtomicBool::new(false),
        audio_end: Mutex::new(None),
        audio_ctl: audio_ctl::Shared::default(),
        seek_lock: Mutex::new(()),
        frames: Mutex::new(Vec::new()),
        reported: Mutex::new(Vec::new()),
        screen: Mutex::default(),
        steps: Mutex::new(0),
        scan_hold: None,
    });
    (pipeline, rx)
}

struct CountGuard(Arc<AtomicUsize>);

impl CountGuard {
    fn new(counter: &Arc<AtomicUsize>) -> CountGuard {
        counter.fetch_add(1, Ordering::SeqCst);
        CountGuard(counter.clone())
    }
}

impl Drop for CountGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

enum Msg {
    Cmd(Command),
    OnScreen(Sender<Option<OnScreen>>),
    /// The number of the output that is gone.
    OutputLost(u64),
    /// The number of the output whose system default is another device now.
    DefaultMoved {
        output: u64,
        unasked: bool,
    },
    /// The number of the output a followed default could not be opened on.
    OutputFailed(u64),
    Quit,
}

pub struct Player {
    tx: Sender<Msg>,
    clock: PlaybackClock,
    threads: Arc<AtomicUsize>,
    probe: Arc<Probe>,
    control: Option<JoinHandle<()>>,
    events: Option<JoinHandle<()>>,
    closing: Arc<AtomicBool>,
    interrupt_audio: Interrupter,
}

impl Player {
    /// `on_event` runs on a dedicated thread and must not block for long.
    /// `sink.present` runs on the video thread.
    pub fn new(
        sink: Arc<dyn VideoSink>,
        audio: Box<dyn AudioBackend>,
        on_event: Box<dyn Fn(Event) + Send + Sync>,
    ) -> Player {
        let (event_tx, event_rx) = mpsc::channel::<Event>();
        let closing = Arc::new(AtomicBool::new(false));
        let events = {
            let closing = closing.clone();
            thread::spawn(move || {
                // Backends keep event senders alive through their feed, so
                // disconnection alone cannot end this loop.
                loop {
                    match event_rx.recv_timeout(EVENT_POLL) {
                        Ok(e) => on_event(e),
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            if closing.load(Ordering::Acquire) {
                                break;
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
            })
        };
        let clock = PlaybackClock::new();
        let threads = Arc::new(AtomicUsize::new(0));
        let probe = Arc::new(Probe::default());
        let (tx, rx) = mpsc::channel();
        let interrupt_audio = audio.interrupter();
        let control = Control {
            tx: tx.clone(),
            output: 0,
            failed_output: None,
            unannounced: false,
            announced: false,
            opened_unasked: false,
            sink,
            backend: audio,
            clock: clock.clone(),
            events: event_tx,
            threads: threads.clone(),
            probe: probe.clone(),
            active: None,
            volume: 1.0,
            muted: false,
            audio_settings: AudioSettings::default(),
            suspended: false,
            hardware_override: None,
            queue: VecDeque::new(),
            held: None,
        };
        let control = thread::spawn(move || control.run(rx));
        Player {
            tx,
            clock,
            threads,
            probe,
            control: Some(control),
            events: Some(events),
            closing,
            interrupt_audio,
        }
    }

    pub fn send(&self, cmd: Command) {
        let _ = self.tx.send(Msg::Cmd(cmd));
    }

    /// The frame on screen once every command sent before has taken effect.
    /// Blocks while a seek or step is decoding.
    pub fn frame_on_screen(&self) -> Option<OnScreen> {
        let (tx, rx) = mpsc::channel();
        self.tx.send(Msg::OnScreen(tx)).ok()?;
        rx.recv_timeout(SETTLE_LIMIT + Duration::from_millis(500))
            .ok()?
    }

    pub fn clock(&self) -> PlaybackClock {
        self.clock.clone()
    }

    pub fn thread_count(&self) -> usize {
        self.threads.load(Ordering::SeqCst)
    }

    pub fn clip_stats(&self) -> ClipStats {
        self.probe.stats()
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Quit);
        (self.interrupt_audio)();
        if let Some(h) = self.control.take() {
            let _ = h.join();
        }
        self.closing.store(true, Ordering::Release);
        if let Some(h) = self.events.take() {
            let _ = h.join();
        }
    }
}

struct Active {
    pipeline: Arc<Pipeline>,
    audio: Option<audio_ctl::AudioPath>,
    handles: Vec<JoinHandle<()>>,
    scans: Vec<Scan>,
}

struct Scan {
    clips: std::ops::Range<usize>,
    stop: Arc<AtomicBool>,
    handle: JoinHandle<()>,
}

impl Scan {
    fn start(p: &Arc<Pipeline>, clips: std::ops::Range<usize>) -> Scan {
        let stop = Arc::new(AtomicBool::new(false));
        let (pipeline, flag, range) = (p.clone(), stop.clone(), clips.clone());
        let indexing = demux::Indexing::new(clips.clone(), p);
        Scan {
            clips,
            stop,
            handle: thread::spawn(move || demux::scan(range, indexing, pipeline, flag)),
        }
    }

    fn halt(self) {
        self.stop.store(true, Ordering::Release);
        let _ = self.handle.join();
    }
}

/// Offsets chain from `start` (or zero) by the same rounded sums as the editor.
fn clip_runtimes(
    paths: &[PathBuf],
    infos: impl Iterator<Item = MediaInfo>,
    start: Option<Timestamp>,
) -> Vec<Arc<ClipRt>> {
    let mut offset = start.unwrap_or(Timestamp::new(0, MICROS));
    let mut out = Vec::new();
    for (path, info) in paths.iter().zip(infos) {
        let clip = ClipRt::new(path.clone(), info, offset);
        offset = clip.end();
        out.push(Arc::new(clip));
    }
    out
}

struct Control {
    tx: Sender<Msg>,
    /// Counts the outputs opened, to tell a late loss of an earlier one.
    output: u64,
    /// The output that could not be opened or died unused, if that was the last one tried.
    /// It still tells when the default moves.
    failed_output: Option<u64>,
    /// Its loss is still to be announced, unless an output opens first.
    unannounced: bool,
    /// The user knows that there is no sound: no more notices until some was heard, or the file or
    /// the settings change.
    announced: bool,
    /// The current output was opened for a default that the one before may have moved itself.
    opened_unasked: bool,
    sink: Arc<dyn VideoSink>,
    backend: Box<dyn AudioBackend>,
    clock: PlaybackClock,
    events: EventTx,
    threads: Arc<AtomicUsize>,
    probe: Arc<Probe>,
    active: Option<Active>,
    volume: f32,
    muted: bool,
    audio_settings: AudioSettings,
    /// Between `SuspendAudio` and `ResumeAudio`.
    suspended: bool,
    /// Set by `SetHardwareDecode`; wins over `PlayerSettings` on the next `Open` only.
    hardware_override: Option<bool>,
    queue: VecDeque<Msg>,
    /// A long seek waiting for the clip's seek index.
    held: Option<(Timestamp, bool)>,
}

impl Control {
    fn run(mut self, rx: Receiver<Msg>) {
        let mut ticked = Instant::now();
        loop {
            self.release_held();
            if ticked.elapsed() >= CLOCK_EVENT_INTERVAL {
                self.tick();
                ticked = Instant::now();
            }
            let msg = match self.queue.pop_front() {
                Some(m) => m,
                None => {
                    match rx.recv_timeout(CLOCK_EVENT_INTERVAL.saturating_sub(ticked.elapsed())) {
                        Ok(m) => m,
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
            };
            while let Ok(next) = rx.try_recv() {
                self.queue.push_back(next);
            }
            match msg {
                Msg::Quit => break,
                Msg::OutputLost(output) => self.output_lost(output),
                Msg::DefaultMoved { output, unasked } => self.default_moved(output, unasked),
                Msg::OutputFailed(output) => self.output_failed(output),
                Msg::OnScreen(reply) => {
                    let pipeline = self.active.as_ref().filter(|_| self.held.is_none());
                    let _ = reply.send(pipeline.and_then(|a| a.pipeline.frame_on_screen()));
                }
                Msg::Cmd(Command::Seek {
                    mut target,
                    mut scrub,
                }) => {
                    while let Some(Msg::Cmd(Command::Seek {
                        target: t,
                        scrub: s,
                    })) = self.queue.front()
                    {
                        (target, scrub) = (*t, *s);
                        self.queue.pop_front();
                    }
                    self.handle(Command::Seek { target, scrub });
                }
                Msg::Cmd(cmd) => self.handle(cmd),
            }
        }
        self.teardown();
    }

    fn seek(&mut self, target: Timestamp, scrub: bool) {
        self.held = None;
        if let Some(a) = &self.active {
            if a.pipeline.must_wait(target) {
                self.held = Some((target, scrub));
                return;
            }
            self.backend.set_muted(scrub || self.muted);
            let kind = if scrub {
                GoalKind::Scrub
            } else {
                GoalKind::Exact
            };
            a.pipeline.seek(target, kind);
            a.pipeline.emit_clock();
        }
    }

    fn release_held(&mut self) {
        let waiting = self
            .held
            .zip(self.active.as_ref())
            .is_some_and(|((t, _), a)| a.pipeline.must_wait(t));
        if !waiting && let Some((target, scrub)) = self.held.take() {
            self.seek(target, scrub);
        }
    }

    /// Muted by choice, or because a scrub is showing pictures only.
    fn sync_mute(&mut self) {
        let scrubbing = self.active.as_ref().is_some_and(|a| a.pipeline.scrubbing());
        self.backend.set_muted(self.muted || scrubbing);
    }

    fn tick(&self) {
        if let Some(a) = &self.active
            && a.pipeline.gate.snapshot().playing
        {
            a.pipeline.emit_clock();
        }
    }

    fn handle(&mut self, cmd: Command) {
        match cmd {
            Command::Open { clips, settings } => {
                self.teardown();
                let _ = self.events.send(Event::OpenStarted);
                self.open(clips, settings);
            }
            Command::SetPlaylist { clips } => self.set_playlist(clips),
            Command::Close => self.teardown(),
            Command::Play => {
                self.backend.set_muted(self.muted);
                if let Some(a) = &self.active {
                    a.pipeline.play();
                    a.pipeline.emit_clock();
                }
            }
            Command::Pause => {
                if let Some(a) = &self.active {
                    a.pipeline.pause();
                    a.pipeline.emit_clock();
                }
            }
            Command::Seek { target, scrub } => self.seek(target, scrub),
            Command::Step { forward } => {
                self.held = None;
                if let Some(a) = &self.active {
                    a.pipeline.step(forward);
                }
            }
            Command::SetSpeed(speed) => self.set_speed(speed),
            Command::SetVolume(v) => {
                if !v.is_nan() {
                    self.volume = v.clamp(0.0, 1.0);
                }
                self.backend.set_volume(self.volume);
            }
            Command::SetMuted(m) => self.set_muted(m),
            Command::SetAudioTrack(index) => self.set_audio_track(index),
            Command::SetAudioSettings(settings) => self.set_audio_settings(settings),
            Command::SuspendAudio => self.suspend_audio(),
            Command::ResumeAudio => {
                self.suspended = false;
                self.set_audio_settings(self.audio_settings.clone());
            }
            Command::SetHardwareDecode(on) => self.set_hardware_decode(on),
        }
    }

    fn error(&self, key: MessageKey) {
        let _ = self.events.send(Event::Error(key));
    }

    fn open(&mut self, clips: Vec<PathBuf>, settings: PlayerSettings) {
        if clips.is_empty() {
            return self.error(MessageKey::PlayerOpenFailed);
        }
        let mut first = None;
        let mut infos = Vec::new();
        for path in &clips {
            match demux::open_clip(path, settings.audio_track) {
                Ok(d) => {
                    infos.push(d.info().clone());
                    first.get_or_insert(d);
                }
                Err(MediaError::NoVideo) => return self.error(MessageKey::PlayerNoVideo),
                Err(_) => return self.error(MessageKey::PlayerOpenFailed),
            }
        }
        let first = first.expect("at least one clip was opened");
        self.audio_settings = settings.audio.clone();
        self.suspended = false;
        let rts = clip_runtimes(&clips, infos.into_iter(), None);
        let audio_tracks = rts
            .iter()
            .map(|c| c.info.audio_tracks.len())
            .max()
            .unwrap_or(0);
        let rts_have_audio = audio_tracks > 0;
        let epoch = self.clock.generation() + 1;
        let gate = Gate::new(1, epoch);
        self.clock.reset(Timestamp::new(0, MICROS), epoch);
        self.clock.set_speed(1.0);

        let link = Arc::new(AudioLink {
            enabled: AtomicBool::new(false),
            clock: self.clock.clone(),
            events: self.events.clone(),
        });
        let (mut writer, feed) = self.new_feed();
        let mut audio_format = None;
        if rts_have_audio {
            match self.backend.open(&settings.audio, feed) {
                Ok(opened) => {
                    self.backend.set_volume(self.volume);
                    self.backend.set_muted(self.muted);
                    writer.set_generation(epoch);
                    self.announce_fallback(&opened);
                    audio_format = Some(opened.format);
                    link.enabled.store(true, Ordering::Release);
                    self.clock.use_audio_clock();
                }
                Err(_) => {
                    self.clock.use_system_clock();
                    self.failed_output = Some(self.output);
                    self.announce_lost_unless_followed();
                }
            }
        } else {
            self.clock.use_system_clock();
        }
        let writer = Some(Arc::new(Mutex::new(writer)));

        self.probe.reset();
        let pipeline = Arc::new(Pipeline {
            gate,
            video_q: Queue::new(VIDEO_QUEUE),
            audio_q: Queue::new(AUDIO_QUEUE),
            clock: self.clock.clone(),
            events: self.events.clone(),
            link,
            writer,
            clips: Mutex::new(rts),
            probe: self.probe.clone(),
            touched: AtomicUsize::new(0),
            speed: AtomicU64::new(1.0f64.to_bits()),
            ended: AtomicBool::new(false),
            opened: AtomicBool::new(false),
            audio_end: Mutex::new(None),
            audio_ctl: audio_ctl::Shared::new(settings.audio_track),
            seek_lock: Mutex::new(()),
            frames: Mutex::new(Vec::new()),
            reported: Mutex::new(Vec::new()),
            screen: Mutex::default(),
            steps: Mutex::new(0),
            scan_hold: settings.hold_scan.clone(),
        });

        let spans = pipeline.spans();
        let first_clip = pipeline.clip(0).expect("one clip");
        if let Some(decoders) = ClipDecoders::new(&first) {
            let _ = first_clip.decoders.set(Arc::new(decoders));
        }
        // Before the other threads, so `Indexing` precedes `Opened`.
        let scans = vec![Scan::start(&pipeline, 0..clips.len())];
        let mut handles = Vec::new();
        {
            let p = pipeline.clone();
            let g = CountGuard::new(&self.threads);
            handles.push(thread::spawn(move || {
                let _g = g;
                demux::run(first, p);
            }));
        }
        {
            let ctx = video::Context {
                pipeline: pipeline.clone(),
                sink: self.sink.clone(),
                hardware: self
                    .hardware_override
                    .take()
                    .unwrap_or(settings.hardware_decode),
                spans,
                history_bytes: settings.history_bytes,
            };
            let g = CountGuard::new(&self.threads);
            handles.push(thread::spawn(move || {
                let _g = g;
                video::run(ctx);
            }));
        }
        let mut audio_path = None;
        if rts_have_audio {
            let thread =
                audio_format.map(|format| audio_ctl::spawn_worker(self, &pipeline, format));
            audio_path = Some(audio_ctl::AudioPath {
                tracks: audio_tracks,
                thread,
            });
        }

        self.active = Some(Active {
            audio: audio_path,
            pipeline,
            handles,
            scans,
        });
    }

    fn set_playlist(&mut self, clips: Vec<PathBuf>) {
        let Some(p) = self.active.as_ref().map(|a| a.pipeline.clone()) else {
            return self.error(MessageKey::PlayerBadPlaylist);
        };
        let loaded = p.clip_paths();
        let common = clips.len().min(loaded.len());
        if clips.is_empty() || clips[..common] != loaded[..common] {
            return self.error(MessageKey::PlayerBadPlaylist);
        }
        if clips.len() < loaded.len() {
            return self.shorten(&p, clips.len());
        }
        if clips.len() == loaded.len() {
            let _ = self.events.send(Event::PlaylistChanged(p.spans()));
            return;
        }
        let mut infos = Vec::new();
        for path in &clips[loaded.len()..] {
            match demux::open_clip(path, p.selected_track()) {
                Ok(d) => infos.push(d.info().clone()),
                Err(MediaError::NoVideo) => return self.error(MessageKey::PlayerNoVideo),
                Err(_) => return self.error(MessageKey::PlayerOpenFailed),
            }
        }
        let last = p.lock_clips().last().cloned().expect("a loaded clip");
        let new = clip_runtimes(&clips[loaded.len()..], infos.into_iter(), Some(last.end()));
        let tracks = new
            .iter()
            .map(|c| c.info.audio_tracks.len())
            .max()
            .unwrap_or(0);
        {
            let _guard = p.lock_seek();
            p.append(new);
        }
        let mut first_audio = false;
        if let Some(a) = self.active.as_mut() {
            match a.audio.as_mut() {
                Some(audio) => audio.tracks = audio.tracks.max(tracks),
                None if tracks > 0 => {
                    a.audio = Some(audio_ctl::AudioPath {
                        tracks,
                        thread: None,
                    });
                    first_audio = true;
                }
                None => {}
            }
            a.scans.push(Scan::start(&p, loaded.len()..clips.len()));
        }
        if first_audio {
            self.set_audio_settings(self.audio_settings.clone());
        }
        let _ = self.events.send(Event::PlaylistChanged(p.spans()));
    }

    /// Scans that reach into the removed clips are stopped and joined before
    /// anything changes; those of kept clips that had not reported yet restart.
    fn shorten(&mut self, p: &Arc<Pipeline>, len: usize) {
        let Some(a) = self.active.as_mut() else {
            return;
        };
        let (stale, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut a.scans)
            .into_iter()
            .partition(|s| s.clips.end > len);
        a.scans = kept;
        let ranges: Vec<_> = stale.iter().map(|s| s.clips.clone()).collect();
        for scan in stale {
            scan.halt();
        }
        {
            let _guard = p.lock_seek();
            let touched = p.touched.load(Ordering::SeqCst) > len;
            p.truncate(len);
            if touched {
                let at = p.clock.now();
                p.seek_locked(at, GoalKind::Exact);
            }
        }
        for clip in ranges.into_iter().flatten().filter(|&c| c < len) {
            if !p.scan_reported(clip) {
                a.scans.push(Scan::start(p, clip..clip + 1));
            }
        }
        self.sync_mute();
        let _ = self.events.send(Event::PlaylistChanged(p.spans()));
    }

    fn teardown(&mut self) {
        self.held = None;
        self.unannounced = false;
        self.announced = false;
        if let Some(a) = self.active.take() {
            self.clock.pause();
            for scan in &a.scans {
                scan.stop.store(true, Ordering::Release);
            }
            a.pipeline.stop();
            for h in a.handles {
                let _ = h.join();
            }
            for scan in a.scans {
                scan.halt();
            }
            if let Some(t) = a.audio.and_then(|audio| audio.thread) {
                let _ = t.join();
            }
        }
        self.backend.close();
    }
}

#[cfg(test)]
mod tests {
    use sharpcut_media::{AudioTrackInfo, VideoStreamInfo};

    use super::*;
    use crate::segments::{ClipId, ClipInfo, Editor};

    fn info(duration: Timestamp) -> MediaInfo {
        MediaInfo {
            container: String::new(),
            duration: Some(duration),
            start: Timestamp::new(0, Rational::new(1, 90_000)),
            video: Some(VideoStreamInfo {
                index: 0,
                codec: String::new(),
                width: 2,
                height: 2,
                time_base: Rational::new(1, 90_000),
                avg_frame_rate: Rational::new(30_000, 1001),
                pix_fmt: String::new(),
                duration: None,
                rotation: 0,
                crop: Default::default(),
            }),
            audio_streams: 0,
            audio_tracks: Vec::<AudioTrackInfo>::new(),
            subtitle_streams: 0,
            chapters: 0,
        }
    }

    #[test]
    fn only_long_seeks_wait_for_a_missing_seek_index() {
        let s = super::samples::generate(super::samples::Sample::AvH264);
        let p = test_pipeline(&s.path, &Demuxer::open(&s.path, None).unwrap());
        let at = |s: i64| Timestamp::new(s * 1_000_000, MICROS);
        assert!(!p.must_wait(at(6)));
        let rt = p.clip(0).unwrap();
        rt.needs_index.store(true, Ordering::Release);
        assert!(p.must_wait(at(6)));
        assert!(!p.must_wait(at(4)));
        rt.seek_index.set(Vec::new()).unwrap();
        assert!(!p.must_wait(at(6)));
    }

    #[test]
    fn offsets_follow_the_editor_for_durations_that_do_not_round_exactly() {
        let tb = Rational::new(1, 90_000);
        let durations = [
            Timestamp::new(540_541, tb),
            Timestamp::new(300_004, tb),
            Timestamp::new(123_457, tb),
            Timestamp::new(1, Rational::new(1, 30_000)),
        ];
        let paths: Vec<PathBuf> = (0..durations.len())
            .map(|i| PathBuf::from(format!("{i}")))
            .collect();
        let rts = clip_runtimes(&paths, durations.iter().map(|&d| info(d)), None);
        let editor = Editor::with_clips(
            durations
                .iter()
                .enumerate()
                .map(|(i, &duration)| ClipInfo {
                    id: ClipId(i as u64),
                    name: String::new(),
                    duration,
                    frames: crate::segments::FrameIndex::new(vec![0], tb),
                })
                .collect(),
        );
        for (i, rt) in rts.iter().enumerate() {
            assert_eq!(rt.offset, editor.clip_offset(ClipId(i as u64)), "clip {i}");
        }
        assert_ne!(
            rts[1].offset.pts * 90_000,
            540_541 * 1_000_000,
            "rounding was exercised"
        );
    }

    #[test]
    fn a_clock_event_never_comes_after_the_end_with_an_older_state() {
        let s = super::samples::generate(super::samples::Sample::AvH264);
        let dem = Demuxer::open(&s.path, None).unwrap();
        let (p, events) = test_pipeline_events(&s.path, &dem);
        p.gate.update(|g| g.playing = true);
        // The end is being worked out while the control thread wants to send the clock.
        let ending = p.lock_seek();
        let sent = {
            let p = p.clone();
            thread::spawn(move || p.emit_clock())
        };
        thread::sleep(Duration::from_millis(100));
        p.pause_clock();
        p.hold_at_end();
        let _ = p.events.send(Event::Ended);
        drop(ending);
        sent.join().unwrap();
        let playing: Vec<bool> = events
            .try_iter()
            .filter_map(|e| match e {
                Event::Clock { playing, .. } => Some(playing),
                _ => None,
            })
            .collect();
        assert_eq!(playing, [false, false]);
    }

    #[test]
    fn pause_waits_for_a_seek_in_flight() {
        let s = super::samples::generate(super::samples::Sample::AvH264);
        let p = test_pipeline(&s.path, &Demuxer::open(&s.path, None).unwrap());
        let guard = p.lock_seek();
        let paused = {
            let p = p.clone();
            thread::spawn(move || p.pause())
        };
        thread::sleep(Duration::from_millis(100));
        assert!(!paused.is_finished());
        drop(guard);
        paused.join().unwrap();
    }
    #[test]
    fn times_resolve_to_a_clip_after_clamping_to_the_playlist() {
        let paths = [PathBuf::from("a"), PathBuf::from("b")];
        let durations = [6, 4].map(|s| Timestamp::new(s * 1_000_000, MICROS));
        let s = super::samples::generate(super::samples::Sample::AvH264);
        let p = test_pipeline(&s.path, &Demuxer::open(&s.path, None).unwrap());
        *p.lock_clips() = clip_runtimes(&paths, durations.into_iter().map(info), None);
        for (at, clip) in [
            (-1, 0),
            (0, 0),
            (5_999_999, 0),
            (6_000_000, 1),
            (11_000_000, 1),
        ] {
            let t = clamp_time(Timestamp::new(at, MICROS), p.total());
            assert!(t.pts >= 0 && t.pts <= 10_000_000, "{at}");
            assert_eq!(p.resolve(t).0, clip, "{at}");
        }
    }
}
