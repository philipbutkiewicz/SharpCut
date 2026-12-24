use std::sync::{Arc, Mutex};
use std::time::Duration;

use i_slint_backend_testing::{ElementHandle, mock_elapsed_time};
use sharpcut_app::app::{AppDirs, AppHandle};
use sharpcut_app::bind::open_url::on_event;
use sharpcut_app::bind::{self, bind_all};
use sharpcut_app::{AppState, MainWindow};
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::player::{PresentedFrame, VideoSink};
use sharpcut_engine::session::{SessionEvent, UiCommand};
use slint::{ComponentHandle, PhysicalSize};

struct NullSink;
impl VideoSink for NullSink {
    fn present(&self, _frame: PresentedFrame) {}
}

#[test]
fn the_dialog_strips_logins_asks_for_them_and_cancels() {
    i_slint_backend_testing::init_no_event_loop();
    let win = MainWindow::new().unwrap();
    win.window().set_size(PhysicalSize::new(1000, 700));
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
    let sent: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = sent.clone();
    app.set_tap(move |c| {
        if let UiCommand::OpenUrl {
            url,
            credentials,
            add,
            download,
        } = c
        {
            let login = credentials
                .as_ref()
                .map(|c| format!("{}/{}", c.user, c.password));
            log.lock()
                .unwrap()
                .push(format!("{} {login:?} {add} {download}", url.display()));
        } else {
            log.lock().unwrap().push(format!("{c:?}"));
        }
    });
    bind_all(&win, &app);
    let s = win.global::<AppState>();

    s.invoke_open_url();
    assert!(s.get_url_dialog_open() && s.get_modal_open());
    s.set_url_text("file:///etc/passwd".into());
    s.invoke_url_submit(false);
    assert!(s.get_url_invalid() && s.get_url_dialog_open());
    assert!(sent.lock().unwrap().is_empty());

    s.set_url_text("ftp://bob:pw@h.example/a.mp4".into());
    s.invoke_url_submit(false);
    assert!(!s.get_url_dialog_open());
    assert_eq!(s.get_url_text(), "", "nothing typed stays behind");
    assert_eq!(
        sent.lock().unwrap().pop().unwrap(),
        "ftp://h.example/a.mp4 Some(\"bob/pw\") false false"
    );

    on_event(
        &win,
        &SessionEvent::RemoteLogin {
            url: "http://h.example/a.mp4".into(),
            failed: true,
        },
    );
    assert!(s.get_url_dialog_open() && s.get_url_login() && s.get_url_login_failed());
    s.set_url_user("bob".into());
    s.set_url_password("pw2".into());
    s.invoke_url_submit(false);
    assert_eq!(s.get_url_password(), "");
    assert_eq!(
        sent.lock().unwrap().pop().unwrap(),
        "http://h.example/a.mp4 Some(\"bob/pw2\") false false"
    );

    s.invoke_open_url();
    s.set_url_download_first(true);
    s.invoke_url_download_toggled(true);
    assert!(
        sent.lock()
            .unwrap()
            .pop()
            .unwrap()
            .contains("download_first: true"),
        "remembered in the settings"
    );
    s.set_url_text("https://h.example/b.mp4".into());
    s.invoke_url_submit(false);
    assert_eq!(
        sent.lock().unwrap().pop().unwrap(),
        "https://h.example/b.mp4 None false true"
    );

    on_event(&win, &SessionEvent::RemoteOpening(true));
    assert!(!s.get_connecting_shown());
    mock_elapsed_time(Duration::from_millis(350));
    assert!(s.get_connecting_shown() && !s.get_modal_open());
    s.invoke_url_cancel();
    assert_eq!(sent.lock().unwrap().pop().unwrap(), "CancelOpenUrl");
    on_event(&win, &SessionEvent::RemoteOpening(false));
    assert!(!s.get_connecting_shown());
}

#[test]
fn the_connecting_card_gives_way_to_the_opening_one() {
    i_slint_backend_testing::init_no_event_loop();
    let win = MainWindow::new().unwrap();
    win.window().set_size(PhysicalSize::new(1000, 700));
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
    let cards = || {
        ["Connecting…", "Opening media…"].map(|title| {
            ElementHandle::find_by_accessible_label(&win, title)
                .next()
                .is_some()
        })
    };

    bind::on_event(&win, &SessionEvent::RemoteOpening(true));
    mock_elapsed_time(Duration::from_millis(350));
    assert_eq!(cards(), [true, false]);
    // The order the Session sends for an answered server.
    bind::on_event(&win, &SessionEvent::Opening(true));
    assert_eq!(cards(), [false, true]);
    // A file opened while the server is still being asked: its card goes, the wait stays.
    bind::on_event(&win, &SessionEvent::Opening(false));
    assert_eq!(cards(), [true, false]);
    bind::on_event(&win, &SessionEvent::RemoteOpening(false));
    assert_eq!(cards(), [false, false]);
    app.shutdown();
}
