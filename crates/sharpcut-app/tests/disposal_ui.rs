use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use i_slint_backend_testing::ElementHandle;
use sharpcut_app::app::{AppDirs, AppHandle};
use sharpcut_app::bind::{bind_all, on_event};
use sharpcut_app::{AppState, DisposalState, MainWindow};
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::disposal::{Candidate, Keep, Removal, RemovalResult};
use sharpcut_engine::player::{PresentedFrame, VideoSink};
use sharpcut_engine::session::{Confirm, DisposalCommand, DisposalEvent, SessionEvent, UiCommand};
use slint::platform::WindowEvent;
use slint::{ComponentHandle, Model, PhysicalSize};

struct NullSink;
impl VideoSink for NullSink {
    fn present(&self, _frame: PresentedFrame) {}
}

struct Ui {
    win: MainWindow,
    sent: Arc<Mutex<Vec<UiCommand>>>,
    app: AppHandle,
    _dir: tempfile::TempDir,
}

impl Drop for Ui {
    fn drop(&mut self) {
        self.app.shutdown();
    }
}

fn ui() -> Ui {
    thread_local!(static INIT: std::sync::Once = const { std::sync::Once::new() });
    INIT.with(|o| o.call_once(i_slint_backend_testing::init_no_event_loop));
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
    let sent: Arc<Mutex<Vec<UiCommand>>> = Arc::default();
    let log = sent.clone();
    app.set_tap(move |c| log.lock().unwrap().push(c.clone()));
    bind_all(&win, &app);
    Ui {
        win,
        sent,
        app,
        _dir: dir,
    }
}

fn confirm(run: u64, names: &[&str], permanent: usize) -> Box<Confirm> {
    Box::new(Confirm {
        run,
        title: "job".into(),
        files: names
            .iter()
            .map(|n| Candidate {
                path: PathBuf::from(format!("/media/{n}")),
                size: 1_000_000,
                mtime: None,
            })
            .collect(),
        kept: vec![(PathBuf::from("/media/kept.mp4"), Keep::Open)],
        permanent: (0..permanent)
            .map(|i| PathBuf::from(format!("/net/{i}.mp4")))
            .collect(),
    })
}

impl Ui {
    fn disposal(&self) -> DisposalState<'_> {
        self.win.global::<DisposalState>()
    }

    fn event(&self, e: DisposalEvent) {
        on_event(&self.win, &SessionEvent::Disposal(e));
    }

    fn visible(&self, label: &str) -> Vec<ElementHandle> {
        ElementHandle::find_by_accessible_label(&self.win, label)
            .filter(|e| e.size().width > 0.0)
            .collect()
    }

    fn click(&self, label: &str) {
        self.visible(label)
            .first()
            .unwrap_or_else(|| panic!("no element {label:?}"))
            .invoke_accessible_default_action();
    }

    fn answers(&self) -> Vec<(u64, bool)> {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .filter_map(|c| match c {
                UiCommand::Disposal(DisposalCommand::Answer { run, delete }) => {
                    Some((*run, *delete))
                }
                _ => None,
            })
            .collect()
    }

    fn toasts(&self) -> Vec<String> {
        let rows = self.win.global::<AppState>().get_toasts();
        rows.iter().map(|t| t.text.to_string()).collect()
    }
}

#[test]
fn the_question_lists_the_files_and_delete_answers_yes() {
    let ui = ui();
    ui.event(DisposalEvent::Confirm(confirm(7, &["a.mp4", "b.mp4"], 0)));
    assert!(ui.disposal().get_asking());
    assert!(ui.win.global::<AppState>().get_modal_open());
    assert_eq!(ui.disposal().get_count(), 2);
    assert_eq!(ui.disposal().get_files().row_count(), 2);
    assert_eq!(ui.disposal().get_kept().row_count(), 1);
    assert!(!ui.visible("Delete source files?").is_empty());
    assert!(ui.answers().is_empty(), "nothing is sent before the answer");
    ui.click("Delete");
    assert_eq!(ui.answers(), vec![(7, true)]);
    assert!(!ui.disposal().get_asking());
    assert!(!ui.win.global::<AppState>().get_modal_open());
}

#[test]
fn cancel_and_x_and_escape_answer_no() {
    for how in ["Cancel", "Close", "Escape"] {
        let ui = ui();
        ui.event(DisposalEvent::Confirm(confirm(3, &["a.mp4"], 0)));
        if how == "Escape" {
            ui.win.window().dispatch_event(WindowEvent::KeyPressed {
                text: slint::platform::Key::Escape.into(),
            });
            ui.win.window().dispatch_event(WindowEvent::KeyReleased {
                text: slint::platform::Key::Escape.into(),
            });
        } else {
            ui.click(how);
        }
        assert_eq!(ui.answers(), vec![(3, false)], "{how}");
        assert!(!ui.disposal().get_asking(), "{how}");
    }
}

#[test]
fn files_without_a_trash_are_called_out() {
    let ui = ui();
    ui.event(DisposalEvent::Confirm(confirm(1, &["a.mp4", "b.mp4"], 2)));
    assert_eq!(ui.disposal().get_permanent(), 2);
}

#[test]
fn the_question_says_that_a_refused_file_is_deleted() {
    let refused = "Files the trash refuses are deleted permanently.";
    for (permanent, shown) in [(0, 1), (1, 1), (2, 0)] {
        let ui = ui();
        ui.event(DisposalEvent::Confirm(confirm(
            1,
            &["a.mp4", "b.mp4"],
            permanent,
        )));
        assert_eq!(
            ui.visible(refused).len(),
            shown,
            "{permanent} without a trash"
        );
    }
}

#[test]
fn a_second_question_waits_for_the_first() {
    let ui = ui();
    ui.event(DisposalEvent::Confirm(confirm(1, &["a.mp4"], 0)));
    ui.event(DisposalEvent::Confirm(confirm(2, &["b.mp4", "c.mp4"], 0)));
    assert_eq!(ui.disposal().get_waiting(), 1);
    assert_eq!(ui.disposal().get_count(), 1);
    ui.click("Cancel");
    assert_eq!(ui.disposal().get_count(), 2);
    assert!(ui.disposal().get_asking());
    assert_eq!(ui.disposal().get_waiting(), 0);
    ui.click("Delete");
    assert_eq!(ui.answers(), vec![(1, false), (2, true)]);
}

#[test]
fn a_question_waits_while_another_dialog_is_open_until_reviewed() {
    let ui = ui();
    ui.win.global::<AppState>().set_url_dialog_open(true);
    ui.event(DisposalEvent::Confirm(confirm(5, &["a.mp4"], 0)));
    assert!(!ui.disposal().get_asking());
    assert_eq!(ui.disposal().get_waiting(), 1);
    ui.disposal().invoke_review();
    assert!(ui.disposal().get_asking());
}

fn removed(results: Vec<(&str, Removal)>) -> DisposalEvent {
    DisposalEvent::Removed {
        title: "job".into(),
        results: results
            .into_iter()
            .map(|(n, result)| RemovalResult {
                path: PathBuf::from(format!("/media/{n}")),
                result,
            })
            .collect(),
        kept: Vec::new(),
    }
}

#[test]
fn a_clean_removal_is_a_toast() {
    let ui = ui();
    ui.event(removed(vec![
        ("a.mp4", Removal::Trashed),
        ("b.mp4", Removal::Trashed),
    ]));
    assert!(!ui.disposal().get_reporting());
    assert_eq!(ui.toasts(), vec!["2 source files removed".to_string()]);
}

#[test]
fn a_failure_is_listed_per_file() {
    let ui = ui();
    ui.event(removed(vec![
        ("a.mp4", Removal::Trashed),
        ("b.mp4", Removal::Failed("Permission denied".into())),
        ("c.mp4", Removal::Kept(Keep::Open)),
    ]));
    assert!(ui.disposal().get_reporting());
    assert_eq!(ui.disposal().get_rows().row_count(), 3);
    assert_eq!(ui.disposal().get_report_count(), 1);
    assert!(!ui.visible("Failed: Permission denied").is_empty());
    assert!(!ui.visible("Open in the editor").is_empty());
    ui.click("Close");
    assert!(!ui.disposal().get_reporting());
    assert!(!ui.win.global::<AppState>().get_modal_open());
}

#[test]
fn a_file_deleted_for_good_is_told_apart_from_a_trashed_one() {
    let ui = ui();
    ui.event(removed(vec![
        ("a.mp4", Removal::Trashed),
        ("b.mp4", Removal::Deleted),
    ]));
    assert!(ui.disposal().get_reporting());
    assert_eq!(ui.disposal().get_report_count(), 2);
    assert!(!ui.visible("Moved to the trash").is_empty());
    assert!(!ui.visible("Deleted").is_empty());
}

#[test]
fn a_saved_list_is_a_toast_and_a_failed_one_a_dialog() {
    let ui = ui();
    ui.event(DisposalEvent::Listed {
        title: "job".into(),
        list: PathBuf::from("/out/a-delete-list.txt"),
        count: 2,
        kept: Vec::new(),
    });
    assert_eq!(
        ui.toasts(),
        vec!["Delete list saved: a-delete-list.txt".to_string()]
    );
    ui.event(DisposalEvent::ListFailed {
        title: "job".into(),
        error: "Read-only file system".into(),
    });
    assert!(ui.disposal().get_reporting());
}

#[test]
fn nothing_qualifying_says_why() {
    let ui = ui();
    ui.event(DisposalEvent::NoneLeft {
        title: "job".into(),
        kept: vec![
            (PathBuf::from("/media/a.mp4"), Keep::Unfinished),
            (PathBuf::from("/media/b.mp4"), Keep::Damaged),
        ],
    });
    assert!(ui.disposal().get_reporting());
    assert!(!ui.visible("Not every job that used it finished").is_empty());
    assert!(!ui.visible("A source is damaged or cut short").is_empty());
}
