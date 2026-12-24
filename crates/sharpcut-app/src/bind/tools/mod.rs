mod batch;
mod chapters;
mod crop;
pub(super) mod inputs;
mod jobs;
mod merge;
mod models;
mod objects;
pub(crate) mod options;
mod remux;
mod transcode;
mod transform;

use sharpcut_engine::session::SessionEvent;
use sharpcut_engine::tools::ToolEvent;
use slint::ComponentHandle;

use crate::MainWindow;
use crate::app::AppHandle;

pub(super) fn retranslate_jobs() {
    jobs::retranslate();
}

pub fn bind_all_tools(win: &MainWindow, app: &AppHandle) {
    jobs::bind(win, app);
    chapters::bind(win, app);
    remux::bind(win, app);
    batch::bind(win, app);
    merge::bind(win, app);
    transcode::bind(win, app);
    transform::bind(win, app);
    inputs::bind(win, app);
    options::bind(win, app);
    objects::bind(win, app);
    models::bind(win, app);
}

/// UI thread only.
pub fn on_event(win: &MainWindow, event: &ToolEvent) {
    jobs::on_event(win, event);
    chapters::on_event(win, event);
    remux::on_event(win, event);
    merge::on_event(win, event);
    transcode::on_event(win, event);
    transform::on_event(win, event);
    inputs::on_event(win, event);
    options::on_event(win, event);
    objects::on_event(win, event);
}

/// UI thread only.
pub fn on_session(win: &MainWindow, event: &SessionEvent) {
    chapters::on_session(win, event);
    remux::on_session(win, event);
    batch::on_session(win, event);
    objects::on_session(win, event);
}

/// Ends model tasks before the process exits.
pub fn shutdown() {
    models::shutdown();
}

/// False keeps the app open.
pub fn may_quit(win: &MainWindow) -> bool {
    // Its question takes the keys; nothing may come up over it.
    if win.global::<crate::JobsState>().get_quit_confirm() {
        return false;
    }
    crate::bind::project::may_quit(win)
        && jobs_may_quit(win)
        && crate::bind::training::may_quit(win)
}

pub(crate) fn jobs_may_quit(win: &MainWindow) -> bool {
    jobs::may_quit(win)
}
