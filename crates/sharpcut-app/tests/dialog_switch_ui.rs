//! Menus while a dialog is up, the Markers sidebar, and how tall dialogs get.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use i_slint_backend_testing::ElementHandle;
use sharpcut_app::app::{AppDirs, AppHandle};
use sharpcut_app::bind::bind_all;
use sharpcut_app::{
    AppState, DetectState, DialogId, InputsState, MainWindow, MarkersState, MergeState,
    ModelsState, ObjectsState, RemuxState, TrainingState, TranscodeState, TransformState,
    ViewsState,
};
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::player::{PresentedFrame, VideoSink};
use slint::platform::{Key, WindowEvent};
use slint::{ComponentHandle, Model, ModelRc, PhysicalSize, SharedString, VecModel};

struct NullSink;
impl VideoSink for NullSink {
    fn present(&self, _frame: PresentedFrame) {}
}

struct Bound {
    win: MainWindow,
    app: AppHandle,
    _dir: tempfile::TempDir,
}

impl Drop for Bound {
    fn drop(&mut self) {
        self.app.shutdown();
    }
}

fn bound(width: u32, height: u32) -> Bound {
    thread_local!(static INIT: std::sync::Once = const { std::sync::Once::new() });
    INIT.with(|o| o.call_once(i_slint_backend_testing::init_no_event_loop));
    let win = MainWindow::new().unwrap();
    win.window().set_size(PhysicalSize::new(width, height));
    win.show().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let app = AppHandle::start(
        AppDirs {
            config: dir.path().join("cfg"),
            data: dir.path().join("data"),
        },
        Arc::new(NullSink),
        Box::new(NullBackend::new()),
        Box::new(|_| {}),
    );
    bind_all(&win, &app);
    win.global::<AppState>().set_media_open(true);
    settle();
    Bound {
        win,
        app,
        _dir: dir,
    }
}

fn settle() {
    slint::platform::update_timers_and_animations();
}

fn choose(win: &MainWindow, id: DialogId) {
    win.invoke_choose(id);
    settle();
}

fn press(win: &MainWindow, text: impl Into<SharedString>) {
    let text = text.into();
    win.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    win.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
    settle();
}

fn click(win: &MainWindow, label: &str) {
    let hit = ElementHandle::find_by_accessible_label(win, label)
        .filter(|e| e.size().width > 0.0 && e.accessible_enabled().unwrap_or(true))
        .last()
        .unwrap_or_else(|| panic!("no element labelled {label:?}"));
    hit.invoke_accessible_default_action();
    settle();
}

/// The dialogs that are up, by the flags their states keep.
fn up(win: &MainWindow) -> Vec<DialogId> {
    let s = win.global::<AppState>();
    let info = s.get_info_dialog();
    let t = win.global::<TransformState>();
    let transform = t.get_shown().then(|| t.get_kind());
    [
        (win.global::<MergeState>().get_shown(), DialogId::Merge),
        (win.global::<RemuxState>().get_shown(), DialogId::Remux),
        (
            win.global::<TranscodeState>().get_shown(),
            DialogId::Transcode,
        ),
        (transform == Some(0), DialogId::Rotate),
        (transform == Some(1), DialogId::Crop),
        (transform == Some(2), DialogId::Resize),
        (win.global::<DetectState>().get_shown(), DialogId::Detect),
        (win.global::<ObjectsState>().get_shown(), DialogId::Objects),
        (win.global::<ModelsState>().get_shown(), DialogId::Models),
        (
            win.global::<TrainingState>().get_shown(),
            DialogId::Training,
        ),
        (s.get_settings_open(), DialogId::Settings),
        (s.get_url_dialog_open(), DialogId::Url),
        (info == 1, DialogId::Shortcuts),
        (info == 2, DialogId::About),
        (info == 4, DialogId::Licenses),
        (s.get_segment_dialog() == 2, DialogId::SetStart),
        (s.get_segment_dialog() == 4, DialogId::GoTo),
    ]
    .into_iter()
    .filter_map(|(on, id)| on.then_some(id))
    .collect()
}

const DIALOGS: [DialogId; 17] = [
    DialogId::Merge,
    DialogId::Remux,
    DialogId::Transcode,
    DialogId::Rotate,
    DialogId::Crop,
    DialogId::Resize,
    DialogId::Detect,
    DialogId::Objects,
    DialogId::Models,
    DialogId::Training,
    DialogId::Settings,
    DialogId::Url,
    DialogId::Shortcuts,
    DialogId::About,
    DialogId::Licenses,
    DialogId::SetStart,
    DialogId::GoTo,
];

#[test]
fn choosing_a_dialog_replaces_the_one_that_is_up() {
    let b = bound(1200, 800);
    for from in DIALOGS {
        for to in DIALOGS {
            choose(&b.win, from);
            assert_eq!(up(&b.win), [from], "{from:?}");
            choose(&b.win, to);
            assert_eq!(up(&b.win), [to], "{from:?} -> {to:?}");
            assert!(!b.win.global::<AppState>().get_discard_question());
            press(&b.win, Key::Escape);
            // Models opened from Detect Objects goes back to it.
            assert_eq!(up(&b.win), [], "Esc after {from:?} -> {to:?}");
        }
    }
}

#[test]
fn keys_stay_in_the_dialog_that_replaced_another() {
    let b = bound(1200, 800);
    let hits = Rc::new(Cell::new(0));
    let h = hits.clone();
    b.win
        .global::<AppState>()
        .on_insert_cut(move || h.set(h.get() + 1));
    for (from, to) in [
        (DialogId::Merge, DialogId::Transcode),
        (DialogId::Detect, DialogId::About),
        (DialogId::Settings, DialogId::Remux),
    ] {
        choose(&b.win, from);
        choose(&b.win, to);
        press(&b.win, "i");
        press(&b.win, Key::Tab);
        press(&b.win, "i");
        press(&b.win, Key::Escape);
        assert_eq!(up(&b.win), [], "{from:?} -> {to:?}");
    }
    assert_eq!(hits.get(), 0);
    press(&b.win, "i");
    assert_eq!(hits.get(), 1);
}

fn edit_settings(win: &MainWindow) {
    let s = win.global::<AppState>();
    let on = s.get_settings_autosave();
    s.invoke_settings_autosave_toggled(!on);
}

#[test]
fn edits_are_only_discarded_when_asked_for() {
    let b = bound(1200, 800);
    let s = b.win.global::<AppState>();

    choose(&b.win, DialogId::Settings);
    edit_settings(&b.win);
    choose(&b.win, DialogId::Merge);
    assert!(s.get_discard_question());
    assert_eq!(up(&b.win), [DialogId::Settings]);
    // The menu waits for the answer.
    choose(&b.win, DialogId::About);
    assert_eq!(up(&b.win), [DialogId::Settings]);

    press(&b.win, Key::Escape);
    assert!(!s.get_discard_question());
    assert_eq!(up(&b.win), [DialogId::Settings]);

    choose(&b.win, DialogId::Merge);
    click(&b.win, "Discard");
    assert_eq!(up(&b.win), [DialogId::Merge]);
    assert!(!s.get_discard_question());
}

#[test]
fn a_list_of_inputs_counts_as_edits() {
    let b = bound(1200, 800);
    let s = b.win.global::<AppState>();
    choose(&b.win, DialogId::Merge);
    b.win
        .global::<InputsState>()
        .invoke_add_paths(ModelRc::new(VecModel::from(vec![SharedString::from(
            "/nonexistent/a.mp4",
        )])));
    choose(&b.win, DialogId::Settings);
    assert!(s.get_discard_question());
    assert_eq!(up(&b.win), [DialogId::Merge]);
    click(&b.win, "Cancel");
    assert_eq!(b.win.global::<InputsState>().get_rows().iter().count(), 1);

    // Closed by hand, the next one starts clean.
    press(&b.win, Key::Escape);
    choose(&b.win, DialogId::Merge);
    choose(&b.win, DialogId::Settings);
    assert_eq!(up(&b.win), [DialogId::Settings]);
}

#[test]
fn a_question_is_not_replaced() {
    let b = bound(1200, 800);
    let s = b.win.global::<AppState>();
    s.set_save_question(true);
    settle();
    choose(&b.win, DialogId::Settings);
    assert_eq!(up(&b.win), []);
    assert!(s.get_save_question());
}

#[test]
fn leaving_the_training_dialog_does_not_stop_training() {
    let b = bound(1200, 800);
    let t = b.win.global::<TrainingState>();
    let cancelled = Rc::new(Cell::new(false));
    let c = cancelled.clone();
    t.on_cancel_training(move || c.set(true));
    choose(&b.win, DialogId::Training);
    t.set_run_state(1);
    choose(&b.win, DialogId::Settings);
    assert_eq!(up(&b.win), [DialogId::Settings]);
    choose(&b.win, DialogId::Training);
    assert_eq!(t.get_run_state(), 1);
    assert!(!cancelled.get());
}

#[test]
fn a_typed_dialog_replacing_another_starts_with_its_own_text() {
    let b = bound(1200, 800);
    let s = b.win.global::<AppState>();
    s.set_segment_dialog_text("00:00:01.000".into());
    s.set_segment_dialog(2);
    settle();
    s.set_segment_dialog_text("00:00:07.000".into());
    s.set_segment_dialog(4);
    settle();
    let field: Vec<_> = ElementHandle::find_by_accessible_label(&b.win, "Rename segment").collect();
    assert!(
        field
            .iter()
            .any(|f| f.accessible_value().as_deref() == Some("00:00:07.000"))
    );
}

fn rect(win: &MainWindow, name: &str) -> Option<(f32, f32, f32, f32)> {
    let e = ElementHandle::find_by_element_type_name(win, name).next()?;
    let p = e.absolute_position();
    let z = e.size();
    Some((p.x, p.y, z.width, z.height))
}

#[test]
fn markers_sit_beside_the_segments_at_the_smallest_window() {
    let b = bound(960, 460);
    let s = b.win.global::<AppState>();
    let m = b.win.global::<MarkersState>();
    s.set_jobs_collapsed(false);
    settle();
    assert!(rect(&b.win, "MarkersHandle").is_some());
    assert!(rect(&b.win, "MarkersPanel").is_none());

    click(&b.win, "Show markers");
    assert!(m.get_shown());
    assert!(rect(&b.win, "MarkersHandle").is_none());
    let jobs = rect(&b.win, "JobsPanel").unwrap();
    let markers = rect(&b.win, "MarkersPanel").unwrap();
    let segments = rect(&b.win, "SegmentsPanel").unwrap();
    assert!(markers.0 + markers.2 <= segments.0 + 0.5);
    assert!(segments.0 + segments.2 <= 960.5);
    assert!(
        markers.0 - (jobs.0 + jobs.2) >= 199.5,
        "no room for the video: {jobs:?} {markers:?} {segments:?}"
    );
    assert!(markers.2 >= 180.0);

    s.invoke_toggle_markers();
    settle();
    assert!(rect(&b.win, "MarkersPanel").is_none());
    // With room to spare the panels are full width.
    assert_eq!(rect(&b.win, "SegmentsPanel").unwrap().2, 280.0);
}

#[test]
fn settings_lists_take_the_height_they_need_up_to_the_window() {
    for (height, shortcuts, export) in [(600, 340.0, 340.0), (900, 640.0, 450.0)] {
        let b = bound(1440, height);
        choose(&b.win, DialogId::Settings);
        for tab in [3, 4] {
            b.win.global::<AppState>().set_settings_tab(tab);
            settle();
            let (name, least) = if tab == 3 {
                ("ShortcutsTab", shortcuts)
            } else {
                ("ExportTab", export)
            };
            let (_, y, _, h) = rect(&b.win, name).unwrap();
            assert!(h >= least, "{name} is {h} high in a {height} window");
            assert!(y + h <= height as f32);
        }
    }
}

#[test]
fn every_dialog_fits_the_window() {
    for (width, height) in [(960, 460), (1920, 1200)] {
        let b = bound(width, height);
        for id in DIALOGS {
            choose(&b.win, id);
            let lowest = ["Close", "Cancel", "OK"]
                .iter()
                .flat_map(|l| ElementHandle::find_by_accessible_label(&b.win, l))
                .filter(|e| e.size().height > 0.0)
                .map(|e| e.absolute_position().y + e.size().height)
                .fold(0.0, f32::max);
            assert!(
                lowest > 0.0 && lowest <= height as f32,
                "{id:?} ends at {lowest} in {width}x{height}"
            );
        }
    }
}

#[test]
fn a_typed_model_form_counts_as_edits() {
    let b = bound(1200, 800);
    let m = b.win.global::<ModelsState>();
    choose(&b.win, DialogId::Models);
    m.set_view(2);
    settle();
    ElementHandle::find_by_accessible_label(&b.win, "Name")
        .find(|e| e.accessible_value().is_some())
        .unwrap()
        .set_accessible_value("Lamp");
    settle();
    choose(&b.win, DialogId::Settings);
    assert!(b.win.global::<AppState>().get_discard_question());
    assert_eq!(up(&b.win), [DialogId::Models]);
}

#[test]
fn a_model_sub_view_opened_from_detection_is_replaced_in_one_go() {
    let b = bound(1200, 800);
    let m = b.win.global::<ModelsState>();
    choose(&b.win, DialogId::Objects);
    click(&b.win, "Manage models…");
    m.set_view(1);
    settle();
    choose(&b.win, DialogId::Settings);
    assert_eq!(up(&b.win), [DialogId::Settings]);
}

#[test]
fn the_advanced_batch_detection_fits_the_smallest_window() {
    let b = bound(960, 460);
    let d = b.win.global::<DetectState>();
    b.win.global::<ViewsState>().set_detect(true);
    choose(&b.win, DialogId::Detect);
    d.set_scope(1);
    settle();
    let edges = |label: &str| {
        let e = ElementHandle::find_by_accessible_label(&b.win, label)
            .find(|e| e.size().height > 0.0)
            .unwrap_or_else(|| panic!("no element labelled {label:?}"));
        let top = e.absolute_position().y;
        (top, top + e.size().height)
    };
    // The column headings sit between the two.
    assert!(edges("Add URL…").1 + 20.0 <= edges("Blank Threshold").0);
}

#[test]
fn the_compact_layout_starts_below_a_window_of_600() {
    for (height, low) in [(620, false), (600, false), (599, true)] {
        let b = bound(960, height);
        assert_eq!(b.win.get_low(), low, "window {height}");
    }
}

#[test]
fn nothing_overlaps_at_the_smallest_window() {
    let b = bound(960, 460);
    let s = b.win.global::<AppState>();
    s.set_thumbnails_on(true);
    s.set_waveform_on(true);
    s.set_jobs_collapsed(false);
    for lanes in [0, 2, 5] {
        b.win.global::<MarkersState>().set_lanes(lanes);
        settle();
        let at = |name: &str| rect(&b.win, name).unwrap();
        let bottom = |name: &str| at(name).1 + at(name).3;
        for panel in ["JobsPanel", "SegmentsPanel"] {
            assert!(
                bottom(panel) <= at("TransportBar").1 + 0.5,
                "{panel}, {lanes} lanes"
            );
            assert!(at(panel).3 >= 86.0, "{panel}, {lanes} lanes");
        }
        assert!(bottom("TransportBar") <= at("CutToolbar").1 + 0.5);
        assert!(bottom("CutToolbar") <= at("Timeline").1 + 0.5);
        assert!(bottom("Timeline") <= 460.5, "{lanes} lanes");
    }
}

/// The label tab does not scroll the dialog: a finger draws boxes there.
#[test]
fn the_label_tab_fits_the_smallest_window() {
    let b = bound(960, 460);
    choose(&b.win, DialogId::Training);
    b.win.global::<TrainingState>().set_tab(0);
    settle();
    for label in ["Video position", "Add Frame"] {
        let e = ElementHandle::find_by_accessible_label(&b.win, label)
            .find(|e| e.size().height > 0.0)
            .unwrap_or_else(|| panic!("no element labelled {label:?}"));
        // The card ends 16 above the window's edge and pads its body by 20.
        let bottom = e.absolute_position().y + e.size().height;
        assert!(bottom <= 424.0, "{label} ends at {bottom}");
    }
}

/// The smallest window on a screen that has room for it.
#[test]
fn everything_is_usable_at_the_full_minimum() {
    let b = bound(960, 900);
    let full = b.win.get_full_height();
    b.win.window().set_size(PhysicalSize::new(960, full as u32));
    let s = b.win.global::<AppState>();
    s.set_thumbnails_on(true);
    s.set_waveform_on(true);
    s.set_jobs_collapsed(false);
    s.set_segments_collapsed(false);
    settle();
    let at = |name: &str| rect(&b.win, name).unwrap();
    let bottom = |name: &str| at(name).1 + at(name).3;
    assert!(b.win.get_low());
    // Header 36, list padding 8, two rows of 68 with 2 between, total 50.
    assert!(at("SegmentsPanel").3 >= 232.0, "{:?}", at("SegmentsPanel"));
    // The ruler 44, the lane 62 with block times, the strips 60 and 24 below.
    assert!(at("Timeline").3 >= 190.0, "{:?}", at("Timeline"));
    assert!(bottom("Timeline") <= full + 0.5);
}

// The finder skips what is scrolled out of sight.
#[test]
fn the_label_tab_error_is_visible_when_it_appears() {
    let b = bound(960, 460);
    choose(&b.win, DialogId::Training);
    b.win.global::<TrainingState>().set_tab(0);
    b.win.global::<TrainingState>().set_error(2);
    settle();
    let e = ElementHandle::find_by_accessible_label(&b.win, "A class needs its own name.")
        .find(|e| e.size().height > 0.0)
        .expect("the error");
    let bottom = e.absolute_position().y + e.size().height;
    assert!(bottom <= 424.0, "ends at {bottom}");
}
