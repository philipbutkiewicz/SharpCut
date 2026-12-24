//! The shared dialog shape, and where toasts go.

use std::sync::Arc;

use i_slint_backend_testing::ElementHandle;
use sharpcut_app::app::{AppDirs, AppHandle};
use sharpcut_app::bind::bind_all;
use sharpcut_app::{AppState, DialogId, MainWindow};
use sharpcut_engine::MessageKey;
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::player::{PresentedFrame, VideoSink};
use sharpcut_engine::session::SessionEvent;
use slint::{ComponentHandle, PhysicalSize};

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
    for _ in 0..3 {
        slint::platform::update_timers_and_animations();
    }
}

fn choose(win: &MainWindow, id: DialogId) {
    win.invoke_choose(id);
    settle();
}

/// Left, top, right, bottom of the last visible element with this label.
fn edges(win: &MainWindow, label: &str) -> Option<(f32, f32, f32, f32)> {
    ElementHandle::find_by_accessible_label(win, label)
        .filter(|e| e.size().height > 0.0)
        .last()
        .map(|e| {
            let (p, s) = (e.absolute_position(), e.size());
            (p.x, p.y, p.x + s.width, p.y + s.height)
        })
}

const ACTION: [DialogId; 10] = [
    DialogId::Merge,
    DialogId::Remux,
    DialogId::Transcode,
    DialogId::Rotate,
    DialogId::Crop,
    DialogId::Resize,
    DialogId::Detect,
    DialogId::Objects,
    DialogId::Settings,
    DialogId::GoTo,
];

const PLAIN: [DialogId; 4] = [
    DialogId::Models,
    DialogId::Shortcuts,
    DialogId::About,
    DialogId::Licenses,
];

#[test]
fn every_dialog_has_an_x_and_only_action_dialogs_have_cancel() {
    let b = bound(1440, 900);
    for id in ACTION.into_iter().chain(PLAIN) {
        choose(&b.win, id);
        let x = edges(&b.win, "Close").unwrap_or_else(|| panic!("{id:?}: no X"));
        assert!(x.3 - x.1 <= 34.0, "{id:?}");
        let cancel = edges(&b.win, "Cancel");
        assert_eq!(cancel.is_some(), ACTION.contains(&id), "{id:?}");
        if let Some(c) = cancel {
            assert!(c.1 > x.3, "{id:?}: Cancel belongs in the footer");
        }
        ElementHandle::find_by_accessible_label(&b.win, "Close")
            .last()
            .unwrap()
            .invoke_accessible_default_action();
        settle();
        assert!(!b.win.global::<AppState>().get_modal_open(), "{id:?}: X");
    }
}

// Slint draws the menu bar itself on Linux, from Palette.
#[test]
fn a_forced_appearance_reaches_the_menu_bar() {
    let b = bound(1200, 800);
    let theme = b.win.global::<sharpcut_app::Theme>();
    theme.set_os(1);
    theme.set_appearance(2);
    settle();
    assert!(b.win.get_menu_dark());
    theme.set_appearance(1);
    settle();
    assert!(!b.win.get_menu_dark());
}

#[test]
fn close_is_only_ever_the_x() {
    let mut found = Vec::new();
    let mut folders = vec![std::path::PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/ui"
    ))];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else if path.extension().is_some_and(|e| e == "slint")
                && std::fs::read_to_string(&path)
                    .unwrap()
                    .contains("@tr(\"Close\")")
            {
                found.push(path.file_name().unwrap().to_string_lossy().into_owned());
            }
        }
    }
    assert_eq!(found, ["dialog-card.slint"]);
}

#[test]
fn settings_are_only_as_tall_as_their_tab() {
    let b = bound(1440, 1200);
    choose(&b.win, DialogId::Settings);
    let height = |tab: i32| {
        b.win.global::<AppState>().set_settings_tab(tab);
        settle();
        let top = edges(&b.win, "Close").unwrap().1;
        (top, edges(&b.win, "OK").unwrap().3 - top)
    };
    let general = height(0);
    let audio = height(2);
    let shortcuts = height(3);
    assert!(general.1 < 600.0, "{general:?}");
    assert!(audio.1 < general.1, "{audio:?} {general:?}");
    assert!(shortcuts.1 > 900.0, "{shortcuts:?}");
    // Changing tabs does not move the tab bar.
    assert_eq!(general.0, audio.0);
}

fn toast(win: &MainWindow) {
    sharpcut_app::bind::on_event(
        win,
        &SessionEvent::Rejected(MessageKey::EditNothingSelected),
    );
    settle();
}

#[test]
fn toasts_sit_top_right_of_the_video_clear_of_the_segments_panel() {
    let b = bound(1440, 900);
    toast(&b.win);
    let (_, top, right, _) = edges(&b.win, "Dismiss").unwrap();
    assert!(
        right > 1440.0 - 450.0 && right < 1440.0 - 250.0 && top < 90.0,
        "{right} {top}"
    );
}

#[test]
fn toasts_cover_no_dialog_header_or_footer() {
    for (width, height) in [(960, 460), (1440, 900)] {
        let b = bound(width, height);
        toast(&b.win);
        let toast_bottom = edges(&b.win, "Dismiss").unwrap().3 + 8.0;
        let toast_left = edges(&b.win, "Dismiss").unwrap().2 + 8.0 - 320.0;
        for id in ACTION.into_iter().chain(PLAIN) {
            choose(&b.win, id);
            for label in ["Close", "Cancel"] {
                let Some((_, top, right, bottom)) = edges(&b.win, label) else {
                    continue;
                };
                assert!(
                    right <= toast_left || top >= toast_bottom,
                    "{id:?} {label} under the toast in {width}x{height}: {right} {top}"
                );
                assert!(bottom <= height as f32, "{id:?} {label} {bottom}");
            }
        }
    }
}
