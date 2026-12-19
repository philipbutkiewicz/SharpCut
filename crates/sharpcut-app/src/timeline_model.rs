#[cfg(test)]
use sharpcut_engine::Editor;
use sharpcut_engine::{ClipId, Rgb, Segment, SegmentId, TIMELINE_BASE};
use sharpcut_media::Timestamp;
use std::borrow::Cow;

use crate::bind::tools::options::size_text;
use crate::ui_bridge::format_time;

pub struct TimelineGeometry {
    pub duration: Timestamp,
    pub width_px: f64,
}

#[cfg(test)]
pub struct ClipMark {
    pub x: f64,
    pub name: String,
}

#[cfg(test)]
pub struct SegmentRect {
    pub start_x: f64,
    pub end_x: Option<f64>,
    pub clip: ClipId,
}

impl TimelineGeometry {
    fn duration_us(&self) -> i64 {
        self.duration.rescale(TIMELINE_BASE).pts.max(0)
    }

    pub fn x_of(&self, t: Timestamp) -> f64 {
        let dur = self.duration_us();
        if dur == 0 || self.width_px <= 0.0 {
            return 0.0;
        }
        let us = t.rescale(TIMELINE_BASE).pts.clamp(0, dur);
        us as f64 / dur as f64 * self.width_px
    }

    pub fn time_at(&self, x: f64) -> Timestamp {
        let dur = self.duration_us();
        if dur == 0 || self.width_px <= 0.0 || x.is_nan() {
            return Timestamp::new(0, TIMELINE_BASE);
        }
        let frac = (x / self.width_px).clamp(0.0, 1.0);
        let us = ((frac * dur as f64).round() as i64).clamp(0, dur);
        Timestamp::new(us, TIMELINE_BASE)
    }
}

/// Keyframes must already be timeline times (see `Editor::to_timeline`).
pub fn tick_positions(
    keyframes: &[Timestamp],
    geometry: &TimelineGeometry,
    min_spacing_px: f64,
) -> Vec<f64> {
    let mut xs: Vec<f64> = keyframes.iter().map(|&t| geometry.x_of(t)).collect();
    xs.sort_by(f64::total_cmp);
    let mut out: Vec<f64> = Vec::new();
    for x in xs {
        if out.last().is_none_or(|&last| x - last >= min_spacing_px) {
            out.push(x);
        }
    }
    out
}

#[cfg(test)]
pub fn clip_boundaries(editor: &Editor, geometry: &TimelineGeometry) -> Vec<ClipMark> {
    editor
        .clips()
        .iter()
        .map(|c| ClipMark {
            x: geometry.x_of(editor.clip_offset(c.id)),
            name: c.name.clone(),
        })
        .collect()
}

#[cfg(test)]
pub fn segment_rect(
    editor: &Editor,
    segment: &Segment,
    geometry: &TimelineGeometry,
) -> SegmentRect {
    SegmentRect {
        start_x: geometry.x_of(editor.to_timeline(segment.clip, segment.start)),
        end_x: segment
            .end
            .map(|e| geometry.x_of(editor.to_timeline(segment.clip, e))),
        clip: segment.clip,
    }
}

#[derive(Clone, Debug)]
pub struct ClipLayout {
    pub id: ClipId,
    pub name: String,
    pub offset: Timestamp,
    pub duration: Timestamp,
}

impl ClipLayout {
    pub fn to_timeline(&self, local: Timestamp) -> Timestamp {
        Timestamp::new(
            self.offset.rescale(TIMELINE_BASE).pts + local.rescale(TIMELINE_BASE).pts,
            TIMELINE_BASE,
        )
    }

    fn end(&self) -> Timestamp {
        Timestamp::new(
            self.offset.rescale(TIMELINE_BASE).pts + self.duration.rescale(TIMELINE_BASE).pts,
            TIMELINE_BASE,
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SegmentView {
    pub start: f32,
    pub end: f32,
    pub open: bool,
    /// Empty when the stored name is blank: the UI then shows `Segment {number}`.
    pub name: String,
    /// 1-based position in the segment list, used for the fallback label.
    pub number: i32,
    /// Position in the segment list, the index `select-segment` takes.
    pub index: i32,
    pub lane: i32,
    pub color: Rgb,
    pub start_text: String,
    pub end_text: String,
    pub duration_text: String,
    pub selected: bool,
}

/// Segment list texts; empty when unknown.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SegmentDetail {
    pub duration_text: String,
    pub size_text: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TimelineView {
    pub ticks: Vec<f32>,
    pub clip_marks: Vec<(f32, String)>,
    pub segments: Vec<SegmentView>,
    /// One per segment of the list, in its order.
    pub details: Vec<SegmentDetail>,
    pub total_duration_text: String,
    pub total_size_text: String,
    pub selection_label: String,
    pub selection_name: String,
    pub selection_number: i32,
    pub lanes: i32,
    pub time_labels: Vec<(f32, String)>,
    /// Left edge as 0..1 of the scrollable range.
    pub view_start: f32,
    /// Visible share of the whole timeline.
    pub view_span: f32,
}

/// The visible part of the timeline: `scroll` is the left edge as a fraction of the total.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Window {
    pub zoom: f64,
    pub scroll: f64,
}

impl Default for Window {
    fn default() -> Self {
        Window {
            zoom: 1.0,
            scroll: 0.0,
        }
    }
}

impl Window {
    fn clamped(self, max_zoom: f64) -> Window {
        let zoom = if self.zoom.is_finite() {
            self.zoom.clamp(1.0, max_zoom.max(1.0))
        } else {
            1.0
        };
        let scroll = if self.scroll.is_finite() {
            self.scroll.clamp(0.0, 1.0 - 1.0 / zoom)
        } else {
            0.0
        };
        Window { zoom, scroll }
    }
}

const FRAME_PX: f64 = 8.0;
const DEFAULT_FPS: f64 = 30.0;
/// Blocks are cut this far outside the window, which keeps their borders off screen and
/// their clip layers within the GPU texture limit.
const OVERHANG: f32 = 0.01;
/// Room a clip name needs before the next boundary.
const PINNED_NAME_PX: f64 = 120.0;
/// A position change this large while playing is a seek.
const JUMP_US: i64 = 1_000_000;

fn estimate_text(bytes: u64) -> String {
    if bytes < 100_000 {
        format!("~{} KB", bytes.div_ceil(1000))
    } else {
        format!("~{}", size_text(bytes))
    }
}

/// Blank and whitespace-only names count as unnamed.
pub fn is_unnamed(name: &str) -> bool {
    name.trim().is_empty()
}

/// The name to show, or "" when the UI should show the translated `Segment {number}`
/// fallback; the number is the 1-based list position, so it follows reorder and delete.
pub fn display_name(name: &str, position: usize) -> (String, i32) {
    let shown = if is_unnamed(name) { "" } else { name };
    (shown.to_string(), position as i32 + 1)
}

/// Greedy interval packing: each rect `(start, end)` goes to the first lane whose last end
/// is at or before its start. Rects are visited by start, then list order, so the result
/// (one lane per input rect) is deterministic and equal starts keep list order.
pub fn pack_lanes(rects: &[(f32, f32)]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..rects.len()).collect();
    order.sort_by(|&a, &b| rects[a].0.total_cmp(&rects[b].0).then(a.cmp(&b)));
    let mut lane_ends: Vec<f32> = Vec::new();
    let mut lanes = vec![0; rects.len()];
    for i in order {
        let (start, end) = rects[i];
        let lane = match lane_ends.iter().position(|&e| e <= start) {
            Some(l) => l,
            None => {
                lane_ends.push(end);
                lane_ends.len() - 1
            }
        };
        lane_ends[lane] = end.max(start);
        lanes[i] = lane;
    }
    lanes
}

const MIN_TICK_SPACING_PX: f64 = 8.0;
const MIN_LABEL_SPACING_PX: f64 = 80.0;
const FALLBACK_WIDTH_PX: f64 = 800.0;

const RULER_STEPS_US: [i64; 15] = [
    100_000,
    200_000,
    500_000,
    1_000_000,
    2_000_000,
    5_000_000,
    10_000_000,
    15_000_000,
    30_000_000,
    60_000_000,
    120_000_000,
    300_000_000,
    600_000_000,
    1_800_000_000,
    3_600_000_000,
];

/// Smallest nice step whose labels are at least `min_px` apart.
pub fn ruler_step_us(duration_us: i64, width_px: f64, min_px: f64) -> i64 {
    if duration_us <= 0 || width_px <= 0.0 {
        return RULER_STEPS_US[RULER_STEPS_US.len() - 1];
    }
    let px_per_us = width_px / duration_us as f64;
    let mut step = RULER_STEPS_US
        .iter()
        .copied()
        .find(|&s| s as f64 * px_per_us >= min_px);
    if step.is_none() {
        let mut s = RULER_STEPS_US[RULER_STEPS_US.len() - 1];
        while (s as f64 * px_per_us) < min_px {
            s *= 2;
        }
        step = Some(s);
    }
    step.unwrap_or(RULER_STEPS_US[RULER_STEPS_US.len() - 1])
}

fn ruler_text(us: i64, step_us: i64, with_hours: bool) -> String {
    let tenths = us / 100_000;
    let secs = tenths / 10;
    let (h, m, s) = (secs / 3600, (secs / 60) % 60, secs % 60);
    let base = if with_hours {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{}:{s:02}", secs / 60)
    };
    if step_us < 1_000_000 {
        format!("{base}.{}", tenths % 10)
    } else {
        base
    }
}

const FRAME_STEPS: [i64; 8] = [1, 2, 5, 10, 15, 20, 30, 50];

/// Labels between `left` and `right` of a geometry as wide as the whole zoomed timeline.
/// With a frame rate, steps under a second are counted in frames.
pub fn ruler_labels(
    geometry: &TimelineGeometry,
    min_px: f64,
    fps: Option<f64>,
    left: f64,
    right: f64,
) -> Vec<(f64, String)> {
    let dur = geometry.duration_us();
    if dur == 0 || geometry.width_px <= 0.0 {
        return Vec::new();
    }
    let px_per_us = geometry.width_px / dur as f64;
    let with_hours = dur >= 3_600_000_000;
    let mut out = Vec::new();
    // A label that would run past the end of the timeline is dropped.
    let mut push = |x: f64, text: String| {
        if x + min_px >= left && x <= right && (x + min_px * 0.6 <= geometry.width_px || x == 0.0) {
            out.push((x, text));
        }
    };
    let first_us = ((left - min_px).max(0.0) / px_per_us) as i64;
    let frames = fps.and_then(|fps| {
        FRAME_STEPS
            .iter()
            .copied()
            .find(|&n| n as f64 / fps * 1e6 * px_per_us >= min_px)
            .filter(|&n| (n as f64) < fps)
            .map(|n| (fps, n))
    });
    if let Some((fps, n)) = frames {
        let first_frame = |s: i64| (s as f64 * fps - 1e-6).ceil() as i64;
        let mut s = first_us / 1_000_000;
        while s * 1_000_000 <= dur && s as f64 * 1e6 * px_per_us <= right {
            let (from, next) = (first_frame(s), first_frame(s + 1));
            let base = ruler_text(s * 1_000_000, 1_000_000, with_hours);
            let mut k = from;
            while k == from || next - k >= n {
                let us = k as f64 / fps * 1e6;
                if us > dur as f64 {
                    break;
                }
                let text = if k == from {
                    base.clone()
                } else {
                    format!("{base}+{}f", k - from)
                };
                push(us * px_per_us, text);
                k += n;
            }
            s += 1;
        }
    } else {
        let step = ruler_step_us(dur, geometry.width_px, min_px);
        let mut us = first_us / step * step;
        while us <= dur && us as f64 * px_per_us <= right {
            push(us as f64 * px_per_us, ruler_text(us, step, with_hours));
            us += step;
        }
    }
    out
}

/// Fires at most once per `interval`; a value offered too early is kept and replaced by newer ones.
#[derive(Debug)]
pub struct Throttle<T> {
    interval: std::time::Duration,
    last: Option<std::time::Instant>,
    pending: Option<T>,
}

impl<T> Throttle<T> {
    pub fn new(interval: std::time::Duration) -> Self {
        Throttle {
            interval,
            last: None,
            pending: None,
        }
    }

    pub fn offer(&mut self, now: std::time::Instant, value: T) -> Option<T> {
        match self.last {
            Some(last) if now.duration_since(last) < self.interval => {
                self.pending = Some(value);
                None
            }
            _ => {
                self.last = Some(now);
                self.pending = None;
                Some(value)
            }
        }
    }

    #[cfg(test)]
    pub fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub fn remaining(&self, now: std::time::Instant) -> std::time::Duration {
        self.last.map_or(std::time::Duration::ZERO, |l| {
            self.interval.saturating_sub(now.duration_since(l))
        })
    }

    pub fn take_pending(&mut self, now: std::time::Instant) -> Option<T> {
        let v = self.pending.take()?;
        self.last = Some(now);
        Some(v)
    }

    pub fn reset(&mut self) {
        self.last = None;
        self.pending = None;
    }
}

/// Scroll distance of one wheel notch, in logical px.
const NOTCH_PX: f32 = 60.0;
const WHEEL_IDLE: std::time::Duration = std::time::Duration::from_millis(200);

/// Turns scroll deltas into whole notches.
#[derive(Debug, Default)]
pub struct Wheel {
    rest: f32,
    last: Option<std::time::Instant>,
}

impl Wheel {
    /// `detents` marks a device that reports clicks, where even a small delta is one.
    pub fn notches(&mut self, delta: f32, detents: bool, now: std::time::Instant) -> i32 {
        let idle = self
            .last
            .replace(now)
            .is_none_or(|l| now.duration_since(l) >= WHEEL_IDLE);
        if idle || self.rest * delta < 0.0 {
            self.rest = 0.0;
        }
        if detents && delta != 0.0 && delta.abs() < NOTCH_PX {
            self.rest = 0.0;
            return delta.signum() as i32;
        }
        self.rest += delta;
        let n = (self.rest / NOTCH_PX).trunc();
        self.rest -= n * NOTCH_PX;
        n as i32
    }
}

/// Where the playhead goes; a notch up (positive) is forwards, as in v1, unless `reverse`.
pub fn wheel_target(base_us: i64, notches: i32, step_us: i64, total_us: i64, reverse: bool) -> i64 {
    let notches = if reverse { -notches } else { notches };
    (base_us + i64::from(notches) * step_us).clamp(0, total_us.max(0))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragZone {
    Start,
    End,
    Body,
}

/// Clip-local microseconds of a segment dragged by `delta`; `None` is an open end.
pub fn drag_bounds(
    (start, end): (i64, Option<i64>),
    clip: i64,
    frame: i64,
    zone: DragZone,
    delta: i64,
) -> (i64, Option<i64>) {
    match zone {
        DragZone::Start => {
            let max = (end.unwrap_or(clip) - frame).max(0);
            ((start + delta).clamp(0, max), end)
        }
        DragZone::End => {
            let e = (end.unwrap_or(clip) + delta).max(start + frame).min(clip);
            (start, Some(e))
        }
        DragZone::Body => match end {
            Some(e) => {
                let len = e - start;
                let s = (start + delta).clamp(0, (clip - len).max(0));
                (s, Some(s + len))
            }
            None => ((start + delta).clamp(0, (clip - frame).max(0)), None),
        },
    }
}

#[derive(Debug)]
pub struct SegmentDrag {
    pub id: SegmentId,
    pub zone: DragZone,
    /// Timeline time under the pointer when the drag began.
    press_us: i64,
    origin: (Timestamp, Option<Timestamp>),
    pub current: (Timestamp, Option<Timestamp>),
    /// Rows as they were, so blocks do not jump while dragged over each other.
    lanes: Vec<(SegmentId, i32)>,
    /// Where the playhead was.
    pub restore: Timestamp,
    /// Released, and shown until the session answers.
    pub released: bool,
}

impl SegmentDrag {
    pub fn changed(&self) -> bool {
        self.current != self.origin
    }
}

#[derive(Debug)]
pub struct TimelineState {
    pub drag: Option<SegmentDrag>,
    pub clips: Vec<ClipLayout>,
    pub keyframes: Vec<Option<Vec<Timestamp>>>,
    pub segments: Vec<Segment>,
    pub selected: Option<SegmentId>,
    /// Bytes of each clip's file, 0 when unknown.
    pub clip_sizes: Vec<(ClipId, u64)>,
    pub width_px: f64,
    /// As requested; `window()` is what fits the current media and width.
    pub requested: Window,
    pub fps: Option<f64>,
    pub position: Timestamp,
    pub playing: bool,
    pub dragging: bool,
    /// A new project's view is in, its media is not: clock events are the old file's.
    pub awaiting_media: bool,
}

impl Default for TimelineState {
    fn default() -> Self {
        TimelineState {
            drag: None,
            clips: Vec::new(),
            keyframes: Vec::new(),
            segments: Vec::new(),
            selected: None,
            clip_sizes: Vec::new(),
            width_px: 0.0,
            requested: Window::default(),
            fps: None,
            position: Timestamp::new(0, TIMELINE_BASE),
            playing: false,
            dragging: false,
            awaiting_media: false,
        }
    }
}

impl TimelineState {
    pub fn total(&self) -> Timestamp {
        self.clips
            .last()
            .map_or(Timestamp::new(0, TIMELINE_BASE), ClipLayout::end)
    }

    pub fn geometry(&self) -> TimelineGeometry {
        TimelineGeometry {
            duration: self.total(),
            width_px: if self.width_px > 0.0 {
                self.width_px
            } else {
                FALLBACK_WIDTH_PX
            },
        }
    }

    pub fn max_zoom(&self) -> f64 {
        let g = self.geometry();
        let visible_us = g.width_px / FRAME_PX / self.fps.unwrap_or(DEFAULT_FPS) * 1e6;
        (g.duration_us() as f64 / visible_us).max(1.0)
    }

    pub fn window(&self) -> Window {
        self.requested.clamped(self.max_zoom())
    }

    /// `fraction` is of the visible window.
    pub fn time_at_fraction(&self, fraction: f32) -> Timestamp {
        let g = self.geometry();
        let w = self.window();
        let whole = w.scroll + f64::from(fraction).clamp(0.0, 1.0) / w.zoom;
        g.time_at(whole * g.width_px)
    }

    /// Where `t` falls in the visible window; outside 0..1 when scrolled away.
    pub fn fraction_of(&self, t: Timestamp) -> f32 {
        let w = self.window();
        ((self.whole_of(t) - w.scroll) * w.zoom) as f32
    }

    fn whole_of(&self, t: Timestamp) -> f64 {
        let g = self.geometry();
        g.x_of(t) / g.width_px
    }

    fn set_window(&mut self, window: Window) {
        self.requested = window.clamped(self.max_zoom());
    }

    /// Zoom is relative to the total, so it is rescaled to keep the same time span in
    /// view; true when the request changed.
    pub fn set_clips(&mut self, clips: Vec<ClipLayout>) -> bool {
        let window = self.window();
        let old = self.geometry().duration_us() as f64;
        self.clips = clips;
        let new = self.geometry().duration_us() as f64;
        if old == 0.0 || new == 0.0 || old == new || window.zoom <= 1.0 {
            return false;
        }
        let before = self.requested;
        self.set_window(Window {
            zoom: window.zoom * new / old,
            scroll: window.scroll * old / new,
        });
        self.requested != before
    }

    /// Keeps the time under `anchor` (a fraction of the window) in place.
    pub fn zoom_at(&mut self, anchor: f64, factor: f64) {
        if self.clips.is_empty() || !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let w = self.window();
        let anchor = anchor.clamp(0.0, 1.0);
        let at = w.scroll + anchor / w.zoom;
        let zoom = (w.zoom * factor).clamp(1.0, self.max_zoom());
        self.set_window(Window {
            zoom,
            scroll: at - anchor / zoom,
        });
    }

    /// Zoom from the keyboard: around the playhead when it is visible.
    pub fn zoom_step(&mut self, factor: f64) {
        let at = f64::from(self.fraction_of(self.position));
        let anchor = if (0.0..=1.0).contains(&at) { at } else { 0.5 };
        self.zoom_at(anchor, factor);
    }

    pub fn fit(&mut self) {
        if !self.clips.is_empty() {
            self.requested = Window::default();
            self.dragging = false;
        }
    }

    /// `delta` is in window widths, positive towards the end.
    pub fn pan(&mut self, delta: f64) {
        if self.clips.is_empty() {
            return;
        }
        let w = self.window();
        self.set_window(Window {
            scroll: w.scroll + delta / w.zoom,
            ..w
        });
    }

    /// `progress` is 0..1 of the scrollable range.
    pub fn pan_to(&mut self, progress: f64) {
        if self.clips.is_empty() {
            return;
        }
        let w = self.window();
        self.set_window(Window {
            scroll: progress * (1.0 - 1.0 / w.zoom),
            ..w
        });
    }

    /// Records the playhead and pages the window to it; true when the window moved.
    pub fn follow(&mut self, position: Timestamp, playing: bool) -> bool {
        let previous = std::mem::replace(&mut self.position, position);
        let was_playing = std::mem::replace(&mut self.playing, playing);
        let started = playing && !was_playing;
        let stopped = was_playing && !playing;
        if self.clips.is_empty() || self.dragging {
            return false;
        }
        // A frame of slack: a seek to the edge may report the frame just before it.
        let slack = FRAME_PX / self.geometry().width_px;
        let visible = |v: f64| (-slack..=1.0 + slack).contains(&v);
        let now = f64::from(self.fraction_of(position));
        if visible(now) {
            return false;
        }
        let us = |t: Timestamp| t.rescale(TIMELINE_BASE).pts;
        let moved = us(position) != us(previous);
        let jumped = (us(position) - us(previous)).abs() > JUMP_US;
        // Panning away while playing is left alone until the playhead is seen again or jumps.
        let paused = !playing && !stopped;
        let wanted = started
            || (moved && (paused || jumped || visible(f64::from(self.fraction_of(previous)))));
        if !wanted {
            return false;
        }
        let w = self.window();
        let lead = if now < 0.0 { 0.95 } else { 0.05 };
        let before = w;
        self.set_window(Window {
            scroll: self.whole_of(position) - lead / w.zoom,
            ..w
        });
        self.requested != before
    }

    /// Starts dragging the segment at `index` of the list, pointer at `fraction`.
    pub fn drag_start(&mut self, index: usize, zone: DragZone, fraction: f32) -> bool {
        let Some(s) = self.segments.get(index) else {
            return false;
        };
        let (id, origin) = (s.id, (s.start, s.end));
        let lanes = self
            .view()
            .segments
            .iter()
            .filter_map(|v| Some((self.segments.get(v.index as usize)?.id, v.lane)))
            .collect();
        self.drag = Some(SegmentDrag {
            id,
            zone,
            press_us: self.time_at_fraction(fraction).rescale(TIMELINE_BASE).pts,
            origin,
            current: origin,
            lanes,
            restore: self.position,
            released: false,
        });
        true
    }

    /// Moves the dragged edge or body; the timeline time of the edge to show.
    pub fn drag_to(&mut self, fraction: f32) -> Option<Timestamp> {
        let pointer = self.time_at_fraction(fraction).rescale(TIMELINE_BASE).pts;
        let drag = self.drag.as_ref().filter(|d| !d.released)?;
        let clip_id = self.segments.iter().find(|s| s.id == drag.id)?.clip;
        let clip = self.layout_of(clip_id)?;
        let us = |t: Timestamp| t.rescale(TIMELINE_BASE).pts;
        let at = |v: i64| Timestamp::new(v, TIMELINE_BASE);
        let frame = (1e6 / self.fps.unwrap_or(DEFAULT_FPS)).round() as i64;
        let (start, end) = drag.origin;
        let (s, e) = drag_bounds(
            (us(start), end.map(us)),
            us(clip.duration),
            frame,
            drag.zone,
            // To the millisecond: the pointer fraction is not finer than that.
            (pointer - drag.press_us + 500).div_euclid(1000) * 1000,
        );
        // An edge that did not move keeps its stored value exactly.
        let new_start = if s == us(start) { start } else { at(s) };
        let new_end = match (e, end) {
            (Some(e), Some(old)) if e == us(old) => Some(old),
            (e, _) => e.map(at),
        };
        let edge = match (drag.zone, new_end) {
            (DragZone::End, Some(e)) => e,
            _ => new_start,
        };
        let shown = clip.to_timeline(edge);
        if let Some(d) = self.drag.as_mut() {
            d.current = (new_start, new_end);
        }
        Some(shown)
    }

    fn layout_of(&self, clip: ClipId) -> Option<&ClipLayout> {
        self.clips.iter().find(|c| c.id == clip)
    }

    fn dragged_segments(&self) -> Cow<'_, [Segment]> {
        match &self.drag {
            Some(d) => {
                let mut segments = self.segments.clone();
                if let Some(s) = segments.iter_mut().find(|s| s.id == d.id) {
                    (s.start, s.end) = d.current;
                }
                Cow::Owned(segments)
            }
            None => Cow::Borrowed(&self.segments),
        }
    }

    /// Per segment (length, estimated bytes of a stream copy), from the file's average bitrate.
    fn measure(&self, s: &Segment) -> (Option<i64>, Option<u64>) {
        let us = |t: Timestamp| t.rescale(TIMELINE_BASE).pts;
        let clip = self.layout_of(s.clip);
        let Some(end) = s.end.or_else(|| clip.map(|c| c.duration)) else {
            return (None, None);
        };
        let length = (us(end) - us(s.start)).max(0);
        let bytes = clip.and_then(|c| {
            let size = self.clip_sizes.iter().find(|x| x.0 == c.id)?.1;
            let whole = us(c.duration);
            (size > 0 && whole > 0)
                .then(|| (u128::from(size) * length.min(whole) as u128 / whole as u128) as u64)
        });
        (Some(length), bytes)
    }

    pub fn view(&self) -> TimelineView {
        let g = self.geometry();
        let w = self.window();
        let zoomed = TimelineGeometry {
            duration: g.duration,
            width_px: g.width_px * w.zoom,
        };
        let left = w.scroll * zoomed.width_px;
        let in_view = |x: f64| ((x - left) / g.width_px) as f32;

        let shifted: Vec<Timestamp> = self
            .clips
            .iter()
            .zip(&self.keyframes)
            .filter_map(|(c, k)| k.as_ref().map(|k| (c, k)))
            .flat_map(|(c, k)| k.iter().map(|&t| c.to_timeline(t)))
            .collect();
        let ticks = tick_positions(&shifted, &zoomed, MIN_TICK_SPACING_PX)
            .into_iter()
            .filter(|&x| x >= left && x <= left + g.width_px)
            .map(in_view)
            .collect();

        let mut clip_marks = Vec::new();
        if self.clips.len() > 1 {
            let mut pinned = None;
            for c in &self.clips {
                let x = self.fraction_of(c.offset);
                if x < 0.0 {
                    pinned = Some(c.name.clone());
                } else if x < 1.0 {
                    clip_marks.push((x, c.name.clone()));
                }
            }
            let room = (PINNED_NAME_PX / g.width_px) as f32;
            if let Some(name) = pinned
                && clip_marks.first().is_none_or(|m| m.0 >= room)
            {
                clip_marks.insert(0, (-OVERHANG, name));
            }
        }

        let dragged = self.dragged_segments();
        let selected_id = self.drag.as_ref().map_or(self.selected, |d| Some(d.id));
        let mut segments: Vec<SegmentView> = dragged
            .iter()
            .enumerate()
            .filter_map(|(position, s)| {
                let c = self.layout_of(s.clip)?;
                let (name, number) = display_name(&s.name, position);
                let start_us = s.start.rescale(TIMELINE_BASE).pts;
                let end_local = s.end.unwrap_or(c.duration);
                let dur_us = (end_local.rescale(TIMELINE_BASE).pts - start_us).max(0);
                Some(SegmentView {
                    start: self.fraction_of(c.to_timeline(s.start)),
                    end: self.fraction_of(c.to_timeline(end_local)),
                    open: s.end.is_none(),
                    name,
                    number,
                    index: position as i32,
                    lane: 0,
                    color: s.color,
                    start_text: format_time(s.start),
                    end_text: s.end.map(format_time).unwrap_or_default(),
                    duration_text: if s.end.is_some() {
                        format_time(Timestamp::new(dur_us, TIMELINE_BASE))
                    } else {
                        String::new()
                    },
                    selected: Some(s.id) == selected_id,
                })
            })
            .collect();

        let measured: Vec<_> = dragged.iter().map(|s| self.measure(s)).collect();
        let duration_text = |us: Option<i64>| {
            us.map_or_else(String::new, |us| {
                format_time(Timestamp::new(us, TIMELINE_BASE))
            })
        };
        let details = measured
            .iter()
            .map(|&(length, bytes)| SegmentDetail {
                duration_text: duration_text(length),
                size_text: bytes.map_or_else(String::new, estimate_text),
            })
            .collect();
        let total_duration_text = duration_text(measured.iter().map(|m| m.0).sum());
        let total_size_text = measured
            .iter()
            .map(|m| m.1)
            .sum::<Option<u64>>()
            .filter(|_| !measured.is_empty())
            .map_or_else(String::new, estimate_text);

        let lanes = pack_lanes(
            &segments
                .iter()
                .map(|v| (v.start, v.end))
                .collect::<Vec<_>>(),
        );
        for (v, lane) in segments.iter_mut().zip(&lanes) {
            v.lane = *lane as i32;
        }
        if let Some(d) = self.drag.as_ref().filter(|d| !d.released) {
            for v in &mut segments {
                let id = self.segments[v.index as usize].id;
                if let Some(&(_, lane)) = d.lanes.iter().find(|l| l.0 == id) {
                    v.lane = lane;
                }
            }
        }
        let lane_count = segments.iter().map(|v| v.lane + 1).max().unwrap_or(1);
        for v in &mut segments {
            v.start = v.start.clamp(-OVERHANG, 1.0 + OVERHANG);
            v.end = v.end.clamp(-OVERHANG, 1.0 + OVERHANG);
        }

        let selected = selected_id.and_then(|id| dragged.iter().position(|s| s.id == id));
        let (selection_name, selection_number) = selected
            .map(|i| display_name(&dragged[i].name, i))
            .unwrap_or_default();
        let selection_label = selected
            .map(|i| &dragged[i])
            .map(|s| {
                let start = format_time(s.start);
                match s.end {
                    Some(e) => {
                        let d = e.rescale(TIMELINE_BASE).pts - s.start.rescale(TIMELINE_BASE).pts;
                        let d = format_time(Timestamp::new(d.max(0), TIMELINE_BASE));
                        format!("{start} - {} ({d})", format_time(e))
                    }
                    None => format!("{start} - ..."),
                }
            })
            .unwrap_or_default();

        let right = left + g.width_px;
        let time_labels = ruler_labels(&zoomed, MIN_LABEL_SPACING_PX, self.fps, left, right)
            .into_iter()
            .map(|(x, t)| (in_view(x), t))
            .collect();
        let scrollable = 1.0 - 1.0 / w.zoom;

        TimelineView {
            ticks,
            clip_marks,
            segments,
            details,
            total_duration_text,
            total_size_text,
            selection_label,
            selection_name,
            selection_number,
            lanes: lane_count,
            time_labels,
            view_start: if scrollable > 0.0 {
                (w.scroll / scrollable) as f32
            } else {
                0.0
            },
            view_span: (1.0 / w.zoom) as f32,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sharpcut_engine::{ClipInfo, FrameIndex, Rgb, SegmentId};
    use sharpcut_media::Rational;

    const TB: Rational = Rational::new(1, 25);

    fn tl(secs: i64) -> Timestamp {
        Timestamp::new(secs * 1_000_000, TIMELINE_BASE)
    }

    fn geo(secs: i64, w: f64) -> TimelineGeometry {
        TimelineGeometry {
            duration: tl(secs),
            width_px: w,
        }
    }

    fn clip(id: u64, secs: i64) -> ClipInfo {
        ClipInfo {
            id: ClipId(id),
            name: format!("clip{id}"),
            duration: Timestamp::new(secs * 25, TB),
            frames: FrameIndex::new((0..secs * 25).collect(), TB),
        }
    }

    fn two_clips() -> Editor {
        Editor::with_clips(vec![clip(1, 6), clip(2, 4)])
    }

    #[test]
    fn round_trip_within_one_pixel() {
        let g = geo(10, 800.0);
        let px_us = 10_000_000 / 800;
        for ms in [0, 1, 999, 2500, 7777, 10_000] {
            let t = tl(0);
            let t = Timestamp::new(ms * 1000 + t.pts, TIMELINE_BASE);
            let back = g.time_at(g.x_of(t));
            assert!((back.pts - t.pts).abs() <= px_us, "{ms}");
        }
    }

    #[test]
    fn x_clamps_at_both_ends() {
        let g = geo(10, 800.0);
        assert_eq!(g.x_of(Timestamp::new(-5, TIMELINE_BASE)), 0.0);
        assert_eq!(g.x_of(tl(99)), 800.0);
        assert_eq!(g.time_at(-10.0).pts, 0);
        assert_eq!(g.time_at(5000.0).pts, 10_000_000);
        assert_eq!(g.x_of(tl(5)), 400.0);
    }

    #[test]
    fn ticks_thinned_and_first_kept() {
        let g = geo(10, 1000.0);
        let kfs: Vec<Timestamp> = (0..100)
            .map(|i| Timestamp::new(i * 100_000, TIMELINE_BASE))
            .collect();
        let xs = tick_positions(&kfs, &g, 20.0);
        assert_eq!(xs[0], 0.0);
        assert!(xs.len() < kfs.len());
        assert!(xs.windows(2).all(|w| w[1] - w[0] >= 20.0));
        let dense = tick_positions(&kfs, &g, 0.0);
        assert_eq!(dense.len(), kfs.len());
    }

    #[test]
    fn open_ended_segment_has_no_end_x() {
        let e = Editor::with_clips(vec![clip(1, 6)]);
        let g = geo(6, 600.0);
        let mut seg = Segment {
            id: SegmentId(1),
            clip: ClipId(1),
            start: Timestamp::new(75, TB),
            end: None,
            name: String::new(),
            color: Rgb(0, 0, 0),
        };
        let r = segment_rect(&e, &seg, &g);
        assert_eq!(r.start_x, 300.0);
        assert!(r.end_x.is_none());
        seg.end = Some(Timestamp::new(100, TB));
        assert_eq!(segment_rect(&e, &seg, &g).end_x, Some(400.0));
    }

    #[test]
    fn boundary_and_clip2_geometry() {
        let e = two_clips();
        let g = geo(10, 1000.0);
        let marks = clip_boundaries(&e, &g);
        assert_eq!(marks.len(), 2);
        assert_eq!(marks[0].x, 0.0);
        assert_eq!(marks[1].name, "clip2");
        assert_eq!(marks[1].x, g.x_of(e.clip_offset(ClipId(2))));
        assert_eq!(marks[1].x, 600.0);

        let kfs: Vec<Timestamp> = [0, 2, 4]
            .iter()
            .map(|&f| e.to_timeline(ClipId(2), Timestamp::new(f * 25, TB)))
            .collect();
        let xs = tick_positions(&kfs, &g, 1.0);
        assert!(xs.iter().all(|&x| x >= marks[1].x));
    }

    #[test]
    fn clip2_segment_starts_after_boundary() {
        let mut e = two_clips();
        e.insert_cut(e.to_timeline(ClipId(2), Timestamp::new(50, TB)))
            .unwrap();
        let g = geo(10, 1000.0);
        let b = clip_boundaries(&e, &g)[1].x;
        let rects: Vec<SegmentRect> = e
            .segments()
            .iter()
            .filter(|s| s.clip == ClipId(2))
            .map(|s| segment_rect(&e, s, &g))
            .collect();
        assert!(!rects.is_empty());
        assert!(rects.iter().all(|r| r.start_x >= b && r.clip == ClipId(2)));
    }

    #[test]
    fn degenerate_geometry_does_not_panic() {
        for g in [geo(0, 800.0), geo(10, 0.0), geo(0, 0.0)] {
            let t = tl(3);
            assert!(g.x_of(t).is_finite());
            let _ = g.time_at(12.0);
            let _ = tick_positions(&[t], &g, 5.0);
            let _ = clip_boundaries(&two_clips(), &g);
        }
    }
}

#[cfg(test)]
mod view_tests {
    use super::*;
    use sharpcut_engine::{ClipInfo, FrameIndex};
    use sharpcut_media::Rational;
    use std::time::{Duration, Instant};

    const TB: Rational = Rational::new(1, 25);

    fn us(secs: i64) -> Timestamp {
        Timestamp::new(secs * 1_000_000, TIMELINE_BASE)
    }

    fn geo(secs: i64, w: f64) -> TimelineGeometry {
        TimelineGeometry {
            duration: us(secs),
            width_px: w,
        }
    }

    fn seg(id: u64, clip: u64, start_f: i64, end_f: Option<i64>) -> Segment {
        Segment {
            id: SegmentId(id),
            clip: ClipId(clip),
            start: Timestamp::new(start_f, TB),
            end: end_f.map(|e| Timestamp::new(e, TB)),
            name: format!("s{id}"),
            color: Rgb(1, 2, 3),
        }
    }

    fn layouts(durs: &[i64]) -> Vec<ClipLayout> {
        let mut off = 0;
        durs.iter()
            .enumerate()
            .map(|(i, &d)| {
                let l = ClipLayout {
                    id: ClipId(i as u64 + 1),
                    name: format!("clip{}", i + 1),
                    offset: Timestamp::new(off, TIMELINE_BASE),
                    duration: us(d),
                };
                off += d * 1_000_000;
                l
            })
            .collect()
    }

    fn state(durs: &[i64], w: f64) -> TimelineState {
        TimelineState {
            clips: layouts(durs),
            keyframes: vec![None; durs.len()],
            width_px: w,
            ..Default::default()
        }
    }

    #[test]
    fn details_give_each_length_and_the_share_of_its_file() {
        let mut st = state(&[100, 50], 1000.0);
        st.clip_sizes = vec![(ClipId(1), 200_000_000), (ClipId(2), 1_000_000)];
        st.segments = vec![
            seg(1, 1, 250, Some(500)),
            seg(2, 1, 375, Some(750)),
            seg(3, 2, 1125, None),
        ];
        let v = st.view();
        assert_eq!(
            texts(&v),
            [
                ("00:00:10.000", "~20 MB"),
                ("00:00:15.000", "~30 MB"),
                ("00:00:05.000", "~0.1 MB"),
            ]
        );
        assert_eq!(v.total_duration_text, "00:00:30.000");
        assert_eq!(v.total_size_text, "~50 MB");
    }

    #[test]
    fn details_leave_out_sizes_that_are_unknown() {
        let mut st = state(&[100, 50], 1000.0);
        st.clip_sizes = vec![(ClipId(1), 200_000_000), (ClipId(2), 0)];
        st.segments = vec![seg(1, 1, 0, Some(250)), seg(2, 2, 0, Some(250))];
        let v = st.view();
        assert_eq!(
            texts(&v),
            [("00:00:10.000", "~20 MB"), ("00:00:10.000", "")]
        );
        assert_eq!(v.total_duration_text, "00:00:20.000");
        assert_eq!(v.total_size_text, "");
    }

    #[test]
    fn details_wait_for_the_media_before_measuring_an_open_end() {
        let st = TimelineState {
            segments: vec![seg(1, 1, 250, Some(500)), seg(2, 1, 750, None)],
            ..Default::default()
        };
        let v = st.view();
        assert_eq!(texts(&v), [("00:00:10.000", ""), ("", "")]);
        assert_eq!(v.total_duration_text, "");
        assert_eq!(v.total_size_text, "");
    }

    #[test]
    fn small_segments_are_sized_in_kilobytes() {
        let mut st = state(&[100], 1000.0);
        st.clip_sizes = vec![(ClipId(1), 4_000_000)];
        st.segments = vec![seg(1, 1, 0, Some(25))];
        assert_eq!(st.view().details[0].size_text, "~40 KB");
    }

    #[test]
    fn details_follow_a_dragged_edge() {
        let mut st = state(&[100], 1000.0);
        st.clip_sizes = vec![(ClipId(1), 100_000_000)];
        st.segments = vec![seg(1, 1, 250, Some(500))];
        assert!(st.drag_start(0, DragZone::End, 0.2));
        st.drag_to(0.5);
        let v = st.view();
        assert_eq!(texts(&v), [("00:00:40.000", "~40 MB")]);
        assert_eq!(v.total_duration_text, "00:00:40.000");
        assert_eq!(v.total_size_text, "~40 MB");
    }

    fn texts(v: &TimelineView) -> Vec<(&str, &str)> {
        v.details
            .iter()
            .map(|d| (d.duration_text.as_str(), d.size_text.as_str()))
            .collect()
    }

    fn whole_labels(g: &TimelineGeometry) -> Vec<(f64, String)> {
        ruler_labels(g, 80.0, None, 0.0, g.width_px)
    }

    #[test]
    fn ruler_step_grows_as_width_shrinks() {
        let wide = ruler_step_us(60_000_000, 1600.0, 80.0);
        let narrow = ruler_step_us(60_000_000, 200.0, 80.0);
        assert!(wide < narrow);
        assert!(wide as f64 * 1600.0 / 60e6 >= 80.0);
        assert_eq!(ruler_step_us(0, 800.0, 80.0), 3_600_000_000);
    }

    #[test]
    fn ruler_labels_for_several_durations() {
        let l = whole_labels(&geo(10, 800.0));
        assert_eq!(l[0], (0.0, "0:00".to_string()));
        assert_eq!(l[1].1, "0:01");
        assert!(l.windows(2).all(|w| w[1].0 - w[0].0 >= 80.0 - 1e-9));

        let l = whole_labels(&geo(1, 800.0));
        assert_eq!(l[1].1, "0:00.1");

        let l = whole_labels(&geo(7200, 800.0));
        assert_eq!(l[0].1, "0:00:00");
        assert!(l.iter().any(|(_, t)| t == "1:00:00"));
        assert!(l.iter().all(|(x, _)| *x <= 800.0));

        let l = whole_labels(&geo(600, 300.0));
        assert!(l.len() <= 5);
        assert!(whole_labels(&geo(0, 800.0)).is_empty());
        assert!(whole_labels(&geo(10, 0.0)).is_empty());
    }

    #[test]
    fn keyframe_ticks_shift_by_clip_offset_and_thin() {
        let mut st = state(&[6, 4], 1000.0);
        st.keyframes[0] = Some((0..6).map(us).collect());
        st.keyframes[1] = Some((0..4).map(us).collect());
        let v = st.view();
        assert_eq!(v.ticks.len(), 10);
        assert_eq!(v.ticks[6], 0.6);
        assert!(v.ticks[6..].iter().all(|&x| x >= 0.6));

        let mut dense = state(&[10], 100.0);
        dense.keyframes[0] = Some(
            (0..100)
                .map(|i| Timestamp::new(i * 100_000, TIMELINE_BASE))
                .collect(),
        );
        let v = dense.view();
        assert_eq!(v.ticks[0], 0.0);
        assert!(v.ticks.len() < 100);
        assert!(v.ticks.windows(2).all(|w| (w[1] - w[0]) * 100.0 >= 7.99));
    }

    #[test]
    fn clip_marks_only_with_several_clips() {
        assert!(state(&[6], 800.0).view().clip_marks.is_empty());
        let m = state(&[6, 4], 800.0).view().clip_marks;
        assert_eq!(
            m,
            vec![(0.0, "clip1".to_string()), (0.6, "clip2".to_string())]
        );
    }

    #[test]
    fn segment_views_open_ended_and_clip_two() {
        let mut st = state(&[6, 4], 1000.0);
        st.segments = vec![seg(1, 1, 0, Some(75)), seg(2, 2, 25, None)];
        st.selected = Some(SegmentId(2));
        let v = st.view();
        let a = &v.segments[0];
        assert_eq!(
            (a.start, a.end, a.open, a.selected),
            (0.0, 0.3, false, false)
        );
        assert_eq!(a.start_text, "00:00:00.000");
        assert_eq!(a.end_text, "00:00:03.000");
        assert_eq!(a.duration_text, "00:00:03.000");
        let b = &v.segments[1];
        assert_eq!((b.start, b.end, b.open, b.selected), (0.7, 1.0, true, true));
        assert_eq!(b.end_text, "");
        assert_eq!(b.duration_text, "");
        assert_eq!(v.selection_label, "00:00:01.000 - ...");
    }

    fn lanes_of(r: &[(f32, f32)]) -> Vec<usize> {
        pack_lanes(r)
    }

    #[test]
    fn non_overlapping_segments_share_lane_zero() {
        assert_eq!(lanes_of(&[(0.0, 0.2), (0.2, 0.4), (0.5, 0.6)]), [0, 0, 0]);
        assert_eq!(lanes_of(&[]), Vec::<usize>::new());
    }

    #[test]
    fn overlapping_segments_get_distinct_lanes() {
        assert_eq!(lanes_of(&[(0.0, 0.5), (0.2, 0.6)]), [0, 1]);
        assert_eq!(lanes_of(&[(0.0, 1.0), (0.1, 1.0), (0.2, 1.0)]), [0, 1, 2]);
    }

    #[test]
    fn chain_reuses_the_first_free_lane() {
        assert_eq!(lanes_of(&[(0.0, 0.4), (0.3, 0.7), (0.5, 0.9)]), [0, 1, 0]);
    }

    #[test]
    fn equal_starts_keep_list_order_and_unsorted_input_works() {
        assert_eq!(lanes_of(&[(0.1, 0.5), (0.1, 0.5), (0.1, 0.2)]), [0, 1, 2]);
        assert_eq!(lanes_of(&[(0.6, 0.9), (0.0, 0.5), (0.4, 0.7)]), [0, 0, 1]);
    }

    #[test]
    fn open_ended_and_zero_length_segments() {
        assert_eq!(lanes_of(&[(0.5, 1.0), (0.2, 0.5), (0.8, 1.0)]), [0, 0, 1]);
        assert_eq!(lanes_of(&[(0.3, 0.3), (0.3, 0.3), (0.3, 0.6)]), [0, 0, 0]);
        assert_eq!(lanes_of(&[(0.0, 0.5), (0.2, 0.2)]), [0, 1]);
    }

    #[test]
    fn many_segments_pack_into_the_minimum_lane_count() {
        let rects: Vec<(f32, f32)> = (0..50)
            .map(|i| (i as f32 / 100.0, (i + 5) as f32 / 100.0))
            .collect();
        let lanes = lanes_of(&rects);
        assert_eq!(*lanes.iter().max().unwrap(), 4);
        for i in 0..rects.len() {
            for j in (i + 1)..rects.len() {
                if lanes[i] == lanes[j] {
                    assert!(rects[i].1 <= rects[j].0 || rects[j].1 <= rects[i].0);
                }
            }
        }
    }

    #[test]
    fn unnamed_means_blank_or_whitespace() {
        assert!(is_unnamed(""));
        assert!(is_unnamed("  \t "));
        assert!(!is_unnamed("Intro"));
        assert_eq!(display_name("", 0), (String::new(), 1));
        assert_eq!(display_name("   ", 4), (String::new(), 5));
        assert_eq!(display_name(" Intro ", 2), (" Intro ".to_string(), 3));
    }

    #[test]
    fn fallback_numbers_follow_list_order_and_stored_names_stay() {
        let mut st = state(&[10], 1000.0);
        st.segments = vec![
            seg(1, 1, 0, Some(25)),
            seg(2, 1, 50, Some(75)),
            seg(3, 1, 100, Some(125)),
        ];
        for s in &mut st.segments {
            s.name = String::new();
        }
        st.selected = Some(SegmentId(3));
        let v = st.view();
        assert_eq!(
            v.segments.iter().map(|s| s.number).collect::<Vec<_>>(),
            [1, 2, 3]
        );
        assert_eq!((v.selection_name.as_str(), v.selection_number), ("", 3));
        st.segments.remove(0);
        let v = st.view();
        assert_eq!(
            v.segments
                .iter()
                .map(|s| (s.number, s.index))
                .collect::<Vec<_>>(),
            [(1, 0), (2, 1)]
        );
        assert_eq!(v.selection_number, 2);
        st.segments.swap(0, 1);
        assert_eq!(st.view().segments[0].number, 1);
        assert_eq!(st.segments[0].name, "");
    }

    #[test]
    fn view_packs_overlapping_segments_into_lanes() {
        let mut st = state(&[60], 1000.0);
        st.segments = vec![seg(1, 1, 50, None), seg(2, 1, 115, None)];
        let v = st.view();
        assert_eq!(v.lanes, 2);
        assert_eq!((v.segments[0].lane, v.segments[1].lane), (0, 1));
        st.segments = vec![seg(1, 1, 0, Some(25)), seg(2, 1, 25, Some(50))];
        assert_eq!(st.view().lanes, 1);
    }

    #[test]
    fn selection_label_closed_and_none() {
        let mut st = state(&[6], 800.0);
        st.segments = vec![seg(1, 1, 25, Some(100))];
        assert_eq!(st.view().selection_label, "");
        st.selected = Some(SegmentId(1));
        assert_eq!(
            st.view().selection_label,
            "00:00:01.000 - 00:00:04.000 (00:00:03.000)"
        );
    }

    #[test]
    fn layout_offsets_match_the_editor() {
        let clip = |id: u64, secs: i64| ClipInfo {
            id: ClipId(id),
            name: String::new(),
            duration: Timestamp::new(secs * 25, TB),
            frames: FrameIndex::new((0..secs * 25).collect(), TB),
        };
        let e = Editor::with_clips(vec![clip(1, 6), clip(2, 4)]);
        let l = layouts(&[6, 4]);
        for c in &l {
            assert_eq!(c.offset.pts, e.clip_offset(c.id).pts);
            assert_eq!(
                c.to_timeline(Timestamp::new(50, TB)).pts,
                e.to_timeline(c.id, Timestamp::new(50, TB)).pts
            );
        }
    }

    #[test]
    fn fraction_time_conversion_selects_the_segment_under_the_click() {
        let clip = |id: u64, secs: i64| ClipInfo {
            id: ClipId(id),
            name: String::new(),
            duration: Timestamp::new(secs * 25, TB),
            frames: FrameIndex::new((0..secs * 25).collect(), TB),
        };
        let mut e = Editor::with_clips(Vec::new());
        e.add_clip(clip(1, 6));
        e.add_clip(clip(2, 4));
        let mut st = state(&[6, 4], 1000.0);
        st.segments = e.segments().to_vec();
        let first = st.segments[0].id;
        let second = st.segments[1].id;
        assert_eq!(e.select_at(st.time_at_fraction(0.3)), Some(first));
        assert_eq!(e.select_at(st.time_at_fraction(0.8)), Some(second));
        assert_eq!(st.time_at_fraction(-1.0).pts, 0);
        assert_eq!(st.time_at_fraction(2.0).pts, 10_000_000);
        assert_eq!(st.fraction_of(us(5)), 0.5);
    }

    #[test]
    fn throttle_sends_one_per_interval_and_keeps_the_latest() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut th = Throttle::new(ms(16));
        assert_eq!(th.offer(t0, 0.1), Some(0.1));
        assert_eq!(th.offer(t0 + ms(5), 0.2), None);
        assert_eq!(th.offer(t0 + ms(9), 0.3), None);
        assert!(th.has_pending());
        assert_eq!(th.remaining(t0 + ms(9)), ms(7));
        assert_eq!(th.take_pending(t0 + ms(16)), Some(0.3));
        assert!(!th.has_pending());
        assert_eq!(th.offer(t0 + ms(20), 0.4), None);
        assert_eq!(th.offer(t0 + ms(40), 0.5), Some(0.5));
        assert!(!th.has_pending());
        th.reset();
        assert_eq!(th.offer(t0 + ms(41), 0.6), Some(0.6));
    }

    /// 100 s at 25 fps, 800 px: one frame is 8 px at zoom 25.
    fn zoomable() -> TimelineState {
        let mut st = state(&[100], 800.0);
        st.fps = Some(25.0);
        st
    }

    #[test]
    fn max_zoom_makes_a_frame_a_few_pixels() {
        let st = zoomable();
        assert_eq!(st.max_zoom(), 25.0);
        assert_eq!(state(&[1], 800.0).max_zoom(), 1.0);
        assert_eq!(TimelineState::default().max_zoom(), 1.0);
    }

    #[test]
    fn zoom_keeps_the_time_under_the_pointer() {
        let mut st = zoomable();
        let before = st.time_at_fraction(0.3);
        st.zoom_at(0.3, 4.0);
        assert_eq!(st.window().zoom, 4.0);
        assert!((st.time_at_fraction(0.3).pts - before.pts).abs() <= 10);
        st.zoom_at(0.0, 1000.0);
        assert_eq!(st.window().zoom, 25.0);
        st.zoom_at(0.5, 0.0001);
        assert_eq!(st.window(), Window::default());
    }

    #[test]
    fn view_and_time_round_trip_when_zoomed() {
        let mut st = zoomable();
        st.requested = Window {
            zoom: 10.0,
            scroll: 0.42,
        };
        assert_eq!(st.time_at_fraction(0.0).pts, 42_000_000);
        assert_eq!(st.time_at_fraction(1.0).pts, 52_000_000);
        assert_eq!(st.time_at_fraction(2.0).pts, 52_000_000);
        for s in [42, 45, 52] {
            let back = st.time_at_fraction(st.fraction_of(us(s)));
            assert!((back.pts - us(s).pts).abs() <= 10, "{s}");
        }
        assert!(st.fraction_of(us(10)) < 0.0);
        assert!(st.fraction_of(us(90)) > 1.0);
    }

    #[test]
    fn pan_stays_inside_the_timeline() {
        let mut st = zoomable();
        st.requested.zoom = 4.0;
        st.pan(-1.0);
        assert_eq!(st.window().scroll, 0.0);
        st.pan(1.0);
        assert_eq!(st.window().scroll, 0.25);
        st.pan(100.0);
        assert_eq!(st.window().scroll, 0.75);
        st.pan_to(0.5);
        assert_eq!(st.window().scroll, 0.375);
        let v = st.view();
        assert_eq!((v.view_start, v.view_span), (0.5, 0.25));
        st.fit();
        assert_eq!(st.view().view_span, 1.0);
    }

    #[test]
    fn a_restored_window_survives_until_the_media_is_known() {
        let mut st = TimelineState {
            requested: Window {
                zoom: 4.0,
                scroll: 0.5,
            },
            ..Default::default()
        };
        assert_eq!(st.window(), Window::default());
        st.view();
        st.zoom_at(0.5, 2.0);
        st.clips = layouts(&[100]);
        st.width_px = 800.0;
        assert_eq!(st.window().scroll, 0.5);
    }

    #[test]
    fn zoomed_view_holds_only_what_is_visible() {
        let mut st = zoomable();
        st.keyframes[0] = Some((0..100).map(us).collect());
        st.segments = vec![seg(1, 1, 1000, Some(1500))];
        st.requested = Window {
            zoom: 10.0,
            scroll: 0.4,
        };
        let v = st.view();
        assert_eq!((v.segments[0].start, v.segments[0].end), (0.0, 1.01));
        assert_eq!(v.ticks.len(), 11);
        assert_eq!(v.ticks[1], 0.1);
        assert!(v.time_labels.len() < 20);
        assert!(
            v.time_labels
                .iter()
                .any(|(x, t)| x.abs() < 1e-6 && t == "0:40")
        );
    }

    #[test]
    fn blocks_are_cut_to_the_window() {
        let mut st = zoomable();
        st.segments = vec![
            seg(1, 1, 0, None),
            seg(2, 1, 0, Some(25)),
            seg(3, 1, 2400, None),
        ];
        st.requested = Window {
            zoom: 25.0,
            scroll: 0.4,
        };
        let v = st.view();
        let ends: Vec<_> = v.segments.iter().map(|s| (s.start, s.end)).collect();
        assert_eq!(ends, [(-0.01, 1.01), (-0.01, -0.01), (1.01, 1.01)]);
        assert_eq!(v.lanes, 2);
    }

    #[test]
    fn pausing_after_panning_away_keeps_the_view() {
        let mut st = zoomable();
        st.requested.zoom = 10.0;
        st.follow(us(5), true);
        st.pan(3.0);
        assert!(!st.follow(Timestamp::new(5_040_000, TIMELINE_BASE), false));
        assert_eq!(st.window().scroll, 0.3);
        // A later step or seek while paused still follows.
        assert!(st.follow(Timestamp::new(5_080_000, TIMELINE_BASE), false));
    }

    #[test]
    fn pausing_at_the_edge_still_pages() {
        let mut st = zoomable();
        st.requested.zoom = 10.0;
        st.follow(Timestamp::new(9_990_000, TIMELINE_BASE), true);
        assert!(st.follow(Timestamp::new(10_200_000, TIMELINE_BASE), false));
    }

    #[test]
    fn changing_the_clips_keeps_the_visible_time() {
        let mut st = zoomable();
        st.requested = Window {
            zoom: 10.0,
            scroll: 0.4,
        };
        assert!(st.set_clips(layouts(&[100, 100])));
        assert_eq!(
            (st.time_at_fraction(0.0).pts, st.time_at_fraction(1.0).pts),
            (40_000_000, 50_000_000)
        );
        assert!(st.set_clips(layouts(&[100])));
        assert_eq!(st.time_at_fraction(0.0).pts, 40_000_000);
        st.requested = Window::default();
        assert!(!st.set_clips(layouts(&[100, 100])));
        assert_eq!(st.window(), Window::default());
    }

    #[test]
    fn the_clip_under_the_left_edge_keeps_its_mark() {
        let mut st = state(&[60, 60, 60], 800.0);
        st.requested = Window {
            zoom: 6.0,
            scroll: 0.5,
        };
        let marks = st.view().clip_marks;
        assert_eq!(marks, vec![(-0.01, "clip2".to_string())]);
        // Too close to the next boundary for both names.
        st.requested.scroll = 0.65;
        let names: Vec<String> = st.view().clip_marks.into_iter().map(|m| m.1).collect();
        assert_eq!(names, ["clip3"]);
    }

    #[test]
    fn ruler_counts_frames_when_zoomed_far_in() {
        let mut st = zoomable();
        st.requested = Window {
            zoom: 25.0,
            scroll: 0.4,
        };
        let text: Vec<String> = st.view().time_labels.into_iter().map(|l| l.1).collect();
        assert!(text.contains(&"0:40".to_string()), "{text:?}");
        assert!(text.contains(&"0:40+10f".to_string()), "{text:?}");
        assert!(text.contains(&"0:41".to_string()), "{text:?}");
        assert!(!text.contains(&"0:40+20f".to_string()), "{text:?}");
    }

    #[test]
    fn ruler_counts_minutes_when_long() {
        let l = whole_labels(&geo(3000, 800.0));
        assert_eq!(l[1].1, "5:00");
    }

    #[test]
    fn playback_pages_the_window() {
        let mut st = zoomable();
        st.requested.zoom = 10.0;
        assert!(!st.follow(us(5), true));
        assert!(!st.follow(us(9), true));
        st.position = Timestamp::new(9_900_000, TIMELINE_BASE);
        assert!(st.follow(Timestamp::new(10_200_000, TIMELINE_BASE), true));
        assert!((st.window().scroll - 0.097).abs() < 1e-9);
    }

    #[test]
    fn following_waits_while_dragging_or_panned_away() {
        let mut st = zoomable();
        st.requested.zoom = 10.0;
        st.follow(us(5), true);
        st.dragging = true;
        assert!(!st.follow(us(50), true));
        st.dragging = false;
        st.follow(us(5), true);
        st.pan(3.0);
        assert!(!st.follow(Timestamp::new(5_100_000, TIMELINE_BASE), true));
        assert_eq!(st.window().scroll, 0.3);
        // A seek still brings the view along.
        assert!(st.follow(us(70), true));
    }

    #[test]
    fn a_paused_step_or_pressing_play_reveals_the_playhead() {
        let mut st = zoomable();
        st.requested.zoom = 10.0;
        assert!(st.follow(us(50), false));
        st.pan(2.0);
        assert!(!st.follow(us(50), false));
        assert!(st.follow(us(50), true));
        assert!(st.fraction_of(us(50)) > 0.0);
    }

    #[test]
    fn keys_zoom_around_the_playhead() {
        let mut st = zoomable();
        st.position = us(30);
        st.zoom_step(2.0);
        assert!((st.fraction_of(us(30)) - 0.3).abs() < 1e-6);
    }

    fn ms(v: i64) -> i64 {
        v * 1000
    }

    #[test]
    fn dragging_an_edge_stays_in_the_clip_and_a_frame_apart() {
        let d = |zone, delta, end: Option<i64>| {
            drag_bounds((ms(2000), end), ms(10_000), ms(40), zone, delta)
        };
        let end = Some(ms(5000));
        assert_eq!(d(DragZone::Start, ms(1000), end), (ms(3000), end));
        assert_eq!(d(DragZone::Start, ms(9000), end), (ms(4960), end));
        assert_eq!(d(DragZone::Start, -ms(9000), end), (0, end));
        assert_eq!(
            d(DragZone::End, ms(9000), end),
            (ms(2000), Some(ms(10_000)))
        );
        assert_eq!(d(DragZone::End, -ms(9000), end), (ms(2000), Some(ms(2040))));
    }

    #[test]
    fn dragging_the_body_keeps_the_length() {
        let d = |delta| {
            drag_bounds(
                (ms(2000), Some(ms(5000))),
                ms(10_000),
                ms(40),
                DragZone::Body,
                delta,
            )
        };
        assert_eq!(d(ms(1000)), (ms(3000), Some(ms(6000))));
        assert_eq!(d(ms(99_000)), (ms(7000), Some(ms(10_000))));
        assert_eq!(d(-ms(99_000)), (0, Some(ms(3000))));
    }

    #[test]
    fn an_open_segment_stays_open_unless_its_end_is_dragged() {
        let d = |zone, delta| drag_bounds((ms(2000), None), ms(10_000), ms(40), zone, delta);
        assert_eq!(d(DragZone::Body, ms(99_000)), (ms(9960), None));
        assert_eq!(d(DragZone::Start, -ms(500)), (ms(1500), None));
        assert_eq!(d(DragZone::End, -ms(1000)), (ms(2000), Some(ms(9000))));
    }

    #[test]
    fn wheel_deltas_add_up_to_notches() {
        let t = std::time::Instant::now();
        let mut w = Wheel::default();
        let sum: i32 = (0..10).map(|_| w.notches(13.0, false, t)).sum();
        assert_eq!(sum, 2);
        // A turn around or a pause starts over.
        assert_eq!(w.notches(-50.0, false, t), 0);
        assert_eq!(w.notches(-10.0, false, t), -1);
        assert_eq!(w.notches(50.0, false, t), 0);
        assert_eq!(w.notches(50.0, false, t + WHEEL_IDLE), 0);
        assert_eq!(w.notches(6.0, true, t), 1);
        assert_eq!(w.notches(-180.0, true, t), -3);
    }

    #[test]
    fn a_notch_up_goes_forward_and_stops_at_the_ends() {
        assert_eq!(
            wheel_target(ms(5000), 2, ms(1000), ms(10_000), false),
            ms(7000)
        );
        assert_eq!(
            wheel_target(ms(5000), 9, ms(1000), ms(10_000), false),
            ms(10_000)
        );
        assert_eq!(wheel_target(ms(500), -1, ms(1000), ms(10_000), false), 0);
    }

    #[test]
    fn reversing_the_wheel_flips_the_direction() {
        assert_eq!(
            wheel_target(ms(5000), 2, ms(1000), ms(10_000), true),
            ms(3000)
        );
    }

    #[test]
    fn a_dragged_segment_keeps_its_row_and_shows_its_new_times() {
        let mut st = state(&[10], 1000.0);
        st.segments = vec![seg(1, 1, 0, Some(100)), seg(2, 1, 150, Some(200))];
        st.segments[0].end = Some(us(2));
        st.segments[1].start = us(5);
        st.segments[1].end = Some(us(7));
        assert!(st.drag_start(1, DragZone::Body, 0.6));
        let shown = st.drag_to(0.2).unwrap();
        assert_eq!(shown, us(1).rescale(TIMELINE_BASE));
        let view = st.view();
        assert_eq!((view.segments[1].start, view.segments[1].end), (0.1, 0.3));
        assert_eq!((view.segments[1].lane, view.lanes), (0, 1));
        assert!(view.segments[1].selected);
        assert_eq!(
            st.segments[1].start,
            us(5),
            "nothing is stored before release"
        );
        st.drag_to(0.6);
        assert!(!st.drag.as_ref().unwrap().changed());
    }
}
