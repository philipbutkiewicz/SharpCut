//! The Detect Objects dialog, its results and the boxes over the video.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use sharpcut_engine::TIMELINE_BASE;
use sharpcut_engine::detect::{DetectError, DetectRequest, DetectResult};
use sharpcut_engine::jobs::ObjectsFound;
use sharpcut_engine::ml::{Accel, Manifest};
use sharpcut_engine::player::Event;
use sharpcut_engine::session::ClipDetections;
use sharpcut_engine::session::{SessionEvent, UiCommand};
use sharpcut_engine::tools::{ToolCommand, ToolEvent};
use sharpcut_media::Timestamp;
use slint::{ComponentHandle, Model, ModelRc, VecModel};

use super::models;
use crate::app::AppHandle;
use crate::bind::state;
use crate::ui_bridge::format_time;
use crate::{BoxRow, ClassRow, JobsState, MainWindow, ObjectsRow, ObjectsState, ViewsState};

const EVERY_MS: [u32; 4] = [500, 1000, 2000, 5000];
/// After the model's own.
const CONFIDENCE: [f32; 4] = [0.25, 0.4, 0.6, 0.8];

struct Found {
    result: DetectResult,
    every_ms: u32,
}

#[derive(Default)]
struct View {
    app: Option<AppHandle>,
    sources: Vec<PathBuf>,
    /// Offset and length of each clip on the timeline, in microseconds.
    spans: Vec<(i64, i64)>,
    position: i64,
    results: HashMap<PathBuf, Rc<Found>>,
    /// Which sample's boxes are on screen.
    drawn: Option<(PathBuf, usize)>,
    model: Option<Chosen>,
}

/// The model the dialog is set to.
struct Chosen {
    id: String,
    confidence: f32,
    iou: f32,
    classes: Vec<String>,
    on: Vec<bool>,
}

impl View {
    /// The clip under the playhead: its path and timeline offset.
    fn clip(&self) -> Option<(PathBuf, i64)> {
        let index = self
            .spans
            .iter()
            .rposition(|&(offset, _)| offset <= self.position)
            .unwrap_or(0);
        let offset = self.spans.get(index).map_or(0, |s| s.0);
        Some((self.sources.get(index)?.clone(), offset))
    }
}

thread_local! {
    static VIEW: RefCell<View> = RefCell::new(View::default());
}

pub fn bind(win: &MainWindow, app: &AppHandle) {
    VIEW.with_borrow_mut(|v| {
        *v = View {
            app: Some(app.clone()),
            ..View::default()
        }
    });
    let s = win.global::<ObjectsState>();
    s.set_gpu(sharpcut_engine::ml::HAS_ACCELERATOR);
    on!(win, s, on_open, |win| open(&win));
    on!(win, s, on_close, |win| close(&win));
    on!(win, s, on_start, |win| start(&win));
    on!(win, s, on_seek, |win, row| seek(&win, row));
    on!(win, s, on_manage, |win| {
        close(&win);
        models::open(&win, true);
    });
    on!(win, s, on_edited, |win| {
        parameters(&win);
    });
    on!(win, s, on_model_selected, |win, index| models::show_info(
        &win, index
    ));
    on!(win, s, on_class_toggled, |win, index, on| toggle(
        &win, index, on
    ));
    on!(win, s, on_classes_all, |win, on| toggle_shown(&win, on));
    on!(win, s, on_classes_filtered, |win| show_classes(&win));
    on!(win, s, on_boxes_toggled, |win| {
        VIEW.with_borrow_mut(|v| v.drawn = None);
        draw(&win);
    });
}

/// The clip under the playhead and the time into it, in milliseconds.
pub(super) fn current_frame() -> Option<(PathBuf, i64)> {
    VIEW.with_borrow(|v| {
        let (source, offset) = v.clip()?;
        Some((source, (v.position - offset).max(0) / 1000))
    })
}

fn percent(v: f32) -> String {
    format!(
        "{}",
        (f64::from(v.clamp(0.01, 0.99)) * 1000.0).round() / 10.0
    )
}

/// A new model brings its own thresholds; the classes left out are remembered.
pub(super) fn set_model(win: &MainWindow, model: Option<(String, Manifest, Vec<String>)>) {
    let s = win.global::<ObjectsState>();
    let fresh = VIEW.with_borrow_mut(|v| {
        let old = v.model.take();
        let (id, m, excluded) = model?;
        let chosen = Chosen {
            id,
            confidence: m.thresholds.confidence,
            iou: m.thresholds.iou,
            on: m.classes.iter().map(|c| !excluded.contains(c)).collect(),
            classes: m.classes,
        };
        let same = old.is_some_and(|o| {
            (&o.id, o.confidence, o.iou) == (&chosen.id, chosen.confidence, chosen.iou)
        });
        let fresh = (!same).then_some((chosen.id.clone(), chosen.confidence, chosen.iou));
        v.model = Some(chosen);
        fresh
    });
    if let Some((_, confidence, iou)) = fresh {
        s.set_confidence(percent(confidence).into());
        s.set_overlap(format!("{}", (f64::from(iou) * 1000.0).round() / 10.0).into());
        s.set_class_filter("".into());
    }
    show_classes(win);
}

/// The rows matching the search, and whether there is anything to start.
fn show_classes(win: &MainWindow) {
    let s = win.global::<ObjectsState>();
    let filter = s.get_class_filter().trim().to_lowercase();
    let (rows, total, chosen) = VIEW.with_borrow(|v| {
        let Some(m) = &v.model else {
            return (Vec::new(), 0, 0);
        };
        let rows = m
            .classes
            .iter()
            .enumerate()
            .filter(|(_, name)| name.to_lowercase().contains(&filter))
            .map(|(i, name)| ClassRow {
                index: i as i32,
                name: name.as_str().into(),
                on: m.on[i],
            })
            .collect();
        let chosen = m.on.iter().filter(|&&on| on).count();
        (rows, m.classes.len(), chosen)
    });
    s.set_classes(ModelRc::new(VecModel::from(rows)));
    s.set_class_total(total as i32);
    s.set_class_chosen(chosen as i32);
    s.set_can_start(chosen > 0);
}

fn set_classes(indices: &[i32], on: bool) {
    let kept = VIEW.with_borrow_mut(|v| {
        let m = v.model.as_mut()?;
        for &i in indices {
            if let Some(flag) = usize::try_from(i).ok().and_then(|i| m.on.get_mut(i)) {
                *flag = on;
            }
        }
        let excluded: Vec<String> = m
            .classes
            .iter()
            .zip(&m.on)
            .filter(|&(_, &on)| !on)
            .map(|(name, _)| name.clone())
            .collect();
        Some((m.id.clone(), excluded))
    });
    if let Some((id, excluded)) = kept {
        models::remember_excluded(&id, &excluded);
    }
}

fn toggle(win: &MainWindow, index: i32, on: bool) {
    set_classes(&[index], on);
    // The row is updated in place so the box keeps the keyboard.
    let rows = win.global::<ObjectsState>().get_classes();
    for i in 0..rows.row_count() {
        if let Some(mut row) = rows.row_data(i)
            && row.index == index
        {
            row.on = on;
            rows.set_row_data(i, row);
        }
    }
    let chosen = VIEW.with_borrow(|v| {
        v.model
            .as_ref()
            .map_or(0, |m| m.on.iter().filter(|&&on| on).count())
    });
    let s = win.global::<ObjectsState>();
    s.set_class_chosen(chosen as i32);
    s.set_can_start(chosen > 0);
}

fn toggle_shown(win: &MainWindow, on: bool) {
    let rows = win.global::<ObjectsState>().get_classes();
    let shown: Vec<i32> = rows.iter().map(|r| r.index).collect();
    set_classes(&shown, on);
    show_classes(win);
}

pub(super) fn open(win: &MainWindow) {
    models::refresh(win);
    win.global::<ObjectsState>().set_shown(true);
    state(win).set_tool_dialog_open(true);
    show_results(win);
}

fn close(win: &MainWindow) {
    let s = win.global::<ObjectsState>();
    if s.get_shown() {
        s.set_shown(false);
        state(win).set_tool_dialog_open(false);
    }
}

#[derive(Clone, Copy)]
struct Parameters {
    every_ms: u32,
    confidence: f32,
    iou: Option<f32>,
    accel: Accel,
}

fn number(text: &str, range: std::ops::RangeInclusive<f32>) -> Option<f32> {
    let n: f32 = text.trim().replace(',', ".").parse().ok()?;
    range.contains(&n).then_some(n)
}

/// What the view on screen says to run with; marks the fields it cannot read.
fn parameters(win: &MainWindow) -> Option<Parameters> {
    let s = win.global::<ObjectsState>();
    if !win.global::<ViewsState>().get_objects() {
        let pick = |i: i32| usize::try_from(i).unwrap_or(0).min(3);
        let preset = usize::try_from(s.get_confidence_index() - 1).ok();
        let own = VIEW.with_borrow(|v| v.model.as_ref().map(|m| m.confidence));
        return Some(Parameters {
            every_ms: EVERY_MS[pick(s.get_every_index())],
            confidence: preset
                .map(|i| CONFIDENCE[i.min(3)])
                .or(own)
                .unwrap_or(CONFIDENCE[1]),
            iou: None,
            accel: Accel::Auto,
        });
    }
    let every = number(&s.get_every(), 0.04..=3600.0);
    let confidence = number(&s.get_confidence(), 1.0..=99.0);
    let overlap = number(&s.get_overlap(), 1.0..=100.0);
    s.set_bad_every(every.is_none());
    s.set_bad_confidence(confidence.is_none());
    s.set_bad_overlap(overlap.is_none());
    Some(Parameters {
        every_ms: (every? * 1000.0).round() as u32,
        confidence: confidence? / 100.0,
        iou: Some(overlap? / 100.0),
        accel: if s.get_device() == 1 {
            Accel::Cpu
        } else {
            Accel::Auto
        },
    })
}

fn start(win: &MainWindow) {
    let s = win.global::<ObjectsState>();
    let Some(Parameters {
        every_ms,
        confidence,
        iou,
        accel,
    }) = parameters(win)
    else {
        return;
    };
    let Some(model) = models::id_at(s.get_model_index()) else {
        return;
    };
    if s.get_class_chosen() == 0 {
        return;
    }
    let sent = VIEW.with_borrow(|v| {
        let (Some((source, _)), Some(app)) = (v.clip(), v.app.as_ref()) else {
            return false;
        };
        let request = DetectRequest {
            source,
            models_dir: models::dir(app),
            model,
            every_ms,
            confidence,
            iou,
            classes: v.model.as_ref().and_then(|m| {
                let chosen: Vec<usize> = (0..m.on.len()).filter(|&i| m.on[i]).collect();
                (chosen.len() < m.on.len()).then_some(chosen)
            }),
            accel,
        };
        app.send(UiCommand::Tools(ToolCommand::DetectObjects(request)));
        true
    });
    if !sent {
        return;
    }
    s.set_status(0);
    s.set_error(0);
    s.set_provider("".into());
    close(win);
    win.global::<JobsState>().invoke_open();
}

fn finish(win: &MainWindow, found: &ObjectsFound) {
    let s = win.global::<ObjectsState>();
    let result = &found.result;
    s.set_status(if result.cancelled {
        0
    } else if result.error.is_some() {
        3
    } else {
        1
    });
    s.set_error(match result.error {
        None => 0,
        Some(DetectError::Model) => 1,
        Some(DetectError::Media) => 2,
    });
    s.set_provider(result.provider.map(|p| p.name()).unwrap_or_default().into());
    VIEW.with_borrow_mut(|v| {
        // A stopped run keeps what it saw.
        if !result.frames.is_empty() {
            let kept = Found {
                result: result.clone(),
                every_ms: found.every_ms,
            };
            v.results.insert(found.source.clone(), Rc::new(kept));
        }
        v.drawn = None;
    });
    show_results(win);
    draw(win);
}

pub fn on_event(win: &MainWindow, event: &ToolEvent) {
    if let ToolEvent::Objects { found, .. } = event {
        finish(win, found);
    }
}

fn current() -> Option<(Rc<Found>, PathBuf, i64)> {
    VIEW.with_borrow(|v| {
        let (source, offset) = v.clip()?;
        Some((v.results.get(&source)?.clone(), source, offset))
    })
}

fn show_results(win: &MainWindow) {
    let rows: Vec<ObjectsRow> = current()
        .map(|(found, ..)| {
            found
                .result
                .markers
                .iter()
                .map(|m| ObjectsRow {
                    time: format_time(Timestamp::new(1, m.start)).into(),
                    label: m.label.as_str().into(),
                    score: (m.confidence * 100.0).round() as i32,
                })
                .collect()
        })
        .unwrap_or_default();
    win.global::<ObjectsState>()
        .set_results(ModelRc::new(VecModel::from(rows)));
}

fn seek(win: &MainWindow, row: i32) {
    let Some((found, _, offset)) = current() else {
        return;
    };
    let marker = usize::try_from(row)
        .ok()
        .and_then(|i| found.result.markers.get(i));
    let Some(marker) = marker else { return };
    let start = Timestamp::new(1, marker.start).rescale(TIMELINE_BASE).pts;
    close(win);
    VIEW.with_borrow(|v| {
        if let Some(app) = &v.app {
            app.send(UiCommand::Seek {
                target: Timestamp::new(offset + start, TIMELINE_BASE),
                scrub: false,
            });
        }
    });
}

/// Boxes of the sample at or just before the playhead.
fn draw(win: &MainWindow) {
    let s = win.global::<ObjectsState>();
    let now = s.get_show_boxes().then(current).flatten();
    let sample = now.as_ref().and_then(|(found, _, offset)| {
        let local = VIEW.with_borrow(|v| v.position - offset) / 1000;
        let frames = &found.result.frames;
        let i = frames
            .partition_point(|f| f.time_ms <= local)
            .checked_sub(1)?;
        (local - frames[i].time_ms < i64::from(found.every_ms)).then_some(i)
    });
    let key = sample.zip(now.as_ref()).map(|(i, n)| (n.1.clone(), i));
    let same = VIEW.with_borrow_mut(|v| {
        let same = v.drawn == key;
        v.drawn = key;
        same
    });
    if same && (sample.is_some() || s.get_boxes().row_count() == 0) {
        return;
    }
    let rows: Vec<BoxRow> = sample
        .zip(now)
        .map(|(i, (found, ..))| {
            let result = &found.result;
            result.frames[i]
                .boxes
                .iter()
                .map(|b| BoxRow {
                    x: b.x,
                    y: b.y,
                    w: b.w,
                    h: b.h,
                    label: result
                        .classes
                        .get(b.class)
                        .cloned()
                        .unwrap_or_default()
                        .into(),
                    score: (b.score * 100.0).round() as i32,
                })
                .collect()
        })
        .unwrap_or_default();
    s.set_boxes(ModelRc::new(VecModel::from(rows)));
}

/// Boxes a project had stored; a clip without frames has had them cleared.
fn restore(win: &MainWindow, clips: &[ClipDetections]) {
    VIEW.with_borrow_mut(|v| {
        for c in clips {
            if c.frames.is_empty() {
                v.results.remove(&c.source);
            } else {
                let found = Found {
                    result: DetectResult {
                        markers: c.markers.clone(),
                        frames: c.frames.clone(),
                        classes: c.classes.clone(),
                        ..DetectResult::default()
                    },
                    every_ms: c.every_ms,
                };
                v.results.insert(c.source.clone(), Rc::new(found));
            }
        }
        v.drawn = None;
    });
    show_results(win);
    draw(win);
}

pub fn on_session(win: &MainWindow, event: &SessionEvent) {
    match event {
        SessionEvent::Detections(clips) => restore(win, clips),
        SessionEvent::ProjectState(info) => {
            let sources: Vec<PathBuf> = info.clips.iter().map(|c| c.path.clone()).collect();
            let empty = sources.is_empty();
            VIEW.with_borrow_mut(|v| {
                if v.sources != sources {
                    v.sources = sources;
                    v.drawn = None;
                }
                if empty {
                    v.spans.clear();
                    v.position = 0;
                }
            });
            if empty {
                close(win);
            }
            draw(win);
        }
        SessionEvent::Player(Event::Opened(spans) | Event::PlaylistChanged(spans)) => {
            let spans = spans
                .iter()
                .map(|c| (c.offset.pts, c.duration.pts))
                .collect();
            VIEW.with_borrow_mut(|v| v.spans = spans);
            draw(win);
        }
        SessionEvent::Player(Event::Clock { position, .. }) => {
            VIEW.with_borrow_mut(|v| v.position = position.rescale(TIMELINE_BASE).pts);
            draw(win);
        }
        _ => {}
    }
}
