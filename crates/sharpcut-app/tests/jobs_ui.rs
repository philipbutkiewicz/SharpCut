use std::sync::{Arc, Mutex};

use i_slint_backend_testing::ElementHandle;
use sharpcut_app::app::{AppDirs, AppHandle};
use sharpcut_app::bind::{bind_all, tools};
use sharpcut_app::{AppState, JobsState, MainWindow};
use sharpcut_engine::MessageKey;
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::job::JobId;
use sharpcut_engine::jobs::{JobKind, JobState, JobView, Stage, TaskProgress};
use sharpcut_engine::player::{PresentedFrame, VideoSink};
use sharpcut_engine::tools::ToolEvent;
use slint::platform::WindowEvent;
use slint::{ComponentHandle, LogicalPosition, Model, PhysicalSize};

struct NullSink;
impl VideoSink for NullSink {
    fn present(&self, _frame: PresentedFrame) {}
}

struct Bound {
    win: MainWindow,
    app: AppHandle,
    sent: Arc<Mutex<Vec<String>>>,
    _dir: tempfile::TempDir,
}

impl Bound {
    fn jobs(&self) -> JobsState<'_> {
        self.win.global::<JobsState>()
    }

    fn event(&self, views: Vec<JobView>) {
        tools::on_event(&self.win, &ToolEvent::Jobs(views));
    }

    fn all(&self, label: &str) -> Vec<ElementHandle> {
        ElementHandle::find_by_accessible_label(&self.win, label)
            .filter(|e| e.size().width > 0.0)
            .collect()
    }

    fn toasts(&self) -> Vec<String> {
        let rows = self.win.global::<AppState>().get_toasts();
        rows.iter().map(|t| t.text.to_string()).collect()
    }

    fn click(&self, label: &str) {
        self.all(label)
            .first()
            .unwrap_or_else(|| panic!("no element {label:?}"))
            .invoke_accessible_default_action();
    }

    fn sent(&self, needle: &str) -> usize {
        let sent = self.sent.lock().unwrap();
        sent.iter().filter(|c| c.contains(needle)).count()
    }
}

fn bound() -> Bound {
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
    let sent: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = sent.clone();
    app.set_tap(move |c| log.lock().unwrap().push(format!("{c:?}")));
    bind_all(&win, &app);
    Bound {
        win,
        app,
        sent,
        _dir: dir,
    }
}

fn view(id: u64, state: JobState) -> JobView {
    JobView {
        id: JobId(id),
        kind: JobKind::Remux,
        title: format!("job {id}"),
        state,
        progress: None,
        outputs: Vec::new(),
        error: None,
        warnings: Vec::new(),
        can_retry_software: false,
    }
}

fn running(id: u64, fraction: f32) -> JobView {
    JobView {
        progress: Some(TaskProgress {
            transfer: None,
            fraction,
            stage: Stage::Copying,
            item: 1,
            items: 3,
        }),
        ..view(id, JobState::Running)
    }
}

#[test]
fn rows_follow_events() {
    let b = bound();
    b.jobs().invoke_open();
    b.event(vec![running(1, 0.42), view(2, JobState::Queued)]);
    assert_eq!(b.jobs().get_rows().row_count(), 2);
    assert_eq!(b.all("job 1").len(), 1);
    assert_eq!(b.all("42%").len(), 1);
    assert_eq!(b.all("Copying").len(), 1);
    assert_eq!(b.all("Waiting").len(), 1);
    assert_eq!(b.all("2 jobs, 42%").len(), 0, "chip hidden while open");

    let done = JobView {
        outputs: vec!["/tmp/out.mkv".into()],
        warnings: vec![MessageKey::ExportAvOffset { ms: 7 }],
        ..view(1, JobState::Done)
    };
    let failed = JobView {
        error: Some(MessageKey::ExportCancelled),
        ..view(2, JobState::Failed)
    };
    b.event(vec![done, failed]);
    assert_eq!(b.all("Done").len(), 1);
    assert_eq!(b.all("Show in folder").len(), 1);
    assert_eq!(b.all("Abort").len(), 0);
    let rows = b.jobs().get_rows();
    assert!(rows.row_data(0).unwrap().warnings.contains('7'));
    assert!(!rows.row_data(1).unwrap().error.is_empty());

    b.click("Clear Finished");
    assert_eq!(b.sent("ClearFinished"), 1);
    b.event(vec![view(3, JobState::Queued)]);
    assert_eq!(b.jobs().get_rows().row_count(), 1);
    assert_eq!(b.all("job 1").len(), 0);
    b.app.shutdown();
}

#[test]
fn chip_counts_active_jobs_and_opens_the_panel() {
    let b = bound();
    assert_eq!(b.all("Hide jobs").len(), 0);
    b.event(vec![running(1, 0.5), view(2, JobState::Queued)]);
    b.click("2 jobs, 50%");
    assert_eq!(b.all("Hide jobs").len(), 1);
    b.click("Hide jobs");
    assert_eq!(b.all("Hide jobs").len(), 0);
    b.event(vec![running(1, 0.5)]);
    assert_eq!(b.all("1 job, 50%").len(), 1);
    b.win.global::<AppState>().set_info_dialog(2);
    assert_eq!(b.all("1 job, 50%").len(), 0);
    b.win.global::<AppState>().set_info_dialog(0);
    b.event(vec![view(1, JobState::Done)]);
    assert!(b.all("1 job, 50%").is_empty());
    b.app.shutdown();
}

#[test]
fn panel_is_a_sidebar_on_the_left() {
    let b = bound();
    let left = |label: &str| b.all(label)[0].absolute_position().x;
    assert!(!b.jobs().get_shown());
    assert!(left("Show jobs") < 28.0);
    b.click("Show jobs");
    assert!(b.jobs().get_shown());
    assert!(b.all("Show jobs").is_empty());
    assert!(left("Jobs") < 1.0);
    assert_eq!(b.all("Jobs")[0].size().width, 280.0);
    b.click("Hide jobs");
    assert!(!b.jobs().get_shown());
    b.jobs().invoke_open();
    b.jobs().invoke_open();
    assert!(b.jobs().get_shown(), "open never closes");
    b.app.shutdown();
}

#[test]
fn pill_stays_until_finished_jobs_are_cleared() {
    let b = bound();
    b.event(vec![running(1, 0.5)]);
    b.event(vec![view(1, JobState::Done)]);
    assert_eq!(b.all("Jobs queue finished").len(), 2, "pill and toast");
    assert_eq!(b.toasts(), ["Jobs queue finished"]);
    assert!(b.all("Jobs queue finished")[0].absolute_position().x < 100.0);
    b.click("Jobs queue finished");
    assert!(b.jobs().get_shown());
    assert_eq!(
        b.all("Jobs queue finished").len(),
        1,
        "pill hidden while open"
    );
    b.click("Hide jobs");
    b.event(vec![]);
    assert_eq!(b.all("Jobs queue finished").len(), 1, "only the toast");
    b.app.shutdown();
}

#[test]
fn finished_text_counts_failures() {
    let b = bound();
    b.event(vec![running(1, 0.5), view(2, JobState::Queued)]);
    b.event(vec![view(1, JobState::Failed), running(2, 0.1)]);
    assert!(b.toasts().is_empty());
    b.event(vec![view(1, JobState::Failed), view(2, JobState::Done)]);
    assert_eq!(b.toasts(), ["Jobs queue finished, 1 failed"]);
    assert!(
        b.win
            .global::<AppState>()
            .get_toasts()
            .row_data(0)
            .unwrap()
            .error
    );
    // Repeated events say nothing more.
    b.event(vec![view(1, JobState::Failed), view(2, JobState::Done)]);
    assert_eq!(b.toasts().len(), 1);
    // The pill speaks for the list, the toast for the last run.
    b.event(vec![view(1, JobState::Failed), running(3, 0.1)]);
    b.event(vec![view(1, JobState::Failed), view(3, JobState::Done)]);
    assert_eq!(
        b.toasts(),
        ["Jobs queue finished, 1 failed", "Jobs queue finished"]
    );
    assert_eq!(b.all("Jobs queue finished, 1 failed").len(), 2);
    b.app.shutdown();
}

#[test]
fn draining_again_does_not_stack_toasts() {
    let b = bound();
    for id in 1..4 {
        b.event(vec![running(id, 0.5)]);
        b.event(vec![view(id, JobState::Done)]);
    }
    assert_eq!(b.toasts(), ["Jobs queue finished"]);
    b.app.shutdown();
}

#[test]
fn cancelling_everything_is_silent() {
    let b = bound();
    b.event(vec![running(1, 0.5), view(2, JobState::Queued)]);
    b.event(vec![
        view(1, JobState::Cancelled),
        view(2, JobState::Cancelled),
    ]);
    assert!(b.toasts().is_empty());
    assert_eq!(b.all("Jobs queue finished").len(), 1, "the pill stays");
    // One that finished is still news.
    b.event(vec![running(3, 0.5), view(4, JobState::Queued)]);
    b.event(vec![view(3, JobState::Done), view(4, JobState::Cancelled)]);
    assert_eq!(b.toasts(), ["Jobs queue finished"]);
    b.app.shutdown();
}

#[test]
fn cancel_sends_command_once() {
    let b = bound();
    b.jobs().invoke_open();
    b.event(vec![running(4, 0.1)]);
    b.click("Abort");
    assert!(b.jobs().get_rows().row_data(0).unwrap().cancelling);
    for e in b.all("Aborting") {
        e.invoke_accessible_default_action();
    }
    b.jobs().invoke_cancel(4);
    b.event(vec![running(4, 0.2)]);
    assert!(b.jobs().get_rows().row_data(0).unwrap().cancelling);
    assert_eq!(b.sent("CancelJob(JobId(4))"), 1);
    b.app.shutdown();
}

#[test]
fn retry_button_only_when_offered() {
    let b = bound();
    b.jobs().invoke_open();
    let failed = |retry| JobView {
        can_retry_software: retry,
        ..view(5, JobState::Failed)
    };
    b.event(vec![failed(false)]);
    assert!(b.all("Retry with Software").is_empty());
    b.event(vec![failed(true)]);
    b.click("Retry with Software");
    assert_eq!(b.sent("RetrySoftware(JobId(5))"), 1);
    b.event(vec![failed(true)]);
    assert!(b.all("Retry with Software").is_empty());
    b.app.shutdown();
}

#[test]
fn quit_with_running_job_asks() {
    let b = bound();
    b.event(vec![view(1, JobState::Queued)]);
    assert!(!tools::may_quit(&b.win));
    assert!(b.win.global::<AppState>().get_modal_open());
    assert_eq!(
        b.all("Jobs are not finished. Quit and abort them?").len(),
        1
    );
    b.click("Cancel");
    assert!(!b.win.global::<AppState>().get_modal_open());
    assert!(
        b.all("Jobs are not finished. Quit and abort them?")
            .is_empty()
    );
    assert_eq!(b.sent("CancelAllJobs"), 0);

    assert!(!tools::may_quit(&b.win));
    assert!(!tools::may_quit(&b.win));
    b.win.window().dispatch_event(WindowEvent::KeyPressed {
        text: slint::platform::Key::Escape.into(),
    });
    assert!(!b.win.global::<AppState>().get_modal_open());

    b.event(vec![running(1, 0.3)]);
    assert!(!tools::may_quit(&b.win));
    b.click("Quit");
    assert_eq!(b.sent("CancelAllJobs"), 1);
    b.app.shutdown();
}

fn paused(id: u64) -> JobView {
    JobView {
        state: JobState::Paused,
        ..running(id, 0.3)
    }
}

#[test]
fn jobs_pause_resume_and_abort() {
    let b = bound();
    b.jobs().invoke_open();
    b.event(vec![running(1, 0.3)]);
    b.click("Pause");
    assert_eq!(b.sent("PauseJob(JobId(1))"), 1);
    b.event(vec![paused(1)]);
    assert_eq!(b.all("Paused").len(), 1);
    assert_eq!(b.all("30%").len(), 1);
    assert!(b.all("Pause").is_empty());
    b.click("Resume");
    assert_eq!(b.sent("ResumeJob(JobId(1))"), 1);
    b.click("Abort");
    assert_eq!(b.sent("CancelJob(JobId(1))"), 1);
    assert_eq!(b.all("Aborting").len(), 1);
    b.app.shutdown();
}

#[test]
fn the_queue_pauses_resumes_and_aborts() {
    let b = bound();
    b.jobs().invoke_open();
    assert!(b.all("Pause all").is_empty() && b.all("Abort all").is_empty());
    b.event(vec![running(1, 0.3), view(2, JobState::Queued)]);
    b.click("Pause all");
    assert_eq!(b.sent("PauseAllJobs"), 1);
    b.event(vec![paused(1), view(2, JobState::Paused)]);
    assert!(b.all("Pause all").is_empty());
    b.click("Resume all");
    assert_eq!(b.sent("ResumeAllJobs"), 1);
    b.click("Abort all");
    assert_eq!(b.sent("CancelAllJobs"), 1);
    b.click("Hide jobs");
    assert_eq!(b.all("2 jobs, paused").len(), 1);
    b.app.shutdown();
}

#[test]
fn quit_with_paused_jobs_asks() {
    let b = bound();
    b.event(vec![paused(1)]);
    assert!(!tools::may_quit(&b.win));
    assert_eq!(
        b.all("Jobs are not finished. Quit and abort them?").len(),
        1
    );
    b.click("Quit");
    assert_eq!(b.sent("CancelAllJobs"), 1);
    b.app.shutdown();
}

#[test]
fn quit_idle_does_not() {
    let b = bound();
    assert!(tools::may_quit(&b.win));
    b.event(vec![
        view(1, JobState::Done),
        view(2, JobState::Failed),
        view(3, JobState::Cancelled),
    ]);
    assert!(tools::may_quit(&b.win));
    assert!(!b.win.global::<AppState>().get_modal_open());
    b.app.shutdown();
}

#[test]
fn progress_update_keeps_scroll_position() {
    let b = bound();
    b.jobs().invoke_open();
    let views = |f| {
        let mut v = vec![running(1, f)];
        v.extend((2..30).map(|i| view(i, JobState::Queued)));
        v
    };
    b.event(views(0.1));
    let model = b.jobs().get_rows();
    let y = || b.all("job 3")[0].absolute_position().y;
    let before = y();
    let position = LogicalPosition::new(100.0, 300.0);
    b.win
        .window()
        .dispatch_event(WindowEvent::PointerMoved { position });
    b.win.window().dispatch_event(WindowEvent::PointerScrolled {
        position,
        delta_x: 0.0,
        delta_y: -90.0,
    });
    let scrolled = y();
    assert!(scrolled < before, "{scrolled} {before}");
    b.event(views(0.6));
    assert_eq!(y(), scrolled);
    assert!(b.jobs().get_rows() == model);
    assert_eq!(model.row_data(0).unwrap().progress, 0.6);
    b.app.shutdown();
}
