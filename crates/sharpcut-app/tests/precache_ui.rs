use std::time::{Duration, Instant};

use i_slint_backend_testing::{ElementHandle, mock_elapsed_time};
use sharpcut_app::app::{AppDirs, AppHandle};
use sharpcut_app::bind::{bind_all, precache, previews};
use sharpcut_app::{
    AppState, BatchState, JobsState, MainWindow, PrecacheState, WorkingFolderState,
};
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::player::{PresentedFrame, VideoSink};
use sharpcut_testmedia::{Cont, Kind, generate};
use slint::{ComponentHandle, PhysicalSize};

struct NullSink;
impl VideoSink for NullSink {
    fn present(&self, _frame: PresentedFrame) {}
}

fn label(win: &MainWindow, text: &str) -> bool {
    ElementHandle::find_by_accessible_label(win, text)
        .next()
        .is_some()
}

#[test]
fn a_folder_is_cached_and_the_unreadable_files_are_counted() {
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
        std::sync::Arc::new(NullSink),
        Box::new(NullBackend::new()),
        Box::new(|_| {}),
    );
    bind_all(&win, &app);
    let cache = dir.path().join("cache");
    previews::start(&win, cache.clone());
    let media = dir.path().join("media");
    std::fs::create_dir_all(media.join("sub")).unwrap();
    let fixture = generate(Kind::ClosedGop, Cont::Mp4);
    std::fs::copy(&fixture.path, media.join("sub/a.mp4")).unwrap();
    std::fs::write(media.join("junk.mp4"), b"not a video").unwrap();

    let s = win.global::<PrecacheState>();
    win.global::<AppState>().invoke_precache_previews();
    assert!(win.global::<AppState>().get_modal_open());
    precache::choose(&win, media);
    s.set_subfolders(true);
    s.set_parallel(2);
    s.invoke_start();
    assert!(s.get_running());
    let began = Instant::now();
    while s.get_running() {
        assert!(began.elapsed() < Duration::from_secs(60), "never finished");
        std::thread::sleep(Duration::from_millis(20));
        mock_elapsed_time(Duration::from_millis(100));
    }
    assert!(label(&win, "Cached 1 of 2 videos"));
    assert!(!s.get_overflowed());
    assert!(std::fs::read_dir(&cache).unwrap().count() >= 1);

    s.invoke_close();
    assert!(!s.get_shown() && !win.global::<AppState>().get_modal_open());
    previews::stop();
}

#[test]
fn closing_the_quit_question_keeps_the_dialog_under_it_modal() {
    i_slint_backend_testing::init_no_event_loop();
    let win = MainWindow::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let app = AppHandle::start(
        AppDirs {
            config: dir.path().join("cfg"),
            data: dir.path().join("data"),
        },
        std::sync::Arc::new(NullSink),
        Box::new(NullBackend::new()),
        Box::new(|_| {}),
    );
    bind_all(&win, &app);
    let s = win.global::<AppState>();
    let dismiss = || win.global::<JobsState>().invoke_quit_dismissed();

    s.invoke_precache_previews();
    dismiss();
    assert!(s.get_modal_open(), "pre-cache");
    win.global::<PrecacheState>().invoke_close();
    dismiss();
    assert!(!s.get_modal_open());

    win.global::<WorkingFolderState>().set_shown(true);
    dismiss();
    assert!(s.get_modal_open(), "working folder");
    win.global::<WorkingFolderState>().set_shown(false);

    win.global::<BatchState>().set_shown(true);
    dismiss();
    assert!(s.get_modal_open(), "batch");
}
