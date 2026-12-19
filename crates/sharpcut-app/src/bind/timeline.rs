use sharpcut_media::{Timestamp, remote};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use sharpcut_engine::player::Event;
use sharpcut_engine::project::ViewState;
use sharpcut_engine::session::{SessionEvent, UiCommand};
use sharpcut_engine::{ClipId, TIMELINE_BASE};
use slint::winit_030::winit;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use super::state;
use crate::app::AppHandle;
use crate::timeline_model::{
    ClipLayout, DragZone, Throttle, TimelineState, TimelineView, Wheel, Window, wheel_target,
};
use crate::{ClipMarkRow, MainWindow, SegmentDetail, SegmentRect, TimeLabel};

const SCRUB_INTERVAL: Duration = Duration::from_millis(16);
/// A playhead held this still during playback lets it run on from there.
const HOLD_SETTLE: Duration = Duration::from_millis(120);
const ZOOM_KEY_FACTOR: f64 = 1.5;
/// A wheel burst ends this long after its last step.
const WHEEL_SETTLE: Duration = Duration::from_millis(200);

thread_local! {
    // UI thread only, like every Slint handle.
    static STATE: RefCell<TimelineState> = RefCell::new(TimelineState::default());
    // For the view the playhead moves on its own.
    static APP: RefCell<Option<AppHandle>> = const { RefCell::new(None) };
    static CLIP_NAMES: RefCell<Vec<(ClipId, String)>> = const { RefCell::new(Vec::new()) };
    static WHEEL: RefCell<WheelState> = RefCell::new(WheelState::default());
    static LIVE: RefCell<Option<LiveDrag>> = const { RefCell::new(None) };
}

struct WheelState {
    wheel: Wheel,
    /// The last event came from a wheel with clicks rather than a trackpad.
    detents: bool,
    step_us: i64,
    reverse: bool,
    /// Where the running burst is heading; the clock lags behind it.
    target: Option<i64>,
    settle: Rc<slint::Timer>,
}

impl Default for WheelState {
    fn default() -> Self {
        WheelState {
            wheel: Wheel::default(),
            detents: false,
            step_us: 1_000_000,
            reverse: false,
            target: None,
            settle: Rc::default(),
        }
    }
}

/// Only macOS reports line deltas for click wheels alone; its slow clicks are a fraction of a line.
pub(super) fn winit_wheel(event: &winit::event::WindowEvent) {
    if let winit::event::WindowEvent::MouseWheel { delta, .. } = event {
        let lines = matches!(delta, winit::event::MouseScrollDelta::LineDelta(..));
        WHEEL.with(|w| w.borrow_mut().detents = cfg!(target_os = "macos") && lines);
    }
}

/// Ends a wheel burst without its final seek.
fn drop_wheel() {
    WHEEL.with(|w| {
        let mut w = w.borrow_mut();
        w.target = None;
        w.settle.stop();
    });
}

/// The playhead held by the pointer while playing.
struct Held {
    target: Timestamp,
    /// Playback already runs on from `target`.
    resumed: bool,
}

/// Dragging the playhead during playback: moving it seeks, holding it still plays on.
#[derive(Clone)]
struct LiveDrag {
    scrubber: Scrubber,
    held: Rc<RefCell<Option<Held>>>,
    settle: Rc<slint::Timer>,
    /// Where the pointer was when a pause took the playhead from it.
    snapped: Rc<Cell<Option<Timestamp>>>,
}

impl LiveDrag {
    fn active(&self) -> bool {
        self.held.borrow().is_some()
    }

    fn offer(&self, target: Timestamp) {
        if self
            .held
            .borrow()
            .as_ref()
            .is_some_and(|h| h.target == target)
        {
            return;
        }
        *self.held.borrow_mut() = Some(Held {
            target,
            resumed: false,
        });
        self.scrubber.offer(target);
        let this = self.clone();
        self.settle
            .start(slint::TimerMode::SingleShot, HOLD_SETTLE, move || {
                this.resume()
            });
    }

    fn resume(&self) {
        let target = self
            .held
            .borrow_mut()
            .as_mut()
            .and_then(|h| (!std::mem::replace(&mut h.resumed, true)).then_some(h.target));
        if let Some(target) = target {
            self.scrubber.finish(target);
        }
    }

    fn snap(&self) {
        let target = self.held.borrow().as_ref().map(|h| h.target);
        if target.is_some() {
            self.release();
            self.snapped.set(target);
        }
    }

    /// No seek here once playback has moved on: the playhead stays where it is.
    fn release(&self) {
        self.settle.stop();
        self.resume();
        *self.held.borrow_mut() = None;
    }
}

/// Seeks while something is being dragged: at most one per interval, the latest wins.
#[derive(Clone)]
struct Scrubber {
    app: AppHandle,
    throttle: Rc<RefCell<Throttle<Timestamp>>>,
    flush: Rc<slint::Timer>,
}

impl Scrubber {
    fn offer(&self, target: Timestamp) {
        super::previews::activity();
        let now = Instant::now();
        let send = self.throttle.borrow_mut().offer(now, target);
        if let Some(target) = send {
            self.flush.stop();
            self.app.send(UiCommand::Seek {
                target,
                scrub: true,
            });
        } else if !self.flush.running() {
            let (app, th) = (self.app.clone(), self.throttle.clone());
            let wait = th.borrow().remaining(now);
            self.flush
                .start(slint::TimerMode::SingleShot, wait, move || {
                    if let Some(target) = th.borrow_mut().take_pending(Instant::now()) {
                        app.send(UiCommand::Seek {
                            target,
                            scrub: true,
                        });
                    }
                });
        }
    }

    fn finish(&self, target: Timestamp) {
        self.flush.stop();
        self.throttle.borrow_mut().reset();
        self.app.send(UiCommand::Seek {
            target,
            scrub: false,
        });
    }
}

fn floats(v: &[f32]) -> ModelRc<f32> {
    ModelRc::new(VecModel::from(v.to_vec()))
}

/// What the timeline shows, for drawing the previews under it.
pub(super) struct Shown {
    /// Clips as (timeline offset, duration) in microseconds.
    pub clips: Vec<(i64, i64)>,
    /// Visible start and length in microseconds.
    pub start_us: f64,
    pub span_us: f64,
    pub width_px: f64,
    pub playhead_us: i64,
}

pub(super) fn shown() -> Shown {
    STATE.with(|st| {
        let st = st.borrow();
        let us = |t: Timestamp| t.rescale(TIMELINE_BASE).pts;
        let total = us(st.total()) as f64;
        let w = st.window();
        Shown {
            clips: st
                .clips
                .iter()
                .map(|c| (us(c.offset), us(c.duration)))
                .collect(),
            start_us: w.scroll * total,
            span_us: total / w.zoom,
            width_px: st.geometry().width_px,
            playhead_us: us(st.position),
        }
    })
}

fn publish(win: &MainWindow) {
    let (view, position): (TimelineView, f32) = STATE.with(|st| {
        let st = st.borrow();
        (st.view(), st.fraction_of(st.position))
    });
    let s = state(win);
    s.set_position_fraction(position);
    s.set_timeline_view_start(view.view_start);
    s.set_timeline_view_span(view.view_span);
    s.set_timeline_ticks(floats(&view.ticks));
    s.set_clip_marks(ModelRc::new(VecModel::from(
        view.clip_marks
            .into_iter()
            .map(|(x, name)| ClipMarkRow {
                x,
                name: name.into(),
            })
            .collect::<Vec<_>>(),
    )));
    set_segments(
        win,
        TimelineView {
            segments: view.segments,
            details: view.details,
            total_duration_text: view.total_duration_text,
            total_size_text: view.total_size_text,
            selection_label: view.selection_label,
            selection_name: view.selection_name,
            selection_number: view.selection_number,
            lanes: view.lanes,
            ..TimelineView::default()
        },
    );
    s.set_timeline_time_labels(ModelRc::new(VecModel::from(
        view.time_labels
            .into_iter()
            .map(|(x, text)| TimeLabel {
                x,
                text: text.into(),
            })
            .collect::<Vec<_>>(),
    )));
    super::previews::view_changed(win);
    super::detect::view_changed(win);
}

fn set_segments(win: &MainWindow, view: TimelineView) {
    let s = state(win);
    let rows: Vec<SegmentRect> = view
        .segments
        .into_iter()
        .map(|v| SegmentRect {
            start: v.start,
            end: v.end,
            open: v.open,
            name: v.name.into(),
            number: v.number,
            index: v.index,
            lane: v.lane,
            color: slint::Color::from_rgb_u8(v.color.0, v.color.1, v.color.2),
            start_text: v.start_text.into(),
            end_text: v.end_text.into(),
            duration_text: v.duration_text.into(),
            selected: v.selected,
        })
        .collect();
    // In place where possible: a new model would rebuild the blocks and drop a drag.
    let old = s.get_segment_rects();
    match old.as_any().downcast_ref::<VecModel<SegmentRect>>() {
        Some(model) if model.row_count() == rows.len() => {
            for (i, row) in rows.into_iter().enumerate() {
                model.set_row_data(i, row);
            }
        }
        _ => s.set_segment_rects(ModelRc::new(VecModel::from(rows))),
    }
    let details: Vec<SegmentDetail> = view
        .details
        .into_iter()
        .map(|d| SegmentDetail {
            duration_text: d.duration_text.into(),
            size_text: d.size_text.into(),
        })
        .collect();
    s.set_segment_details(ModelRc::new(VecModel::from(details)));
    s.set_segments_total_duration(view.total_duration_text.into());
    s.set_segments_total_size(view.total_size_text.into());
    s.set_selection_label(SharedString::from(view.selection_label));
    s.set_selection_name(SharedString::from(view.selection_name));
    s.set_selection_number(view.selection_number);
    s.set_timeline_lanes(view.lanes);
}

/// Applies a user's zoom or scroll and hands the result to the project.
fn change_window(
    win: &slint::Weak<MainWindow>,
    app: &AppHandle,
    change: impl Fn(&mut TimelineState),
) {
    let changed = STATE.with(|st| {
        let mut st = st.borrow_mut();
        let before = st.requested;
        change(&mut st);
        (st.requested != before).then_some(st.requested)
    });
    if let Some(w) = changed {
        store_window(app, w);
        if let Some(win) = win.upgrade() {
            publish(&win);
        }
    }
}

fn store_window(app: &AppHandle, w: Window) {
    app.send(UiCommand::SetView(ViewState {
        zoom: w.zoom,
        scroll: w.scroll,
    }));
}

fn set_dragging(dragging: bool) {
    STATE.with(|st| st.borrow_mut().dragging = dragging);
}

/// A pause takes the playhead back from the pointer.
pub(super) fn playback_stopped(win: &MainWindow) {
    let Some(live) = LIVE.with(|l| l.borrow().clone()) else {
        return;
    };
    if live.active() {
        state(win).set_held_fraction(-1.0);
        live.snap();
    }
}

fn fraction_time(fraction: f32) -> Timestamp {
    STATE.with(|st| st.borrow().time_at_fraction(fraction))
}

/// `timeline-resized` passes the Timeline component width in logical px, which is also
/// the unit of the tick and label spacing limits.
pub fn bind_timeline(win: &MainWindow, app: &AppHandle) {
    let s = state(win);
    APP.with(|a| *a.borrow_mut() = Some(app.clone()));

    let scrubber = Scrubber {
        app: app.clone(),
        throttle: Rc::new(RefCell::new(Throttle::new(SCRUB_INTERVAL))),
        flush: Rc::default(),
    };

    let live = LiveDrag {
        scrubber: scrubber.clone(),
        held: Rc::default(),
        settle: Rc::default(),
        snapped: Rc::default(),
    };
    LIVE.with(|l| *l.borrow_mut() = Some(live.clone()));

    let (weak, sc, drag) = (win.as_weak(), scrubber.clone(), live.clone());
    s.on_scrub(move |fraction| {
        let Some(win) = weak.upgrade() else { return };
        // Until the pointer moves again, the pause keeps the playhead.
        if drag.snapped.get() == Some(fraction_time(fraction)) {
            return;
        }
        drag.snapped.set(None);
        drop_wheel();
        set_dragging(true);
        // Decided on the press: the drag's own preview seeks do not change it.
        if drag.active() || state(&win).get_playing() {
            state(&win).set_held_fraction(fraction.clamp(0.0, 1.0));
            drag.offer(fraction_time(fraction));
        } else {
            sc.offer(fraction_time(fraction));
        }
    });

    let (weak, sc) = (win.as_weak(), scrubber.clone());
    s.on_scrub_end(move |fraction| {
        set_dragging(false);
        if live.snapped.take().is_some() {
            return;
        }
        if live.active() {
            if let Some(win) = weak.upgrade() {
                state(&win).set_held_fraction(-1.0);
            }
            live.release();
        } else {
            sc.finish(fraction_time(fraction));
        }
    });

    bind_wheel(win, &scrubber);
    bind_segment_drag(win, app, &scrubber);

    let a = app.clone();
    s.on_select_at(move |fraction| a.send(UiCommand::SelectAt(fraction_time(fraction))));

    let (weak, a) = (win.as_weak(), app.clone());
    s.on_timeline_zoom_at(move |anchor, factor| {
        change_window(&weak, &a, |st| st.zoom_at(anchor.into(), factor.into()));
    });
    let (weak, a) = (win.as_weak(), app.clone());
    s.on_timeline_zoom_in(move || {
        change_window(&weak, &a, |st| st.zoom_step(ZOOM_KEY_FACTOR));
    });
    let (weak, a) = (win.as_weak(), app.clone());
    s.on_timeline_zoom_out(move || {
        change_window(&weak, &a, |st| st.zoom_step(1.0 / ZOOM_KEY_FACTOR));
    });
    let (weak, a) = (win.as_weak(), app.clone());
    s.on_timeline_zoom_fit(move || change_window(&weak, &a, TimelineState::fit));
    let (weak, a) = (win.as_weak(), app.clone());
    s.on_timeline_pan(move |delta| change_window(&weak, &a, |st| st.pan(delta.into())));
    let (weak, a) = (win.as_weak(), app.clone());
    s.on_timeline_pan_to(move |progress| {
        change_window(&weak, &a, |st| st.pan_to(progress.into()));
    });
    s.on_timeline_drag(set_dragging);

    let weak = win.as_weak();
    s.on_timeline_resized(move |width| {
        STATE.with(|st| st.borrow_mut().width_px = f64::from(width));
        if let Some(win) = weak.upgrade() {
            publish(&win);
        }
    });
}

fn bind_wheel(win: &MainWindow, scrubber: &Scrubber) {
    let (weak, sc) = (win.as_weak(), scrubber.clone());
    state(win).on_wheel_seek(move |delta, fine| {
        let Some(win) = weak.upgrade() else { return };
        let s = state(&win);
        if !s.get_media_open() || s.get_modal_open() || s.get_segment_dragging() {
            return;
        }
        let (total, position) = STATE.with(|st| {
            let st = st.borrow();
            let us = |t: Timestamp| t.rescale(TIMELINE_BASE).pts;
            (us(st.total()), us(st.position))
        });
        let at = |us: i64| Timestamp::new(us, TIMELINE_BASE);
        let step = WHEEL.with(|w| {
            let mut w = w.borrow_mut();
            let detents = w.detents;
            let notches = w.wheel.notches(delta, detents, Instant::now());
            if notches == 0 || total <= 0 {
                return None;
            }
            let step = if fine { w.step_us / 5 } else { w.step_us };
            let target = wheel_target(
                w.target.unwrap_or(position),
                notches,
                step,
                total,
                w.reverse,
            );
            w.target = Some(target);
            Some((target, w.settle.clone()))
        });
        let Some((target, settle)) = step else { return };
        sc.offer(at(target));
        let sc = sc.clone();
        settle.start(slint::TimerMode::SingleShot, WHEEL_SETTLE, move || {
            if let Some(target) = WHEEL.with(|w| w.borrow_mut().target.take()) {
                sc.finish(at(target));
            }
        });
    });
}

fn publish_segments(win: &MainWindow) {
    let view = STATE.with(|st| st.borrow().view());
    set_segments(win, view);
}

fn bind_segment_drag(win: &MainWindow, app: &AppHandle, scrubber: &Scrubber) {
    let s = state(win);
    let weak = win.as_weak();
    s.on_segment_drag_start(move |index, zone, fraction| {
        let Some(win) = weak.upgrade() else { return };
        let zone = match zone {
            0 => DragZone::Start,
            1 => DragZone::End,
            _ => DragZone::Body,
        };
        drop_wheel();
        let started = STATE.with(|st| {
            let mut st = st.borrow_mut();
            let started = st.drag_start(index.max(0) as usize, zone, fraction);
            st.dragging |= started;
            started
        });
        state(&win).set_segment_dragging(started);
    });

    let (weak, sc) = (win.as_weak(), scrubber.clone());
    s.on_segment_drag_move(move |fraction| {
        let Some(win) = weak.upgrade() else { return };
        let Some(edge) = STATE.with(|st| st.borrow_mut().drag_to(fraction)) else {
            return;
        };
        publish_segments(&win);
        sc.offer(edge);
    });

    let (weak, a, sc) = (win.as_weak(), app.clone(), scrubber.clone());
    s.on_segment_drag_end(move || {
        let Some(win) = weak.upgrade() else { return };
        state(&win).set_segment_dragging(false);
        let done = STATE.with(|st| {
            let mut st = st.borrow_mut();
            let st = &mut *st;
            let drag = st.drag.as_mut().filter(|d| !d.released)?;
            st.dragging = false;
            drag.released = true;
            let (id, (start, end), changed) = (drag.id, drag.current, drag.changed());
            let clip = st.segments.iter().find(|s| s.id == id)?.clip;
            let edge = match (drag.zone, end) {
                (DragZone::End, Some(end)) => end,
                _ => start,
            };
            let edge = st.clips.iter().find(|c| c.id == clip)?.to_timeline(edge);
            if !changed {
                st.drag = None;
            }
            Some((id, start, end, edge, changed))
        });
        let Some((id, start, end, edge, changed)) = done else {
            return;
        };
        // Before the seek, so that the cut under the new playhead is this one.
        if changed {
            a.send(UiCommand::SetBounds { id, start, end });
        } else {
            a.send(UiCommand::SelectSegment(id));
        }
        sc.finish(edge);
        publish_segments(&win);
    });

    let (weak, sc) = (win.as_weak(), scrubber.clone());
    s.on_segment_drag_cancel(move || {
        let Some(win) = weak.upgrade() else { return };
        state(&win).set_segment_dragging(false);
        let restore = STATE.with(|st| {
            let mut st = st.borrow_mut();
            st.drag.take_if(|d| !d.released).map(|d| {
                st.dragging = false;
                d.restore
            })
        });
        if let Some(restore) = restore {
            sc.finish(restore);
            publish_segments(&win);
        }
    });
}

fn rebuild_layout(spans: &[sharpcut_engine::player::ClipSpan]) -> Vec<ClipLayout> {
    CLIP_NAMES.with(|names| {
        let names = names.borrow();
        spans
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let (id, name) = names
                    .get(i)
                    .cloned()
                    .unwrap_or((ClipId(i as u64), String::new()));
                ClipLayout {
                    id,
                    name,
                    offset: c.offset,
                    duration: c.duration,
                }
            })
            .collect()
    })
}

/// The highest of the clips' rates, so every clip can be zoomed to its frames.
fn frame_rate(spans: &[sharpcut_engine::player::ClipSpan]) -> Option<f64> {
    spans
        .iter()
        .filter_map(|s| s.info.video.as_ref())
        .filter(|v| v.avg_frame_rate.num > 0 && v.avg_frame_rate.den > 0)
        .map(|v| f64::from(v.avg_frame_rate.num) / f64::from(v.avg_frame_rate.den))
        .reduce(f64::max)
}

pub fn on_event(win: &MainWindow, event: &SessionEvent) {
    match event {
        SessionEvent::ProjectState(info) if info.clips.is_empty() => {
            drop_wheel();
            CLIP_NAMES.with(|n| n.borrow_mut().clear());
            state(win).set_segment_dragging(false);
            STATE.with(|st| {
                let mut st = st.borrow_mut();
                let width_px = st.width_px;
                *st = TimelineState {
                    width_px,
                    ..TimelineState::default()
                };
            });
            publish(win);
        }
        SessionEvent::ProjectState(info) => {
            CLIP_NAMES.with(|n| {
                *n.borrow_mut() = info
                    .clips
                    .iter()
                    .map(|c| {
                        let name = remote::name(&c.path)
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        (c.id, name)
                    })
                    .collect();
            });
            let renamed = STATE.with(|st| {
                let mut st = st.borrow_mut();
                st.clip_sizes = info.clips.iter().map(|c| (c.id, c.size)).collect();
                CLIP_NAMES.with(|n| {
                    for (c, (id, name)) in st.clips.iter_mut().zip(n.borrow().iter()) {
                        c.id = *id;
                        c.name = name.clone();
                    }
                });
                !st.clips.is_empty()
            });
            if renamed {
                publish(win);
            }
        }
        SessionEvent::View(view) => {
            STATE.with(|st| {
                let mut st = st.borrow_mut();
                st.requested = Window {
                    zoom: view.zoom,
                    scroll: view.scroll,
                };
                st.awaiting_media = true;
            });
            publish(win);
        }
        SessionEvent::Player(Event::OpenStarted) => {
            drop_wheel();
            state(win).set_segment_dragging(false);
            // A previous file's ruler, ticks and segment blocks must not linger while the next one loads.
            STATE.with(|st| {
                let mut st = st.borrow_mut();
                let width_px = st.width_px;
                // `View` arrives before the player starts opening.
                let requested = st.requested;
                let awaiting_media = st.awaiting_media;
                // `ProjectState` also arrives before the player starts opening, as do the clip names.
                let clip_sizes = std::mem::take(&mut st.clip_sizes);
                *st = TimelineState {
                    clip_sizes,
                    width_px,
                    requested,
                    awaiting_media,
                    ..TimelineState::default()
                };
            });
            publish(win);
        }
        SessionEvent::Player(Event::Opened(spans)) => {
            STATE.with(|st| {
                let mut st = st.borrow_mut();
                st.clips = rebuild_layout(spans);
                st.keyframes = vec![None; spans.len()];
                st.fps = frame_rate(spans);
                st.awaiting_media = false;
            });
            publish(win);
        }
        SessionEvent::Player(Event::PlaylistChanged(spans)) => {
            let rescaled = STATE.with(|st| {
                let mut st = st.borrow_mut();
                st.fps = frame_rate(spans);
                st.keyframes.resize(spans.len(), None);
                st.awaiting_media = false;
                st.set_clips(rebuild_layout(spans)).then_some(st.requested)
            });
            if let Some(w) = rescaled
                && let Some(app) = APP.with(|a| a.borrow().clone())
            {
                store_window(&app, w);
            }
            publish(win);
        }
        SessionEvent::Player(Event::KeyframesReady { clip, index }) => {
            STATE.with(|st| {
                if let Some(slot) = st.borrow_mut().keyframes.get_mut(*clip) {
                    *slot = Some(index.keyframes.clone());
                }
            });
            publish(win);
        }
        SessionEvent::Player(Event::FrameIndexReady { .. }) => publish(win),
        SessionEvent::SettingsChanged(settings) => {
            WHEEL.with(|w| {
                let mut w = w.borrow_mut();
                w.step_us = i64::from(settings.wheel_step_ms) * 1000;
                w.reverse = settings.wheel_reverse;
            });
        }
        SessionEvent::Rejected(_) => {
            let dropped = STATE.with(|st| st.borrow_mut().drag.take_if(|d| d.released).is_some());
            if dropped {
                publish(win);
            }
        }
        SessionEvent::SegmentsChanged(segments, selected) => {
            // Added or removed blocks are rebuilt, and the pressed one would never be released.
            let rebuilt = STATE.with(|st| {
                let st = st.borrow();
                st.drag.as_ref().is_some_and(|d| !d.released)
                    && !st
                        .segments
                        .iter()
                        .map(|s| s.id)
                        .eq(segments.iter().map(|s| s.id))
            });
            if rebuilt {
                state(win).invoke_segment_drag_cancel();
            }
            STATE.with(|st| {
                let mut st = st.borrow_mut();
                st.drag.take_if(|d| d.released);
                st.segments = segments.clone();
                st.selected = *selected;
            });
            publish(win);
        }
        SessionEvent::Player(Event::Clock { position, playing }) => {
            if STATE.with(|st| st.borrow().awaiting_media) {
                return;
            }
            let (moved, f) = STATE.with(|st| {
                let mut st = st.borrow_mut();
                let moved = st.follow(*position, *playing).then_some(st.requested);
                (moved, st.fraction_of(*position))
            });
            match moved {
                Some(w) => {
                    if let Some(app) = APP.with(|a| a.borrow().clone()) {
                        store_window(&app, w);
                    }
                    publish(win);
                }
                None => state(win).set_position_fraction(f),
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod live_drag_tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use i_slint_backend_testing::mock_elapsed_time;
    use sharpcut_engine::audio::NullBackend;
    use sharpcut_engine::player::{PresentedFrame, VideoSink};

    use super::*;
    use crate::app::AppDirs;

    struct NoSink;
    impl VideoSink for NoSink {
        fn present(&self, _frame: PresentedFrame) {}
    }

    type Seeks = Arc<Mutex<Vec<(i64, bool)>>>;

    /// The drag, the seeks it sent as (microseconds, scrub), and the app's folder.
    fn drag() -> (LiveDrag, Seeks, tempfile::TempDir) {
        i_slint_backend_testing::init_no_event_loop();
        let dir = tempfile::tempdir().unwrap();
        let app = AppHandle::start(
            AppDirs {
                config: dir.path().join("cfg"),
                data: dir.path().join("data"),
            },
            Arc::new(NoSink),
            Box::new(NullBackend::new()),
            Box::new(|_| {}),
        );
        let seeks: Seeks = Arc::default();
        let log = seeks.clone();
        app.set_tap(move |c| {
            if let UiCommand::Seek { target, scrub } = c {
                log.lock()
                    .unwrap()
                    .push((target.rescale(TIMELINE_BASE).pts, *scrub));
            }
        });
        let live = LiveDrag {
            scrubber: Scrubber {
                app,
                throttle: Rc::new(RefCell::new(Throttle::new(SCRUB_INTERVAL))),
                flush: Rc::default(),
            },
            held: Rc::default(),
            settle: Rc::default(),
            snapped: Rc::default(),
        };
        (live, seeks, dir)
    }

    fn at(us: i64) -> Timestamp {
        Timestamp::new(us, TIMELINE_BASE)
    }

    #[test]
    fn a_held_playhead_lets_playback_run_and_release_does_not_seek() {
        let (live, seeks, _dir) = drag();
        live.offer(at(5_000_000));
        assert_eq!(*seeks.lock().unwrap(), [(5_000_000, true)]);
        mock_elapsed_time(HOLD_SETTLE + Duration::from_millis(10));
        assert_eq!(seeks.lock().unwrap().last(), Some(&(5_000_000, false)));
        // The pointer jitters within the same spot.
        live.offer(at(5_000_000));
        mock_elapsed_time(HOLD_SETTLE + Duration::from_millis(10));
        live.release();
        assert_eq!(seeks.lock().unwrap().len(), 2);
        assert!(!live.active());
    }

    #[test]
    fn a_pause_drops_the_held_playhead_without_moving_again() {
        let (live, seeks, _dir) = drag();
        live.offer(at(3_000_000));
        mock_elapsed_time(HOLD_SETTLE + Duration::from_millis(10));
        live.snap();
        assert!(!live.active());
        assert_eq!(live.snapped.get(), Some(at(3_000_000)));
        mock_elapsed_time(HOLD_SETTLE + Duration::from_millis(10));
        assert_eq!(seeks.lock().unwrap().len(), 2);
    }

    #[test]
    fn a_quick_release_goes_where_it_was_dropped() {
        let (live, seeks, _dir) = drag();
        live.offer(at(7_000_000));
        live.release();
        mock_elapsed_time(HOLD_SETTLE + Duration::from_millis(10));
        assert_eq!(
            *seeks.lock().unwrap(),
            [(7_000_000, true), (7_000_000, false)]
        );
    }
}
