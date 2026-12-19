use sharpcut_media::{Rational, Timestamp};

use std::borrow::Cow;
use std::path::Path;
use std::sync::Arc;

use crate::frames::LazyFrames;
use crate::history::History;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SegmentId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ClipId(pub u64);

pub const TIMELINE_BASE: Rational = Rational::new(1, 1_000_000);

/// Where the clip after one starting at `offset` begins. The editor and the
/// player both sum durations rounded to microseconds one by one, so their
/// timelines agree to the microsecond.
pub(crate) fn next_clip_offset(offset: Timestamp, duration: Timestamp) -> Timestamp {
    Timestamp::new(
        offset.pts + duration.rescale(TIMELINE_BASE).pts,
        TIMELINE_BASE,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    pub id: SegmentId,
    pub clip: ClipId,
    pub start: Timestamp,
    pub end: Option<Timestamp>,
    pub name: String,
    pub color: Rgb,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditRejected {
    NoVideo,
    DuplicateStart,
    LastSegmentOpen,
    NothingSelected,
    EndNotAfterStart,
    StartAtOrAfterDuration,
    NotInsideSegment,
    PlayheadInEarlierClip,
    NothingLeft,
}

#[derive(Clone, Debug)]
pub struct FrameIndex {
    pts: Vec<i64>,
    pub(crate) tb: Rational,
    /// Set for a file that seeks directly: frame times are read when asked for.
    lazy: Option<Arc<LazyFrames>>,
}

impl FrameIndex {
    pub fn new(mut pts: Vec<i64>, tb: Rational) -> Self {
        pts.sort_unstable();
        pts.dedup();
        FrameIndex {
            pts,
            tb,
            lazy: None,
        }
    }

    /// `start` is the container start, `tb` the video time base.
    pub fn lazy(path: &Path, start: Timestamp, tb: Rational) -> Self {
        FrameIndex {
            pts: Vec::new(),
            tb,
            lazy: Some(Arc::new(LazyFrames::new(path, start, tb))),
        }
    }

    /// False when snapping `t` would have to wait for the network. Only
    /// meaningful on a thread set not to wait.
    pub(crate) fn cached(&self, t: Timestamp) -> bool {
        sharpcut_media::remote::take_miss();
        self.around(t);
        !sharpcut_media::remote::take_miss()
    }

    /// The listed frames, or those read around `t`.
    pub(crate) fn around(&self, t: Timestamp) -> Cow<'_, FrameIndex> {
        match &self.lazy {
            Some(lazy) => Cow::Owned(FrameIndex::new(lazy.around(t), self.tb)),
            None => Cow::Borrowed(self),
        }
    }

    pub(crate) fn times(&self) -> impl Iterator<Item = Timestamp> + '_ {
        self.pts.iter().map(|&p| Timestamp::new(p, self.tb))
    }

    pub fn is_empty(&self) -> bool {
        self.lazy.is_none() && self.pts.is_empty()
    }

    pub(crate) fn next_after(&self, t: Timestamp) -> Option<Timestamp> {
        let near = self.around(t);
        let i = near
            .pts
            .partition_point(|&p| Timestamp::new(p, near.tb) <= t);
        near.pts.get(i).map(|&p| Timestamp::new(p, near.tb))
    }

    /// `snap` without file reads, for the paths run on every playhead move: a file
    /// read on demand keeps `t`, which for playback and stored cuts is a frame time.
    fn snap_listed(&self, t: Timestamp) -> Timestamp {
        match self.lazy {
            Some(_) => t,
            None => self.snap(t),
        }
    }

    /// Nearest frame pts; a tie goes to the earlier frame. An empty index returns `t` unchanged.
    pub fn snap(&self, t: Timestamp) -> Timestamp {
        if self.lazy.is_some() {
            return self.around(t).snap(t);
        }
        let (Some(&first), Some(&last)) = (self.pts.first(), self.pts.last()) else {
            return t;
        };
        let at = |p: i64| Timestamp::new(p, self.tb);
        let i = self.pts.partition_point(|&p| at(p) < t);
        if i == 0 {
            return at(first);
        }
        if i == self.pts.len() {
            return at(last);
        }
        let (before, after) = (self.pts[i - 1], self.pts[i]);
        if at(after) == t {
            return at(after);
        }
        if self.past_midpoint(t, before, after) {
            at(after)
        } else {
            at(before)
        }
    }

    /// Do not rescale `t` first: rounding flips exact ties.
    fn past_midpoint(&self, t: Timestamp, before: i64, after: i64) -> bool {
        let lhs = 2 * t.pts as i128 * t.tb.num as i128 * self.tb.den as i128;
        let rhs = (before as i128 + after as i128) * t.tb.den as i128 * self.tb.num as i128;
        let flip = (t.tb.den as i128 * self.tb.num as i128) < 0;
        if flip { lhs < rhs } else { lhs > rhs }
    }
}

#[derive(Clone, Debug)]
pub struct ClipInfo {
    pub id: ClipId,
    pub name: String,
    pub duration: Timestamp,
    pub frames: FrameIndex,
}

const PALETTE: [Rgb; 8] = [
    Rgb(231, 76, 60),
    Rgb(52, 152, 219),
    Rgb(46, 204, 113),
    Rgb(241, 196, 15),
    Rgb(155, 89, 182),
    Rgb(230, 126, 34),
    Rgb(26, 188, 156),
    Rgb(236, 112, 99),
];

#[derive(Clone, Debug)]
struct State {
    // An edit removed the last segment, so nothing may be seeded back.
    emptied: bool,
    segments: Vec<Segment>,
    selected: Option<SegmentId>,
    clip_count: usize,
}

#[derive(Debug)]
pub struct Editor {
    // Holds clips beyond `state.clip_count` after an undo of add_clip, so redo can restore them.
    clips: Vec<ClipInfo>,
    offsets: Vec<Timestamp>,
    state: State,
    history: History<State>,
    // Never rewound by undo, so an id is not reused after an undone insert.
    next_id: u64,
    seed: u64,
}

impl Editor {
    pub fn new(duration: Timestamp, frames: FrameIndex) -> Self {
        Self::with_seed(duration, frames, 0)
    }

    pub fn with_seed(duration: Timestamp, frames: FrameIndex, seed: u64) -> Self {
        let mut e = Self::with_clips(vec![ClipInfo {
            id: ClipId(0),
            name: String::new(),
            duration,
            frames,
        }]);
        e.seed = seed;
        e
    }

    pub fn with_clips(clips: Vec<ClipInfo>) -> Self {
        let mut e = Editor {
            state: State {
                emptied: false,
                segments: Vec::new(),
                selected: None,
                clip_count: clips.len(),
            },
            clips: Vec::new(),
            offsets: Vec::new(),
            history: History::new(),
            next_id: 1,
            seed: 0,
        };
        for c in clips {
            e.push_clip(c);
        }
        e
    }

    fn push_clip(&mut self, clip: ClipInfo) {
        let off = match (self.offsets.last(), self.clips.last()) {
            (Some(&o), Some(c)) => next_clip_offset(o, c.duration),
            _ => Timestamp::new(0, TIMELINE_BASE),
        };
        self.offsets.push(off);
        self.clips.push(clip);
    }

    pub fn clips(&self) -> &[ClipInfo] {
        &self.clips[..self.state.clip_count]
    }

    fn index_of(&self, clip: ClipId) -> Option<usize> {
        self.clips().iter().position(|c| c.id == clip)
    }

    pub fn clip_offset(&self, clip: ClipId) -> Timestamp {
        self.index_of(clip)
            .map_or(Timestamp::new(0, TIMELINE_BASE), |i| self.offsets[i])
    }

    pub fn to_timeline(&self, clip: ClipId, local: Timestamp) -> Timestamp {
        let off = self.clip_offset(clip);
        let l = local.rescale(TIMELINE_BASE);
        Timestamp::new(off.pts + l.pts, TIMELINE_BASE)
    }

    /// Offset zero keeps `t` untouched, so a single clip never loses exactness to microsecond rounding.
    fn local_in(&self, i: usize, t: Timestamp) -> Timestamp {
        let off = self.offsets[i];
        if off.pts == 0 {
            t
        } else {
            let t = t.rescale(TIMELINE_BASE);
            Timestamp::new(t.pts - off.pts, TIMELINE_BASE)
        }
    }

    fn clamp_in(&self, i: usize, local: Timestamp) -> Timestamp {
        let zero = Timestamp::new(0, self.clips[i].frames.tb);
        local.max(zero).min(self.clips[i].duration)
    }

    fn clip_index_at(&self, t: Timestamp) -> Option<usize> {
        let n = self.state.clip_count;
        if n == 0 {
            return None;
        }
        Some(
            (0..n - 1)
                .find(|&i| t < self.offsets[i + 1])
                .unwrap_or(n - 1),
        )
    }

    fn locate(&self, t: Timestamp) -> Option<(usize, Timestamp)> {
        let i = self.clip_index_at(t)?;
        Some((i, self.clamp_in(i, self.local_in(i, t))))
    }

    pub fn resolve(&self, t: Timestamp) -> Option<(ClipId, Timestamp)> {
        let (i, l) = self.locate(t)?;
        Some((
            self.clips[i].id,
            self.clips[i].frames.snap(l).min(self.clips[i].duration),
        ))
    }

    /// The frames that snapping the timeline time `t` looks at, and `t` in their clip.
    pub(crate) fn frames_at(&self, t: Timestamp) -> Option<(FrameIndex, Timestamp)> {
        let (i, local) = self.locate(t)?;
        Some((self.clips[i].frames.clone(), local))
    }

    fn locate_snapped(&self, t: Timestamp) -> Result<(usize, Timestamp), EditRejected> {
        let (i, l) = self.locate(t).ok_or(EditRejected::NoVideo)?;
        if self.clips[i].frames.is_empty() {
            return Err(EditRejected::NoVideo);
        }
        Ok((i, self.clips[i].frames.snap(l)))
    }

    /// Like `add_clip`, but when the only existing clip has no segment yet it first gets a whole-file one, in the same undo step, so the segment list never omits a clip.
    pub fn add_clip_seeding_first(&mut self, clip: ClipInfo) -> Option<SegmentId> {
        self.add_clip_inner(clip, true, &[])
    }

    /// None for an id already in use or a clip with nothing in it.
    pub fn add_clip(&mut self, clip: ClipInfo) -> Option<SegmentId> {
        self.add_clip_inner(clip, false, &[])
    }

    /// A clip that arrives while its folder is opening: not an edit, so undo and redo keep it. The first clip gets its whole-file segment with the second.
    pub fn append_opened(&mut self, clip: ClipInfo) -> bool {
        self.append_opened_with(clip, &[])
    }

    /// `segments` replace the whole-file one; they must already fit the clip.
    pub(crate) fn append_opened_with(&mut self, clip: ClipInfo, segments: &[Segment]) -> bool {
        if !self.accepts(&clip) {
            return false;
        }
        let count = self.state.clip_count;
        let seed = (count == 1).then(|| self.whole_file(0));
        self.clips.truncate(count);
        self.offsets.truncate(count);
        self.push_clip(clip);
        let new = self.clip_segments(count, segments);
        let add = |s: &mut State| {
            if s.clip_count != count {
                return;
            }
            if let Some(seed) = &seed
                && s.segments.is_empty()
                && !s.emptied
            {
                s.segments.push(seed.clone());
            }
            s.segments.extend(new.iter().cloned());
            s.clip_count += 1;
        };
        add(&mut self.state);
        self.history.amend(add);
        true
    }

    fn accepts(&self, clip: &ClipInfo) -> bool {
        clip.duration.pts > 0 && self.index_of(clip.id).is_none()
    }

    fn whole_file(&mut self, index: usize) -> Segment {
        let c = &self.clips[index];
        let (id, name, duration) = (c.id, c.name.clone(), c.duration);
        let zero = Timestamp::new(0, c.frames.tb);
        let mut seg = self.new_segment(id, zero, Some(duration));
        seg.name = name;
        seg
    }

    /// The whole file, or copies of `from` as segments of the clip.
    fn clip_segments(&mut self, index: usize, from: &[Segment]) -> Vec<Segment> {
        if from.is_empty() {
            return vec![self.whole_file(index)];
        }
        let id = self.clips[index].id;
        from.iter()
            .map(|s| {
                let mut seg = self.new_segment(id, s.start, s.end);
                seg.name.clone_from(&s.name);
                seg.color = s.color;
                seg
            })
            .collect()
    }

    pub(crate) fn add_clip_with(
        &mut self,
        clip: ClipInfo,
        seed_first: bool,
        segments: &[Segment],
    ) -> Option<SegmentId> {
        self.add_clip_inner(clip, seed_first, segments)
    }

    fn add_clip_inner(
        &mut self,
        clip: ClipInfo,
        seed_first: bool,
        segments: &[Segment],
    ) -> Option<SegmentId> {
        if !self.accepts(&clip) {
            return None;
        }
        let before = self.state.clone();
        if seed_first
            && !self.state.emptied
            && self.state.clip_count == 1
            && self.state.segments.is_empty()
        {
            let first = &self.clips[0];
            let (id, name, duration) = (first.id, first.name.clone(), first.duration);
            let zero = Timestamp::new(0, first.frames.tb);
            let mut seg = self.new_segment(id, zero, Some(duration));
            seg.name = name;
            self.state.segments.push(seg);
        }
        self.clips.truncate(self.state.clip_count);
        self.offsets.truncate(self.state.clip_count);
        self.push_clip(clip);
        let new = self.clip_segments(self.clips.len() - 1, segments);
        let seg_id = new[0].id;
        self.state.clip_count = self.clips.len();
        self.state.segments.extend(new);
        self.state.selected = Some(seg_id);
        self.history.record(before);
        Some(seg_id)
    }

    /// Replaces all segments WITHOUT validating them and drops undo history. Callers must check every invariant first; `Project::apply_to` is the validated entry point.
    pub(crate) fn load_segments(
        &mut self,
        segs: Vec<(ClipId, Timestamp, Option<Timestamp>, String, Rgb)>,
    ) {
        let segments = segs
            .into_iter()
            .map(|(clip, start, end, name, color)| {
                let mut seg = self.new_segment(clip, start, end);
                seg.name = name;
                seg.color = color;
                seg
            })
            .collect();
        self.state.segments = segments;
        self.state.selected = None;
        self.history = History::new();
    }

    pub fn segments(&self) -> &[Segment] {
        &self.state.segments
    }

    pub fn selected(&self) -> Option<SegmentId> {
        self.state.selected
    }

    pub fn export_blockers(&self) -> Vec<SegmentId> {
        self.state
            .segments
            .iter()
            .filter(|s| s.end.is_none())
            .map(|s| s.id)
            .collect()
    }

    pub fn can_undo(&self) -> bool {
        self.history.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    pub fn undo(&mut self) -> bool {
        match self.history.undo(self.state.clone()) {
            Some(prev) => {
                self.state = prev;
                true
            }
            None => false,
        }
    }

    pub fn redo(&mut self) -> bool {
        match self.history.redo(self.state.clone()) {
            Some(next) => {
                self.state = next;
                true
            }
            None => false,
        }
    }

    /// `f` must mutate only the `State` it is given, never `self.state`, or a rejection leaks changes.
    fn edit<T>(
        &mut self,
        f: impl FnOnce(&mut Self, &mut State) -> Result<T, EditRejected>,
    ) -> Result<T, EditRejected> {
        if self.clips().iter().all(|c| c.frames.is_empty()) {
            return Err(EditRejected::NoVideo);
        }
        let mut work = self.state.clone();
        let out = f(self, &mut work)?;
        work.emptied =
            work.segments.is_empty() && (work.emptied || !self.state.segments.is_empty());
        let before = std::mem::replace(&mut self.state, work);
        self.history.record(before);
        Ok(out)
    }

    fn new_segment(&mut self, clip: ClipId, start: Timestamp, end: Option<Timestamp>) -> Segment {
        let n = self.next_id;
        self.next_id += 1;
        Segment {
            id: SegmentId(n),
            clip,
            start,
            end,
            name: String::new(),
            color: PALETTE[(self.seed.wrapping_add(n) % PALETTE.len() as u64) as usize],
        }
    }

    pub fn insert_cut(&mut self, playhead: Timestamp) -> Result<(), EditRejected> {
        self.edit(|e, st| {
            let (i, start) = e.locate_snapped(playhead)?;
            let (clip, duration) = (e.clips[i].id, e.clips[i].duration);
            if start >= duration {
                return Err(EditRejected::StartAtOrAfterDuration);
            }
            // The same exact comparison as `Project::apply_to`, or a segment accepted here would be dropped on reload.
            if st
                .segments
                .iter()
                .any(|s| s.clip == clip && s.start == start)
            {
                return Err(EditRejected::DuplicateStart);
            }
            if let Some(last) = st.segments.iter().rev().find(|s| s.clip == clip)
                && last.end.is_none()
            {
                return Err(EditRejected::LastSegmentOpen);
            }
            let seg = e.new_segment(clip, start, Some(duration));
            st.selected = Some(seg.id);
            st.segments.push(seg);
            Ok(())
        })
    }

    /// Splits the selected segment if the playhead is inside it, else the inside one that starts last.
    pub fn split_cut(&mut self, playhead: Timestamp) -> Result<(), EditRejected> {
        self.edit(|e, st| {
            let (i, at) = e.locate_snapped(playhead)?;
            let (clip, duration) = (e.clips[i].id, e.clips[i].duration);
            let inside =
                |s: &Segment| s.clip == clip && s.start < at && at < s.end.unwrap_or(duration);
            let index = st
                .segments
                .iter()
                .position(|s| st.selected == Some(s.id) && inside(s))
                .or_else(|| {
                    (0..st.segments.len())
                        .filter(|&n| inside(&st.segments[n]))
                        .max_by_key(|&n| st.segments[n].start)
                })
                .ok_or(EditRejected::NotInsideSegment)?;
            if st.segments.iter().any(|s| s.clip == clip && s.start == at) {
                return Err(EditRejected::DuplicateStart);
            }
            let second = e.new_segment(clip, at, st.segments[index].end);
            let first = &mut st.segments[index];
            first.end = Some(at);
            st.selected = Some(first.id);
            st.segments.insert(index + 1, second);
            Ok(())
        })
    }

    pub fn select_segment(&mut self, id: SegmentId) -> bool {
        let known = self.state.segments.iter().any(|s| s.id == id);
        if known {
            self.state.selected = Some(id);
        }
        known
    }

    pub fn remove_segment(&mut self, id: SegmentId) -> Result<(), EditRejected> {
        self.edit(|_, st| {
            if !st.segments.iter().any(|s| s.id == id) {
                return Err(EditRejected::NothingSelected);
            }
            st.segments.retain(|s| s.id != id);
            st.selected = None;
            Ok(())
        })
    }

    pub fn clear_segments(&mut self) -> Result<(), EditRejected> {
        self.edit(|_, st| {
            if st.segments.is_empty() {
                return Err(EditRejected::NothingSelected);
            }
            st.segments.clear();
            st.selected = None;
            Ok(())
        })
    }

    /// Replaces every segment, in one undo step, with the union of the ranges
    /// (clip-local, with labels) when `keep`, else with what is left around it.
    pub fn create_segments(
        &mut self,
        ranges: &[(ClipId, Timestamp, Timestamp, String)],
        keep: bool,
    ) -> Result<(), EditRejected> {
        self.edit(|e, st| {
            let mut out = Vec::new();
            for i in 0..st.clip_count {
                let clip = e.clips[i].id;
                let duration = e.clips[i].duration;
                let zero = Timestamp::new(0, e.clips[i].frames.tb);
                let mut found: Vec<(Timestamp, Timestamp, Vec<&str>)> = ranges
                    .iter()
                    .filter(|r| r.0 == clip)
                    .filter_map(|r| {
                        let snap = |t: Timestamp| {
                            let t = e.clamp_in(i, t);
                            if t == duration {
                                duration
                            } else {
                                e.clips[i].frames.snap_listed(t).min(duration)
                            }
                        };
                        let (a, b) = (snap(r.1), snap(r.2));
                        (a < b).then(|| (a, b, vec![r.3.as_str()]))
                    })
                    .collect();
                found.sort_by_key(|r| r.0);
                let mut union: Vec<(Timestamp, Timestamp, Vec<&str>)> = Vec::new();
                for (a, b, labels) in found {
                    match union.last_mut() {
                        Some(last) if a <= last.1 => {
                            last.1 = last.1.max(b);
                            for l in labels {
                                if !last.2.contains(&l) {
                                    last.2.push(l);
                                }
                            }
                        }
                        _ => union.push((a, b, labels)),
                    }
                }
                if keep {
                    for (a, b, mut labels) in union {
                        labels.retain(|l| !l.is_empty());
                        out.push((clip, a, b, labels.join(", ")));
                    }
                } else {
                    let mut at = zero;
                    for (a, b, _) in union {
                        if at < a {
                            out.push((clip, at, a, String::new()));
                        }
                        at = b;
                    }
                    if at < duration {
                        out.push((clip, at, duration, String::new()));
                    }
                }
            }
            if out.is_empty() {
                return Err(EditRejected::NothingLeft);
            }
            st.segments = out
                .into_iter()
                .map(|(clip, start, end, name)| {
                    let mut seg = e.new_segment(clip, start, Some(end));
                    seg.name = name;
                    seg
                })
                .collect();
            st.selected = None;
            Ok(())
        })
    }

    pub fn remove_cut(&mut self) -> Result<(), EditRejected> {
        self.edit(|_, st| {
            let id = st.selected.ok_or(EditRejected::NothingSelected)?;
            st.segments.retain(|s| s.id != id);
            st.selected = None;
            Ok(())
        })
    }

    /// The Start button: moves the selected segment's start where it can, else inserts one.
    pub fn start_here(&mut self, playhead: Timestamp) -> Result<(), EditRejected> {
        let (i, at) = self.locate_snapped(playhead)?;
        let clip = self.clips[i].id;
        let movable = self.segments().iter().any(|s| {
            Some(s.id) == self.selected() && s.clip == clip && s.end.is_none_or(|end| at < end)
        });
        if movable {
            self.set_start(playhead)
        } else {
            self.insert_cut(playhead)
        }
    }

    /// Moves the selected segment's start; past its end, starts a new open segment instead.
    pub fn set_start(&mut self, playhead: Timestamp) -> Result<(), EditRejected> {
        self.edit(|e, st| {
            let (i, start) = e.locate_snapped(playhead)?;
            let (clip, duration) = (e.clips[i].id, e.clips[i].duration);
            if start >= duration {
                return Err(EditRejected::StartAtOrAfterDuration);
            }
            let selected_id = st
                .selected
                .filter(|id| st.segments.iter().any(|s| s.id == *id && s.clip == clip));
            if st
                .segments
                .iter()
                .any(|s| s.clip == clip && s.start == start && Some(s.id) != selected_id)
            {
                return Err(EditRejected::DuplicateStart);
            }
            if let Some(seg) =
                selected_id.and_then(|id| st.segments.iter_mut().find(|s| s.id == id))
            {
                // At the end counts as after: start == end would be a zero-length segment.
                if seg.end.is_none_or(|end| start < end) {
                    seg.start = start;
                    return Ok(());
                }
            }
            let seg = e.new_segment(clip, start, None);
            st.selected = Some(seg.id);
            st.segments.push(seg);
            Ok(())
        })
    }

    pub fn set_end(&mut self, playhead: Timestamp) -> Result<(), EditRejected> {
        self.edit(|e, st| {
            let id = st.selected.ok_or(EditRejected::NothingSelected)?;
            let seg = st
                .segments
                .iter_mut()
                .find(|s| s.id == id)
                .ok_or(EditRejected::NothingSelected)?;
            let i = e.index_of(seg.clip).ok_or(EditRejected::NothingSelected)?;
            let duration = e.clips[i].duration;
            if e.clip_index_at(playhead).is_some_and(|at| at < i) {
                return Err(EditRejected::PlayheadInEarlierClip);
            }
            // Relative to the selected segment's clip, so a playhead past it clamps instead of landing in the next clip.
            let p = e.clamp_in(i, e.local_in(i, playhead));
            // The duration is not necessarily a frame pts, and the nearest frame may lie past it.
            let end = if p == duration {
                duration
            } else {
                e.clips[i].frames.snap(p).min(duration)
            };
            if end <= seg.start {
                return Err(EditRejected::EndNotAfterStart);
            }
            seg.end = Some(end);
            Ok(())
        })
    }

    /// Both ends at once, as one undo step. A value equal to the stored one is kept
    /// as it is; a new one is clamped into the clip and snapped to a frame, at least
    /// one frame from the other end. False when nothing changed.
    pub fn set_bounds(
        &mut self,
        id: SegmentId,
        start: Timestamp,
        end: Option<Timestamp>,
    ) -> Result<bool, EditRejected> {
        let seg = self
            .state
            .segments
            .iter()
            .find(|s| s.id == id)
            .ok_or(EditRejected::NothingSelected)?;
        let (clip, old_start, old_end) = (seg.clip, seg.start, seg.end);
        let i = self.index_of(clip).ok_or(EditRejected::NothingSelected)?;
        let (duration, frames) = (self.clips[i].duration, &self.clips[i].frames);
        if frames.is_empty() {
            return Err(EditRejected::NoVideo);
        }
        let last_before = |t: Timestamp| {
            let near = frames.around(t);
            near.times().take_while(|&f| f < t).last()
        };
        let snap = |t: Timestamp| {
            let t = self.clamp_in(i, t);
            if t == duration {
                duration
            } else {
                frames.snap(t).min(duration)
            }
        };
        let mut new_start = old_start;
        if start != old_start {
            new_start = snap(start);
            if new_start >= duration {
                new_start = last_before(duration).unwrap_or(old_start);
            }
        }
        let mut new_end = match end {
            Some(e) if end != old_end => Some(snap(e)),
            _ => end,
        };
        if let Some(e) = new_end
            && e <= new_start
        {
            if end == old_end {
                new_start = last_before(e).unwrap_or(old_start);
            } else {
                new_end = Some(
                    frames
                        .next_after(new_start)
                        .map_or(duration, |f| f.min(duration)),
                );
            }
        }
        if (new_start, new_end) == (old_start, old_end) {
            self.state.selected = Some(id);
            return Ok(false);
        }
        if self
            .state
            .segments
            .iter()
            .any(|s| s.id != id && s.clip == clip && s.start == new_start)
        {
            return Err(EditRejected::DuplicateStart);
        }
        self.edit(|_, st| {
            let seg = st
                .segments
                .iter_mut()
                .find(|s| s.id == id)
                .ok_or(EditRejected::NothingSelected)?;
            (seg.start, seg.end) = (new_start, new_end);
            st.selected = Some(id);
            Ok(true)
        })
    }

    /// Selection is view state, not an undo step.
    pub fn select_at(&mut self, time: Timestamp) -> Option<SegmentId> {
        let t = time.rescale(TIMELINE_BASE);
        let found = self
            .state
            .segments
            .iter()
            .rev()
            .find(|s| {
                let Some(i) = self.index_of(s.clip) else {
                    return false;
                };
                let end = s.end.unwrap_or(self.clips[i].duration);
                let (lo, hi) = (
                    self.to_timeline(s.clip, s.start),
                    self.to_timeline(s.clip, end),
                );
                lo <= t && t <= hi
            })
            .map(|s| s.id);
        self.state.selected = found;
        found
    }

    /// Segments containing the frame at `playhead`, ends included, latest start first.
    pub fn cuts_at(&self, playhead: Timestamp) -> Vec<SegmentId> {
        let Some(p) = self.snapped_micros(playhead) else {
            return Vec::new();
        };
        let mut hits: Vec<_> = self
            .segment_bounds()
            .into_iter()
            .filter(|s| s.1 <= p && p <= s.2)
            .collect();
        hits.sort_by_key(|s| (std::cmp::Reverse(s.1), s.0));
        hits.into_iter().map(|s| s.0).collect()
    }

    fn snapped_micros(&self, playhead: Timestamp) -> Option<i64> {
        let (i, local) = self.locate(playhead)?;
        let c = &self.clips[i];
        let local = if local >= c.duration {
            c.duration
        } else {
            c.frames.snap_listed(local)
        };
        Some(self.to_timeline(c.id, local).rescale(TIMELINE_BASE).pts)
    }

    pub fn rename(&mut self, id: SegmentId, name: String) -> Result<(), EditRejected> {
        self.edit(|_, st| {
            let seg = st
                .segments
                .iter_mut()
                .find(|s| s.id == id)
                .ok_or(EditRejected::NothingSelected)?;
            seg.name = name;
            Ok(())
        })
    }

    /// An unknown id or an unchanged position is a no-op and records no undo step.
    pub fn reorder(&mut self, id: SegmentId, new_index: usize) {
        let _ = self.edit(|_, st| {
            let from = st
                .segments
                .iter()
                .position(|s| s.id == id)
                .ok_or(EditRejected::NothingSelected)?;
            let to = new_index.min(st.segments.len() - 1);
            if from == to {
                return Err(EditRejected::NothingSelected);
            }
            let seg = st.segments.remove(from);
            st.segments.insert(to, seg);
            Ok(())
        });
    }

    /// A clip at offset zero keeps its exact clip-local value, so single-clip results lose nothing to rounding.
    fn exact_timeline(&self, clip: ClipId, local: Timestamp) -> Timestamp {
        if self.clip_offset(clip).pts == 0 {
            local
        } else {
            self.to_timeline(clip, local)
        }
    }

    fn cut_points(&self) -> impl Iterator<Item = Timestamp> + '_ {
        self.state.segments.iter().flat_map(|s| {
            std::iter::once(s.start)
                .chain(s.end)
                .map(|t| self.exact_timeline(s.clip, t))
        })
    }

    fn clamp_timeline(&self, playhead: Timestamp) -> Timestamp {
        let zero = Timestamp::new(0, TIMELINE_BASE);
        let total = self.clips().len().checked_sub(1).map_or(zero, |i| {
            self.to_timeline(self.clips[i].id, self.clips[i].duration)
        });
        playhead.max(zero).min(total)
    }

    /// Boundaries as frame-snapped timeline microseconds, so equality means "the same displayed frame". A segment end is exclusive in export: the frame shown at the end time is the first one after the segment.
    fn segment_bounds(&self) -> Vec<(SegmentId, i64, i64, Timestamp, Timestamp)> {
        self.state
            .segments
            .iter()
            .filter_map(|s| {
                let i = self.index_of(s.clip)?;
                let c = &self.clips[i];
                let snap = |t: Timestamp| {
                    if t >= c.duration {
                        c.duration
                    } else {
                        c.frames.snap_listed(t)
                    }
                };
                let (a, b) = (snap(s.start), snap(s.end.unwrap_or(c.duration)));
                let (a, b) = (
                    self.exact_timeline(s.clip, a),
                    self.exact_timeline(s.clip, b),
                );
                Some((
                    s.id,
                    a.rescale(TIMELINE_BASE).pts,
                    b.rescale(TIMELINE_BASE).pts,
                    a,
                    b,
                ))
            })
            .collect()
    }

    /// Where "go to segment start" (`end == false`) or "go to segment end" goes from `playhead`: inside a segment, its own boundary, or the neighbouring segment's when already on it. Segments are ordered by start for starts and by end for ends.
    pub fn segment_boundary(
        &self,
        playhead: Timestamp,
        end: bool,
    ) -> Option<(SegmentId, Timestamp)> {
        let p = self.snapped_micros(playhead)?;
        let segs = self.segment_bounds();
        let inside = |s: &&(SegmentId, i64, i64, Timestamp, Timestamp)| s.1 <= p && p <= s.2;
        if end {
            let here = segs.iter().filter(inside).min_by_key(|s| s.2);
            let pick = match here {
                Some(h) if p < h.2 => Some(h),
                _ => segs.iter().filter(|s| s.2 > p).min_by_key(|s| s.2),
            };
            pick.map(|s| (s.0, s.4))
        } else {
            let here = segs.iter().filter(inside).max_by_key(|s| s.1);
            let pick = match here {
                Some(h) if p > h.1 => Some(h),
                _ => segs.iter().filter(|s| s.1 < p).max_by_key(|s| s.1),
            };
            pick.map(|s| (s.0, s.3))
        }
    }

    pub fn prev_cut_location(&self, playhead: Timestamp) -> Option<Timestamp> {
        let p = self.clamp_timeline(playhead);
        self.cut_points().filter(|&t| t < p).max()
    }

    pub fn next_cut_location(&self, playhead: Timestamp) -> Option<Timestamp> {
        let p = self.clamp_timeline(playhead);
        self.cut_points().filter(|&t| t > p).min()
    }
}

#[cfg(test)]
mod load_tests {
    use super::*;

    #[test]
    fn load_segments_drops_history_and_selection() {
        let tb = Rational::new(1, 25);
        let mut e = Editor::new(
            Timestamp::new(250, tb),
            FrameIndex::new((0..250).collect(), tb),
        );
        e.insert_cut(Timestamp::new(50, tb)).unwrap();
        assert!(e.selected().is_some());
        e.load_segments(vec![(
            ClipId(0),
            Timestamp::new(0, tb),
            None,
            "n".into(),
            Rgb(1, 2, 3),
        )]);
        assert_eq!(e.segments().len(), 1);
        assert_eq!(e.selected(), None);
        assert!(!e.undo());
    }
}

#[cfg(test)]
mod offset_tests {
    use super::*;

    #[test]
    fn the_editor_chains_offsets_with_the_shared_rounding() {
        let third = Rational::new(1, 3);
        let durations = [
            Timestamp::new(10, third),
            Timestamp::new(7, third),
            Timestamp::new(1, Rational::new(1, 30)),
        ];
        let clips = durations
            .iter()
            .enumerate()
            .map(|(i, &duration)| ClipInfo {
                id: ClipId(i as u64),
                name: String::new(),
                duration,
                frames: FrameIndex::new(vec![0], third),
            })
            .collect();
        let e = Editor::with_clips(clips);
        let mut offset = Timestamp::new(0, TIMELINE_BASE);
        for (i, &d) in durations.iter().enumerate() {
            assert_eq!(e.clip_offset(ClipId(i as u64)), offset);
            offset = next_clip_offset(offset, d);
        }
        assert_eq!(e.clip_offset(ClipId(1)).pts, 3_333_333);
        assert_eq!(e.clip_offset(ClipId(2)).pts, 3_333_333 + 2_333_333);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::*;

    #[test]
    fn following_the_playhead_over_many_cuts_reads_nothing() {
        let tb = Rational::new(1, 25);
        let at = |f: i64| Timestamp::new(f, tb);
        let zero = at(0);
        let frames = FrameIndex::lazy(Path::new("/no/such/file"), zero, tb);
        let reads = frames.lazy.clone().unwrap();
        let mut e = Editor::new(at(25_000), frames);
        for i in 0..20 {
            let id = e.new_segment(ClipId(0), at(i * 1000), Some(at(i * 1000 + 500)));
            e.state.segments.push(id);
        }
        for f in (0..25_000).step_by(100) {
            e.cuts_at(at(f));
        }
        assert_eq!(e.cuts_at(at(1500)), [e.segments()[1].id]);
        assert!(e.segment_boundary(at(1100), true).is_some());
        assert_eq!(reads.reads.load(Ordering::Relaxed), 0);
    }
}
