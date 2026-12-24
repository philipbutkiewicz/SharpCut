use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use sharpcut_engine::messages::MessageKey;
use sharpcut_engine::player::Event;
use sharpcut_engine::session::SessionEvent;
use sharpcut_media::remote;
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};

use super::export_progress::reveal;
use super::state;
use crate::app::AppHandle;
use crate::message_text::message_text;
use crate::{MainWindow, ToastRow};

const INFO_TIME: Duration = Duration::from_secs(4);
const ERROR_TIME: Duration = Duration::from_secs(10);
const MAX_TOASTS: usize = 3;

/// Builds a toast's text in the current language.
type Build = Rc<dyn Fn(&MainWindow) -> SharedString>;

thread_local! {
    static TIMERS: RefCell<HashMap<i32, Timer>> = RefCell::default();
    static BUILDS: RefCell<HashMap<i32, Build>> = RefCell::default();
    static NEXT: Cell<i32> = const { Cell::new(0) };
}

fn rows(model: &ModelRc<ToastRow>) -> Option<&VecModel<ToastRow>> {
    model.as_any().downcast_ref()
}

fn dismiss(win: &MainWindow, id: i32) {
    let model = state(win).get_toasts();
    let Some(rows) = rows(&model) else { return };
    if let Some(i) = rows.iter().position(|t| t.id == id) {
        rows.remove(i);
    }
}

/// A message already shown restarts its time instead of stacking. `build` runs again when the language changes while the toast is up.
pub(crate) fn toast(
    win: &MainWindow,
    build: impl Fn(&MainWindow) -> SharedString + 'static,
    error: bool,
) {
    show(win, Rc::new(build), error, SharedString::new());
}

/// Rebuilds the text of the toasts on screen.
pub(crate) fn retranslate(win: &MainWindow) {
    let model = state(win).get_toasts();
    let Some(rows) = rows(&model) else { return };
    for i in 0..rows.row_count() {
        let Some(mut row) = rows.row_data(i) else {
            continue;
        };
        if let Some(build) = BUILDS.with_borrow(|b| b.get(&row.id).cloned()) {
            row.text = build(win);
            rows.set_row_data(i, row);
        }
    }
}

fn show(win: &MainWindow, build: Build, error: bool, reveal: SharedString) {
    let text = build(win);
    let s = state(win);
    if rows(&s.get_toasts()).is_none() {
        s.set_toasts(ModelRc::new(VecModel::<ToastRow>::default()));
    }
    let model = s.get_toasts();
    let Some(rows) = rows(&model) else { return };
    if let Some(i) = rows.iter().position(|t| t.text == text) {
        rows.remove(i);
    }
    while rows.row_count() >= MAX_TOASTS {
        rows.remove(0);
    }
    let id = NEXT.replace(NEXT.get().wrapping_add(1));
    rows.push(ToastRow {
        id,
        text,
        error,
        reveal,
    });
    let timer = Timer::default();
    let weak = win.as_weak();
    let time = if error { ERROR_TIME } else { INFO_TIME };
    timer.start(TimerMode::SingleShot, time, move || {
        if let Some(win) = weak.upgrade() {
            dismiss(&win, id);
        }
    });
    TIMERS.with_borrow_mut(|t| {
        t.retain(|id, _| rows.iter().any(|r| r.id == *id));
        t.insert(id, timer);
    });
    BUILDS.with_borrow_mut(|b| {
        b.retain(|id, _| rows.iter().any(|r| r.id == *id));
        b.insert(id, build);
    });
}

pub fn bind_status(win: &MainWindow, _app: &AppHandle) {
    let weak = win.as_weak();
    state(win).on_reveal_toast(move |id| {
        let Some(win) = weak.upgrade() else { return };
        let model = state(&win).get_toasts();
        let path = rows(&model).and_then(|r| r.iter().find(|t| t.id == id).map(|t| t.reveal));
        if let Some(path) = path.filter(|p| !p.is_empty()) {
            reveal(Path::new(path.as_str()));
            dismiss(&win, id);
        }
    });
    let weak = win.as_weak();
    state(win).on_dismiss_toast(move |id| {
        if let Some(win) = weak.upgrade() {
            dismiss(&win, id);
        }
    });
}

pub fn on_event(win: &MainWindow, event: &SessionEvent) {
    match event {
        SessionEvent::Rejected(key) | SessionEvent::Player(Event::Error(key)) => {
            let key = key.clone();
            toast(win, move |_| message_text(&key), true);
        }
        SessionEvent::Player(Event::Notice(key)) => {
            let key = key.clone();
            toast(win, move |_| message_text(&key), false);
        }
        SessionEvent::Captured(path) => {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let build = move |_: &MainWindow| {
                message_text(&MessageKey::CaptureSaved { name: name.clone() })
            };
            show(
                win,
                Rc::new(build),
                false,
                path.to_string_lossy().as_ref().into(),
            );
        }
        SessionEvent::ProjectState(info) => {
            let title = info
                .clips
                .first()
                .map(|c| remote::name(&c.path))
                .and_then(|p| Some(p.file_name()?.to_string_lossy().into_owned()))
                .unwrap_or_default();
            state(win).set_project_title(title.into());
        }
        _ => {}
    }
}
