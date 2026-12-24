use std::ops::Range;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sharpcut_media::{Demuxer, KeyframeIndex, MediaError, Rational, StreamKind, Timestamp};

use super::audio_ctl::{RewindRequest, Rewinder};
use super::seek::GoalKind;
use super::sync::{Push, SeekReq};
use super::{Alive, ClipDecoders, ClipRt, Event, Frames, Item, MICROS, Pipeline};
use crate::messages::MessageKey;
use crate::segments::FrameIndex;
use crate::store::MediaIdentity;

const IDLE: Duration = Duration::from_millis(20);
/// The next clip is opened when playback gets this close to the boundary,
/// scaled by the speed so a fast play still has a head start.
const LEAD_US: i64 = 1_500_000;
const PUSH_WAIT: Duration = Duration::from_millis(20);
/// Files that store audio well ahead of the video must not stall the video
/// path behind a full audio queue, so audio gets a much deeper queue.
const AUDIO_DEPTH_FACTOR: usize = 16;

/// False when the demux thread should stop. Audio is dropped when nobody can
/// consume it any more.
fn send(p: &Pipeline, audio: bool, mut item: Item) -> bool {
    let queue = if audio { &p.audio_q } else { &p.video_q };
    let limit = if audio {
        queue.capacity() * AUDIO_DEPTH_FACTOR
    } else {
        queue.capacity()
    };
    loop {
        match queue.push_wait(item, limit, PUSH_WAIT) {
            Push::Done => return true,
            Push::Closed => return audio,
            Push::Full(back) => {
                item = back;
                if p.gate.snapshot().stop {
                    return false;
                }
                if audio && !p.link.enabled() {
                    return true;
                }
            }
        }
    }
}

/// A track the clip does not have leaves its default track.
pub(super) fn open_clip(path: &Path, track: Option<usize>) -> Result<Demuxer, MediaError> {
    let mut d = Demuxer::open(path, None)?;
    if let Some(i) = track {
        d.set_audio_track(i);
    }
    Ok(d)
}

struct Held {
    clip: usize,
    /// Identity: the same index can hold another file after an undo and a new append.
    rt: Arc<ClipRt>,
    demuxer: Demuxer,
    indexed: bool,
    _alive: Alive,
}

/// At most two clips are open: the one being read and the one after it.
struct Reader {
    p: Arc<Pipeline>,
    cur: Option<Held>,
    nxt: Option<Held>,
    generation: u64,
    /// Video packets sent in this generation.
    sent: u64,
    eof: bool,
    rewinder: Rewinder,
}

pub(super) fn run(first: Demuxer, p: Arc<Pipeline>) {
    let generation = p.gate.snapshot().seek_gen;
    let alive = p.probe.demuxer_opened(0, p.clock.now());
    p.touch(0);
    Reader {
        cur: Some(Held {
            clip: 0,
            rt: p.clip(0).expect("the first clip"),
            demuxer: first,
            indexed: false,
            _alive: alive,
        }),
        nxt: None,
        generation,
        sent: 0,
        eof: false,
        rewinder: Rewinder::default(),
        p,
    }
    .run();
}

impl Reader {
    fn run(&mut self) {
        loop {
            let state = self.p.gate.snapshot();
            if state.stop {
                return;
            }
            self.apply_track();
            if let Some(req) = self.p.gate.take_seek() {
                self.rewinder.cancel();
                self.p.take_audio_rewind();
                self.seek(req);
                continue;
            }
            if let Some(req) = self.p.take_audio_rewind() {
                self.rewind(req);
                continue;
            }
            self.keep_open();
            if self.eof {
                if !self.advance() {
                    self.p.gate.wait(state.version(), IDLE);
                }
                continue;
            }
            let Some(held) = self.cur.as_mut() else {
                self.p.gate.wait(state.version(), IDLE);
                continue;
            };
            let clip = held.clip;
            match held.demuxer.read() {
                Ok(Some(packet)) => {
                    if !self.rewinder.keep(&packet) {
                        continue;
                    }
                    let audio = packet.kind == StreamKind::Audio;
                    if audio && !self.p.link.enabled() {
                        continue;
                    }
                    let item = Item::Packet {
                        generation: self.generation,
                        clip,
                        number: self.sent,
                        packet,
                    };
                    self.sent += u64::from(!audio);
                    if !send(&self.p, audio, item) {
                        return;
                    }
                }
                Ok(None) => self.end_of_stream(clip),
                Err(e) => {
                    let _ = self.p.events.send(Event::Error(e.into()));
                    self.end_of_stream(clip);
                }
            }
        }
    }

    fn end_of_stream(&mut self, clip: usize) {
        self.eof = true;
        let generation = self.generation;
        let has_audio = self.p.clip(clip).is_some_and(|c| c.has_audio);
        let video = self.rewinder.video_eof_pending();
        if (!video || send(&self.p, false, Item::Eof { generation, clip }))
            && self.p.link.enabled()
            && has_audio
        {
            send(&self.p, true, Item::Eof { generation, clip });
        }
    }

    /// A clip that cannot be opened ends the playlist before it.
    fn open(&self, clip: usize) -> Option<Held> {
        let rt = self.p.clip(clip)?;
        let at = self.p.clock.now();
        match open_clip(&rt.path, self.p.selected_track()) {
            Ok(demuxer) => {
                if let Some(d) = ClipDecoders::new(&demuxer) {
                    let _ = rt.decoders.set(Arc::new(d));
                }
                self.p.touch(clip);
                Some(Held {
                    clip,
                    rt,
                    demuxer,
                    indexed: false,
                    _alive: self.p.probe.demuxer_opened(clip, at),
                })
            }
            Err(_) => {
                let _ = self
                    .p
                    .events
                    .send(Event::Error(MessageKey::PlayerOpenFailed));
                self.p.truncate(clip);
                let _ = self.p.events.send(Event::PlaylistChanged(self.p.spans()));
                None
            }
        }
    }

    /// Still the clip at its index, not one appended after an undo.
    fn current(&self, held: &Held) -> bool {
        self.p
            .clip(held.clip)
            .is_some_and(|c| Arc::ptr_eq(&c, &held.rt))
    }

    fn near_boundary(&self, clip: usize) -> bool {
        let Some(next) = self.p.clip(clip + 1) else {
            return false;
        };
        let lead = (LEAD_US as f64 * self.p.speed().max(1.0)) as i64;
        self.p.clock.now().rescale(MICROS).pts >= next.offset.pts - lead
    }

    fn keep_open(&mut self) {
        let Some(cur) = self.cur.as_ref().map(|h| h.clip) else {
            return;
        };
        if self
            .nxt
            .as_ref()
            .is_some_and(|n| n.clip != cur + 1 || !self.current(n))
            || !self.p.has_clip_after(cur)
        {
            self.nxt = None;
        }
        if self.nxt.is_none() && self.p.has_clip_after(cur) && self.near_boundary(cur) {
            self.nxt = self.open(cur + 1);
        }
    }

    /// After the end of a clip: continue with the next one once it is open.
    fn advance(&mut self) -> bool {
        match self.nxt.take() {
            Some(next) => {
                self.cur = Some(next);
                self.rewinder.cancel();
                self.eof = false;
                true
            }
            None => false,
        }
    }

    /// A track chosen with `SetAudioTrack` applies to every open clip that has
    /// it; later clips open with it through `selected_track`.
    fn apply_track(&mut self) {
        let Some(track) = self.p.take_audio_track() else {
            return;
        };
        for held in self.cur.iter_mut().chain(self.nxt.iter_mut()) {
            held.demuxer.set_audio_track(track);
            if let Some((stream, _)) = held.demuxer.audio_track_parameters(track) {
                self.p.set_wanted_stream(held.clip, stream);
            }
        }
    }

    /// Restarts audio shortly before the playhead. Only possible while this
    /// thread is still reading the playhead's clip; otherwise everything is
    /// re-read from the playhead.
    fn rewind(&mut self, req: RewindRequest) {
        match self.cur.as_mut() {
            Some(h) if h.clip == req.clip => {
                self.rewinder.apply(&mut h.demuxer, &self.p, req);
                self.eof = false;
            }
            _ => {
                let at = self.p.clock.now();
                self.p.seek(at, GoalKind::Exact);
            }
        }
    }

    fn seek(&mut self, req: SeekReq) {
        self.generation = req.generation;
        self.sent = 0;
        self.eof = false;
        if self.p.clip(req.clip).is_none() {
            return self.end_of_stream(req.clip);
        }
        if self
            .cur
            .as_ref()
            .is_none_or(|h| h.clip != req.clip || !self.current(h))
        {
            if self
                .nxt
                .as_ref()
                .is_some_and(|n| n.clip == req.clip && self.current(n))
            {
                self.cur = self.nxt.take();
            } else {
                self.cur = None;
                self.nxt = None;
                self.cur = self.open(req.clip);
            }
        }
        if self
            .nxt
            .as_ref()
            .is_some_and(|n| n.clip != req.clip + 1 || !self.current(n))
        {
            self.nxt = None;
        }
        match self.cur.as_mut() {
            Some(h) => {
                if !h.indexed
                    && let Some(index) = h.rt.seek_index.get()
                {
                    h.demuxer.add_seek_index(index);
                    h.indexed = true;
                }
                // MPEG-TS cannot seek to its first group of frames by time.
                let first = h.rt.info.container.starts_with("mpegts")
                    && req.target.rescale(MICROS).pts < h.rt.start.rescale(MICROS).pts;
                let seeked = if first {
                    h.demuxer.rewind()
                } else {
                    h.demuxer.seek_to_keyframe(req.target)
                };
                if seeked.is_err() {
                    let _ = self.p.events.send(Event::Error(MessageKey::MediaSeek));
                }
            }
            None if req.clip > 0 => {
                let total = self.p.total();
                self.p.seek(total, GoalKind::Exact);
            }
            None => self.end_of_stream(0),
        }
    }
}

/// Reports the keyframes and frame times of each clip in `clips`. Only a clip
/// without a seek index is read whole, by its own demuxer so playback never
/// waits on it.
pub(super) fn scan(
    clips: Range<usize>,
    mut indexing: Indexing,
    p: Arc<Pipeline>,
    stop: Arc<AtomicBool>,
) {
    for clip in clips {
        if !scan_clip(clip, &p, &stop, &mut indexing) {
            // Nothing else ends the progress card when a close or an undo stops the scan.
            if !indexing.pending.is_empty() {
                indexing.send(&p, None);
            }
            return;
        }
    }
}

/// Progress over the clips of one scan that have no seek index. Built before
/// the scan starts, so the first event precedes anything the clips report.
pub(super) struct Indexing {
    end: usize,
    /// Clip index and file size.
    pending: Vec<(usize, u64)>,
    total: u64,
    done: u64,
    sent: u8,
}

impl Indexing {
    pub(super) fn new(clips: Range<usize>, p: &Pipeline) -> Indexing {
        let pending: Vec<(usize, u64)> = clips
            .clone()
            .filter_map(|clip| {
                let rt = p.clip(clip)?;
                if !rt.info.container.starts_with("matroska") {
                    return None;
                }
                let mut demuxer = Demuxer::open(&rt.path, Some(usize::MAX)).ok()?;
                if demuxer.has_seek_index() {
                    return None;
                }
                rt.needs_index.store(true, Ordering::Release);
                Some((clip, MediaIdentity::of(&rt.path).ok()?.size.max(1)))
            })
            .collect();
        let indexing = Indexing {
            end: clips.end,
            total: pending.iter().map(|c| c.1).sum(),
            pending,
            done: 0,
            sent: 0,
        };
        if !indexing.pending.is_empty() {
            indexing.send(p, Some(0));
        }
        indexing
    }

    fn needs(&self, clip: usize) -> bool {
        self.pending.iter().any(|c| c.0 == clip)
    }

    fn send(&self, p: &Pipeline, percent: Option<u8>) {
        let _ = p.events.send(Event::Indexing {
            end: self.end,
            percent,
        });
    }

    fn advance(&mut self, p: &Pipeline, read: u64) {
        let percent = ((self.done + read).saturating_mul(100) / self.total.max(1)).min(99) as u8;
        if percent > self.sent {
            self.sent = percent;
            self.send(p, Some(percent));
        }
    }

    fn finish(&mut self, p: &Pipeline, clip: usize) {
        let Some(i) = self.pending.iter().position(|c| c.0 == clip) else {
            return;
        };
        self.done += self.pending.remove(i).1;
        if self.pending.is_empty() {
            self.send(p, None);
        }
    }
}

struct Index {
    /// Clip-local; `None` when the container index does not list them.
    keyframes: Option<Vec<Timestamp>>,
    frames: FrameIndex,
    on_player: Frames,
    complete: bool,
}

/// False when the scan was stopped. A clip that cannot be read still reports,
/// with an empty frame index and an error, so nobody waits for it.
fn scan_clip(clip: usize, p: &Pipeline, stop: &AtomicBool, indexing: &mut Indexing) -> bool {
    let Some(rt) = p.clip(clip) else {
        return false;
    };
    while p
        .scan_hold
        .as_ref()
        .is_some_and(|h| h.load(Ordering::Acquire))
    {
        if stop.load(Ordering::Acquire) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let index = if indexing.needs(clip) {
        match read_index(&rt, p, stop, |read| indexing.advance(p, read)) {
            Err(Stopped) => return false,
            Ok(index) => index,
        }
    } else {
        seek_only_index(&rt)
    };
    if let Some(index) = &index {
        p.set_frames(clip, index.on_player.clone());
    }
    indexing.finish(p, clip);
    while !p.opened.load(Ordering::Acquire) {
        if stop.load(Ordering::Acquire) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    if stop.load(Ordering::Acquire) {
        return false;
    }
    // Held while sending, so nothing of a dropped clip follows `PlaylistChanged`.
    let clips = p.lock_clips();
    if !clips.get(clip).is_some_and(|c| Arc::ptr_eq(c, &rt)) {
        return false;
    }
    match index {
        Some(index) => {
            if let Some(mut keyframes) = index.keyframes {
                keyframes.sort();
                keyframes.dedup();
                let _ = p.events.send(Event::KeyframesReady {
                    clip,
                    index: KeyframeIndex {
                        keyframes,
                        complete: index.complete,
                    },
                });
            }
            let _ = p.events.send(Event::FrameIndexReady {
                clip,
                frames: index.frames,
            });
        }
        None => {
            let tb = rt
                .info
                .video
                .as_ref()
                .map_or(Rational::new(1, 1_000_000), |v| v.time_base);
            let _ = p.events.send(Event::FrameIndexReady {
                clip,
                frames: FrameIndex::new(Vec::new(), tb),
            });
            let _ = p.events.send(Event::Error(MessageKey::PlayerOpenFailed));
        }
    }
    drop(clips);
    p.mark_reported(clip);
    true
}

/// For a file that seeks directly: nothing beyond its first frame is read.
fn seek_only_index(rt: &ClipRt) -> Option<Index> {
    let mut demuxer = Demuxer::open(&rt.path, Some(usize::MAX)).ok()?;
    let tb = rt.info.video.as_ref()?.time_base;
    let keyframes: Vec<_> = demuxer
        .indexed_keyframes()?
        .into_iter()
        .map(|t| rt.local(t))
        .collect();
    let frames = FrameIndex::lazy(&rt.path, rt.info.start, tb);
    Some(Index {
        keyframes: (!keyframes.is_empty()).then_some(keyframes),
        on_player: Frames::Lazy(frames.clone()),
        frames,
        complete: true,
    })
}

struct Stopped;

/// Reads the whole file. `None` when it cannot be opened or holds no video.
fn read_index(
    rt: &ClipRt,
    p: &Pipeline,
    stop: &AtomicBool,
    mut progress: impl FnMut(u64),
) -> Result<Option<Index>, Stopped> {
    let Ok(mut demuxer) = Demuxer::open(&rt.path, Some(usize::MAX)) else {
        return Ok(None);
    };
    let mut keyframes = Vec::new();
    let mut frames = Vec::new();
    let mut on_timeline = Vec::new();
    let mut tb = None;
    let mut complete = true;
    loop {
        if stop.load(Ordering::Acquire) {
            return Err(Stopped);
        }
        match demuxer.read() {
            Ok(Some(packet)) => {
                p.probe.scan_packets.fetch_add(1, Ordering::Relaxed);
                progress(demuxer.position());
                if packet.kind != StreamKind::Video {
                    continue;
                }
                let Some(t) = packet.pts.or(packet.dts) else {
                    continue;
                };
                let local = rt.local(t);
                tb = Some(local.tb);
                frames.push(local.pts);
                on_timeline.push(rt.timeline(t));
                if packet.keyframe {
                    keyframes.push(local);
                }
            }
            Ok(None) => break,
            Err(_) => {
                complete = false;
                break;
            }
        }
    }
    let _ = rt.seek_index.set(demuxer.seek_index());
    on_timeline.sort();
    on_timeline.dedup();
    Ok(tb.map(|tb| Index {
        keyframes: Some(keyframes),
        frames: FrameIndex::new(frames, tb),
        on_player: Frames::All(Arc::new(on_timeline)),
        complete,
    }))
}

#[cfg(test)]
mod tests {
    use super::super::samples::{Sample, generate};
    use super::*;

    #[test]
    fn a_scan_stopped_while_indexing_reports_that_it_ended() {
        let s = generate(Sample::AvH264);
        let dem = Demuxer::open(&s.path, None).unwrap();
        let (p, rx) = super::super::test_pipeline_events(&s.path, &dem);
        let indexing = Indexing {
            end: 1,
            pending: vec![(0, 1)],
            total: 1,
            done: 0,
            sent: 0,
        };
        scan(0..1, indexing, p, Arc::new(AtomicBool::new(true)));
        let events: Vec<_> = rx.try_iter().collect();
        assert!(matches!(
            events.as_slice(),
            [Event::Indexing { percent: None, .. }]
        ));
    }

    #[test]
    fn a_clip_that_cannot_be_scanned_still_reports_an_empty_index_and_an_error() {
        let s = generate(Sample::AvH264);
        let dir = tempfile::tempdir().unwrap();
        // The pipeline keeps decoders open on the real clip, so only its path points at a missing file.
        let missing = dir.path().join("gone.mp4");
        let dem = Demuxer::open(&s.path, None).unwrap();
        let (p, rx) = super::super::test_pipeline_events(&missing, &dem);
        p.opened.store(true, Ordering::Release);
        let mut indexing = Indexing::new(0..1, &p);
        assert!(scan_clip(0, &p, &AtomicBool::new(false), &mut indexing));
        let events: Vec<_> = rx.try_iter().collect();
        assert!(matches!(
            events.as_slice(),
            [
                Event::FrameIndexReady { clip: 0, frames },
                Event::Error(MessageKey::PlayerOpenFailed)
            ] if frames.is_empty()
        ));
        assert!(p.scan_reported(0));
    }
}
