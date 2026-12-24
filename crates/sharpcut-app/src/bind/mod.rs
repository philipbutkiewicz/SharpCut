//! One file per UI area: `bind_*` wires that area's AppState callbacks to Session
//! commands, `on_event` writes its AppState properties from Session events. A new
//! feature adds code to its own area's file and nothing else here.

use slint::private_unstable_api::re_exports::WindowInner;
use std::time::Duration;

use sharpcut_engine::session::SessionEvent;
use slint::ComponentHandle;

use crate::MainWindow;
use crate::app::AppHandle;

/// Hooks a callback of the state global `$s` to the window, which it holds only weakly.
macro_rules! on {
    ($win:ident, $s:ident, $hook:ident, |$w:ident $(, $arg:ident)*| $body:expr) => {{
        let weak = $win.as_weak();
        $s.$hook(move |$($arg),*| {
            if let Some($w) = weak.upgrade() {
                $body
            }
        });
    }};
}

/// The containers of the export dropdowns, in the order of their Slint lists.
pub(crate) const CONTAINERS: [sharpcut_media::export::Container; 5] = {
    use sharpcut_media::export::Container::*;
    [Mp4, Mov, Mkv, WebM, MpegTs]
};

pub(crate) mod after;
mod detect;
mod disposal;
pub mod export;
pub mod export_progress;
mod menu;
pub mod open_url;
pub mod opening;
pub mod precache;
pub mod previews;
mod project;
pub use project::{add_window_hook, drop_files};
mod segments;
mod settings;
pub mod settings_export;
pub mod shortcuts_settings;
mod status;
mod timeline;
pub mod tools;
pub mod training;
mod transport;
pub mod update;
pub mod working_folder;

pub use menu::{bind_keys, bind_menu, set_keymap};
pub use status::bind_status;
pub use timeline::bind_timeline;
pub use transport::bind_transport;

/// The extensions of a filter in an open dialog.
fn filter_extensions(extensions: &[&str]) -> Vec<String> {
    #[cfg(target_os = "linux")]
    return extensions
        .iter()
        .map(|e| crate::linux::any_case(e))
        .collect();
    #[cfg(not(target_os = "linux"))]
    extensions.iter().map(|e| e.to_string()).collect()
}

/// The open dialog now holds something that closing it would lose.
fn mark_edited(win: &MainWindow) {
    state(win).set_dialog_edited(true);
}

pub fn bind_all(win: &MainWindow, app: &AppHandle) {
    bind_transport(win, app);
    bind_timeline(win, app);
    bind_menu(win, app);
    bind_status(win, app);
    previews::bind_previews(win);
    opening::bind_opening(win, app);
    open_url::bind_open_url(win, app);
    project::bind_project(win, app);
    settings::bind_settings(win, app);
    shortcuts_settings::bind(win);
    export::bind_export(win, app);
    export_progress::bind_export_progress(win, app);
    settings_export::bind_settings_export(win);
    update::bind_update(win);
    tools::bind_all_tools(win, app);
    detect::bind(win, app);
    disposal::bind(win, app);
    training::bind(win);
    working_folder::bind(win, app);
    precache::bind(win);
    watch_focus(win);
}

/// Slint drops the focus with a focused item that goes away, and then Esc and every
/// shortcut are dead. Nothing reports it, so it is polled.
pub fn watch_focus(win: &MainWindow) {
    thread_local!(static TIMER: slint::Timer = slint::Timer::default());
    let weak = win.as_weak();
    TIMER.with(|t| {
        t.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(100),
            move || {
                let Some(win) = weak.upgrade() else { return };
                let item = WindowInner::from_pub(win.window())
                    .focus_item
                    .borrow()
                    .upgrade();
                if item.is_none() {
                    win.invoke_restore_focus();
                }
            },
        );
    });
}

/// Text that was built in one language and stays on screen is rebuilt in the new one.
fn retranslate(win: &MainWindow) {
    status::retranslate(win);
    tools::retranslate_jobs();
    project::refresh_title(win);
    settings_export::retranslate(win);
}

/// UI thread only.
pub fn on_event(win: &MainWindow, event: &SessionEvent) {
    transport::on_event(win, event);
    timeline::on_event(win, event);
    previews::on_event(win, event);
    menu::on_event(win, event);
    status::on_event(win, event);
    opening::on_event(win, event);
    open_url::on_event(win, event);
    project::on_event(win, event);
    settings::on_event(win, event);
    export::on_event(win, event);
    export_progress::on_event(win, event);
    settings_export::on_event(win, event);
    tools::on_session(win, event);
    detect::on_event(win, event);
    disposal::on_event(win, event);
    training::on_session(event);
    working_folder::on_event(win, event);
    if let SessionEvent::Tools(event) = event {
        tools::on_event(win, event);
    }
}

pub(crate) fn state(win: &MainWindow) -> crate::AppState<'_> {
    win.global::<crate::AppState>()
}
