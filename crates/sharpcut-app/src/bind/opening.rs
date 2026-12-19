use std::cell::Cell;
use std::time::Duration;

use sharpcut_engine::player::Event;
use sharpcut_engine::session::{SessionEvent, UiCommand};
use slint::{ComponentHandle, Timer, TimerMode};

use super::state;
use crate::MainWindow;
use crate::app::AppHandle;

const SHOW_AFTER: Duration = Duration::from_millis(300);

thread_local! {
    static TIMER: Timer = Timer::default();
    static OPENED: Cell<bool> = const { Cell::new(false) };
    /// The read in progress is for clips appended to an already open project.
    static APPENDED: Cell<bool> = const { Cell::new(false) };
    /// A folder's clips are not undo steps, so their reads offer no cancel.
    static FOLDER: Cell<bool> = const { Cell::new(false) };
}

pub fn set_folder_opening(on: bool) {
    FOLDER.set(on);
}

fn hide(win: &MainWindow) {
    TIMER.with(Timer::stop);
    let s = state(win);
    s.set_opening(false);
    s.set_opening_shown(false);
}

pub fn bind_opening(win: &MainWindow, app: &AppHandle) {
    let (a, weak) = (app.clone(), win.as_weak());
    state(win).on_opening_cancel(move || {
        a.send(if APPENDED.get() {
            UiCommand::Undo
        } else {
            super::previews::close();
            UiCommand::Close
        });
        if let Some(win) = weak.upgrade() {
            hide(&win);
        }
    });
}

pub fn on_event(win: &MainWindow, event: &SessionEvent) {
    match event {
        SessionEvent::Player(Event::OpenStarted) => {
            OPENED.set(false);
            hide(win);
        }
        SessionEvent::Player(Event::Opened(_)) => OPENED.set(true),
        SessionEvent::Player(Event::Indexing { percent: None, .. }) => hide(win),
        SessionEvent::Player(Event::Indexing {
            percent: Some(percent),
            ..
        }) => {
            let s = state(win);
            s.set_opening_percent(i32::from(*percent));
            if s.get_opening() {
                return;
            }
            // Cancelled: progress already in flight must not bring it back.
            if *percent > 0 {
                return;
            }
            APPENDED.set(OPENED.get());
            s.set_opening_cancellable(!(APPENDED.get() && FOLDER.get()));
            s.set_opening(true);
            let weak = win.as_weak();
            TIMER.with(|t| {
                t.start(TimerMode::SingleShot, SHOW_AFTER, move || {
                    if let Some(win) = weak.upgrade() {
                        state(&win).set_opening_shown(true);
                    }
                })
            });
        }
        // Cancel undoes the append, which after an edit would undo the edit instead.
        SessionEvent::SegmentsChanged(..) if APPENDED.get() => {
            state(win).set_opening_cancellable(false);
        }
        _ => {}
    }
}
