//! The whole path with a real event loop, against a local server. One test per process.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use sharpcut_app::bind::update::{bind_update, on_start, set_source};
use sharpcut_app::{AppState, MainWindow};
use sharpcut_engine::settings::Settings;
use slint::{ComponentHandle, Timer, TimerMode};

fn serve() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/releases", listener.local_addr().unwrap());
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    std::thread::spawn(move || {
        let body = r#"[{"tag_name":"v99.0.0","body":"notes","html_url":""}]"#;
        for mut stream in listener.incoming().map(Result::unwrap) {
            let _ = BufReader::new(&stream)
                .lines()
                .map(Result::unwrap)
                .take_while(|l| !l.is_empty())
                .count();
            seen.fetch_add(1, Ordering::SeqCst);
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    (url, count)
}

/// Runs the event loop until the update dialog is up, or for a while if none is expected.
fn run(win: &MainWindow, expect_dialog: bool) -> bool {
    let timer = Timer::default();
    let weak = win.as_weak();
    let mut ticks = 0;
    timer.start(TimerMode::Repeated, Duration::from_millis(10), move || {
        ticks += 1;
        let up = weak.unwrap().global::<AppState>().get_info_dialog() == 3;
        if up || ticks > if expect_dialog { 3000 } else { 50 } {
            slint::quit_event_loop().unwrap();
        }
    });
    slint::run_event_loop_until_quit().unwrap();
    let state = win.global::<AppState>();
    let up = state.get_info_dialog() == 3;
    state.set_info_dialog(0);
    up
}

#[test]
fn checks_on_request_and_at_start_once_a_day_unless_off() {
    i_slint_backend_testing::init_integration_test_with_system_time();
    let win = MainWindow::new().unwrap();
    win.show().unwrap();
    bind_update(&win);
    let (url, requests) = serve();
    set_source(&url);
    let dir = tempfile::tempdir().unwrap();

    let off = Settings {
        check_for_updates: false,
        ..Settings::default()
    };
    on_start(&win, &off, dir.path());
    assert!(!run(&win, false));
    assert_eq!(requests.load(Ordering::SeqCst), 0);

    on_start(&win, &Settings::default(), dir.path());
    assert!(run(&win, true));
    assert_eq!(win.global::<AppState>().get_update_version(), "99.0.0");

    on_start(&win, &Settings::default(), dir.path());
    assert!(!run(&win, false));
    assert_eq!(requests.load(Ordering::SeqCst), 1);

    // Asking by hand ignores both the setting and the daily limit.
    win.global::<AppState>().invoke_check_for_updates();
    assert!(run(&win, true));
    assert_eq!(requests.load(Ordering::SeqCst), 2);
}
