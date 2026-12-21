use std::cell::Cell;
use std::time::Duration;

use sharpcut_engine::player::Event;
use sharpcut_engine::session::{SessionEvent, UiCommand};
use slint::{ComponentHandle, Timer, TimerMode};

use super::state;
use crate::MainWindow;
use crate::app::AppHandle;

const SHOW_AFTER: Duration = Duration::from_millis(300);
/// The waiting window has no cancel: if the player says nothing for this long after it started,
/// the window goes and the app can be used again.
const WAIT_LIMIT: Duration = Duration::from_secs(30);

thread_local! {
    static TIMER: Timer = Timer::default();
    static WAIT_TIMER: Timer = Timer::default();
    static OPENED: Cell<bool> = const { Cell::new(false) };
    /// The read in progress is for clips appended to an already open project.
    static APPENDED: Cell<bool> = const { Cell::new(false) };
    /// A folder's clips are not undo steps, so their reads offer no cancel.
    static FOLDER: Cell<bool> = const { Cell::new(false) };
    static WAIT: Cell<Wait> = const { Cell::new(Wait::Asked) };
}

/// How far the open behind the waiting window is. Until its `OpenStarted` the player's events
/// are still about the file before.
#[derive(Clone, Copy, PartialEq)]
enum Wait {
    Asked,
    Reading,
    Started,
}

pub fn set_waiting(win: &MainWindow, on: bool) {
    WAIT_TIMER.with(Timer::stop);
    WAIT.set(Wait::Asked);
    state(win).set_opening_waiting(on);
}

pub fn set_folder_opening(on: bool) {
    FOLDER.set(on);
}

/// Starts the limit over: every step of an open that is heard of gives it a new one.
fn arm_wait_limit(win: &MainWindow) {
    let weak = win.as_weak();
    WAIT_TIMER.with(|t| {
        t.start(TimerMode::SingleShot, WAIT_LIMIT, move || {
            if let Some(win) = weak.upgrade() {
                set_waiting(&win, false);
            }
        })
    });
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
    let waiting = state(win).get_opening_waiting();
    let old_player = waiting && WAIT.get() != Wait::Started;
    match event {
        SessionEvent::Opening(on) => {
            set_waiting(win, *on);
            WAIT.set(Wait::Reading);
            if *on {
                arm_wait_limit(win);
            }
        }
        SessionEvent::RemoteOpening(true) => set_waiting(win, false),
        SessionEvent::Player(Event::Error(_)) if !old_player => set_waiting(win, false),
        SessionEvent::Player(Event::OpenStarted) => {
            OPENED.set(false);
            if WAIT.get() == Wait::Reading {
                WAIT.set(Wait::Started);
            }
            if waiting {
                arm_wait_limit(win);
            }
            hide(win);
        }
        SessionEvent::Player(Event::Opened(_)) => {
            OPENED.set(true);
            if !old_player {
                set_waiting(win, false);
            }
        }
        SessionEvent::Player(Event::Indexing { percent: None, .. }) => {
            if !old_player {
                set_waiting(win, false);
            }
            hide(win);
        }
        SessionEvent::Player(Event::Indexing {
            percent: Some(percent),
            ..
        }) if !old_player => {
            set_waiting(win, false);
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
            // Already on screen: no gap while the delay runs.
            if waiting {
                s.set_opening_shown(true);
                return;
            }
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
