use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use sharpcut_media::hw::EXTRA_HW_FRAMES;
use sharpcut_media::{HwPreference, MediaError, Rational, Timestamp, VideoDecoder, VideoPicture};

use super::seek::{Goal, GoalKind};
use super::sync::Pop;
use super::{ClipRt, ClipSpan, Event, Item, MICROS, OpenKind, Pipeline, PresentedFrame, VideoSink};
use crate::messages::MessageKey;

/// Hardware surface pools are finite: frames held here plus the one held by the
/// sink must stay a few at most.
const MAX_PENDING: usize = 3;
/// Decoded frames kept up to the one on screen, so that stepping back does not
/// decode from the key frame again each time.
const MAX_HISTORY: usize = 16;
/// Bounds the history of large pictures.
const HISTORY_BYTES: usize = 192 << 20;
// The history, the pending frames and up to four held by the sink.
const _: () = assert!(MAX_HISTORY + MAX_PENDING + 4 < EXTRA_HW_FRAMES as usize);
/// A frame of a seek, step or still picture that the sink keeps refusing is given up after this.
const REFUSE_LIMIT: Duration = Duration::from_secs(5);
const MAX_WAIT: Duration = Duration::from_millis(20);
const FEED_WAIT: Duration = Duration::from_millis(10);
const DEFAULT_PERIOD_US: i64 = 40_000;
/// Consecutive decode errors tolerated before the rest of the video is given up.
const MAX_ERRORS: u32 = 8;
/// How long Ended waits for audio that never reports its end.
const AUDIO_TAIL_GRACE_US: i64 = 2_000_000;

pub(super) struct Context {
    pub pipeline: Arc<Pipeline>,
    pub sink: Arc<dyn VideoSink>,
    pub hardware: bool,
    pub spans: Vec<ClipSpan>,
}

struct Frame {
    pts: Timestamp,
    picture: VideoPicture,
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
    generation: u64,
    pending: VecDeque<Frame>,
    /// Since when the sink has refused the frame that has to be shown.
    refused_since: Option<Instant>,
    refuse_limit: Duration,
    /// The latest frame the sink refused during playback; the history is empty then. It pins a
    /// surface beyond `MAX_PENDING` (`EXTRA_HW_FRAMES` covers it): a lower limit in `fill` would
    /// leave the decoder undrained while packets are still fed to it, and it drops those.
    unshown: Option<Frame>,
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
    goal: Option<Goal>,
    /// The first frame of this generation was checked against the goal.
    landed: bool,
    settled: bool,
    halted: bool,
    low_latency: bool,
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
            generation,
            pending: VecDeque::new(),
            refused_since: None,
            refuse_limit: REFUSE_LIMIT,
            unshown: None,
            history: VecDeque::new(),
            floor: None,
            shown: false,
            fed_eof: false,
            drained: false,
            last: None,
            broken: false,
            errors: 0,
            goal: None,
            landed: false,
            settled: false,
            halted: false,
            low_latency: false,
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
        if self.hardware && !self.notified && decoder.is_some_and(|d| d.fallback_reason().is_some())
        {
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
                self.refused_since = None;
            }
            self.preopen();
            self.fill();
            if self.overshot() {
                continue;
            }
            let now = self.p.clock.now();
            match self.decide(now, state.playing) {
                Action::Present => self.present(),
                Action::Retry => self.retry(),
                Action::Replay => self.replay(),
                Action::Drop => {
                    self.pending.pop_front();
                    self.forget();
                    self.p.note_gap(self.generation);
                }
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
            match self.dec.receive() {
                Ok(Some(d)) => {
                    self.errors = 0;
                    self.pending.push_back(Frame {
                        pts: self.rt.timeline(d.pts),
                        picture: d.picture,
                    });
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

    fn fall_back(&mut self) {
        match open_decoder(&self.p, &self.rt.clone(), self.clip, HwPreference::Off) {
            Ok(dec) => {
                self.dec = dec;
                self.forget();
                let _ = self
                    .p
                    .events
                    .send(Event::Notice(MessageKey::PlayerHwFallback));
                self.low_latency = false;
                let at = self.p.clock.now();
                self.p.seek(at, GoalKind::Exact);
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
            return self.decide_goal(goal.kind, goal.target);
        }
        if self.halted {
            return Action::Idle;
        }
        let Some(head) = self.pending.front() else {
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
        let next = self.pending.get(1);
        if let Some(n) = next
            && n.pts <= now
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

    fn decide_goal(&self, kind: GoalKind, target: Timestamp) -> Action {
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
        if reached {
            return Action::Present;
        }
        match next {
            Some(_) => Action::Skip,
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
        let item = match self.stash.take() {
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
        let bytes = self
            .rt
            .info
            .video
            .as_ref()
            .map_or(0, |v| v.width as usize * v.height as usize * 4);
        (HISTORY_BYTES / bytes.max(1)).clamp(1, MAX_HISTORY)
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
    /// was before the claim. Otherwise `answer` has to follow.
    fn offer(&self, pts: Timestamp, picture: VideoPicture, claim: &Claim) -> Option<VideoPicture> {
        let rotation = self.rt.info.video.as_ref().map_or(0, |v| v.rotation);
        let refused = self.sink.try_present(PresentedFrame {
            pts,
            picture,
            generation: self.generation,
            rotation,
        })?;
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
        let refused = self.offer(pts, frame.picture, &claim);
        if let Some(picture) = refused {
            let frame = Frame { pts, picture };
            // A seek, a step or a still picture must not be lost: nothing later replaces it.
            if !claim.playing || !self.goal_settled() {
                if self.refused_too_long() {
                    // The frame is gone: nothing after it follows on from the history.
                    self.forget();
                    self.p.note_gap(self.generation);
                    self.last = Some(pts);
                    return self.abandon();
                }
                self.pending.push_front(frame);
                self.p.gate.wait(claim.version, MAX_WAIT);
                return;
            }
            self.forget();
            self.unshown = Some(frame);
            self.refused_since = None;
            self.p.note_gap(self.generation);
            // Playback is under way: the open is over whether or not this picture comes.
            self.announce_open();
        } else {
            self.unshown = None;
            self.refused_since = None;
            match copy {
                Some(picture) => self.remember(Frame { pts, picture }),
                None => self.forget(),
            }
            let newest = self.history.iter().rposition(|f| f.pts == pts);
            self.publish_neighbours(newest);
            self.answer();
        }
        if let Some(prev) = self.last {
            let step = pts.rescale(MICROS).pts - prev.rescale(MICROS).pts;
            if step > 0 {
                self.period_us = step;
            }
        }
        if self.unshown.is_some() {
            self.last = Some(pts);
            self.shown = true;
            return;
        }
        self.delivered(pts);
    }

    fn replay(&mut self) {
        let Some(target) = self.goal.map(|g| g.target) else {
            return;
        };
        let found = self.history.iter().position(|f| f.pts == target);
        let picture = found.and_then(|i| self.history[i].picture.try_clone());
        let (Some(i), Some(picture)) = (found, picture) else {
            self.p.seek(target, GoalKind::Exact);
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
        self.answer();
        self.delivered(target);
    }

    fn retry(&mut self) {
        let Some(Frame { pts, picture }) = self.unshown.take() else {
            return;
        };
        let Some(claim) = self.claim_screen(pts, true) else {
            return;
        };
        if let Some(picture) = self.offer(pts, picture, &claim) {
            if self.refused_too_long() {
                return self.abandon();
            }
            self.unshown = Some(Frame { pts, picture });
            self.p.gate.wait(claim.version, MAX_WAIT);
            return;
        }
        self.refused_since = None;
        self.answer();
        self.p.clock_to_picture(self.generation, pts);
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
            self.settled = true;
            if goal.kind == GoalKind::Scrub {
                self.halted = true;
                self.pending.clear();
            }
            self.p.settle(self.generation, goal.kind, Some(pts));
        }
        if *self.p.pending_steps() != 0 {
            self.p.continue_steps();
        }
        self.announce_open();
    }
}

#[cfg(test)]
mod tests {

    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::Receiver;

    use sharpcut_media::{Demuxer, StreamKind};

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
        }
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
        for _ in 0..25 {
            let packet = dem.read().unwrap().unwrap();
            p.video_q.push_wait(
                Item::Packet {
                    generation: 1,
                    clip: 0,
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
    fn a_frame_refused_during_playback_is_given_up_after_the_pause_too() {
        let s = generate(Sample::AvH264);
        let (mut w, p, _sink, _events) = busy_rig(&s.path);
        w.refuse_limit = Duration::from_secs(1);
        let shown = Timestamp::new(500_000, MICROS);
        let refused = Timestamp::new(2_000_000, MICROS);
        p.screen().pts = Some(shown);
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
        };
        w.remember(frame(40));
        assert!(w.history.is_empty(), "no key frame seen");
        w.floor = Some(frame(80).pts);
        w.remember(frame(40));
        assert!(w.history.is_empty(), "before the key frame");
        for k in 2..100 {
            w.remember(frame(k * 40));
        }
        assert_eq!(w.history.len(), MAX_HISTORY);
        assert_eq!(w.history.back().unwrap().pts, frame(99 * 40).pts);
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
