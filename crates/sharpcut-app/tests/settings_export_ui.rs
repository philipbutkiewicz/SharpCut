use slint::LogicalPosition;
use slint::platform::WindowEvent;
use std::path::PathBuf;
use std::rc::Rc;

use i_slint_backend_testing::ElementHandle;
use sharpcut_app::bind::settings_export::{bind_with, edited, on_event, open};
use sharpcut_app::{AppState, MainWindow};
use sharpcut_engine::export::types::{ExportMode, OnExists, OutputLocation};
use sharpcut_engine::naming::DEFAULT_CUT_TEMPLATE;
use sharpcut_engine::session::SessionEvent;
use sharpcut_engine::settings::{ExportSettings, Settings};
use sharpcut_media::export::{Container, CutMode, SnapMode};
use slint::{ComponentHandle, Model};

fn window(export: ExportSettings, pick: Option<PathBuf>) -> MainWindow {
    i_slint_backend_testing::init_no_event_loop();
    let win = MainWindow::new().unwrap();
    bind_with(&win, Rc::new(move |done| done(pick.clone())));
    win.show().unwrap();
    feed(&win, export);
    open(&win);
    win
}

fn feed(win: &MainWindow, export: ExportSettings) {
    on_event(
        win,
        &SessionEvent::SettingsChanged(Settings {
            export,
            ..Settings::default()
        }),
    );
}

fn state(win: &MainWindow) -> AppState<'_> {
    win.global::<AppState>()
}

fn open_tab(win: &MainWindow) {
    state(win).set_settings_open(true);
    state(win).set_settings_tab(4);
}

fn value(win: &MainWindow, label: &str) -> String {
    ElementHandle::find_by_accessible_label(win, label)
        .find_map(|e| e.accessible_value())
        .unwrap_or_else(|| panic!("no {label}"))
        .into()
}

fn edit_cut(win: &MainWindow, text: &str) {
    state(win).set_settings_export_template_cut(text.into());
    state(win).invoke_settings_export_changed();
}

#[test]
fn fields_show_current_settings() {
    let win = window(ExportSettings::default(), None);
    let s = state(&win);
    assert_eq!(s.get_settings_export_cut_mode(), 0, "keyframe by default");
    open_tab(&win);
    assert_eq!(value(&win, "Cut mode"), "Keyframe cut");

    feed(
        &win,
        ExportSettings {
            mode: ExportMode::Merge,
            cut_mode: CutMode::Exact,
            container: Some(Container::Mkv),
            chapters_merge: false,
            chapters_separate: true,
            location: OutputLocation::WorkingFolder,
            working_folder: Some("/v/out".into()),
            on_exists: OnExists::Overwrite,
            template_cut: "${FILENAME}-${SEG_NUM}${EXT}".into(),
            ..ExportSettings::default()
        },
    );
    assert_eq!(value(&win, "Mode"), "Merge cuts");
    assert_eq!(value(&win, "Cut mode"), "Exact cut");
    assert_eq!(value(&win, "Container"), "MKV");
    assert_eq!(value(&win, "Save to"), "Working folder");
    assert_eq!(value(&win, "Existing files"), "Overwrite");
    assert!(!s.get_settings_export_chapters_merge());
    assert!(s.get_settings_export_chapters_separate());
    assert_eq!(s.get_settings_export_working_folder(), "/v/out");
    assert_eq!(
        s.get_settings_export_template_cut(),
        "${FILENAME}-${SEG_NUM}${EXT}"
    );
    assert_eq!(
        s.get_settings_export_template_cut_default(),
        DEFAULT_CUT_TEMPLATE
    );
    assert!(edited().is_none(), "showing edits nothing");
}

#[test]
fn choices_are_kept_for_apply() {
    let win = window(ExportSettings::default(), None);
    let s = state(&win);
    s.set_settings_export_mode(1);
    s.set_settings_export_cut_mode(1);
    s.set_settings_export_container(5);
    s.set_settings_export_location(1);
    s.set_settings_export_on_exists(1);
    s.set_settings_export_chapters_separate(true);
    s.invoke_settings_export_changed();
    let last = edited().unwrap();
    assert_eq!(last.mode, ExportMode::Merge);
    assert_eq!(last.cut_mode, CutMode::Exact);
    assert_eq!(last.container, Some(Container::MpegTs));
    assert_eq!(last.location, OutputLocation::WorkingFolder);
    assert_eq!(last.on_exists, OnExists::Overwrite);
    assert!(last.chapters_separate);
    feed(&win, last);
    assert!(edited().is_none(), "applied values are not resent");
}

#[test]
fn chapters_checkbox_click_edits() {
    let win = window(ExportSettings::default(), None);
    open_tab(&win);
    ElementHandle::find_by_accessible_label(&win, "Chapters in merged files")
        .next()
        .unwrap()
        .invoke_accessible_default_action();
    assert!(!edited().unwrap().chapters_merge);
}

#[test]
fn invalid_template_is_not_saved_and_shows_position() {
    let win = window(ExportSettings::default(), None);
    let s = state(&win);
    open_tab(&win);
    assert_eq!(value(&win, "Cut mode"), "Keyframe cut");
    edit_cut(&win, "ab-${NOPE}");
    assert!(edited().is_none());
    let issue = s
        .get_settings_export_template_cut_issues()
        .row_data(0)
        .unwrap();
    assert_eq!(issue.start, 3);
    assert!(issue.text.contains("NOPE"), "{}", issue.text);
    assert_eq!(s.get_settings_export_template_cut_preview_first(), "");
    let line = format!("Column 4: {}", issue.text);
    assert!(
        ElementHandle::find_by_accessible_label(&win, &line)
            .next()
            .is_some()
    );

    // Other changes still apply, with the old template.
    s.set_settings_export_cut_mode(1);
    s.invoke_settings_export_changed();
    let last = edited().unwrap();
    assert_eq!(last.template_cut, DEFAULT_CUT_TEMPLATE);
    feed(&win, last);
    assert_eq!(s.get_settings_export_template_cut(), "ab-${NOPE}");
}

#[test]
fn templates_that_collide_are_rejected() {
    let win = window(ExportSettings::default(), None);
    edit_cut(&win, "${FILENAME}-x${EXT}");
    let s = state(&win);
    assert_eq!(s.get_settings_export_template_cut_issues().row_count(), 1);
    s.set_settings_export_template_merged("${FILENAME}${EXT}".into());
    s.invoke_settings_export_changed();
    assert_eq!(
        s.get_settings_export_template_merged_issues().row_count(),
        1
    );
    assert!(edited().is_none());
}

#[test]
fn reopening_the_dialog_drops_unapplied_edits() {
    let win = window(ExportSettings::default(), None);
    state(&win).set_settings_export_cut_mode(1);
    edit_cut(&win, "${");
    open(&win);
    assert_eq!(state(&win).get_settings_export_cut_mode(), 0);
    assert_eq!(
        state(&win).get_settings_export_template_cut(),
        DEFAULT_CUT_TEMPLATE
    );
    assert_eq!(
        state(&win)
            .get_settings_export_template_cut_issues()
            .row_count(),
        0
    );
    assert!(edited().is_none());
}

#[test]
fn unrelated_settings_keep_unapplied_edits() {
    let win = window(ExportSettings::default(), None);
    state(&win).set_settings_export_cut_mode(1);
    state(&win).invoke_settings_export_changed();
    feed(&win, ExportSettings::default());
    assert_eq!(state(&win).get_settings_export_cut_mode(), 1);
    assert_eq!(edited().unwrap().cut_mode, CutMode::Exact);
}

#[test]
fn an_edit_ending_invalid_keeps_the_stored_template() {
    let win = window(ExportSettings::default(), None);
    edit_cut(&win, "${FILENAME}-${SEG_NUM}${EXT}");
    edit_cut(&win, "${FILENAME}-${SEG_NUM}${");
    assert!(edited().is_none());
}

#[test]
fn revert_restores_default() {
    let win = window(
        ExportSettings {
            template_cut: "${FILENAME}-${SEG_NUM}${EXT}".into(),
            template_cut_merged: "${FILENAME}-all${EXT}".into(),
            ..ExportSettings::default()
        },
        None,
    );
    let s = state(&win);
    s.invoke_settings_export_revert_template(0);
    assert_eq!(s.get_settings_export_template_cut(), DEFAULT_CUT_TEMPLATE);
    let last = edited().unwrap();
    assert_eq!(last.template_cut, DEFAULT_CUT_TEMPLATE);
    assert_eq!(last.template_cut_merged, "${FILENAME}-all${EXT}");
    s.invoke_settings_export_revert_template(1);
    let last = edited().unwrap();
    assert_eq!(
        last.template_cut_merged,
        ExportSettings::default().template_cut_merged
    );
}

#[test]
fn working_folder_choice_kept() {
    let win = window(ExportSettings::default(), Some("/v/work".into()));
    state(&win).invoke_settings_export_pick_folder();
    assert_eq!(state(&win).get_settings_export_working_folder(), "/v/work");
    let last = edited().unwrap();
    assert_eq!(last.working_folder, Some(PathBuf::from("/v/work")));
}

#[test]
fn cancelled_folder_picker_changes_nothing() {
    let win = window(ExportSettings::default(), None);
    state(&win).invoke_settings_export_pick_folder();
    assert!(edited().is_none());
}

#[test]
fn snap_mode_dropdown_roundtrip() {
    let win = window(ExportSettings::default(), None);
    open_tab(&win);
    assert_eq!(value(&win, "Keyframe snap"), "Before");
    for (i, mode, text) in [
        (0, SnapMode::Nearest, "Nearest"),
        (2, SnapMode::After, "After"),
        (1, SnapMode::Before, "Before"),
    ] {
        state(&win).set_settings_export_snap(i);
        state(&win).invoke_settings_export_changed();
        let last = edited().unwrap();
        assert_eq!(last.snap, mode);
        feed(&win, last);
        assert_eq!(state(&win).get_settings_export_snap(), i);
        assert_eq!(value(&win, "Keyframe snap"), text);
    }
}

#[test]
fn valid_template_preview_shows_first_and_last() {
    let win = window(ExportSettings::default(), None);
    edit_cut(&win, "${FILENAME}-${SEG_NUM}${EXT}");
    let s = state(&win);
    assert_eq!(
        s.get_settings_export_template_cut_preview_first(),
        "video-01.mp4"
    );
    assert_eq!(
        s.get_settings_export_template_cut_preview_last(),
        "video-02.mp4"
    );
    assert!(edited().is_some());

    s.set_settings_export_container(3);
    s.set_settings_export_template_merged("${FILENAME}-all${EXT}".into());
    s.invoke_settings_export_changed();
    assert_eq!(
        s.get_settings_export_template_cut_preview_first(),
        "video-01.mkv"
    );
    assert_eq!(
        s.get_settings_export_template_merged_preview_first(),
        "video-all.mkv"
    );
}

#[test]
fn an_invalid_template_blocks_ok_and_apply() {
    let win = window(ExportSettings::default(), None);
    assert!(!state(&win).get_settings_export_invalid());
    edit_cut(&win, "${");
    assert!(state(&win).get_settings_export_invalid());
    edit_cut(&win, "${FILENAME}-${SEG_NUM}${EXT}");
    assert!(!state(&win).get_settings_export_invalid());
}

#[test]
fn issue_columns_count_characters() {
    let win = window(ExportSettings::default(), None);
    edit_cut(&win, "éé${NOPE}");
    let columns = state(&win).get_settings_export_template_cut_issue_columns();
    assert_eq!(columns.row_data(0), Some(3));
}

#[test]
fn write_log_checkbox_edits_and_shows_the_stored_value() {
    let win = window(ExportSettings::default(), None);
    open_tab(&win);
    // It is the last row, below the visible part of the tab.
    let size = win.window().size().to_logical(win.window().scale_factor());
    win.window().dispatch_event(WindowEvent::PointerScrolled {
        position: LogicalPosition::new(size.width / 2.0, size.height / 2.0),
        delta_x: 0.0,
        delta_y: -5000.0,
    });
    ElementHandle::find_by_accessible_label(&win, "Write log")
        .next()
        .unwrap()
        .invoke_accessible_default_action();
    let last = edited().unwrap();
    assert!(last.write_log);
    feed(&win, last);
    assert!(state(&win).get_settings_export_write_log());
}

#[test]
fn the_buttons_stay_in_a_short_window_on_every_tab() {
    let win = window(ExportSettings::default(), None);
    win.show().unwrap();
    // The minimum window less a menu bar drawn inside it, and shorter still.
    for height in [560, 480] {
        win.window().set_size(slint::PhysicalSize::new(960, height));
        for tab in 0..5 {
            state(&win).set_settings_tab(tab);
            state(&win).set_settings_open(true);
            slint::platform::update_timers_and_animations();
            let ok = ElementHandle::find_by_accessible_label(&win, "OK")
                .next()
                .unwrap();
            let bottom = ok.absolute_position().y + ok.size().height;
            assert!(bottom <= height as f32, "tab {tab} at {height}: {bottom}");
        }
    }
}
