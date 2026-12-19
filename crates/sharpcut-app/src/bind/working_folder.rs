//! File > Working Folder: the open project's own folder, with the Settings default behind it.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use sharpcut_engine::session::{SessionEvent, UiCommand};
use sharpcut_engine::working_folder::{self, WorkingFolderSource};
use slint::ComponentHandle;

use crate::app::AppHandle;
use crate::bind::state;
use crate::message_text::message_text;
use crate::{MainWindow, WorkingFolderState};

#[derive(Default)]
struct View {
    app: Option<AppHandle>,
    /// The open project's own folder.
    own: Option<PathBuf>,
    /// The default in Settings.
    setting: Option<PathBuf>,
    draft: Option<PathBuf>,
    invalid: bool,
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
    let s = win.global::<WorkingFolderState>();
    let app_state = state(win);
    on!(win, app_state, on_working_folder, |win| open(&win));
    on!(win, s, on_pick, |win| pick(&win));
    on!(win, s, on_clear, |win| choose_none(&win));
    on!(win, s, on_apply, |win| apply(&win));
    on!(win, s, on_close, |win| close(&win));
}

pub fn on_event(win: &MainWindow, event: &SessionEvent) {
    match event {
        SessionEvent::ProjectState(info) => {
            VIEW.with_borrow_mut(|v| v.own = info.working_folder.clone());
            if info.clips.is_empty() {
                close(win);
            }
        }
        SessionEvent::SettingsChanged(settings) => {
            VIEW.with_borrow_mut(|v| v.setting = settings.export.working_folder.clone());
            refresh(win);
        }
        _ => {}
    }
}

/// The folder an export from the open project goes to, and where it comes from.
pub fn effective(own: Option<&Path>, setting: Option<&Path>) -> (String, i32) {
    let w = working_folder::resolve(own, setting);
    let source = match w.source {
        WorkingFolderSource::Project => 0,
        WorkingFolderSource::Setting => 1,
        WorkingFolderSource::None => 2,
    };
    (
        w.path.map(|p| p.display().to_string()).unwrap_or_default(),
        source,
    )
}

fn open(win: &MainWindow) {
    VIEW.with_borrow_mut(|v| {
        v.draft = v.own.clone();
        v.invalid = false;
    });
    let s = win.global::<WorkingFolderState>();
    s.set_error("".into());
    refresh(win);
    s.set_shown(true);
    state(win).set_tool_dialog_open(true);
}

fn close(win: &MainWindow) {
    let s = win.global::<WorkingFolderState>();
    if !s.get_shown() {
        return;
    }
    s.set_shown(false);
    state(win).set_tool_dialog_open(false);
}

fn refresh(win: &MainWindow) {
    let s = win.global::<WorkingFolderState>();
    let (own, effective, source, changed, invalid) = VIEW.with_borrow(|v| {
        let (text, source) = effective(v.draft.as_deref(), v.setting.as_deref());
        let own = v.draft.as_ref().map(|p| p.display().to_string());
        (own, text, source, v.draft != v.own, v.invalid)
    });
    s.set_own(own.unwrap_or_default().into());
    s.set_effective(effective.into());
    s.set_source(source);
    s.set_can_apply(changed && !invalid);
}

/// Checks the folder as the session will, so the reason shows before Apply.
pub fn choose(win: &MainWindow, path: PathBuf) {
    let error = working_folder::validate(&path).err();
    VIEW.with_borrow_mut(|v| {
        v.draft = Some(path);
        v.invalid = error.is_some();
    });
    win.global::<WorkingFolderState>()
        .set_error(error.map(|k| message_text(&k)).unwrap_or_default());
    refresh(win);
}

fn choose_none(win: &MainWindow) {
    VIEW.with_borrow_mut(|v| {
        v.draft = None;
        v.invalid = false;
    });
    win.global::<WorkingFolderState>().set_error("".into());
    refresh(win);
}

fn pick(win: &MainWindow) {
    let weak = win.as_weak();
    let _ = slint::spawn_local(async move {
        let Some(picked) = rfd::AsyncFileDialog::new().pick_folder().await else {
            return;
        };
        let Some(win) = weak.upgrade() else { return };
        if win.global::<WorkingFolderState>().get_shown() {
            choose(&win, picked.path().to_path_buf());
        }
    });
}

fn apply(win: &MainWindow) {
    if !win.global::<WorkingFolderState>().get_can_apply() {
        return;
    }
    let (app, draft) = VIEW.with_borrow(|v| (v.app.clone(), v.draft.clone()));
    if let Some(app) = app {
        app.send(UiCommand::SetWorkingFolder(draft));
    }
    close(win);
}
