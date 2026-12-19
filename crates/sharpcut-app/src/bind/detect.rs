//! The Detect dialog, the markers list and the markers lane.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use sharpcut_engine::detection::{DetectRequest, MarkerSpan};
use sharpcut_engine::markers::MarkerKind;
use sharpcut_engine::player::Event;
use sharpcut_engine::session::{SessionEvent, UiCommand};
use sharpcut_engine::tools::detect::{
    BlankOptions, DetectOptions, FrozenOptions, LowMotionOptions, QuietOptions,
};
use sharpcut_engine::{MessageKey, TIMELINE_BASE};
use sharpcut_media::Timestamp;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use super::state;
use super::tools::inputs::{self, Tool};
use crate::app::AppHandle;
use crate::ui_bridge::format_time;
use crate::{
    DetectRuleRow, DetectState, JobsState, MainWindow, MarkerRect, MarkerRow, MarkersState,
    ViewsState,
};

const CURRENT: i32 = 0;
const BATCH: i32 = 1;

const KINDS: [MarkerKind; 5] = [
    MarkerKind::Blank,
    MarkerKind::Frozen,
    MarkerKind::LowMotion,
    MarkerKind::Quiet,
    MarkerKind::Object,
];
const BLANK: i32 = 0;
const FROZEN: i32 = 1;
const LOW_MOTION: i32 = 2;
const QUIET: i32 = 3;

#[derive(Default)]
struct View {
    app: Option<AppHandle>,
    spans: Vec<MarkerSpan>,
    rules: Rc<VecModel<DetectRuleRow>>,
    clips: Vec<PathBuf>,
    /// The batch list is filled once per opening.
    listed: bool,
}

thread_local! {
    static VIEW: RefCell<View> = RefCell::new(View::default());
}

fn default_rules() -> Vec<DetectRuleRow> {
    let defaults = DetectOptions::default();
    let percent = |share: f32| ((share * 100_000.0).round() / 1000.0).to_string();
    let (blank, frozen, low_motion, quiet) = (
        defaults.blank.unwrap_or_default(),
        defaults.frozen.unwrap_or_default(),
        defaults.low_motion.unwrap_or_default(),
        defaults.quiet.unwrap_or_default(),
    );
    [
        (BLANK, percent(blank.coverage), blank.min_secs),
        (FROZEN, percent(frozen.max_changed), frozen.min_secs),
        (
            LOW_MOTION,
            percent(low_motion.max_changed),
            low_motion.min_secs,
        ),
        (QUIET, quiet.threshold_db.to_string(), quiet.min_secs),
    ]
    .into_iter()
    .map(|(kind, threshold, minimum)| DetectRuleRow {
        kind,
        on: kind == BLANK,
        threshold: threshold.into(),
        minimum: minimum.to_string().into(),
        ..Default::default()
    })
    .collect()
}

fn number(text: &SharedString) -> Option<f32> {
    let n: f32 = text.trim().replace(',', ".").parse().ok()?;
    n.is_finite().then_some(n)
}

fn threshold(row: &DetectRuleRow) -> Option<f32> {
    let range = match row.kind {
        QUIET => -120.0..=0.0,
        // Below half of the picture alike is not a blank one.
        BLANK => 50.0..=100.0,
        _ => 0.0..=100.0,
    };
    number(&row.threshold).filter(|n| range.contains(n))
}

fn minimum(row: &DetectRuleRow) -> Option<f32> {
    number(&row.minimum).filter(|n| (0.001..=3600.0).contains(n))
}

/// The ticked rules, or `None` if there is none or one cannot be read. The
/// simple view hides the numbers, so it runs with the defaults.
fn options(advanced: bool) -> Option<DetectOptions> {
    VIEW.with_borrow(|v| {
        let mut options = DetectOptions::none();
        let mut any = false;
        let defaults = default_rules();
        for mut row in v.rules.iter().filter(|r| r.on) {
            if !advanced && let Some(d) = defaults.iter().find(|d| d.kind == row.kind) {
                row = d.clone();
            }
            let (limit, min_secs) = (threshold(&row)?, minimum(&row)?);
            any = true;
            match row.kind {
                BLANK => {
                    options.blank = Some(BlankOptions {
                        coverage: limit / 100.0,
                        min_secs,
                        ..Default::default()
                    });
                }
                FROZEN => {
                    options.frozen = Some(FrozenOptions {
                        max_changed: limit / 100.0,
                        min_secs,
                        ..Default::default()
                    });
                }
                LOW_MOTION => {
                    options.low_motion = Some(LowMotionOptions {
                        max_changed: limit / 100.0,
                        min_secs,
                        ..Default::default()
                    });
                }
                _ => {
                    options.quiet = Some(QuietOptions {
                        threshold_db: limit,
                        min_secs,
                        ..Default::default()
                    });
                }
            }
        }
        any.then_some(options)
    })
}

fn advanced(win: &MainWindow) -> bool {
    win.global::<ViewsState>().get_detect()
}

fn check(win: &MainWindow) {
    let model = VIEW.with_borrow(|v| v.rules.clone());
    for i in 0..model.row_count() {
        let Some(mut row) = model.row_data(i) else {
            continue;
        };
        let bad = (
            row.on && threshold(&row).is_none(),
            row.on && minimum(&row).is_none(),
        );
        if (row.bad_threshold, row.bad_minimum) != bad {
            (row.bad_threshold, row.bad_minimum) = bad;
            model.set_row_data(i, row);
        }
    }
    let s = win.global::<DetectState>();
    let files = if s.get_scope() == CURRENT {
        state(win).get_media_open()
    } else {
        !inputs::ids().is_empty() && inputs::all_ready()
    };
    s.set_can_start(files && options(advanced(win)).is_some());
}

fn open(win: &MainWindow) {
    let s = win.global::<DetectState>();
    s.set_shown(true);
    state(win).set_tool_dialog_open(true);
    s.set_scope(if state(win).get_media_open() {
        CURRENT
    } else {
        BATCH
    });
    scope_changed(win);
}

fn scope_changed(win: &MainWindow) {
    let batch = win.global::<DetectState>().get_scope() == BATCH;
    let listed = VIEW.with_borrow_mut(|v| std::mem::replace(&mut v.listed, batch));
    if batch && !listed {
        let clips = if state(win).get_media_open() {
            VIEW.with_borrow(|v| v.clips.clone())
        } else {
            Vec::new()
        };
        inputs::open(Tool::Detect, clips);
    } else if !batch && listed {
        inputs::close();
    }
    check(win);
}

fn close(win: &MainWindow) {
    win.global::<DetectState>().set_shown(false);
    state(win).set_tool_dialog_open(false);
    if VIEW.with_borrow_mut(|v| std::mem::take(&mut v.listed)) {
        inputs::close();
    }
}

fn start(win: &MainWindow) {
    check(win);
    let s = win.global::<DetectState>();
    if !s.get_can_start() {
        return;
    }
    let Some(options) = options(advanced(win)) else {
        return;
    };
    let files =
        (s.get_scope() == BATCH).then(|| inputs::infos().into_iter().map(|i| i.path).collect());
    if let Some(app) = VIEW.with_borrow(|v| v.app.clone()) {
        app.send(UiCommand::Detect(DetectRequest { files, options }));
    }
    close(win);
    win.global::<JobsState>().invoke_open();
}

fn confidence(value: f32) -> SharedString {
    if value < 1.0 {
        format!("{:.0}%", value.max(0.0) * 100.0).into()
    } else {
        SharedString::default()
    }
}

fn kind_index(kind: MarkerKind) -> i32 {
    KINDS.iter().position(|&k| k == kind).unwrap_or(0) as i32
}

fn show_rows(win: &MainWindow) {
    let rows: Vec<MarkerRow> = VIEW.with_borrow(|v| {
        v.spans
            .iter()
            .map(|s| MarkerRow {
                index: s.index as i32,
                kind: kind_index(s.marker.kind),
                label: s.marker.label.as_str().into(),
                time: format!("{} - {}", format_time(s.start), format_time(s.end)).into(),
                confidence: confidence(s.marker.confidence),
            })
            .collect()
    });
    win.global::<MarkersState>()
        .set_rows(ModelRc::new(VecModel::from(rows)));
}

/// Places the lane for the visible part of the timeline.
pub(super) fn view_changed(win: &MainWindow) {
    let shown = super::timeline::shown();
    let mut kinds: Vec<i32> = Vec::new();
    let mut rects = Vec::new();
    VIEW.with_borrow(|v| {
        kinds = v.spans.iter().map(|s| kind_index(s.marker.kind)).collect();
        kinds.sort_unstable();
        kinds.dedup();
        if shown.span_us <= 0.0 {
            return;
        }
        let at = |t: Timestamp| {
            ((t.rescale(TIMELINE_BASE).pts as f64 - shown.start_us) / shown.span_us) as f32
        };
        for (i, s) in v.spans.iter().enumerate() {
            let (start, end) = (at(s.start), at(s.end));
            if end <= 0.0 || start >= 1.0 {
                continue;
            }
            let kind = kind_index(s.marker.kind);
            rects.push(MarkerRect {
                // Clipped, so that the label stays in view when zoomed.
                start: start.max(0.0),
                end: end.min(1.0),
                row: kinds.iter().position(|&k| k == kind).unwrap_or(0) as i32,
                kind,
                label: s.marker.label.as_str().into(),
                confidence: confidence(s.marker.confidence),
                at: i as i32,
            });
        }
    });
    let s = win.global::<MarkersState>();
    s.set_lanes(kinds.len() as i32);
    s.set_rects(ModelRc::new(VecModel::from(rects)));
}

pub fn bind(win: &MainWindow, app: &AppHandle) {
    let model = VIEW.with_borrow_mut(|v| {
        *v = View {
            app: Some(app.clone()),
            rules: Rc::new(VecModel::from(default_rules())),
            ..View::default()
        };
        v.rules.clone()
    });
    let s = win.global::<DetectState>();
    s.set_rules(ModelRc::from(model));
    on!(win, s, on_open, |win| open(&win));
    on!(win, s, on_close, |win| close(&win));
    on!(win, s, on_changed, |win| scope_changed(&win));
    on!(win, s, on_start, |win| start(&win));
    let weak = win.as_weak();
    inputs::on_change(move || {
        if let Some(win) = weak.upgrade()
            && win.global::<DetectState>().get_shown()
        {
            check(&win);
        }
    });

    let m = win.global::<MarkersState>();
    let a = app.clone();
    m.on_jump(move |i| {
        let start = VIEW.with_borrow(|v| v.spans.get(i as usize).map(|s| s.start));
        if let Some(start) = start {
            a.send(UiCommand::GoTo(start));
        }
    });
    let a = app.clone();
    m.on_remove(move |index| a.send(UiCommand::RemoveMarker(index as usize)));
    let a = app.clone();
    m.on_clear(move || a.send(UiCommand::ClearMarkers));
    let a = app.clone();
    m.on_create(move |keep_markers| a.send(UiCommand::CreateSegments { keep_markers }));
}

/// UI thread only.
pub fn on_event(win: &MainWindow, event: &SessionEvent) {
    match event {
        SessionEvent::MarkersChanged(spans) => {
            // New markers open the list; edits to it leave it as the user has it.
            let first = VIEW.with_borrow_mut(|v| {
                let first = v.spans.is_empty() && !spans.is_empty();
                v.spans.clone_from(spans);
                first
            });
            if first {
                win.global::<MarkersState>().set_shown(true);
            }
            show_rows(win);
            view_changed(win);
        }
        SessionEvent::ProjectState(info) => {
            let other = VIEW.with_borrow_mut(|v| {
                let clips: Vec<PathBuf> = info.clips.iter().map(|c| c.path.clone()).collect();
                let other = v.clips.first() != clips.first();
                v.clips = clips;
                if other {
                    v.spans.clear();
                }
                other
            });
            if other {
                win.global::<MarkersState>().set_shown(false);
                show_rows(win);
                view_changed(win);
            }
        }
        SessionEvent::Player(Event::Notice(MessageKey::MarkersFound { count }))
            if *count > 0 && VIEW.with_borrow(|v| !v.spans.is_empty()) =>
        {
            win.global::<MarkersState>().set_shown(true);
        }
        _ => {}
    }
}
