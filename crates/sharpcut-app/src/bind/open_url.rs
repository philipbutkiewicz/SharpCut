use std::cell::Cell;
use std::time::Duration;

use sharpcut_engine::MessageKey;
use sharpcut_engine::session::{SessionEvent, UiCommand};
use sharpcut_media::remote::{self, Credentials};
use slint::{ComponentHandle, Timer, TimerMode};

use super::state;
use crate::MainWindow;
use crate::app::AppHandle;
use crate::message_text::message_text;

const SHOW_AFTER: Duration = Duration::from_millis(300);
const POLL: Duration = Duration::from_millis(250);

thread_local! {
    static SHOW: Timer = Timer::default();
    static WATCH: Timer = Timer::default();
    /// The dialog was opened by a server, with an open waiting for the answer.
    static ASKED: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn server_prompt_open(win: &MainWindow) -> bool {
    ASKED.get() && state(win).get_url_dialog_open()
}

fn show(win: &MainWindow, url: &str, login: bool, failed: bool) {
    ASKED.set(false);
    let s = state(win);
    s.set_url_text(url.into());
    s.set_url_user("".into());
    s.set_url_password("".into());
    s.set_url_login(login);
    s.set_url_login_failed(failed);
    s.set_url_invalid(false);
    s.set_url_dialog_open(true);
}

/// Nothing typed stays behind.
fn close(win: &MainWindow) {
    show(win, "", false, false);
    let s = state(win);
    s.set_url_dialog_open(false);
    s.set_text_editing(false);
}

fn submit(win: &MainWindow, app: &AppHandle, add: bool) {
    let s = state(win);
    if !s.get_url_dialog_open() {
        return;
    }
    let Ok((url, inline)) = remote::parse_url(&s.get_url_text()) else {
        s.set_url_invalid(true);
        return;
    };
    let typed = Some(s.get_url_user())
        .filter(|u| !u.is_empty())
        .map(|u| Credentials::new(u.into(), s.get_url_password().into()));
    let download = s.get_url_download_first();
    let answers = server_prompt_open(win);
    close(win);
    let cmd = UiCommand::OpenUrl {
        url,
        credentials: typed.or(inline),
        add,
        download,
    };
    if answers {
        super::settings::prompt_answered();
        app.send_answer(cmd);
    } else {
        app.send(cmd);
    }
}

pub fn bind_open_url(win: &MainWindow, app: &AppHandle) {
    let s = state(win);
    let weak = win.as_weak();
    s.on_open_url(move || {
        if let Some(win) = weak.upgrade()
            && !state(&win).get_modal_open()
        {
            show(&win, "", false, false);
        }
    });
    let (weak, a) = (win.as_weak(), app.clone());
    s.on_url_submit(move |add| {
        if let Some(win) = weak.upgrade() {
            submit(&win, &a, add);
        }
    });
    let weak = win.as_weak();
    s.on_url_download_toggled(move |on| super::settings::set_download_first(&weak, on));
    let (weak, a) = (win.as_weak(), app.clone());
    s.on_url_cancel(move || {
        a.send(UiCommand::CancelOpenUrl);
        if let Some(win) = weak.upgrade() {
            close(&win);
            super::settings::resume_held(&win);
        }
    });
    let weak = win.as_weak();
    WATCH.with(|t| {
        t.start(TimerMode::Repeated, POLL, move || {
            let Some(win) = weak.upgrade() else { return };
            let s = state(&win);
            let now = remote::buffering();
            s.set_buffering(now.is_some());
            s.set_buffering_percent(now.and_then(|b| b.percent).map_or(-1, i32::from));
            if let Some(error) = remote::take_error() {
                let key = MessageKey::from(error);
                super::status::toast(&win, move |_| message_text(&key), true);
            }
        });
    });
}

pub fn on_event(win: &MainWindow, event: &SessionEvent) {
    match event {
        SessionEvent::RemoteOpening(true) => {
            let weak = win.as_weak();
            SHOW.with(|t| {
                t.start(TimerMode::SingleShot, SHOW_AFTER, move || {
                    if let Some(win) = weak.upgrade() {
                        state(&win).set_connecting_shown(true);
                    }
                });
            });
        }
        SessionEvent::RemoteOpening(false) => {
            SHOW.with(Timer::stop);
            state(win).set_connecting_shown(false);
        }
        SessionEvent::RemoteLogin { url, failed } => {
            show(win, &remote::display_url(url), true, *failed);
            ASKED.set(true);
        }
        SessionEvent::RemoteAddress(url) => {
            show(win, &remote::display_url(url), false, false);
            ASKED.set(true);
        }
        _ => {}
    }
}
