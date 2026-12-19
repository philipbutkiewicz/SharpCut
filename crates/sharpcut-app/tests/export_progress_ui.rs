use std::sync::{Arc, Mutex};

use i_slint_backend_testing::ElementHandle;
use sharpcut_app::app::{AppDirs, AppHandle};
use sharpcut_app::bind::bind_all;
use sharpcut_app::bind::export_progress::{on_event, reveal_command};
use sharpcut_app::{AppState, ExportResultRow, JobsState, MainWindow};
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::export::types::{ExportProgress, ExportReport, PartResult, Phase};
use sharpcut_engine::job::JobId;
use sharpcut_engine::jobs::{JobKind, JobState, JobView};
use sharpcut_engine::player::{PresentedFrame, VideoSink};
use sharpcut_engine::session::SessionEvent;
use sharpcut_engine::tools::ToolEvent;
use sharpcut_engine::{ClipId, MessageKey, Rgb, Segment, SegmentId, TIMELINE_BASE};
use sharpcut_media::Timestamp;
use slint::{ComponentHandle, Model, PhysicalSize};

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
    fn state(&self) -> AppState<'_> {
        self.win.global::<AppState>()
    }

    fn rows(&self) -> Vec<ExportResultRow> {
        self.state().get_export_results().iter().collect()
    }

    fn progress(&self, output: usize, fraction: f32, phase: Phase) {
        on_event(
            &self.win,
            &SessionEvent::ExportProgress(
                JobId(1),
                ExportProgress {
                    output,
                    outputs_total: 2,
                    fraction,
                    phase,
                },
            ),
        );
    }

    fn done(&self, report: ExportReport) {
        on_event(&self.win, &SessionEvent::ExportDone(None, report));
    }

    fn find(&self, label: &str) -> Option<ElementHandle> {
        ElementHandle::find_by_accessible_label(&self.win, label).find(|e| e.size().width > 0.0)
    }

    fn click(&self, label: &str) {
        self.find(label)
            .unwrap_or_else(|| panic!("no element {label:?}"))
            .invoke_accessible_default_action();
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

fn segment(id: u64, name: &str) -> Segment {
    Segment {
        id: SegmentId(id),
        clip: ClipId(1),
        start: Timestamp::new(0, TIMELINE_BASE),
        end: None,
        name: name.into(),
        color: Rgb(1, 2, 3),
    }
}

fn progress_of(b: &Bound, job: u64, fraction: f32) {
    on_event(
        &b.win,
        &SessionEvent::ExportProgress(
            JobId(job),
            ExportProgress {
                output: 0,
                outputs_total: 1,
                fraction,
                phase: Phase::Copying,
            },
        ),
    );
}

fn queued(b: &Bound, job: u64) {
    on_event(&b.win, &SessionEvent::ExportQueued(JobId(job)));
}

fn done_of(b: &Bound, job: u64) {
    let event = SessionEvent::ExportDone(Some(JobId(job)), ExportReport::sample());
    on_event(&b.win, &event);
}

fn toasts(b: &Bound) -> Vec<String> {
    let toasts = b.state().get_toasts();
    toasts.iter().map(|t| t.text.to_string()).collect()
}

#[test]
fn a_queued_export_shows_waiting() {
    let b = bound();
    queued(&b, 4);
    assert!(b.state().get_export_progress_open());
    assert!(b.find("Waiting").is_some());
    progress_of(&b, 4, 0.5);
    assert!(b.find("Waiting").is_none());
    assert!(b.find("Copying").is_some());
    b.app.shutdown();
}

#[test]
fn run_in_background_ignores_later_progress() {
    let b = bound();
    queued(&b, 1);
    progress_of(&b, 1, 0.1);
    b.click("Run in Background");
    assert!(!b.state().get_export_progress_open());
    progress_of(&b, 1, 0.5);
    assert!(!b.state().get_export_progress_open());

    // The next export has the dialog, and the first one's end is only a toast.
    queued(&b, 2);
    progress_of(&b, 2, 0.25);
    done_of(&b, 1);
    assert!(!b.state().get_export_done());
    assert_eq!(b.state().get_export_progress(), 0.25);
    assert_eq!(toasts(&b), ["2 files exported"]);
    done_of(&b, 2);
    assert!(b.state().get_export_done());
    assert!(b.find("Run in Background").is_none());
    b.app.shutdown();
}

#[test]
fn run_in_background_before_the_job_is_queued() {
    let b = bound();
    b.state().set_export_progress_open(true);
    b.click("Run in Background");
    queued(&b, 3);
    progress_of(&b, 3, 0.5);
    assert!(!b.state().get_export_progress_open());
    done_of(&b, 3);
    assert!(!b.state().get_export_progress_open());
    assert_eq!(toasts(&b).len(), 1);
    b.app.shutdown();
}

#[test]
fn cancelling_a_second_start_is_not_taken_for_the_first() {
    let b = bound();
    // The first is still reading its source when it goes to the background.
    b.state().set_export_progress_open(true);
    b.click("Run in Background");
    b.state().set_export_progress_open(true);
    b.done(ExportReport {
        cancelled: true,
        outputs: Vec::new(),
        ..ExportReport::sample()
    });
    assert!(b.state().get_export_done());
    assert!(toasts(&b).is_empty());
    queued(&b, 1);
    done_of(&b, 1);
    assert_eq!(toasts(&b).len(), 1);
    b.app.shutdown();
}

#[test]
fn progress_event_updates_bar_and_text() {
    let b = bound();
    b.progress(0, 0.25, Phase::Copying);
    assert!(b.state().get_export_progress_open());
    assert_eq!(b.state().get_export_progress(), 0.25);
    assert!(b.find("Output 1 / 2").is_some());
    assert!(b.find("25%").is_some());
    assert!(b.find("Copying").is_some());
    b.progress(1, 0.75, Phase::Reencoding);
    assert!(b.find("Output 2 / 2").is_some());
    assert!(b.find("Re-encoding").is_some());
    b.progress(1, 1.0, Phase::Finalizing);
    assert!(b.find("Finalizing").is_some());
    assert!(b.find("Show in folder").is_none());
    b.app.shutdown();
}

#[test]
fn a_single_output_shows_only_the_percentage() {
    let b = bound();
    on_event(
        &b.win,
        &SessionEvent::ExportProgress(
            JobId(1),
            ExportProgress {
                output: 0,
                outputs_total: 1,
                fraction: 0.428,
                phase: Phase::Copying,
            },
        ),
    );
    assert!(b.find("42%").is_some());
    assert!(b.find("Output 1 / 1").is_none());
    b.app.shutdown();
}

#[test]
fn cancel_click_sends_command_once() {
    let b = bound();
    b.progress(0, 0.1, Phase::Copying);
    b.click("Cancel");
    assert!(b.state().get_export_cancelling());
    assert!(b.find("Cancel").is_none());
    assert_eq!(
        b.find("Cancelling").unwrap().accessible_enabled(),
        Some(false)
    );
    b.state().invoke_export_cancel();
    b.progress(0, 0.2, Phase::Copying);
    assert!(b.state().get_export_cancelling());
    assert_eq!(*b.sent.lock().unwrap(), ["ExportCancel"]);
    b.app.shutdown();
}

#[test]
fn done_event_lists_method_per_segment() {
    let b = bound();
    on_event(
        &b.win,
        &SessionEvent::SegmentsChanged(vec![segment(1, "Intro"), segment(2, "")], None),
    );
    b.done(ExportReport::sample());
    assert!(b.state().get_export_done());
    let rows = b.rows();
    let names: Vec<_> = rows.iter().map(|r| r.name.to_string()).collect();
    assert_eq!(
        names,
        ["Intro · clip-1.mp4", "", "Segment 2 · clip-2.mp4", ""]
    );
    assert!(
        b.find("Moved to keyframe, starts at 00:00:08.000")
            .is_some()
    );
    assert!(b.find("Stream copy, starts at 00:00:20.000").is_some());
    assert!(b.find("Audio starts 12 ms off from the video").is_some());
    assert_eq!(b.state().get_export_summary(), "2 files exported");
    assert!(b.find("Show in folder").is_some());
    assert!(b.find("Close").is_some());
    assert!(b.find("Cancel").is_none());
    b.app.shutdown();
}

#[test]
fn cancelled_report_lists_finished_files_and_says_cancelled() {
    let b = bound();
    let mut report = ExportReport::sample();
    report.cancelled = true;
    report.outputs[1].parts[0].1 = PartResult::Skipped;
    b.done(report);
    let rows = b.rows();
    assert_eq!(rows[0].name, "clip-1.mp4");
    assert!(rows[0].ok);
    let skipped = rows.iter().find(|r| r.name == "clip-2.mp4").unwrap();
    assert!(!skipped.ok);
    assert!(b.find("Not exported").is_some());
    assert_eq!(
        b.state().get_export_summary(),
        "Export cancelled\n1 file exported"
    );
    b.app.shutdown();
}

#[test]
fn failed_part_shows_message_and_other_rows_stay_ok() {
    let b = bound();
    let mut report = ExportReport::sample();
    report.outputs[0].parts[0].1 = PartResult::Failed(MessageKey::ExportMuxFailed);
    b.done(report);
    let rows = b.rows();
    assert!(!rows[0].ok);
    assert!(rows[1..].iter().all(|r| r.ok));
    assert!(b.find("The output file could not be written").is_some());
    assert_eq!(b.state().get_export_summary(), "1 file exported");
    b.app.shutdown();
}

#[test]
fn disk_full_error_text() {
    let b = bound();
    b.done(ExportReport {
        outputs: Vec::new(),
        cancelled: false,
        error: Some(MessageKey::ExportDiskFull),
        warnings: Vec::new(),
    });
    assert_eq!(
        b.state().get_export_summary(),
        "The disk is full\n0 files exported"
    );
    assert!(b.find("Show in folder").is_none());
    b.app.shutdown();
}

#[test]
fn close_clears_models() {
    let b = bound();
    b.progress(0, 0.5, Phase::Copying);
    b.click("Cancel");
    b.done(ExportReport::sample());
    b.click("Close");
    let s = b.state();
    assert!(!s.get_export_progress_open());
    assert!(!s.get_export_done());
    assert!(!s.get_export_cancelling());
    assert_eq!(s.get_export_progress(), 0.0);
    assert_eq!(s.get_export_progress_text(), "");
    assert_eq!(s.get_export_summary(), "");
    assert_eq!(s.get_export_results().row_count(), 0);
    b.app.shutdown();
}

#[test]
fn reveal_selects_the_file_in_the_file_manager() {
    let cmd = reveal_command(std::path::Path::new("/out/a b.mp4"));
    let text = format!("{cmd:?}");
    // xdg-open cannot select a file, so Linux opens its folder.
    #[cfg(target_os = "linux")]
    assert_eq!(text, r#""xdg-open" "/out""#);
    #[cfg(not(target_os = "linux"))]
    assert!(text.contains("a b.mp4"), "{text}");
    #[cfg(target_os = "macos")]
    assert_eq!(text, r#""open" "-R" "/out/a b.mp4""#);
}

#[test]
fn a_log_warning_is_listed_after_the_outputs() {
    let b = bound();
    let mut report = ExportReport::sample();
    report.warnings = vec![MessageKey::ExportLogFailed {
        name: "clip-1.mp4".into(),
    }];
    b.done(report);
    let last = b.rows().pop().unwrap();
    assert!(last.ok);
    assert!(b.find("Could not write the log for clip-1.mp4").is_some());
    b.app.shutdown();
}

#[test]
fn show_in_folder_needs_a_finished_file() {
    let b = bound();
    let mut report = ExportReport::sample();
    report.cancelled = true;
    for output in &mut report.outputs {
        for part in &mut output.parts {
            part.1 = PartResult::Skipped;
        }
    }
    b.done(report);
    assert!(b.find("Close").is_some());
    assert!(b.find("Show in folder").is_none());
    b.app.shutdown();
}

fn jobs(job: u64, can_retry_software: bool) -> SessionEvent {
    SessionEvent::Tools(ToolEvent::Jobs(vec![JobView {
        id: JobId(job),
        kind: JobKind::Export,
        title: "a.mp4".into(),
        state: JobState::Failed,
        progress: None,
        outputs: Vec::new(),
        error: None,
        warnings: Vec::new(),
        can_retry_software,
    }]))
}

#[test]
fn a_failed_hardware_encode_offers_retry_in_the_result() {
    let b = bound();
    queued(&b, 1);
    done_of(&b, 1);
    on_event(&b.win, &jobs(1, false));
    assert!(b.find("Retry with Software").is_none());
    on_event(&b.win, &jobs(1, true));
    b.click("Retry with Software");
    assert!(!b.state().get_export_progress_open());
    assert!(b.win.global::<JobsState>().get_shown());
    let sent = b.sent.lock().unwrap().clone();
    assert!(sent.iter().any(|c| c.contains("RetrySoftware")), "{sent:?}");
    b.app.shutdown();
}

#[test]
fn a_paused_export_says_so_until_resumed() {
    let b = bound();
    let paused = |job| {
        let mut event = jobs(job, false);
        if let SessionEvent::Tools(ToolEvent::Jobs(views)) = &mut event {
            views[0].state = JobState::Paused;
        }
        event
    };
    // A held queue reports the job before the export names it.
    on_event(&b.win, &paused(4));
    queued(&b, 4);
    assert!(b.find("Paused").is_some());
    assert!(b.find("Waiting").is_none());
    let mut event = jobs(4, false);
    if let SessionEvent::Tools(ToolEvent::Jobs(views)) = &mut event {
        views[0].state = JobState::Running;
    }
    on_event(&b.win, &event);
    assert!(b.find("Paused").is_none());
    assert!(b.find("Waiting").is_some());
    progress_of(&b, 4, 0.5);
    on_event(&b.win, &paused(4));
    assert!(b.find("Paused").is_some());
    assert!(b.find("Copying").is_none());
    b.app.shutdown();
}
