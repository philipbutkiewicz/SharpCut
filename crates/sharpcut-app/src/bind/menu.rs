use std::cell::{Cell, RefCell};

use sharpcut_engine::player::Event;
use sharpcut_engine::session::SessionEvent;

use super::{segments, state};
use crate::app::AppHandle;
use crate::shortcuts::{ACTIONS, Combo, Keymap, dispatch};
use crate::{MainWindow, MarkersState, ShortcutRow};
use slint::{ComponentHandle, ModelRc, VecModel};

thread_local! {
    static KEYMAP: RefCell<Keymap> = RefCell::new(Keymap::defaults());
}

pub fn keymap() -> Keymap {
    KEYMAP.with(|k| k.borrow().clone())
}

/// Publishes the effective keymap to the native menu and the shortcut list.
pub fn set_keymap(win: &MainWindow, keymap: Keymap) {
    let s = state(win);
    s.set_menu_keys(ModelRc::new(VecModel::from(keymap.menu_keys())));
    let rows: Vec<ShortcutRow> = ACTIONS
        .iter()
        .enumerate()
        .filter_map(|(i, a)| {
            Some(ShortcutRow {
                action: a.id.into(),
                keys: keymap.combo(i)?.display(cfg!(target_os = "macos")).into(),
            })
        })
        .collect();
    let insert = rows.iter().find(|r| r.action == "insert-cut");
    s.set_insert_cut_key(insert.map(|r| r.keys.clone()).unwrap_or_default());
    s.set_shortcut_rows(ModelRc::new(VecModel::from(rows)));
    KEYMAP.with(|k| *k.borrow_mut() = keymap);
}

pub fn bind_menu(win: &MainWindow, app: &AppHandle) {
    state(win).set_app_version(env!("CARGO_PKG_VERSION").into());
    bind_keys(win);
    segments::bind_segments(win, app);
}

/// The key handler and menu shortcuts alone, for tests that have no Session.
pub fn bind_keys(win: &MainWindow) {
    let s = state(win);
    set_keymap(win, Keymap::defaults());
    bind_fullscreen(win);
    let weak = win.as_weak();
    s.on_toggle_markers(move || {
        if let Some(win) = weak.upgrade() {
            let m = win.global::<MarkersState>();
            m.set_shown(!m.get_shown());
        }
    });
    let weak = win.as_weak();
    s.on_dispatch_key(move |text, shift, alt, control, meta, repeat| {
        let Some(win) = weak.upgrade() else {
            return false;
        };
        let Some(combo) = Combo::from_event(&text, shift, alt, control, meta) else {
            return false;
        };
        let Some(action) = KEYMAP.with(|k| k.borrow().action_for(&combo)) else {
            return false;
        };
        if !repeat || action.repeat {
            dispatch(&state(&win), action.id);
        }
        true
    });
}

fn bind_fullscreen(win: &MainWindow) {
    let weak = win.as_weak();
    // The system can leave full screen itself; the window's flag follows it.
    state(win).on_window_resized(move || {
        if let Some(win) = weak.upgrade()
            && !win.window().is_fullscreen()
        {
            state(&win).set_fullscreen(false);
        }
    });
    let weak = win.as_weak();
    // The window may have been full screen already, which leaving must keep.
    let before = Cell::new(false);
    state(win).on_toggle_fullscreen(move || {
        let Some(win) = weak.upgrade() else { return };
        let s = state(&win);
        let on = !s.get_fullscreen();
        if on && !s.get_media_open() {
            return;
        }
        if on {
            before.set(win.window().is_fullscreen());
        }
        s.set_fullscreen(on);
        win.window().set_fullscreen(on || before.get());
    });
}

pub fn on_event(win: &MainWindow, event: &SessionEvent) {
    match event {
        SessionEvent::Player(Event::Opened(_)) => state(win).set_media_open(true),
        SessionEvent::ProjectState(info) if info.clips.is_empty() => {
            state(win).set_media_open(false);
            state(win).set_video_frame(slint::Image::default());
        }
        SessionEvent::SettingsChanged(settings) => {
            let next = Keymap::from_overrides(&settings.keymap);
            if next != keymap() {
                set_keymap(win, next);
            }
        }
        _ => {}
    }
    segments::on_event(win, event);
}
