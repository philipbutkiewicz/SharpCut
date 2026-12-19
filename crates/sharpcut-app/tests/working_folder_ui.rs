use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use i_slint_backend_testing::{ElementHandle, mock_elapsed_time};
use sharpcut_app::app::{AppDirs, AppHandle};
use sharpcut_app::bind::{bind_all, export, on_event, working_folder};
use sharpcut_app::message_text::message_text_in;
use sharpcut_app::{AppState, MainWindow, WorkingFolderState};
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::player::{PresentedFrame, VideoSink};
use sharpcut_engine::project::MediaRef;
use sharpcut_engine::session::{ProjectInfo, SessionEvent, UiCommand};
use sharpcut_engine::settings::Settings;
use sharpcut_engine::{ClipId, MessageKey};
use slint::platform::{Key, WindowEvent};
use slint::{ComponentHandle, PhysicalSize, SharedString};

struct NullSink;
impl VideoSink for NullSink {
    fn present(&self, _frame: PresentedFrame) {}
}

struct Ui {
    win: MainWindow,
    sent: Arc<Mutex<Vec<UiCommand>>>,
    app: AppHandle,
    dir: tempfile::TempDir,
}

impl Drop for Ui {
    fn drop(&mut self) {
        self.app.shutdown();
    }
}

fn settle() {
    slint::platform::update_timers_and_animations();
}

fn info(own: Option<&str>, open: bool) -> SessionEvent {
    SessionEvent::ProjectState(ProjectInfo {
        explicit_path: None,
        clips: if open {
            vec![MediaRef {
                id: ClipId(1),
                path: PathBuf::from("/media/clip.mp4"),
                size: 1,
                mtime_unix_ms: 0,
                duration: None,
            }]
        } else {
            Vec::new()
        },
        needs_relink: false,
        audio_track: None,
        working_folder: own.map(PathBuf::from),
    })
}

fn feed(win: &MainWindow, e: SessionEvent) {
    on_event(win, &e);
    export::on_event(win, &e);
    settle();
}

fn ui(default: Option<&str>, own: Option<&str>) -> Ui {
    i_slint_backend_testing::init_no_event_loop();
    let win = MainWindow::new().unwrap();
    win.window().set_size(PhysicalSize::new(1200, 800));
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
    let sent: Arc<Mutex<Vec<UiCommand>>> = Arc::default();
    let log = sent.clone();
    app.set_tap(move |c| log.lock().unwrap().push(c.clone()));
    bind_all(&win, &app);
    let mut settings = Settings::default();
    settings.export.working_folder = default.map(PathBuf::from);
    feed(&win, SessionEvent::SettingsChanged(settings));
    feed(&win, info(own, true));
    Ui {
        win,
        sent,
        app,
        dir,
    }
}

impl Ui {
    fn s(&self) -> WorkingFolderState<'_> {
        self.win.global::<WorkingFolderState>()
    }

    fn commands(&self) -> Vec<UiCommand> {
        self.sent.lock().unwrap().clone()
    }

    fn applied(&self) -> Vec<Option<PathBuf>> {
        self.commands()
            .into_iter()
            .filter_map(|c| match c {
                UiCommand::SetWorkingFolder(f) => Some(f),
                _ => None,
            })
            .collect()
    }

    fn open(&self) {
        self.win.global::<AppState>().invoke_working_folder();
        settle();
    }

    fn press(&self, text: impl Into<SharedString>) {
        let text = text.into();
        self.win
            .window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        self.win
            .window()
            .dispatch_event(WindowEvent::KeyReleased { text });
        settle();
    }

    fn click(&self, label: &str) {
        let hits: Vec<_> = ElementHandle::find_by_accessible_label(&self.win, label)
            .filter(|e| e.size().width > 0.0)
            .collect();
        assert!(!hits.is_empty(), "no element labelled {label:?}");
        hits.last().unwrap().invoke_accessible_default_action();
        settle();
    }
}

#[test]
fn it_shows_the_effective_folder_and_where_it_comes_from() {
    let ui = ui(Some("/default"), None);
    ui.open();
    let s = ui.s();
    assert!(s.get_shown());
    assert!(ui.win.global::<AppState>().get_modal_open());
    assert_eq!(
        (
            s.get_effective().as_str(),
            s.get_source(),
            s.get_own().as_str()
        ),
        ("/default", 1, "")
    );
    ui.press(Key::Escape);
    assert!(!s.get_shown());

    feed(&ui.win, info(Some("/own"), true));
    ui.open();
    assert_eq!((s.get_effective().as_str(), s.get_source()), ("/own", 0));
    ui.press(Key::Escape);

    feed(&ui.win, info(None, true));
    feed(&ui.win, SessionEvent::SettingsChanged(Settings::default()));
    ui.open();
    assert_eq!((s.get_effective().as_str(), s.get_source()), ("", 2));
}

#[test]
fn applying_sends_the_chosen_folder_and_closes() {
    let ui = ui(None, None);
    ui.open();
    assert!(!ui.s().get_can_apply());
    let folder = ui.dir.path().join("out");
    working_folder::choose(&ui.win, folder.clone());
    settle();
    let s = ui.s();
    assert!(s.get_can_apply());
    assert_eq!(s.get_error().as_str(), "");
    assert_eq!(
        (s.get_effective().to_string(), s.get_source()),
        (folder.display().to_string(), 0)
    );
    ui.click("Apply");
    assert_eq!(ui.applied(), [Some(folder)]);
    assert!(!ui.s().get_shown());
}

#[test]
fn cancel_and_the_x_send_nothing() {
    let ui = ui(None, None);
    ui.open();
    working_folder::choose(&ui.win, ui.dir.path().to_path_buf());
    ui.click("Cancel");
    assert!(!ui.s().get_shown());
    ui.open();
    working_folder::choose(&ui.win, ui.dir.path().to_path_buf());
    ui.click("Close");
    assert!(!ui.s().get_shown());
    assert!(ui.applied().is_empty());
    ui.open();
    assert_eq!(ui.s().get_own().as_str(), "");
}

#[test]
fn a_folder_that_cannot_be_used_shows_the_reason_and_cannot_be_applied() {
    let ui = ui(None, None);
    ui.open();
    let file = ui.dir.path().join("f");
    std::fs::write(&file, b"x").unwrap();
    working_folder::choose(&ui.win, file);
    settle();
    let s = ui.s();
    assert_eq!(
        s.get_error().as_str(),
        message_text_in("en", &MessageKey::WorkingFolderCreateFailed)
    );
    assert!(!s.get_can_apply());
    ui.press(Key::Return);
    assert!(ui.applied().is_empty());
    assert!(s.get_shown());
}

#[test]
fn clearing_falls_back_to_the_default_and_applies_none() {
    let ui = ui(Some("/default"), Some("/own"));
    ui.open();
    assert_eq!(ui.s().get_own().as_str(), "/own");
    ui.click("Clear");
    let s = ui.s();
    assert_eq!(
        (
            s.get_own().as_str(),
            s.get_effective().as_str(),
            s.get_source()
        ),
        ("", "/default", 1)
    );
    assert!(s.get_can_apply());
    ui.click("Apply");
    assert_eq!(ui.applied(), [None]);
}

#[test]
fn closing_the_project_closes_the_dialog() {
    let ui = ui(None, Some("/own"));
    ui.open();
    feed(&ui.win, info(None, false));
    assert!(!ui.s().get_shown());
}

#[test]
fn the_export_dialog_names_the_effective_folder_and_requests_it() {
    let ui = ui(Some("/default"), None);
    let app = ui.win.global::<AppState>();
    app.invoke_export();
    settle();
    assert_eq!(app.get_export_working_folder().as_str(), "/default");
    feed(&ui.win, info(Some("/own"), true));
    assert_eq!(app.get_export_working_folder().as_str(), "/own");
    app.set_export_location(1);
    app.invoke_export_changed();
    mock_elapsed_time(Duration::from_millis(200));
    settle();
    let last = ui
        .commands()
        .into_iter()
        .rev()
        .find_map(|c| match c {
            UiCommand::ExportPrepare(r) => Some(r),
            _ => None,
        })
        .unwrap();
    assert_eq!(last.working_folder, Some(PathBuf::from("/own")));
}
