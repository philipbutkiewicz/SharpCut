use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use sharpcut_media::hw::EXTRA_HW_FRAMES;
use sharpcut_media::{
    HwPreference, MediaError, Rational, Received, Timestamp, VideoDecoder, VideoPicture, Wanted,
};

use super::seek::{Goal, GoalKind};
use super::sync::Pop;
use super::{ClipRt, ClipSpan, Event, Item, MICROS, OpenKind, Pipeline, PresentedFrame, VideoSink};
use crate::messages::MessageKey;

/// Hardware surface pools are finite: frames held here plus the one held by the
/// sink must stay a few at most.
const MAX_PENDING: usize = 3;
/// Hardware frames kept up to the one on screen, so that stepping back does not decode from the
/// key frame again each time. Each pins a surface of the decoder's pool.
const MAX_HISTORY: usize = 16;
/// Pictures kept the same way where they do not pin a pooled surface (software, or surfaces
/// that are not pooled): a whole long group of pictures at small sizes.
const MAX_SOFT_HISTORY: usize = 256;
// The history, the pending frames, up to four held by the sink and two by a late decoder.
const _: () = assert!(MAX_HISTORY + MAX_PENDING + 4 + 2 < EXTRA_HW_FRAMES as usize);
/// A frame of a seek, step or still picture that the sink keeps refusing is given up after this.
const REFUSE_LIMIT: Duration = Duration::from_secs(5);
/// The pause between offers of a first frame that was refused past the limit.
const PARKED_WAIT: Duration = Duration::from_millis(250);
const MAX_WAIT: Duration = Duration::from_millis(20);
const FEED_WAIT: Duration = Duration::from_millis(10);
const DEFAULT_PERIOD_US: i64 = 40_000;
/// However late, a picture goes up this often: passing frames over must not freeze the video.
const LATE_PICTURE: Duration = Duration::from_millis(100);
/// Consecutive decode errors tolerated before the rest of the video is given up.
const MAX_ERRORS: u32 = 8;
/// How long Ended waits for audio that never reports its end.
const AUDIO_TAIL_GRACE_US: i64 = 2_000_000;

pub(super) struct Context {
    pub pipeline: Arc<Pipeline>,
    pub sink: Arc<dyn VideoSink>,
    pub hardware: bool,
    pub spans: Vec<ClipSpan>,
    /// Bounds the history of large software pictures.
    pub history_bytes: usize,
}

struct Frame {
    pts: Timestamp,
    picture: VideoPicture,
    /// Late, and kept all the same so that the video goes on moving.
    due: bool,
    /// Frames are missing before this one.
    after_gap: bool,
}

/// The screen while a frame is offered to the sink.
struct Claim {
    version: u64,
    playing: bool,
    /// The frame up before, and its neighbours in the history.
    before: (Option<Timestamp>, Option<Timestamp>, Option<Timestamp>),
}

enum Action {
    Present,
    /// Offer the frame refused during playback again, now that playback stopped.
    Retry,
    /// Present a frame of the history again.
    Replay,
    /// A late frame, passed over during playback.
    Drop,
    /// A frame before the goal, passed over while decoding forward.
    Skip,
    /// The generation ended without a frame for its goal.
    GiveUp,
    /// A step without a frame list found no frame on its side: the clip ended or began.
    StepOver,
    /// The video ended without a picture and nothing is playing: the open is still over.
    NoPicture,
    NeedMore,
    Wait(Duration),
    Finished,
    Idle,
}

struct Worker {
    p: Arc<Pipeline>,
    sink: Arc<dyn VideoSink>,
    dec: VideoDecoder,
    clip: usize,
    rt: Arc<ClipRt>,
    ahead: Option<(Arc<ClipRt>, VideoDecoder)>,
    ahead_failed: Option<Arc<ClipRt>>,
    /// An item of a later clip, waiting until this clip's frames are out.
    stash: Option<Item>,
    /// Nothing of this generation has reached `dec` yet, so it may be swapped.
    fresh: bool,
    hardware: bool,
    notified: bool,
    spans: Option<Vec<ClipSpan>>,
    history_bytes: usize,
    generation: u64,
    pending: VecDeque<Frame>,
    /// Since when the sink has refused the frame that has to be shown.
    refused_since: Option<Instant>,
    refuse_limit: Duration,
    /// The latest frame the sink refused during playback, or the late one held back when a pause
    /// came: it goes up while paused. The history is empty then. It pins a surface beyond
    /// `MAX_PENDING` (`EXTRA_HW_FRAMES` covers it): a lower limit in `fill` would leave the
    /// decoder undrained while packets are still fed to it, and it drops those.
    unshown: Option<Frame>,
    /// `unshown` is a first frame given up on after the limit: it is kept for when the sink frees
    /// up, and offered at a slow pace.
    parked: bool,
    /// An unbroken run of decoded frames, followed by `pending`.
    history: VecDeque<Frame>,
    /// Time of the key frame decoding began at. Frames before it are its
    /// leading pictures, which may lack their references: never kept.
    floor: Option<Timestamp>,
    shown: bool,
    fed_eof: bool,
    drained: bool,
    last: Option<Timestamp>,
    period_us: i64,
    broken: bool,
    errors: u32,
    /// Video packets of this generation taken from the queue.
    received: u64,
    /// The rest of the video was given up on: running out of frames is not the clip's end.
    failed: bool,
    goal: Option<Goal>,
    /// The first frame of this generation was checked against the goal.
    landed: bool,
    settled: bool,
    halted: bool,
    low_latency: bool,
    /// The gate's `playing` at the top of this turn of the loop.
    playing: bool,
    /// `LATE_PICTURE`, and when the next late picture is due.
    late_picture: Duration,
    due_at: Option<Instant>,
    /// The time of the last frame the decoder put out in this generation.
    decoded: Option<i64>,
    /// The decoder has a late frame that is wanted after all if the next one is not due.
    held: bool,
    /// Frames are missing between the last one queued and the next.
    gap: bool,
    /// The decoder was told to leave frames out: any of this generation may follow a gap.
    discarded: bool,
    /// Leaving frames undecoded left too few pictures in this clip: it is not done again.
    keep_decoding: bool,
}

/// What playback that is behind the clock does with the frames the decoder puts out.
struct Lateness {
    /// Timeline time of the clock.
    now: i64,
    period: i64,
    speed: f64,
    interval: Duration,
    due_at: Option<Instant>,
    decoded: Option<i64>,
    keep_decoding: bool,
}

impl Lateness {
    /// What is wanted of the frame, whether it is late and kept all the same, and whether the
    /// decoder is to leave frames out: `None` for as before. `held`: the frame before it was due.
    fn judge(&mut self, pts: Timestamp, real: Instant, held: bool) -> (Wanted, bool, Option<bool>) {
        let at = pts.rescale(MICROS).pts;
        // How long past the time of the next frame, as far as the frame rate tells.
        let behind = self.now - at - self.period;
        let discard = (behind < 0).then_some(false);
        // Not due yet, so the one before it is what belongs on screen.
        if at > self.now {
            self.due_at = real.checked_add(self.interval);
            let want = if held { Wanted::Before } else { Wanted::Yes };
            // Asked about again after the one before: not yet counted as put out.
            if !held {
                self.decoded = Some(at);
            }
            return (want, false, discard);
        }
        let step = self.decoded.replace(at).map_or(0, |last| at - last);
        let far = self.interval.as_secs_f64() * 1e6 * self.speed;
        // So many frames are unused ones here that leaving them out leaves too few.
        if step > self.period && step as f64 > far {
            self.keep_decoding = true;
        }
        let discard = if self.keep_decoding {
            Some(false)
        } else {
            discard.or((behind as f64 >= far).then_some(true))
        };
        let due = self.due_at.is_none_or(|due| real >= due);
        if due {
            // A steady rate, without a burst to make up for a long wait.
            let earliest = real.checked_sub(self.interval / 2).unwrap_or(real);
            let next = self.due_at.unwrap_or(real).max(earliest);
            self.due_at = next.checked_add(self.interval);
        }
        let want = if due { Wanted::Yes } else { Wanted::No };
        (want, due, discard)
    }
}

pub(super) fn run(ctx: Context) {
    if let Some(worker) = Worker::new(ctx) {
        worker.run();
    }
}

impl Worker {
    fn new(ctx: Context) -> Option<Worker> {
        let p = ctx.pipeline;
        let rt = p.clip(0)?;
        let pref = pref(ctx.hardware);
        let dec = match open_decoder(&p, &rt, 0, pref) {
            Ok(d) => d,
            Err(_) => {
                let _ = p.events.send(Event::Error(MessageKey::PlayerOpenFailed));
                return None;
            }
        };
        let generation = p.gate.snapshot().seek_gen;
        let mut worker = Worker {
            period_us: period_of(&rt),
            p,
            sink: ctx.sink,
            dec,
            clip: 0,
            rt,
            ahead: None,
            ahead_failed: None,
            stash: None,
            fresh: true,
            hardware: ctx.hardware,
            notified: false,
            spans: Some(ctx.spans),
            history_bytes: ctx.history_bytes,
            generation,
            pending: VecDeque::new(),
            refused_since: None,
            refuse_limit: REFUSE_LIMIT,
            unshown: None,
            parked: false,
            history: VecDeque::new(),
            floor: None,
            shown: false,
            fed_eof: false,
            drained: false,
            last: None,
            broken: false,
            errors: 0,
            received: 0,
            failed: false,
            goal: None,
            landed: false,
            settled: false,
            halted: false,
            low_latency: false,
            playing: false,
            late_picture: LATE_PICTURE,
            due_at: None,
            decoded: None,
            held: false,
            gap: false,
            discarded: false,
            keep_decoding: false,
        };
        worker.note_fallback(0);
        Some(worker)
    }

    /// One notice per open, however many clips fall back.
    fn note_fallback(&mut self, clip: usize) {
        let decoder = match (clip == self.clip, &self.ahead) {
            (true, _) => Some(&self.dec),
            (false, Some((rt, d))) if self.p.is_current(clip, rt) => Some(d),
            _ => None,
        };
        if self.hardware && decoder.is_some_and(|d| d.fallback_reason().is_some()) {
            self.notify_fallback();
        }
    }

    fn notify_fallback(&mut self) {
        if !self.notified {
            self.notified = true;
            let _ = self
                .p
                .events
                .send(Event::Notice(MessageKey::PlayerHwFallback));
        }
    }

    fn pref(&self) -> HwPreference {
        pref(self.hardware)
    }

    /// Opens the next clip's decoder as soon as the demuxer has registered it.
    /// A decoder opened for a clip that an undo removed is dropped.
    fn preopen(&mut self) {
        let next = self.clip + 1;
        let current = self.p.clip(next);
        if self
            .ahead
            .as_ref()
            .is_some_and(|(rt, _)| current.as_ref().is_none_or(|c| !Arc::ptr_eq(c, rt)))
        {
            self.ahead = None;
        }
        if self
            .ahead_failed
            .as_ref()
            .is_some_and(|rt| current.as_ref().is_none_or(|c| !Arc::ptr_eq(c, rt)))
        {
            self.ahead_failed = None;
        }
        let Some(rt) = current else {
            return;
        };
        if self.ahead.is_some() || self.ahead_failed.is_some() || rt.decoders().is_none() {
            return;
        }
        match open_decoder(&self.p, &rt, next, self.pref()) {
            Ok(d) => {
                self.ahead = Some((rt, d));
                self.note_fallback(next);
            }
            Err(_) => self.ahead_failed = Some(rt),
        }
    }

    /// False when the clip cannot be decoded.
    fn switch_to(&mut self, clip: usize) -> bool {
        let Some(rt) = self.p.clip(clip) else {
            return false;
        };
        let opened = match self.ahead.take() {
            Some((ahead, d)) if Arc::ptr_eq(&ahead, &rt) => Ok(d),
            _ => open_decoder(&self.p, &rt, clip, self.pref()),
        };
        match opened {
            Ok(mut dec) => {
                let scrub = self.goal.is_some_and(|g| g.kind == GoalKind::Scrub);
                self.low_latency = scrub && dec.set_low_latency(true).is_ok();
                self.dec = dec;
                self.note_fallback(clip);
                self.period_us = period_of(&rt);
                self.rt = rt;
                self.forget();
                self.floor = None;
                self.clip = clip;
                self.fed_eof = false;
                self.drained = false;
                self.errors = 0;
                self.failed = false;
                self.decoded = None;
                self.held = false;
                self.discarded = false;
                self.keep_decoding = false;
                true
            }
            Err(_) => {
                self.broken = true;
                let _ = self
                    .p
                    .events
                    .send(Event::Error(MessageKey::PlayerOpenFailed));
                false
            }
        }
    }

    fn goal_settled(&self) -> bool {
        self.goal.is_none() || self.settled
    }

    fn can_advance(&self) -> bool {
        self.drained && self.goal_settled()
    }
}

fn pref(hardware: bool) -> HwPreference {
    if hardware {
        HwPreference::Auto
    } else {
        HwPreference::Off
    }
}

pub(super) fn period_of(rt: &ClipRt) -> i64 {
    let fps = rt
        .info
        .video
        .as_ref()
        .map_or(Rational::new(0, 1), |v| v.avg_frame_rate);
    if fps.num > 0 && fps.den > 0 {
        1_000_000 * fps.den as i64 / fps.num as i64
    } else {
        DEFAULT_PERIOD_US
    }
}

fn open_decoder(
    p: &Pipeline,
    rt: &ClipRt,
    clip: usize,
    pref: HwPreference,
) -> Result<VideoDecoder, MediaError> {
    let decoders = rt.decoders().ok_or(MediaError::Decode)?;
    let pref = if rt.software.load(Ordering::Acquire) {
        HwPreference::Off
    } else {
        pref
    };
    let dec = (decoders.video)(pref)?;
    p.probe.record(OpenKind::VideoDecoder, clip, p.clock.now());
    Ok(dec)
}

impl Worker {
    fn run(mut self) {
        loop {
            let state = self.p.gate.snapshot();
            if state.stop {
                return;
            }
            if state.seek_gen != self.generation {
                self.reset(state.seek_gen);
            } else if let Some(g) = state.goal
                && g.generation == self.generation
                && self.goal.is_none_or(|mine| mine.serial != g.serial)
            {
                self.goal = Some(g);
                self.settled = false;
                // A step moved on from a frame still waiting to be shown.
                self.unshown = None;
                self.parked = false;
                self.refused_since = None;
            }
            if self.dec.renderer_lost() && !self.broken {
                self.fall_back();
                continue;
            }
            self.follow(state.playing);
            self.preopen();
            self.fill();
            if self.overshot() {
                continue;
            }
            let now = self.p.clock.now();
            match self.decide(now, state.playing) {
                Action::Present => self.present(),
                Action::Retry => {
                    self.retry();
                    self.resume_steps();
                }
                Action::Replay => self.replay(),
                Action::Drop => self.drop_late(),
                Action::Skip => {
                    if let Some(frame) = self.pending.pop_front() {
                        self.remember(frame);
                    }
                }
                Action::GiveUp => {
                    if let Some(goal) = self.goal
                        && !(goal.kind != GoalKind::Scrub && self.p.seek_earlier(self.generation))
                    {
                        self.give_up(goal);
                    }
                }
                Action::StepOver => {
                    if let Some(goal) = self.goal
                        && let Some(forward) = goal.step
                        && !self.p.step_over(self.generation, self.clip, forward)
                    {
                        self.give_up(goal);
                    }
                }
                Action::NoPicture => self.announce_open(),
                Action::NeedMore => {
                    if !self.feed(FEED_WAIT) {
                        return;
                    }
                }
                Action::Wait(d) => {
                    if self.pending.len() < MAX_PENDING && (!self.fed_eof || self.can_advance()) {
                        if !self.feed(Duration::ZERO) {
                            return;
                        }
                        if self.pending.len() < MAX_PENDING && !self.fed_eof {
                            self.p.gate.wait(state.version(), d.min(MAX_WAIT));
                        }
                    } else {
                        self.p.gate.wait(state.version(), d.min(MAX_WAIT));
                    }
                }
                Action::Finished => {
                    self.announce_open();
                    self.p.finish(self.generation, self.clip);
                }
                Action::Idle => self.p.gate.wait(state.version(), MAX_WAIT),
            }
        }
    }

    /// Nothing is left out unless playing.
    fn follow(&mut self, playing: bool) {
        self.playing = playing;
        if !playing {
            self.dec.set_discard(false);
            self.due_at = None;
        }
    }

    fn reset(&mut self, generation: u64) {
        self.goal = self
            .p
            .gate
            .snapshot()
            .goal
            .filter(|g| g.generation == generation);
        let scrub = self.goal.is_some_and(|g| g.kind == GoalKind::Scrub);
        if scrub != self.low_latency && self.dec.set_low_latency(scrub).is_ok() {
            self.low_latency = scrub;
        }
        self.dec.flush();
        self.pending.clear();
        self.unshown = None;
        self.parked = false;
        self.refused_since = None;
        self.forget();
        self.floor = None;
        self.stash = None;
        self.fresh = true;
        self.landed = false;
        self.settled = false;
        self.halted = false;
        self.generation = generation;
        self.shown = false;
        self.fed_eof = false;
        self.drained = false;
        self.last = None;
        self.errors = 0;
        self.failed = false;
        self.received = 0;
        self.due_at = None;
        self.decoded = None;
        self.held = false;
        self.gap = false;
        self.discarded = false;
    }

    /// A video that keeps failing to decode ends where it is, with an error.
    fn note_error(&mut self) {
        // A frame may be missing from the run now.
        self.forget();
        self.errors += 1;
        if self.errors == MAX_ERRORS {
            let _ = self
                .p
                .events
                .send(Event::Error(MessageKey::PlayerDecodeFailed));
            self.failed = true;
            self.fed_eof = true;
            self.drained = true;
        }
    }

    fn fill(&mut self) {
        if self.halted {
            return;
        }
        let limit = if self.low_latency { 1 } else { MAX_PENDING };
        while self.pending.len() < limit {
            let (rt, mut lateness) = (self.rt.clone(), self.lateness());
            if lateness.is_none() {
                // Frames that go by unjudged are no gap in what the decoder put out.
                self.decoded = None;
            }
            let (p, generation, held) = (&self.p, self.generation, self.held);
            let serial = self.goal.map(|g| g.serial);
            let (mut due, mut discard, mut verdict) = (false, None, None);
            let received = self.dec.receive_if(|pts| {
                let mut want = Wanted::Yes;
                let pts = rt.timeline(pts);
                if let Some(late) = &mut lateness {
                    (want, due, discard) = late.judge(pts, Instant::now(), held);
                    // A step that has just gone out may decode on from here: then nothing is
                    // passed over. Else it has to seek.
                    if want == Wanted::No && !p.drop_frame(generation, serial) {
                        want = Wanted::Yes;
                    }
                } else if held && pts.rescale(MICROS).pts > p.clock.now().rescale(MICROS).pts {
                    // A pause came in between, and the time of the held frame is not over.
                    want = Wanted::Before;
                }
                verdict = Some(want);
                want
            });
            if let Some(late) = lateness {
                self.due_at = late.due_at;
                self.decoded = late.decoded;
                self.keep_decoding = late.keep_decoding;
            }
            match discard {
                Some(true) => self.discard(),
                Some(false) => self.dec.set_discard(false),
                None => {}
            }
            match received {
                Ok(Some(Received::Picture(d))) => {
                    self.errors = 0;
                    self.held = false;
                    // With no verdict the drained decoder made the held frame itself.
                    let was_held = held && verdict != Some(Wanted::Yes);
                    if held && !was_held {
                        self.note_passed();
                    }
                    let after_gap = std::mem::take(&mut self.gap) || self.discarded;
                    let frame = Frame {
                        pts: self.rt.timeline(d.pts),
                        picture: d.picture,
                        due,
                        after_gap,
                    };
                    if was_held && self.paused_on(frame.pts) {
                        // While paused nothing goes up from the queue, and what it holds is
                        // older: it must not follow this one.
                        let older = self.pending.drain(..).count() as u64;
                        self.p.probe.late_frames.fetch_add(older, Ordering::SeqCst);
                        self.unshown = Some(frame);
                        self.gap = true;
                    } else {
                        self.pending.push_back(frame);
                    }
                }
                Ok(Some(Received::Passed(_))) => {
                    self.errors = 0;
                    if std::mem::replace(&mut self.held, true) {
                        self.note_passed();
                    }
                    // What follows may be no neighbour of what came before.
                    self.forget();
                }
                Ok(None) => {
                    if self.fed_eof {
                        self.drained = true;
                    }
                    break;
                }
                Err(MediaError::HwFailed) => {
                    self.fall_back();
                    break;
                }
                Err(_) => {
                    self.note_error();
                    break;
                }
            }
        }
    }

    /// `None` when every frame the decoder puts out is shown: anything but playback that is
    /// under way, and video below the rate that late playback keeps.
    fn lateness(&self) -> Option<Lateness> {
        let period = period_of(&self.rt);
        let under_way = self.playing
            && self.shown
            && self.goal_settled()
            && self.unshown.is_none()
            && !self.low_latency
            && period <= self.late_picture.as_micros() as i64;
        under_way.then(|| Lateness {
            now: self.p.clock.now().rescale(MICROS).pts,
            period,
            speed: self.p.speed().max(0.01),
            interval: self.late_picture,
            due_at: self.due_at,
            decoded: self.decoded,
            keep_decoding: self.keep_decoding,
        })
    }

    /// The decoder leaves out what it can until playback has caught up. Not when a goal has
    /// gone out: it is decoded in full.
    fn discard(&mut self) {
        if self
            .p
            .drop_frame(self.generation, self.goal.map(|g| g.serial))
        {
            self.dec.set_discard(true);
            self.forget();
            self.discarded = true;
        }
    }

    /// Paused with the clock on this frame or past it. Mostly a pause sets the clock back to the
    /// picture on screen, and the frame after it waits for playback to go on.
    fn paused_on(&self, pts: Timestamp) -> bool {
        !self.p.gate.snapshot().playing && pts <= self.p.clock.now()
    }

    /// A late frame was never made into a picture.
    fn note_passed(&mut self) {
        self.p.probe.late_frames.fetch_add(1, Ordering::SeqCst);
        self.gap = true;
    }

    fn fall_back(&mut self) {
        // The clip may be opened again: decoding runs ahead of the clock, and the seek goes back.
        self.rt.software.store(true, Ordering::Release);
        match open_decoder(&self.p, &self.rt.clone(), self.clip, HwPreference::Off) {
            Ok(dec) => {
                self.dec = dec;
                self.forget();
                self.notify_fallback();
                self.low_latency = false;
                let reached = self.goal.filter(|_| self.settled).map(|g| g.serial);
                self.p.restart(self.generation, reached);
            }
            Err(_) => {
                self.broken = true;
                let _ = self
                    .p
                    .events
                    .send(Event::Error(MessageKey::PlayerOpenFailed));
            }
        }
    }

    /// The demuxer landed past an exact goal; a new seek is on its way.
    fn overshot(&mut self) -> bool {
        let (false, Some(goal), Some(head)) = (self.landed, self.goal, self.pending.front()) else {
            return false;
        };
        self.landed = true;
        let (head, target) = (
            head.pts.rescale(MICROS).pts,
            goal.target.rescale(MICROS).pts,
        );
        let past = match goal.kind {
            GoalKind::Scrub => false,
            GoalKind::Exact => head > target,
            GoalKind::Before => head >= target,
        };
        past && self.p.seek_earlier(self.generation)
    }

    fn decide(&self, now: Timestamp, playing: bool) -> Action {
        if self.broken {
            return Action::Idle;
        }
        if !playing && self.unshown.is_some() && self.goal_settled() {
            return Action::Retry;
        }
        if let Some(goal) = self.goal
            && !self.settled
        {
            if goal.cached {
                return Action::Replay;
            }
            return self.decide_goal(goal);
        }
        if self.halted {
            return Action::Idle;
        }
        let Some(head) = self.pending.front() else {
            if self.dec.stopped_at_keyframe() {
                return Action::Idle;
            }
            if !self.drained {
                return Action::NeedMore;
            }
            if !playing {
                return if self.spans.is_some() && !self.shown {
                    Action::NoPicture
                } else {
                    Action::Idle
                };
            }
            if self.p.has_clip_after(self.clip) {
                return Action::NeedMore;
            }
            let mut end = self.last.map_or(0, |t| t.rescale(MICROS).pts) + self.period_us;
            if self.p.link.enabled() && self.rt.has_audio {
                end = match self.p.audio_end(self.generation, self.clip) {
                    Some(audio) => end.max(audio),
                    // The grace runs from the last sound, however long the track.
                    None => {
                        let heard = self.p.clock.audio_heard();
                        end.max(heard.map_or(0, |t| t.rescale(MICROS).pts)) + AUDIO_TAIL_GRACE_US
                    }
                };
            }
            let wait = end - now.rescale(MICROS).pts;
            return if wait <= 0 {
                Action::Finished
            } else {
                Action::Wait(self.real_wait(wait))
            };
        };
        // Whether a held frame goes up depends on the one after it.
        if !playing && self.held && !self.drained {
            return Action::NeedMore;
        }
        let next = self.pending.get(1);
        if let Some(n) = next
            && n.pts <= now
            && !head.due
        {
            return Action::Drop;
        }
        if next.is_none() && !self.drained {
            return if playing && self.shown && head.pts <= now {
                Action::Present
            } else {
                Action::NeedMore
            };
        }
        if !self.shown && !playing {
            return Action::Present;
        }
        if !playing {
            return Action::Idle;
        }
        if head.pts <= now {
            return Action::Present;
        }
        let wait = head.pts.rescale(MICROS).pts - now.rescale(MICROS).pts;
        Action::Wait(self.real_wait(wait))
    }

    fn decide_goal(&self, goal: Goal) -> Action {
        let (kind, target) = (goal.kind, goal.target);
        let Some(head) = self.pending.front() else {
            return if self.drained {
                Action::GiveUp
            } else {
                Action::NeedMore
            };
        };
        if kind == GoalKind::Scrub {
            return Action::Present;
        }
        let next = self.pending.get(1);
        let reached = match kind {
            // Targets arrive rounded to microseconds, possibly past the frame they name.
            GoalKind::Exact => head.pts.rescale(MICROS).pts >= target.rescale(MICROS).pts,
            _ => head.pts >= target || next.is_some_and(|n| n.pts >= target),
        };
        // A back step whose first frame is no earlier than the frame it started from.
        if goal.step.is_some() && kind == GoalKind::Before && head.pts >= target {
            return Action::StepOver;
        }
        if reached {
            return Action::Present;
        }
        match next {
            Some(_) => Action::Skip,
            None if self.drained && goal.step.is_some() && !self.failed => Action::StepOver,
            None if self.drained => Action::Present,
            None => Action::NeedMore,
        }
    }

    fn real_wait(&self, media_us: i64) -> Duration {
        let micros = media_us.max(0) as f64 / self.p.speed().max(0.01);
        Duration::from_micros(micros as u64)
    }

    /// False when the queue was closed.
    fn feed(&mut self, wait: Duration) -> bool {
        if self.halted || self.broken {
            return true;
        }
        if self.fed_eof && !self.can_advance() {
            return true;
        }
        let stashed = self.stash.take();
        let known = stashed.is_some();
        let item = match stashed {
            Some(item) => item,
            None => match self.p.video_q.pop_timeout(wait) {
                Pop::Closed => return false,
                Pop::Empty => return true,
                Pop::Item(item) => item,
            },
        };
        let (generation, clip) = match &item {
            Item::Packet {
                generation, clip, ..
            }
            | Item::Eof { generation, clip } => (*generation, *clip),
        };
        self.adopt(generation);
        if generation != self.generation {
            return true;
        }
        // Decoding on without the packets in between makes a hardware decoder give up.
        if let Item::Packet { number, .. } = &item
            && !known
        {
            if *number != self.received {
                return true;
            }
            self.received += 1;
        }
        if clip != self.clip || !self.p.is_current(clip, &self.rt) {
            if !(self.fresh || self.fed_eof && self.can_advance()) {
                self.stash = Some(item);
                self.p
                    .gate
                    .wait(self.p.gate.snapshot().version(), FEED_WAIT);
                return true;
            }
            if !self.switch_to(clip) {
                return true;
            }
        }
        if self.fresh
            && let Item::Packet { packet, .. } = &item
        {
            self.floor = packet
                .pts
                .filter(|_| packet.keyframe)
                .map(|t| self.rt.timeline(t));
        }
        self.fresh = false;
        match item {
            Item::Packet { packet, .. } => {
                if let Err(e) = self.dec.send(packet) {
                    if e == MediaError::HwFailed {
                        self.fall_back();
                    } else {
                        self.note_error();
                    }
                }
            }
            Item::Eof { .. } => {
                self.dec.drain();
                self.fed_eof = true;
            }
        }
        true
    }

    /// A seek can land while blocked on the queue, before the loop top saw it.
    fn adopt(&mut self, generation: u64) {
        if generation > self.generation {
            self.reset(generation);
        }
    }

    fn depth(&self) -> usize {
        if self.dec.uses_hardware() && sharpcut_media::hw::surfaces_pooled() {
            return MAX_HISTORY;
        }
        let bytes = self
            .rt
            .info
            .video
            .as_ref()
            .map_or(0, |v| v.width as usize * v.height as usize * 4);
        (self.history_bytes / bytes.max(1)).clamp(1, MAX_SOFT_HISTORY)
    }

    /// Whether the history takes a decoded frame of this time.
    fn keeps(&self, pts: Timestamp) -> bool {
        let scrub = self.goal.is_some_and(|g| g.kind == GoalKind::Scrub);
        !scrub && self.floor.is_some_and(|floor| pts >= floor)
    }

    fn remember(&mut self, frame: Frame) {
        if !self.keeps(frame.pts) {
            return;
        }
        self.history.push_back(frame);
        while self.history.len() > self.depth() {
            self.history.pop_front();
        }
    }

    fn forget(&mut self) {
        self.history.clear();
        self.publish_neighbours(None);
    }

    /// Tells the control thread which steps can be answered from the history.
    fn publish_neighbours(&self, shown: Option<usize>) {
        let at = |i: usize| self.history.get(i).map(|f| f.pts);
        let mut screen = self.p.screen();
        screen.prev = shown.and_then(|i| at(i.checked_sub(1)?));
        screen.next = shown.and_then(|i| at(i + 1));
    }

    /// Marks `pts` as going up. `None` when a seek or a pause got in first and the frame is to be
    /// kept back; `again` for a frame a pause is waiting for.
    fn claim_screen(&self, pts: Timestamp, again: bool) -> Option<Claim> {
        let mut screen = self.p.screen();
        let state = self.p.gate.snapshot();
        // A pause that landed after this frame was chosen keeps it back.
        if state.seek_gen != self.generation
            || (!again && self.shown && !state.playing && self.goal_settled())
        {
            return None;
        }
        let claim = Claim {
            version: state.version(),
            playing: state.playing,
            before: (screen.pts, screen.prev, screen.next),
        };
        screen.pts = Some(pts);
        (screen.prev, screen.next) = (None, None);
        screen.presenting = true;
        Some(claim)
    }

    /// Hands the claimed frame to the sink. `Some` is a refused picture: the screen is then as it
    /// was before the claim. Otherwise `answer` has to follow, through `delivered` for all but
    /// `retry`.
    fn offer(&self, pts: Timestamp, picture: VideoPicture, claim: &Claim) -> Option<VideoPicture> {
        let rotation = self.rt.info.video.as_ref().map_or(0, |v| v.rotation);
        let refused = self.sink.try_present(PresentedFrame {
            pts,
            picture,
            generation: self.generation,
            rotation,
        })?;
        if self.goal_settled() {
            // Before the screen is given back: a step must not wait for the frame that is lost.
            self.p.note_gap(self.generation);
        }
        let mut screen = self.p.screen();
        (screen.pts, screen.prev, screen.next) = claim.before;
        screen.presenting = false;
        Some(refused.picture)
    }

    /// The claimed frame is up. Only now may a step count the goal as done.
    fn answer(&self) {
        let mut screen = self.p.screen();
        screen.answered = (self.generation, self.goal.map_or(0, |g| g.serial));
        screen.presenting = false;
    }

    fn present(&mut self) {
        let Some(pts) = self.pending.front().map(|f| f.pts) else {
            return;
        };
        let Some(claim) = self.claim_screen(pts, false) else {
            return;
        };
        let Some(frame) = self.pending.pop_front() else {
            return;
        };
        // Playback keeps no history: it would copy every picture.
        let copy = (self.goal.is_some() && !self.settled && self.keeps(pts))
            .then(|| frame.picture.try_clone())
            .flatten();
        let after_gap = frame.after_gap;
        let refused = self.offer(pts, frame.picture, &claim);
        if let Some(picture) = refused {
            let frame = Frame {
                pts,
                picture,
                due: false,
                after_gap,
            };
            // A seek, a step or a still picture must not be lost: nothing later replaces it.
            if !claim.playing || !self.goal_settled() {
                if self.refused_too_long() {
                    // The frame is gone: nothing after it follows on from the history.
                    self.forget();
                    self.p.note_gap(self.generation);
                    self.last = Some(pts);
                    // With no picture up, the frame is kept for when the sink frees up.
                    if self.p.screen().pts.is_none() {
                        self.unshown = Some(frame);
                        self.parked = true;
                    }
                    return self.abandon();
                }
                self.pending.push_front(frame);
                self.p.gate.wait(claim.version, MAX_WAIT);
                return;
            }
            self.forget();
            self.unshown = Some(frame);
            self.refused_since = None;
            // Playback is under way: the open is over whether or not this picture comes.
            self.announce_open();
        } else {
            self.unshown = None;
            self.parked = false;
            self.refused_since = None;
            match copy {
                Some(picture) => self.remember(Frame {
                    pts,
                    picture,
                    due: false,
                    after_gap: false,
                }),
                None => self.forget(),
            }
            let newest = self.history.iter().rposition(|f| f.pts == pts);
            self.publish_neighbours(newest);
        }
        // Across a gap the step is not the frame period.
        if let Some(prev) = self.last
            && !after_gap
        {
            let step = pts.rescale(MICROS).pts - prev.rescale(MICROS).pts;
            if step > 0 {
                self.period_us = step;
            }
        }
        if self.unshown.is_some() {
            self.last = Some(pts);
            self.shown = true;
            return self.resume_steps();
        }
        self.delivered(pts);
    }

    fn replay(&mut self) {
        let Some(goal) = self.goal else {
            return;
        };
        let target = goal.target;
        let found = self.history.iter().position(|f| f.pts == target);
        let picture = found.and_then(|i| self.history[i].picture.try_clone());
        let (Some(i), Some(picture)) = (found, picture) else {
            self.p.seek_replayed(self.generation, goal);
            return;
        };
        let Some(claim) = self.claim_screen(target, false) else {
            return;
        };
        // The history keeps the frame, so a refused one is simply replayed again.
        if self.offer(target, picture, &claim).is_some() {
            if self.refused_too_long() {
                return self.abandon();
            }
            self.p.gate.wait(claim.version, MAX_WAIT);
            return;
        }
        self.unshown = None;
        self.refused_since = None;
        self.publish_neighbours(Some(i));
        self.delivered(target);
    }

    fn retry(&mut self) {
        let Some(Frame { pts, picture, .. }) = self.unshown.take() else {
            return;
        };
        let Some(claim) = self.claim_screen(pts, true) else {
            return;
        };
        if let Some(picture) = self.offer(pts, picture, &claim) {
            if !self.parked && self.refused_too_long() {
                if self.p.screen().pts.is_none() {
                    self.unshown = Some(Frame {
                        pts,
                        picture,
                        due: false,
                        after_gap: false,
                    });
                    self.parked = true;
                }
                return self.abandon();
            }
            self.unshown = Some(Frame {
                pts,
                picture,
                due: false,
                after_gap: false,
            });
            let wait = if self.parked { PARKED_WAIT } else { MAX_WAIT };
            self.p.gate.wait(claim.version, wait);
            return;
        }
        self.parked = false;
        self.refused_since = None;
        self.last = Some(pts);
        self.answer();
        self.p.clock_to_picture(self.generation, pts);
    }

    /// Not when a step has gone out since the clock was read: it may lead to this very frame.
    fn drop_late(&mut self) {
        if self
            .p
            .drop_frame(self.generation, self.goal.map(|g| g.serial))
        {
            self.p.probe.late_frames.fetch_add(1, Ordering::SeqCst);
            self.pending.pop_front();
            self.forget();
            match self.pending.front_mut() {
                Some(next) => next.after_gap = true,
                None => self.gap = true,
            }
        }
    }

    fn refused_too_long(&mut self) -> bool {
        self.refused_since
            .get_or_insert_with(Instant::now)
            .elapsed()
            >= self.refuse_limit
    }

    /// The sink has refused the frame for too long. The goal is settled without it and the time
    /// goes back to the picture that is still up, so the two agree. Cut marks follow the picture.
    fn abandon(&mut self) {
        self.refused_since = None;
        self.shown = true;
        if let Some(goal) = self.goal
            && !self.settled
        {
            self.give_up(goal);
        } else {
            self.announce_open();
        }
        let shown = self.p.screen().pts;
        if let Some(pts) = shown {
            self.p.clock_to_picture(self.generation, pts);
        }
    }

    fn give_up(&mut self, goal: Goal) {
        // `play` reads the queued steps and holds the clock for them under this lock: the steps
        // must not be dropped in between.
        let p = self.p.clone();
        let _guard = p.lock_seek();
        self.settled = true;
        self.p.screen().answered = (self.generation, goal.serial);
        *self.p.pending_steps() = 0;
        self.p.settle(self.generation, goal.kind, None);
        self.announce_open();
    }

    fn announce_open(&mut self) {
        if let Some(spans) = self.spans.take() {
            let _ = self.p.events.send(Event::Opened(spans));
            self.p.opened.store(true, Ordering::Release);
        }
    }

    /// What follows a frame going up.
    fn delivered(&mut self, pts: Timestamp) {
        self.last = Some(pts);
        self.shown = true;
        if let Some(goal) = self.goal
            && !self.settled
        {
            // A step may move the clock as soon as the frame is answered: `settle` comes first,
            // and no command gets in between.
            let p = self.p.clone();
            let _guard = p.lock_seek();
            self.settled = true;
            if goal.kind == GoalKind::Scrub {
                self.halted = true;
                self.pending.clear();
            }
            p.settle(self.generation, goal.kind, Some(pts));
            self.answer();
        } else {
            self.answer();
        }
        self.resume_steps();
        self.announce_open();
    }

    /// Steps that came while a frame was going up, or before it was answered.
    fn resume_steps(&self) {
        if *self.p.pending_steps() != 0 {
            self.p.continue_steps();
        }
    }
}

#[cfg(test)]
mod tests {

    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::Receiver;

    use sharpcut_media::{Demuxer, StreamKind};

    use super::super::ClipDecoders;
    use super::super::samples::{Sample, generate};
    use super::*;

    struct NullSink;

    impl VideoSink for NullSink {
        fn present(&self, _: PresentedFrame) {}
    }

    fn rig(path: &std::path::Path) -> (Worker, Demuxer, Arc<Pipeline>) {
        let dem = Demuxer::open(path, Some(usize::MAX)).unwrap();
        let pipeline = super::super::test_pipeline(path, &dem);
        let worker = Worker::new(Context {
            pipeline: pipeline.clone(),
            sink: Arc::new(NullSink),
            hardware: false,
            spans: Vec::new(),
            history_bytes: 512 << 20,
        })
        .unwrap();
        (worker, dem, pipeline)
    }

    /// Refuses every frame until `open` is set.
    #[derive(Default)]
    struct BusySink {
        open: AtomicBool,
        taken: Mutex<Vec<i64>>,
    }

    impl VideoSink for BusySink {
        fn present(&self, frame: PresentedFrame) {
            self.taken.lock().unwrap().push(frame.pts.pts);
        }

        fn try_present(&self, frame: PresentedFrame) -> Option<PresentedFrame> {
            if !self.open.load(Ordering::Relaxed) {
                return Some(frame);
            }
            self.present(frame);
            None
        }
    }

    fn busy_rig(path: &std::path::Path) -> (Worker, Arc<Pipeline>, Arc<BusySink>, Receiver<Event>) {
        let dem = Demuxer::open(path, Some(usize::MAX)).unwrap();
        let (pipeline, events) = super::super::test_pipeline_events(path, &dem);
        let sink = Arc::new(BusySink::default());
        let worker = Worker::new(Context {
            pipeline: pipeline.clone(),
            sink: sink.clone(),
            hardware: false,
            spans: Vec::new(),
            history_bytes: 512 << 20,
        })
        .unwrap();
        (worker, pipeline, sink, events)
    }

    fn blank(pts: Timestamp) -> Frame {
        Frame {
            pts,
            picture: VideoPicture::Rgba {
                width: 1,
                height: 1,
                data: vec![0; 4],
            },
            due: false,
            after_gap: false,
        }
    }

    fn queue_video(p: &Pipeline, dem: &mut Demuxer, number: &mut u64) {
        let packet = loop {
            let packet = dem.read().unwrap().unwrap();
            if packet.kind == StreamKind::Video {
                break packet;
            }
        };
        p.video_q.push_wait(
            Item::Packet {
                generation: 1,
                clip: 0,
                number: *number,
                packet,
            },
            64,
            Duration::ZERO,
        );
        *number += 1;
    }

    /// Feeds and decodes until the queue is full.
    fn fill_up(w: &mut Worker, dem: &mut Demuxer, number: &mut u64) -> Vec<i64> {
        while w.pending.len() < MAX_PENDING {
            queue_video(&w.p.clone(), dem, number);
            assert!(w.feed(Duration::ZERO));
            w.fill();
        }
        queued(w)
    }

    fn queued(w: &Worker) -> Vec<i64> {
        let at = w.pending.iter().map(|f| f.pts.rescale(MICROS).pts / 1000);
        at.collect()
    }

    /// The times in the queue once it is full, decoding from the start with the clock at
    /// `clock_ms`: a decoder that is that far behind.
    fn behind_in(
        path: &std::path::Path,
        clock_ms: i64,
        set: impl FnOnce(&mut Worker),
    ) -> (Worker, Arc<Pipeline>, Vec<i64>) {
        let (mut w, mut dem, p) = rig(path);
        p.clock.reset(Timestamp::new(clock_ms * 1000, MICROS), 1);
        (w.playing, w.shown) = (true, true);
        w.late_picture = Duration::from_secs(3600);
        p.gate.update(|g| (g.playing, g.contiguous) = (true, true));
        set(&mut w);
        let at = fill_up(&mut w, &mut dem, &mut 0);
        (w, p, at)
    }

    fn behind(clock_ms: i64, set: impl FnOnce(&mut Worker)) -> (Worker, Arc<Pipeline>, Vec<i64>) {
        behind_in(&generate(Sample::AvH264).path, clock_ms, set)
    }

    fn goal(serial: u64) -> Goal {
        Goal {
            generation: 1,
            serial,
            kind: GoalKind::Exact,
            target: Timestamp::new(0, MICROS),
            back: 0,
            step: None,
            cached: false,
        }
    }

    #[test]
    fn a_step_that_has_just_gone_out_loses_no_frame() {
        // The step retargeted the decoder after the loop last looked: its goal is not the
        // worker's yet.
        let (w, p, at) = behind(1000, |w| {
            w.p.gate.update(|g| g.goal = Some(goal(2)));
            (w.goal, w.settled) = (Some(goal(1)), true);
        });
        assert_eq!(at, [0, 40, 80]);
        assert_eq!(p.probe.late_frames.load(Ordering::SeqCst), 0);
        assert!(p.gate.snapshot().contiguous);
        drop(w);
    }

    #[test]
    fn frames_decoded_while_not_late_playing_do_not_count_as_left_out() {
        let s = generate(Sample::AvH264);
        let (mut w, mut dem, p) = rig(&s.path);
        p.clock.reset(Timestamp::new(1_000_000, MICROS), 1);
        (w.playing, w.shown) = (true, true);
        w.late_picture = Duration::from_millis(150);
        let mut number = 0;
        fill_up(&mut w, &mut dem, &mut number);
        // A pause, over which the queue is refilled.
        w.playing = false;
        for _ in 0..6 {
            w.pending.pop_front();
            fill_up(&mut w, &mut dem, &mut number);
        }
        w.playing = true;
        p.clock.reset(Timestamp::new(3_000_000, MICROS), 1);
        w.pending.clear();
        fill_up(&mut w, &mut dem, &mut number);
        assert!(!w.keep_decoding);
    }

    #[test]
    fn the_frame_before_a_still_stretch_is_shown_although_late() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.mp4");
        // 25 frames 40 ms apart, then nothing until 4 s.
        let made = std::process::Command::new(sharpcut_testmedia::ffmpeg_bin())
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg("testsrc2=size=320x240:rate=25:duration=2")
            .args([
                "-vf",
                "setpts=(N+gte(N\\,25)*75)/(25*TB)",
                "-fps_mode",
                "vfr",
            ])
            .args(["-c:v", "libx264", "-pix_fmt", "yuv420p"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(made.success());
        let (_, _, at) = behind_in(&path, 1100, |_| {});
        assert_eq!(at, [0, 960, 4000]);
    }

    /// Late playback at 1000 ms with the frame of that time held back, then a pause that leaves
    /// the clock at `clock_ms`.
    fn paused_with_a_held_frame(
        w: &mut Worker,
        dem: &mut Demuxer,
        number: &mut u64,
        clock_ms: i64,
    ) {
        let p = w.p.clone();
        p.clock.reset(Timestamp::new(1_000_000, MICROS), 1);
        p.gate.update(|g| g.playing = true);
        (w.playing, w.shown) = (true, true);
        w.late_picture = Duration::from_secs(3600);
        while w.decoded != Some(1_000_000) {
            queue_video(&p, dem, number);
            assert!(w.feed(Duration::ZERO));
            w.fill();
        }
        assert!(w.held);
        // The one that was due at once.
        assert_eq!(queued(w), [0]);
        assert!(w.pending[0].due);
        p.gate.update(|g| g.playing = false);
        p.clock.reset(Timestamp::new(clock_ms * 1000, MICROS), 1);
        w.follow(false);
    }

    #[test]
    fn a_pause_does_not_lose_the_frame_held_back() {
        let s = generate(Sample::AvH264);
        let (mut w, mut dem, p) = rig(&s.path);
        let mut number = 0;
        // As a rule it goes back to the picture on screen, which is an earlier one.
        paused_with_a_held_frame(&mut w, &mut dem, &mut number, 960);
        assert_eq!(fill_up(&mut w, &mut dem, &mut number), [0, 1000, 1040]);
        assert!(w.unshown.is_none());
        assert_eq!(p.probe.late_frames.load(Ordering::SeqCst), 24);
    }

    #[test]
    fn the_frame_held_back_goes_up_on_a_pause_if_the_clock_is_on_it() {
        let s = generate(Sample::AvH264);
        let (mut w, p, sink, _events) = busy_rig(&s.path);
        let mut dem = Demuxer::open(&s.path, Some(usize::MAX)).unwrap();
        sink.open.store(true, Ordering::Relaxed);
        let mut number = 0;
        paused_with_a_held_frame(&mut w, &mut dem, &mut number, 1010);
        assert_eq!(fill_up(&mut w, &mut dem, &mut number), [1040, 1080, 1120]);
        assert!(w.pending[0].after_gap);
        assert!(matches!(w.decide(p.clock.now(), false), Action::Retry));
        w.retry();
        let at = Timestamp::new(1_000_000, MICROS);
        assert_eq!(p.screen().pts.unwrap().rescale(MICROS), at);
        assert_eq!(p.clock.now().rescale(MICROS), at);
        assert!(matches!(w.decide(at, false), Action::Idle));
        // Playing on goes forward from there.
        p.gate.update(|g| g.playing = true);
        w.playing = true;
        while !w.pending.is_empty() {
            w.present();
        }
        let shown = sink.taken.lock().unwrap().clone();
        assert!(shown.is_sorted() && shown.len() == 4, "{shown:?}");
    }

    #[test]
    fn a_full_queue_does_not_keep_the_held_frame_from_going_up_on_a_pause() {
        let s = generate(Sample::AvH264);
        let (mut w, mut dem, p) = rig(&s.path);
        let mut number = 0;
        paused_with_a_held_frame(&mut w, &mut dem, &mut number, 1010);
        w.pending.push_back(Frame {
            due: true,
            ..blank(Timestamp::new(40_000, MICROS))
        });
        for _ in 0..50 {
            w.fill();
            if !matches!(w.decide(p.clock.now(), false), Action::NeedMore) {
                break;
            }
            queue_video(&p, &mut dem, &mut number);
            assert!(w.feed(Duration::ZERO));
        }
        let up = w.unshown.as_ref().map(|f| f.pts.rescale(MICROS).pts);
        assert_eq!(up, Some(1_000_000));
        assert!(queued(&w).iter().all(|&at| at > 1000));
    }

    #[test]
    fn the_last_frame_goes_up_on_a_pause_that_lands_while_it_is_made() {
        let s = generate(Sample::AvH264);
        let (mut w, p, sink, _events) = busy_rig(&s.path);
        let mut dem = Demuxer::open(&s.path, Some(usize::MAX)).unwrap();
        sink.open.store(true, Ordering::Relaxed);
        p.clock.reset(Timestamp::new(5_970_000, MICROS), 1);
        // Playing when the loop last looked.
        (w.playing, w.shown) = (true, true);
        p.gate.update(|g| g.playing = false);
        w.late_picture = Duration::from_secs(3600);
        while let Some(packet) = dem.read().unwrap() {
            if packet.kind == StreamKind::Video {
                w.dec.send(packet).unwrap();
                w.fill();
            }
        }
        assert_eq!(queued(&w), [0]);
        w.dec.drain();
        w.fed_eof = true;
        w.fill();
        assert!(w.drained);
        // An older one would go up after it.
        assert!(w.pending.is_empty());
        w.retry();
        let at = Timestamp::new(5_960_000, MICROS);
        assert_eq!(p.screen().pts.unwrap().rescale(MICROS), at);
        // It stays up for its time.
        assert!(matches!(w.decide(at, true), Action::Wait(_)));
    }

    #[test]
    fn a_frame_held_back_whose_time_is_over_at_the_pause_is_left_out() {
        let s = generate(Sample::AvH264);
        let (mut w, mut dem, p) = rig(&s.path);
        let mut number = 0;
        paused_with_a_held_frame(&mut w, &mut dem, &mut number, 1500);
        assert_eq!(fill_up(&mut w, &mut dem, &mut number), [0, 1040, 1080]);
        assert!(w.unshown.is_none());
        assert_eq!(p.probe.late_frames.load(Ordering::SeqCst), 25);
    }

    #[test]
    fn frames_whose_time_is_over_are_not_made_into_pictures() {
        let (w, p, at) = behind(1000, |_| {});
        // One late picture is due at once; then nothing until the frame the clock is on.
        assert_eq!(at, [0, 1000, 1040]);
        assert!(w.pending[0].due && !w.pending[1].due);
        assert_eq!(p.probe.late_frames.load(Ordering::SeqCst), 24);
        // A forward step may not decode on: it has to seek.
        assert!(!p.gate.snapshot().contiguous);
        assert!(w.history.is_empty());
        // The one that is due goes up although the next one's time has come.
        assert!(matches!(
            w.decide(Timestamp::new(2_000_000, MICROS), true),
            Action::Present
        ));
    }

    #[test]
    fn every_frame_is_decoded_to_a_picture_unless_playback_is_under_way() {
        let not: [fn(&mut Worker); 4] = [
            |w| w.playing = false,
            |w| w.shown = false,
            |w| {
                w.goal = Some(Goal {
                    generation: 1,
                    serial: 1,
                    kind: GoalKind::Exact,
                    target: Timestamp::new(2_000_000, MICROS),
                    back: 0,
                    step: None,
                    cached: false,
                });
            },
            // A video below the rate that late playback keeps, as one under 10 fps.
            |w| w.late_picture = Duration::from_millis(30),
        ];
        for set in not {
            let (_, p, at) = behind(1000, set);
            assert_eq!(at, [0, 40, 80]);
            assert_eq!(p.probe.late_frames.load(Ordering::SeqCst), 0);
        }
    }

    fn lateness(now: i64, period: i64) -> Lateness {
        Lateness {
            now,
            period,
            speed: 1.0,
            interval: LATE_PICTURE,
            due_at: None,
            decoded: None,
            keep_decoding: false,
        }
    }

    #[test]
    fn late_playback_keeps_ten_pictures_a_second() {
        let start = Instant::now();
        // A decoder that puts out 60 fps video at 50 frames a second, far behind.
        let mut late = lateness(100_000_000, 16_667);
        let shown = (0..100u32)
            .filter(|&i| {
                let pts = Timestamp::new(i64::from(i) * 16_667, MICROS);
                late.judge(pts, start + Duration::from_millis(20) * i, false)
                    .0
                    == Wanted::Yes
            })
            .count();
        assert_eq!(shown, 20);
    }

    #[test]
    fn the_decoder_leaves_frames_out_only_while_far_behind() {
        let now = Instant::now();
        let at = |us| Timestamp::new(us, MICROS);
        let mut late = lateness(1_000_000, 40_000);
        assert_eq!(late.judge(at(880_000), now, false).2, None);
        assert_eq!(late.judge(at(820_000), now, false).2, Some(true));
        // Its slot is not over, then it is not even due.
        assert_eq!(late.judge(at(980_000), now, false).2, Some(false));
        assert_eq!(
            late.judge(at(1_020_000), now, false),
            (Wanted::Yes, false, Some(false))
        );
        assert_eq!(late.judge(at(1_060_000), now, true).0, Wanted::Before);
    }

    #[test]
    fn frames_are_not_left_out_again_where_that_leaves_too_few() {
        let now = Instant::now();
        let at = |us| Timestamp::new(us, MICROS);
        let mut late = lateness(10_000_000, 40_000);
        assert_eq!(late.judge(at(0), now, false).2, Some(true));
        assert_eq!(late.judge(at(360_000), now, false).2, Some(false));
        assert!(late.keep_decoding);
    }

    #[test]
    fn a_pause_and_a_seek_end_leaving_frames_out() {
        let s = generate(Sample::AvH264);
        let (mut w, _dem, p) = rig(&s.path);
        w.follow(true);
        w.discard();
        assert!(w.dec.discarding());
        w.follow(false);
        assert!(!w.dec.discarding());
        w.follow(true);
        w.discard();
        p.seek(Timestamp::new(2_000_000, MICROS), GoalKind::Exact);
        w.reset(p.gate.snapshot().seek_gen);
        assert!(!w.dec.discarding());
    }

    #[test]
    fn leaving_frames_out_ends_the_history_and_the_run() {
        let s = generate(Sample::AvH264);
        let (mut w, _dem, p) = rig(&s.path);
        let [back, up] = [40_000, 80_000].map(|us| Timestamp::new(us, MICROS));
        p.gate.update(|g| g.contiguous = true);
        w.history.extend([blank(back), blank(up)]);
        w.publish_neighbours(Some(1));
        assert_eq!(p.screen().prev, Some(back));
        w.discard();
        assert!(w.history.is_empty());
        assert_eq!(p.screen().prev, None);
        assert!(!p.gate.snapshot().contiguous);
    }

    #[test]
    fn a_frame_queued_before_a_gap_does_not_use_it_up() {
        let s = generate(Sample::AvH264);
        let (mut w, _dem, p) = rig(&s.path);
        let at = |ms: i64| Timestamp::new(ms * 1000, MICROS);
        p.gate.update(|g| g.playing = true);
        (w.last, w.period_us) = (Some(at(0)), 40_000);
        // The gap is between the two queued frames.
        w.pending.push_back(blank(at(40)));
        w.pending.push_back(Frame {
            after_gap: true,
            ..blank(at(2000))
        });
        w.present();
        w.present();
        assert_eq!(w.period_us, 40_000);
    }

    #[test]
    fn a_refused_seek_frame_is_kept_until_the_sink_takes_it() {
        let s = generate(Sample::AvH264);
        let (mut w, p, sink, _events) = busy_rig(&s.path);
        let at = Timestamp::new(2_000_000, MICROS);
        p.seek(at, GoalKind::Exact);
        w.reset(p.gate.snapshot().seek_gen);
        w.floor = Some(at);
        w.pending.push_back(blank(at));
        w.present();
        assert_eq!(p.screen().pts, None);
        assert!(!w.settled);
        assert!(!p.settled(&p.gate.snapshot(), &p.screen()));
        assert_eq!(w.pending.len(), 1);
        assert!(w.history.is_empty());
        sink.open.store(true, Ordering::Relaxed);
        w.present();
        assert_eq!(*sink.taken.lock().unwrap(), [at.pts]);
        assert_eq!(p.screen().pts, Some(at));
        assert!(w.settled);
        assert_eq!(w.history.len(), 1);
    }

    #[test]
    fn a_refused_cached_step_keeps_the_screen_and_is_replayed() {
        let s = generate(Sample::AvH264);
        let (mut w, p, sink, _events) = busy_rig(&s.path);
        let [back, up] = [40_000, 80_000].map(|us| Timestamp::new(us, MICROS));
        p.seek(up, GoalKind::Exact);
        let generation = p.gate.snapshot().seek_gen;
        w.reset(generation);
        w.history.extend([blank(back), blank(up)]);
        {
            let mut screen = p.screen();
            (screen.pts, screen.prev) = (Some(up), Some(back));
        }
        p.replay(generation, back);
        w.goal = p.gate.snapshot().goal;
        w.shown = true;
        assert!(matches!(w.decide(back, false), Action::Replay));
        w.replay();
        {
            let screen = p.screen();
            assert_eq!((screen.pts, screen.prev), (Some(up), Some(back)));
            assert_eq!(screen.next, None);
            assert!(!screen.presenting);
        }
        assert!(!p.settled(&p.gate.snapshot(), &p.screen()));
        assert!(!w.settled);
        assert_eq!(w.history.len(), 2);
        assert!(matches!(w.decide(back, false), Action::Replay));
        sink.open.store(true, Ordering::Relaxed);
        w.replay();
        assert_eq!(*sink.taken.lock().unwrap(), [back.pts]);
        {
            let screen = p.screen();
            assert_eq!((screen.pts, screen.next), (Some(back), Some(up)));
        }
        assert!(p.settled(&p.gate.snapshot(), &p.screen()));
        assert!(w.settled);
    }

    #[test]
    fn a_frame_refused_during_playback_is_shown_after_the_pause() {
        let s = generate(Sample::AvH264);
        let (mut w, p, sink, _events) = busy_rig(&s.path);
        let at = Timestamp::new(1_000_000, MICROS);
        p.gate.update(|g| g.playing = true);
        w.pending.push_back(blank(at));
        w.present();
        assert_eq!(p.screen().pts, None);
        assert!(w.pending.is_empty());
        p.gate.update(|g| g.playing = false);
        assert!(matches!(w.decide(at, false), Action::Retry));
        w.retry();
        assert!(matches!(w.decide(at, false), Action::Retry));
        sink.open.store(true, Ordering::Relaxed);
        w.retry();
        assert_eq!(*sink.taken.lock().unwrap(), [at.pts]);
        assert_eq!(p.screen().pts, Some(at));
        assert!(w.unshown.is_none());
    }

    #[test]
    fn the_clock_goes_back_to_a_frame_shown_after_the_pause() {
        let s = generate(Sample::AvH264);
        let (mut w, p, sink, events) = busy_rig(&s.path);
        let at = Timestamp::new(1_000_000, MICROS);
        p.gate.update(|g| g.playing = true);
        w.pending.push_back(blank(at));
        w.present();
        p.clock
            .reset(Timestamp::new(1_500_000, MICROS), p.gate.snapshot().epoch);
        p.pause();
        sink.open.store(true, Ordering::Relaxed);
        events.try_iter().for_each(drop);
        w.retry();
        assert_eq!(p.clock.now().rescale(MICROS), at);
        assert!(events.try_iter().any(|e| matches!(
            e,
            Event::Clock { position, playing: false } if position == at
        )));
    }

    #[test]
    fn a_refused_frame_does_not_lower_how_far_the_decoder_is_drained() {
        let s = generate(Sample::AvH264);
        let (mut w, mut dem, p) = rig(&s.path);
        for number in 0..25 {
            let packet = dem.read().unwrap().unwrap();
            p.video_q.push_wait(
                Item::Packet {
                    generation: 1,
                    clip: 0,
                    number,
                    packet,
                },
                64,
                Duration::ZERO,
            );
        }
        w.unshown = Some(blank(Timestamp::new(0, MICROS)));
        // Feeding only while there is room is what the run loop does.
        for _ in 0..25 {
            w.fill();
            if w.pending.len() < MAX_PENDING {
                assert!(w.feed(Duration::ZERO));
            }
        }
        assert_eq!(w.pending.len(), MAX_PENDING);
        assert_eq!(w.errors, 0);
    }

    #[test]
    fn a_seek_frame_the_sink_keeps_refusing_is_given_up_with_the_time_on_the_picture() {
        let s = generate(Sample::AvH264);
        let (mut w, p, _sink, events) = busy_rig(&s.path);
        w.refuse_limit = Duration::from_secs(1);
        let shown = Timestamp::new(500_000, MICROS);
        let target = Timestamp::new(2_000_000, MICROS);
        p.screen().pts = Some(shown);
        p.seek(target, GoalKind::Exact);
        w.reset(p.gate.snapshot().seek_gen);
        w.pending.push_back(blank(target));
        w.history.push_back(blank(shown));
        w.present();
        assert_eq!(w.pending.len(), 1, "kept while the limit has not passed");
        assert!(!w.settled);
        assert!(p.gate.snapshot().contiguous);
        // The refusal began longer ago than the limit.
        w.refused_since = Instant::now().checked_sub(Duration::from_secs(2));
        w.present();
        assert!(w.pending.is_empty());
        assert!(w.history.is_empty(), "a hole in the run is no history");
        assert!(
            !p.gate.snapshot().contiguous,
            "the decoder no longer follows the index"
        );
        assert_eq!(w.last, Some(target));
        assert!(w.settled);
        assert!(p.settled(&p.gate.snapshot(), &p.screen()));
        assert_eq!(
            p.screen().pts,
            Some(shown),
            "the label must follow the picture"
        );
        assert_eq!(p.clock.now().rescale(MICROS), shown);
        assert!(events.try_iter().any(|e| matches!(e, Event::Opened(_))));
    }

    #[test]
    fn giving_up_waits_for_a_play_that_is_reading_the_queued_steps() {
        let s = generate(Sample::AvH264);
        let (mut w, p, _sink, _events) = busy_rig(&s.path);
        p.seek(Timestamp::new(2_000_000, MICROS), GoalKind::Exact);
        w.reset(p.gate.snapshot().seek_gen);
        let goal = w.goal.unwrap();
        *p.pending_steps() = -1;
        let (held, taken) = std::sync::mpsc::channel();
        let holder = {
            let p = p.clone();
            std::thread::spawn(move || {
                let _guard = p.lock_seek();
                held.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(150));
                // Still queued: the play that holds the lock has not been overtaken.
                assert_eq!(*p.pending_steps(), -1);
            })
        };
        taken.recv().unwrap();
        w.give_up(goal);
        holder.join().unwrap();
        assert_eq!(*p.pending_steps(), 0);
    }

    #[test]
    fn a_step_right_after_a_seek_frame_keeps_its_time() {
        let s = generate(Sample::AvH264);
        let (mut w, p, sink, _events) = busy_rig(&s.path);
        sink.open.store(true, Ordering::Relaxed);
        let [back, up] = [40_000, 80_000].map(|us| Timestamp::new(us, MICROS));
        p.seek(up, GoalKind::Exact);
        w.reset(p.gate.snapshot().seek_gen);
        w.floor = Some(back);
        w.history.push_back(blank(back));
        w.pending.push_back(blank(up));
        let until = |cond: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_millis(300);
            while !cond() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
            cond()
        };
        let (held, taken) = std::sync::mpsc::channel();
        let answered_early = std::thread::scope(|scope| {
            let other = scope.spawn(|| {
                // `settle` needs the clip list before it touches the clock, so it stops there.
                let clips = p.lock_clips();
                held.send(()).unwrap();
                let answered = until(&|| p.settled(&p.gate.snapshot(), &p.screen()));
                let step = scope.spawn(|| p.step(false));
                until(&|| step.is_finished());
                drop(clips);
                step.join().unwrap();
                answered
            });
            taken.recv().unwrap();
            w.present();
            other.join().unwrap()
        });
        let goal = p.gate.snapshot().goal.unwrap();
        assert_eq!((goal.target, goal.cached), (back, true));
        assert_eq!(*p.pending_steps(), 0);
        assert_eq!(p.clock.now().rescale(MICROS), back);
        assert!(
            !answered_early,
            "answered before the clock was on the frame"
        );
    }

    #[test]
    fn a_step_right_after_giving_up_keeps_its_time() {
        let s = generate(Sample::AvH264);
        let (mut w, p, _sink, _events) = busy_rig(&s.path);
        let [back, up] = [40_000, 80_000].map(|us| Timestamp::new(us, MICROS));
        p.seek(up, GoalKind::Exact);
        let generation = p.gate.snapshot().seek_gen;
        w.reset(generation);
        {
            let mut screen = p.screen();
            (screen.pts, screen.prev) = (Some(up), Some(back));
        }
        w.give_up(w.goal.unwrap());
        p.step(false);
        p.clock_to_picture(generation, up);
        assert_eq!(p.clock.now().rescale(MICROS), back);
    }

    const FRAMES: [Timestamp; 3] = [
        Timestamp::new(2_000_000, MICROS),
        Timestamp::new(2_040_000, MICROS),
        Timestamp::new(2_080_000, MICROS),
    ];

    /// The first of `FRAMES` is on screen and playback is late: the others are both due.
    fn late_playback(w: &mut Worker, p: &Pipeline) {
        p.set_frames(0, super::super::Frames::All(Arc::new(FRAMES.to_vec())));
        p.seek(FRAMES[0], GoalKind::Exact);
        w.reset(p.gate.snapshot().seek_gen);
        w.pending.extend(FRAMES.map(blank));
        w.present();
        assert!(w.settled && p.gate.snapshot().contiguous);
        p.gate.update(|g| g.playing = true);
        p.clock.reset(FRAMES[2], p.gate.snapshot().epoch);
        assert!(matches!(w.decide(FRAMES[2], true), Action::Drop));
    }

    #[test]
    fn a_step_out_before_a_late_frame_is_dropped_still_shows_that_frame() {
        let s = generate(Sample::AvH264);
        let (mut w, p, sink, _events) = busy_rig(&s.path);
        sink.open.store(true, Ordering::Relaxed);
        late_playback(&mut w, &p);
        p.step(true);
        w.drop_late();
        w.goal = p.gate.snapshot().goal;
        w.settled = false;
        assert_eq!(w.goal.unwrap().target, FRAMES[1]);
        w.present();
        assert_eq!(p.screen().pts, Some(FRAMES[1]));
    }

    #[test]
    fn a_step_cannot_ask_for_a_frame_that_was_just_dropped() {
        let s = generate(Sample::AvH264);
        let (mut w, p, sink, _events) = busy_rig(&s.path);
        sink.open.store(true, Ordering::Relaxed);
        late_playback(&mut w, &p);
        w.drop_late();
        // The step had looked at the gate before the drop.
        assert!(!p.retarget(w.generation, FRAMES[1], None));
        assert_eq!(p.gate.snapshot().goal.unwrap().target, FRAMES[0]);
    }

    /// Refuses a frame while a forward step comes in.
    #[derive(Default)]
    struct StepSink {
        p: std::sync::OnceLock<Arc<Pipeline>>,
        refuse: AtomicBool,
    }

    impl VideoSink for StepSink {
        fn present(&self, _: PresentedFrame) {}

        fn try_present(&self, frame: PresentedFrame) -> Option<PresentedFrame> {
            if !self.refuse.load(Ordering::Relaxed) {
                return None;
            }
            self.p.get().unwrap().step(true);
            Some(frame)
        }
    }

    #[test]
    fn a_step_during_a_refused_frame_starts_from_the_picture_still_up() {
        let s = generate(Sample::AvH264);
        let dem = Demuxer::open(&s.path, Some(usize::MAX)).unwrap();
        for paused in [false, true] {
            let p = super::super::test_pipeline(&s.path, &dem);
            let sink = Arc::new(StepSink::default());
            let _ = sink.p.set(p.clone());
            let mut w = Worker::new(Context {
                pipeline: p.clone(),
                sink: sink.clone(),
                hardware: false,
                spans: Vec::new(),
                history_bytes: 512 << 20,
            })
            .unwrap();
            late_playback(&mut w, &p);
            sink.refuse.store(true, Ordering::Relaxed);
            if paused {
                w.unshown = w.pending.pop_front();
                p.pause();
                w.retry();
                w.resume_steps();
            } else {
                w.present();
            }
            assert_eq!(p.screen().pts, Some(FRAMES[0]));
            assert_eq!(*p.pending_steps(), 0);
            let goal = p.gate.snapshot().goal.unwrap();
            assert_eq!(goal.target, FRAMES[1], "paused={paused}");
            assert!(goal.generation > w.generation, "the frame is decoded again");
        }
    }

    #[test]
    fn a_refused_frame_is_a_gap_before_the_screen_is_given_back() {
        let s = generate(Sample::AvH264);
        let (mut w, p, sink, _events) = busy_rig(&s.path);
        sink.open.store(true, Ordering::Relaxed);
        late_playback(&mut w, &p);
        sink.open.store(false, Ordering::Relaxed);
        let claim = w.claim_screen(FRAMES[1], false).unwrap();
        let frame = w.pending.pop_front().unwrap();
        assert!(w.offer(frame.pts, frame.picture, &claim).is_some());
        assert!(!p.screen().presenting);
        assert!(!p.gate.snapshot().contiguous);
    }

    #[test]
    fn a_kept_picture_that_is_gone_is_sought_only_while_its_step_stands() {
        let s = generate(Sample::AvH264);
        let (mut w, p, _sink, _events) = busy_rig(&s.path);
        let [back, up, far] = [40_000, 80_000, 3_000_000].map(|us| Timestamp::new(us, MICROS));
        p.seek(up, GoalKind::Exact);
        let generation = p.gate.snapshot().seek_gen;
        w.reset(generation);
        p.replay(generation, back);
        w.goal = p.gate.snapshot().goal;
        // A step that came meanwhile is still to be taken from the picture sought.
        *p.pending_steps() = -1;
        w.replay();
        let snap = p.gate.snapshot();
        assert_eq!(snap.goal.unwrap().target, back);
        assert!(snap.seek_gen > generation);
        assert_eq!(*p.pending_steps(), -1);

        p.replay(snap.seek_gen, back);
        w.reset(snap.seek_gen);
        p.seek(far, GoalKind::Exact);
        w.replay();
        assert_eq!(p.gate.snapshot().goal.unwrap().target, far);
    }

    #[test]
    fn play_releases_a_hold_that_is_already_settled() {
        let s = generate(Sample::AvH264);
        let (mut w, p, _sink, _events) = busy_rig(&s.path);
        p.seek(Timestamp::new(2_000_000, MICROS), GoalKind::Exact);
        w.reset(p.gate.snapshot().seek_gen);
        let goal = w.goal.unwrap();
        w.give_up(goal);
        // The hold a queued play left behind when the steps were dropped under it.
        p.gate.update(|g| g.hold = true);
        p.play();
        let snap = p.gate.snapshot();
        assert!(snap.playing && !snap.hold);
    }

    #[test]
    fn a_first_frame_refused_past_the_limit_is_shown_when_the_sink_frees_up() {
        let s = generate(Sample::AvH264);
        let (mut w, p, sink, events) = busy_rig(&s.path);
        w.refuse_limit = Duration::from_secs(1);
        let target = Timestamp::new(0, MICROS);
        p.seek(target, GoalKind::Exact);
        w.reset(p.gate.snapshot().seek_gen);
        w.pending.push_back(blank(target));
        w.refused_since = Instant::now().checked_sub(Duration::from_secs(2));
        w.present();
        assert!(events.try_iter().any(|e| matches!(e, Event::Opened(_))));
        assert!(w.settled && w.parked);
        assert!(w.unshown.is_some(), "the frame is kept");
        assert!(w.history.is_empty());
        assert_eq!(p.screen().pts, None);
        assert!(matches!(w.decide(target, false), Action::Retry));
        for _ in 0..2 {
            w.retry();
            assert!(w.unshown.is_some(), "still kept, not given up again");
            assert!(w.parked);
        }
        sink.open.store(true, Ordering::Relaxed);
        w.retry();
        assert_eq!(*sink.taken.lock().unwrap(), [target.pts]);
        assert_eq!(p.screen().pts, Some(target));
        assert!(w.unshown.is_none() && !w.parked);
        assert!(!matches!(w.decide(target, false), Action::Retry));
    }

    #[test]
    fn a_frame_refused_during_playback_is_given_up_after_the_pause_too() {
        let s = generate(Sample::AvH264);
        let (mut w, p, _sink, _events) = busy_rig(&s.path);
        w.refuse_limit = Duration::from_secs(1);
        let shown = Timestamp::new(500_000, MICROS);
        let refused = Timestamp::new(2_000_000, MICROS);
        {
            let mut screen = p.screen();
            (screen.pts, screen.answered) = (Some(shown), (w.generation, 0));
        }
        p.gate.update(|g| g.playing = true);
        w.pending.push_back(blank(refused));
        w.present();
        assert!(w.unshown.is_some());
        assert!(
            w.refused_since.is_none(),
            "a playback refusal leaves no deadline behind"
        );
        p.clock.reset(refused, p.gate.snapshot().epoch);
        p.pause();
        w.retry();
        assert!(w.unshown.is_some(), "kept while the limit has not passed");
        w.refused_since = Instant::now().checked_sub(Duration::from_secs(2));
        w.retry();
        assert!(w.unshown.is_none());
        assert_eq!(
            p.clock.now().rescale(MICROS),
            shown,
            "time and picture agree"
        );
        assert!(w.refused_since.is_none());
    }

    #[test]
    fn a_video_without_a_picture_still_ends_the_open() {
        let s = generate(Sample::AvH264);
        let (mut w, _p, _sink, events) = busy_rig(&s.path);
        w.fed_eof = true;
        w.drained = true;
        let now = Timestamp::new(0, MICROS);
        assert!(matches!(w.decide(now, false), Action::NoPicture));
        w.announce_open();
        assert!(events.try_iter().any(|e| matches!(e, Event::Opened(_))));
        assert!(matches!(w.decide(now, false), Action::Idle));

        // A seek that ends without a frame says so too.
        let (mut w, p2, _sink, events) = busy_rig(&s.path);
        p2.seek(Timestamp::new(1_000_000, MICROS), GoalKind::Exact);
        w.reset(p2.gate.snapshot().seek_gen);
        w.fed_eof = true;
        w.drained = true;
        let goal = w.goal.unwrap();
        assert!(matches!(w.decide(now, false), Action::GiveUp));
        w.give_up(goal);
        assert!(events.try_iter().any(|e| matches!(e, Event::Opened(_))));
    }

    fn seek_lands_while_blocked(p: &Pipeline) {
        p.gate.update(|g| g.seek_gen = 2);
    }

    #[test]
    fn first_packet_of_a_new_generation_is_not_dropped() {
        let s = generate(Sample::AvH264);
        let (mut w, mut dem, p) = rig(&s.path);
        seek_lands_while_blocked(&p);
        let mut n = 0;
        while n < 25 {
            let packet = dem.read().unwrap().unwrap();
            assert_eq!(packet.kind, StreamKind::Video);
            p.video_q.push_wait(
                Item::Packet {
                    generation: 2,
                    clip: 0,
                    number: n,
                    packet,
                },
                64,
                Duration::ZERO,
            );
            n += 1;
        }
        p.video_q.push_wait(
            Item::Eof {
                generation: 2,
                clip: 0,
            },
            64,
            Duration::ZERO,
        );
        for _ in 0..26 {
            assert!(w.feed(Duration::ZERO));
        }
        assert_eq!(w.generation, 2);
        assert!(w.fed_eof);
        w.fill();
        assert_eq!(w.pending.front().map(|f| f.pts.pts), Some(0));
    }

    /// A seek clears the queue just before the generation changes, and the demuxer may add one
    /// more packet of the old one in between.
    #[test]
    fn nothing_is_decoded_past_packets_a_seek_threw_away() {
        let s = generate(Sample::AvH264);
        let (mut w, mut dem, p) = rig(&s.path);
        seek_lands_while_blocked(&p);
        for number in 0..30 {
            let packet = dem.read().unwrap().unwrap();
            // Without the keyframe.
            if number > 0 {
                let item = Item::Packet {
                    generation: 2,
                    clip: 0,
                    number,
                    packet,
                };
                p.video_q.push_wait(item, 64, Duration::ZERO);
            }
        }
        for _ in 0..29 {
            assert!(w.feed(Duration::ZERO));
        }
        assert_eq!(p.video_q.len(), 0);
        w.dec.drain();
        assert!(w.dec.receive().unwrap().is_none());
        assert_eq!(w.received, 0);
    }

    #[test]
    fn eof_as_first_item_of_a_new_generation_is_seen() {
        let s = generate(Sample::AvH264);
        let (mut w, _dem, p) = rig(&s.path);
        seek_lands_while_blocked(&p);
        p.video_q.push_wait(
            Item::Eof {
                generation: 2,
                clip: 0,
            },
            64,
            Duration::ZERO,
        );
        assert!(w.feed(Duration::ZERO));
        assert_eq!(w.generation, 2);
        assert!(w.fed_eof);
    }

    #[test]
    fn stale_items_are_still_dropped() {
        let s = generate(Sample::AvH264);
        let (mut w, _dem, p) = rig(&s.path);
        p.gate.update(|g| g.seek_gen = 3);
        w.reset(3);
        p.video_q.push_wait(
            Item::Eof {
                generation: 2,
                clip: 0,
            },
            64,
            Duration::ZERO,
        );
        assert!(w.feed(Duration::ZERO));
        assert_eq!(w.generation, 3);
        assert!(!w.fed_eof);
    }

    #[test]
    fn playback_ends_when_no_frame_could_be_shown() {
        let s = generate(Sample::VideoOnly);
        let (mut w, _dem, _p) = rig(&s.path);
        w.fed_eof = true;
        w.drained = true;
        let late = Timestamp::new(1_000_000, MICROS);
        assert!(matches!(w.decide(late, true), Action::Finished));
        assert!(matches!(w.decide(late, false), Action::NoPicture));
        w.announce_open();
        assert!(matches!(w.decide(late, false), Action::Idle));
    }

    #[test]
    fn a_back_step_that_lands_on_the_frame_itself_seeks_further_back() {
        let s = generate(Sample::AvH264);
        let (mut w, _dem, p) = rig(&s.path);
        let at = Timestamp::new(2_000_000, MICROS);
        p.seek(at, GoalKind::Before);
        w.reset(p.gate.snapshot().seek_gen);
        w.pending.push_back(Frame {
            pts: at,
            picture: VideoPicture::Rgba {
                width: 1,
                height: 1,
                data: vec![0; 4],
            },
            due: false,
            after_gap: false,
        });
        assert!(w.overshot());
        assert!(p.gate.snapshot().seek_gen > w.generation);
    }
    #[derive(Default)]
    struct Times(std::sync::Mutex<Vec<(i64, u64)>>);

    impl VideoSink for Times {
        fn present(&self, f: PresentedFrame) {
            let at = f.pts.rescale(MICROS).pts / 1000;
            self.0.lock().unwrap().push((at, f.generation));
        }
    }

    #[test]
    fn steps_without_a_frame_list_are_exact_and_reuse_decoded_frames() {
        let s = generate(Sample::AvH264);
        let dem = Demuxer::open(&s.path, Some(usize::MAX)).unwrap();
        let p = super::super::test_pipeline(&s.path, &dem);
        let sink = Arc::new(Times::default());
        let demux = {
            let p = p.clone();
            std::thread::spawn(move || super::super::demux::run(dem, p))
        };
        let video = {
            let ctx = Context {
                pipeline: p.clone(),
                sink: sink.clone(),
                hardware: false,
                spans: Vec::new(),
                history_bytes: 512 << 20,
            };
            std::thread::spawn(move || run(ctx))
        };
        let frame = |n: usize| {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            loop {
                if let Some(f) = sink.0.lock().unwrap().get(n) {
                    return *f;
                }
                assert!(std::time::Instant::now() < deadline, "no frame {n}");
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        frame(0);
        // The sample has a key frame every second.
        p.seek(Timestamp::new(3_480_000, MICROS), GoalKind::Exact);
        assert_eq!(frame(1).0, 3480);
        let mut n = 1;
        let mut step = |forward| {
            p.step(forward);
            n += 1;
            frame(n)
        };
        let first = step(false);
        assert_eq!(first.0, 3440);
        for k in 2..=10 {
            assert_eq!(step(false), (3480 - 40 * k, first.1));
        }
        for k in (0..10).rev() {
            assert_eq!(step(true), (3480 - 40 * k, first.1));
        }
        assert_eq!(step(true), (3520, first.1));
        // Past the key frame there is nothing kept: it seeks.
        for k in 1..=13 {
            assert_eq!(step(false).0, 3520 - 40 * k);
        }
        assert!(p.frame_list(0).is_none());
        p.stop();
        demux.join().unwrap();
        video.join().unwrap();
    }

    #[test]
    fn a_forward_step_past_a_decode_failure_shows_the_last_frame() {
        let s = generate(Sample::AvH264);
        let (mut w, p, sink, events) = busy_rig(&s.path);
        sink.open.store(true, Ordering::Relaxed);
        let last = Timestamp::new(1_000_000, MICROS);
        p.seek_from(
            Timestamp::new(last.pts + 1, MICROS),
            GoalKind::Exact,
            0,
            Some(true),
        );
        let generation = p.gate.snapshot().seek_gen;
        w.reset(generation);
        w.pending.push_back(blank(last));
        for _ in 0..MAX_ERRORS {
            w.note_error();
        }
        assert!(
            events
                .try_iter()
                .any(|e| matches!(e, Event::Error(MessageKey::PlayerDecodeFailed)))
        );
        // A frame that was still inside the decoder does not undo the failure.
        w.errors = 0;
        assert!(matches!(w.decide(last, false), Action::Present));
        w.present();
        assert_eq!(p.screen().pts, Some(last));
        assert_eq!(p.clock.now().rescale(MICROS), last);
        assert!(w.settled);

        // The next seek decodes again, so running out of frames is the clip's end once more.
        p.seek_from(
            Timestamp::new(last.pts + 1, MICROS),
            GoalKind::Exact,
            0,
            Some(true),
        );
        w.reset(p.gate.snapshot().seek_gen);
        w.pending.push_back(blank(last));
        w.drained = true;
        assert!(matches!(w.decide(last, false), Action::StepOver));
    }

    #[test]
    fn the_history_is_bounded_and_skips_leading_pictures() {
        let s = generate(Sample::AvH264);
        let (mut w, _dem, _p) = rig(&s.path);
        let frame = |ms: i64| Frame {
            pts: Timestamp::new(ms * 1000, MICROS),
            picture: VideoPicture::Rgba {
                width: 1,
                height: 1,
                data: vec![0; 4],
            },
            due: false,
            after_gap: false,
        };
        w.remember(frame(40));
        assert!(w.history.is_empty(), "no key frame seen");
        w.floor = Some(frame(80).pts);
        w.remember(frame(40));
        assert!(w.history.is_empty(), "before the key frame");
        for k in 2..400 {
            w.remember(frame(k * 40));
        }
        let (width, height) =
            w.rt.info
                .video
                .as_ref()
                .map_or((1, 1), |v| (v.width, v.height));
        let bytes = width as usize * height as usize * 4;
        assert_eq!(w.history.len(), w.depth());
        assert!(w.depth() == 1 || w.depth() * bytes <= w.history_bytes);
        assert!(w.depth() <= MAX_SOFT_HISTORY);
        assert_eq!(w.history.back().unwrap().pts, frame(399 * 40).pts);
        let before = w.depth();
        w.history_bytes = bytes * 3;
        w.remember(frame(400 * 40));
        assert_eq!(w.depth(), 3.min(before));
        assert_eq!(w.history.len(), w.depth());
    }

    #[test]
    fn a_refused_clip_is_opened_in_software_from_then_on() {
        let (a, b) = (generate(Sample::AvH264), generate(Sample::AvSecond));
        let (mut w, p, _sink, events) = busy_rig(&a.path);
        w.hardware = true;
        let asked = Arc::new(Mutex::new(Vec::new()));
        let dem = Demuxer::open(&b.path, Some(usize::MAX)).unwrap();
        let real = ClipDecoders::new(&dem).unwrap();
        let log = asked.clone();
        let decoders = ClipDecoders {
            video: Box::new(move |hw| {
                log.lock().unwrap().push(hw);
                (real.video)(HwPreference::Off)
            }),
            audio: None,
        };
        let offset = p.total();
        let rt = ClipRt::new(b.path.to_path_buf(), dem.info().clone(), offset);
        assert!(rt.decoders.set(Arc::new(decoders)).is_ok());
        p.clips.lock().unwrap().push(Arc::new(rt));

        // Decoding runs ahead of the clock: the seek goes back into the first clip.
        w.preopen();
        assert!(w.switch_to(1));
        w.fall_back();
        assert_eq!(p.resolve(p.gate.snapshot().goal.unwrap().target).0, 0);
        assert!(w.switch_to(0));
        w.preopen();
        assert!(w.switch_to(1));
        let asked = asked.lock().unwrap();
        assert_eq!(asked[0], HwPreference::Auto);
        assert!(asked.len() > 1);
        assert!(
            asked[1..].iter().all(|h| *h == HwPreference::Off),
            "{asked:?}"
        );

        // Another clip refused later says nothing new.
        assert!(w.switch_to(0));
        w.fall_back();
        let notices = events
            .try_iter()
            .filter(|e| matches!(e, Event::Notice(MessageKey::PlayerHwFallback)))
            .count();
        assert_eq!(notices, 1);
    }

    #[test]
    fn falling_back_keeps_the_seek_it_interrupts() {
        let s = generate(Sample::AvH264);
        let (mut w, _dem, p) = rig(&s.path);
        let target = Timestamp::new(2_000_000, MICROS);
        // Not seen by the worker yet: it stands as it is.
        p.seek(target, GoalKind::Scrub);
        let before = p.gate.snapshot();
        w.fall_back();
        let after = p.gate.snapshot();
        assert_eq!(after.seek_gen, before.seek_gen);
        assert_eq!(after.goal.unwrap().kind, GoalKind::Scrub);
        // The one being decoded is done over, a scrub even after its picture is up.
        for settled in [false, true] {
            w.reset(p.gate.snapshot().seek_gen);
            w.settled = settled;
            let before = p.gate.snapshot().seek_gen;
            w.fall_back();
            let state = p.gate.snapshot();
            assert!(state.seek_gen > before);
            let goal = state.goal.unwrap();
            assert_eq!((goal.kind, goal.target), (GoalKind::Scrub, target));
        }
    }

    #[test]
    fn falling_back_to_software_reports_it_and_seeks_again() {
        let s = generate(Sample::AvH264);
        let dem = Demuxer::open(&s.path, Some(usize::MAX)).unwrap();
        let (p, events) = super::super::test_pipeline_events(&s.path, &dem);
        let mut w = Worker::new(Context {
            pipeline: p.clone(),
            sink: Arc::new(NullSink),
            hardware: false,
            spans: Vec::new(),
            history_bytes: 512 << 20,
        })
        .unwrap();
        let before = p.gate.snapshot().seek_gen;
        w.fall_back();
        assert!(!w.broken);
        assert!(!w.dec.uses_hardware());
        assert!(p.gate.snapshot().seek_gen > before);
        assert!(
            events
                .try_iter()
                .any(|e| matches!(e, Event::Notice(MessageKey::PlayerHwFallback)))
        );
    }
}
