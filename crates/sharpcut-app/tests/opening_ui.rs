use std::sync::{Arc, Mutex};
use std::time::Duration;

use i_slint_backend_testing::{ElementHandle, mock_elapsed_time};
use sharpcut_app::app::{AppDirs, AppHandle};
use sharpcut_app::bind::bind_all;
use sharpcut_app::bind::opening::{on_event, set_folder_opening};
use sharpcut_app::{AppState, MainWindow};
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::player::{Event, PresentedFrame, VideoSink};
use sharpcut_engine::session::SessionEvent;
use slint::{ComponentHandle, PhysicalSize};

struct NullSink;
impl VideoSink for NullSink {
    fn present(&self, _frame: PresentedFrame) {}
}

fn indexing(win: &MainWindow, percent: Option<u8>) {
    on_event(
        win,
        &SessionEvent::Player(Event::Indexing { end: 1, percent }),
    );
}

fn card(win: &MainWindow, percent: u8) -> bool {
    ElementHandle::find_by_accessible_label(win, &format!("Opening file… {percent}%"))
        .next()
        .is_some()
}

#[test]
fn the_card_appears_only_for_a_slow_open_and_cancel_closes() {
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
    app.set_tap(move |c| log.lock().unwrap().push(format!("{c:?}")));
    bind_all(&win, &app);
    let s = win.global::<AppState>();

    indexing(&win, Some(0));
    assert!(!s.get_modal_open(), "input is never blocked");
    mock_elapsed_time(Duration::from_millis(200));
    assert!(!s.get_opening_shown());
    indexing(&win, None);
    mock_elapsed_time(Duration::from_millis(200));
    assert!(!s.get_opening() && !s.get_opening_shown());

    indexing(&win, Some(0));
    mock_elapsed_time(Duration::from_millis(350));
    indexing(&win, Some(42));
    assert!(card(&win, 42));
    assert!(!s.get_modal_open());
    s.invoke_opening_cancel();
    assert!(!s.get_opening_shown());
    assert_eq!(sent.lock().unwrap().as_slice(), ["Close"]);
    indexing(&win, Some(43));
    assert!(!s.get_opening(), "late progress stays hidden");

    on_event(&win, &SessionEvent::Player(Event::Opened(Vec::new())));
    indexing(&win, Some(0));
    s.invoke_opening_cancel();
    assert_eq!(sent.lock().unwrap().last().unwrap(), "Undo");

    // An Undo during a folder open would take back an edit, not the read.
    set_folder_opening(true);
    indexing(&win, None);
    indexing(&win, Some(0));
    assert!(s.get_opening() && !s.get_opening_cancellable());
}
