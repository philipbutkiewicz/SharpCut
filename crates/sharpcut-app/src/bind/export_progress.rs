use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use sharpcut_engine::export::types::{ExportReport, OutputResult, PartResult, Phase};
use sharpcut_engine::job::JobId;
use sharpcut_engine::jobs::JobState;
use sharpcut_engine::session::{SessionEvent, UiCommand};
use sharpcut_engine::tools::{ToolCommand, ToolEvent};
use sharpcut_engine::{MessageKey, Segment, SegmentId};
use sharpcut_media::export::VideoMethod;
use slint::{ComponentHandle, ModelRc, VecModel};

use super::state;
use crate::app::AppHandle;
use crate::message_text::message_text;
use crate::timeline_model::display_name;
use crate::ui_bridge::format_time;
use crate::{AppState, ExportResultRow, JobsState, MainWindow};

#[derive(Default)]
struct View {
    /// The job the dialog shows, once known.
    job: Option<JobId>,
    background: HashSet<JobId>,
    /// Sent to the background before their job id arrived.
    unnamed: usize,
    segments: Vec<Segment>,
    reveal: Option<PathBuf>,
    /// The job whose result is shown.
    result: Option<JobId>,
    /// Paused jobs, the dialog's own perhaps not yet named.
    paused: HashSet<JobId>,
}

thread_local! {
    static VIEW: RefCell<View> = RefCell::new(View::default());
}

pub fn bind_export_progress(win: &MainWindow, app: &AppHandle) {
    let s = state(win);

    let (a, weak) = (app.clone(), win.as_weak());
    s.on_export_cancel(move || {
        let Some(win) = weak.upgrade() else { return };
        let s = state(&win);
        if !s.get_export_cancelling() && !s.get_export_done() {
            s.set_export_cancelling(true);
            a.send(UiCommand::ExportCancel);
        }
    });

    let weak = win.as_weak();
    s.on_export_progress_close(move || {
        if let Some(win) = weak.upgrade() {
            let s = state(&win);
            VIEW.with_borrow_mut(|v| match (s.get_export_done(), v.job.take()) {
                (false, Some(job)) => {
                    v.background.insert(job);
                }
                (false, None) => v.unnamed += 1,
                (true, _) => {}
            });
            clear(&s);
        }
    });

    let (a, weak) = (app.clone(), win.as_weak());
    s.on_export_retry(move || {
        let Some(win) = weak.upgrade() else { return };
        // The retry is a new job: the Jobs panel follows it.
        if let Some(job) = VIEW.with_borrow(|v| v.result) {
            a.send(UiCommand::Tools(ToolCommand::RetrySoftware(job)));
            win.global::<JobsState>().invoke_open();
        }
        clear(&state(&win));
    });

    s.on_export_reveal(|| {
        if let Some(path) = VIEW.with_borrow(|v| v.reveal.clone()) {
            reveal(&path);
        }
    });
}

/// Shows a file in the system's file manager.
pub fn reveal(path: &Path) {
    #[cfg(target_os = "linux")]
    crate::linux::show_in_folder(path);
    #[cfg(not(target_os = "linux"))]
    if let Ok(mut child) = reveal_command(path).spawn() {
        std::thread::spawn(move || child.wait());
    }
}

#[cfg(target_os = "macos")]
pub fn reveal_command(path: &Path) -> Command {
    let mut c = Command::new("open");
    c.arg("-R").arg(path);
    c
}

#[cfg(windows)]
pub fn reveal_command(path: &Path) -> Command {
    use std::os::windows::process::CommandExt;
    let mut c = Command::new("explorer");
    // explorer only accepts the quotes around the path, not around the whole switch.
    c.raw_arg(format!("/select,\"{}\"", path.display()));
    c
}

/// Only for a desktop without a file manager on the bus: cannot select the file.
#[cfg(not(any(target_os = "macos", windows)))]
pub fn reveal_command(path: &Path) -> Command {
    let mut c = Command::new("xdg-open");
    c.arg(path.parent().unwrap_or(path));
    c
}

fn clear(s: &AppState) {
    s.set_export_progress_open(false);
    reset(s);
    VIEW.with_borrow_mut(|v| v.reveal = None);
}

fn reset(s: &AppState) {
    s.set_export_done(false);
    s.set_export_can_reveal(false);
    s.set_export_can_retry(false);
    VIEW.with_borrow_mut(|v| v.result = None);
    s.set_export_cancelling(false);
    s.set_export_paused(false);
    s.set_export_progress(0.0);
    s.set_export_progress_text(Default::default());
    s.set_export_summary(Default::default());
    s.set_export_results(ModelRc::default());
}

pub fn on_event(win: &MainWindow, event: &SessionEvent) {
    let s = state(win);
    match event {
        SessionEvent::SegmentsChanged(segments, _) => {
            VIEW.with_borrow_mut(|v| v.segments = segments.clone());
        }
        SessionEvent::ExportQueued(id) => {
            let hidden = VIEW.with_borrow_mut(|v| {
                if v.unnamed > 0 {
                    v.unnamed -= 1;
                    v.background.insert(*id);
                    return true;
                }
                v.job = Some(*id);
                false
            });
            if hidden {
                return;
            }
            if s.get_export_done() {
                reset(&s);
            }
            s.set_export_progress_open(true);
            s.set_export_summary("waiting".into());
            show_paused(&s);
        }
        SessionEvent::ExportProgress(id, p) => {
            if VIEW.with_borrow(|v| v.background.contains(id)) {
                return;
            }
            VIEW.with_borrow_mut(|v| v.job = Some(*id));
            if s.get_export_done() {
                reset(&s);
            }
            s.set_export_progress_open(true);
            s.set_export_progress(p.fraction);
            let current = (p.output + 1).min(p.outputs_total);
            let count = match p.outputs_total {
                0 | 1 => String::new(),
                total => format!("{current} / {total}"),
            };
            s.set_export_progress_text(count.into());
            let phase = match p.phase {
                Phase::Copying => "copy",
                Phase::Reencoding => "reencode",
                Phase::Finalizing => "finalize",
            };
            s.set_export_summary(phase.into());
            show_paused(&s);
        }
        SessionEvent::ExportDone(id, report) => {
            let hidden = VIEW.with_borrow_mut(|v| match id {
                Some(id) => v.background.remove(id),
                // Refused before it became a job. A cancelled one is the newest,
                // the dialog's own; failures answer the oldest first.
                None if v.unnamed > 0 && !report.cancelled => {
                    v.unnamed -= 1;
                    true
                }
                None => false,
            });
            if hidden {
                let failed = report.error.is_some();
                let report = report.clone();
                return super::status::toast(win, move |_| summary(&report).into(), failed);
            }
            VIEW.with_borrow_mut(|v| {
                v.job = None;
                v.result = *id;
            });
            s.set_export_can_retry(false);
            show_report(win, report)
        }
        SessionEvent::Tools(ToolEvent::Jobs(views)) => {
            VIEW.with_borrow_mut(|v| {
                v.paused = views
                    .iter()
                    .filter(|j| j.state == JobState::Paused)
                    .map(|j| j.id)
                    .collect();
            });
            if !s.get_export_done() {
                return show_paused(&s);
            }
            let result = VIEW.with_borrow(|v| v.result);
            let can = views
                .iter()
                .any(|j| Some(j.id) == result && j.can_retry_software);
            s.set_export_can_retry(can);
        }
        _ => {}
    }
}

fn show_paused(s: &AppState) {
    let paused = VIEW.with_borrow(|v| v.job.is_some_and(|j| v.paused.contains(&j)));
    s.set_export_paused(paused);
}

fn finished(o: &OutputResult) -> bool {
    !o.parts.is_empty()
        && o.parts
            .iter()
            .all(|(_, r)| matches!(r, PartResult::Done { .. }))
}

fn summary(report: &ExportReport) -> String {
    let count = report.outputs.iter().filter(|o| finished(o)).count();
    let state = if report.cancelled {
        Some(MessageKey::ExportCancelled)
    } else {
        report.error.clone()
    };
    state
        .into_iter()
        .chain([MessageKey::ExportDone { count }])
        .map(|k| message_text(&k).to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

fn row(name: &str, method: &str, detail: &str, ok: bool) -> ExportResultRow {
    ExportResultRow {
        name: name.into(),
        method: method.into(),
        offset_text: detail.into(),
        ok,
    }
}

fn segment_label(s: &AppState, id: SegmentId) -> Option<String> {
    let found = VIEW.with_borrow(|v| {
        v.segments
            .iter()
            .position(|g| g.id == id)
            .map(|i| display_name(&v.segments[i].name, i))
    });
    found.map(|(name, number)| s.invoke_segment_label(name.into(), number).into())
}

fn rows_of(s: &AppState, output: &OutputResult) -> Vec<ExportResultRow> {
    let file = output
        .path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut rows = Vec::new();
    for (id, result) in &output.parts {
        let name = match segment_label(s, *id) {
            Some(label) => format!("{label} · {file}"),
            None => file.clone(),
        };
        match result {
            PartResult::Done {
                method,
                actual_start,
                audio_offset_us,
            } => {
                let code = match method {
                    VideoMethod::Copy => "copy",
                    VideoMethod::KeyframeSnap => "snap",
                    VideoMethod::EditList { .. } => "editlist",
                    VideoMethod::BoundaryReencode { .. } => "reencode",
                    VideoMethod::Reencode { .. } => "full",
                    VideoMethod::Unsupported(_) => "skipped",
                };
                rows.push(row(&name, code, &format_time(*actual_start), true));
                let ms = (audio_offset_us + audio_offset_us.signum() * 500) / 1000;
                if ms != 0 {
                    let text = message_text(&MessageKey::ExportAvOffset { ms });
                    rows.push(row("", "note", &text, true));
                }
            }
            PartResult::Failed(key) => {
                rows.push(row(&name, "failed", &message_text(key), false));
            }
            PartResult::Skipped => rows.push(row(&name, "skipped", "", false)),
        }
    }
    rows
}

fn show_report(win: &MainWindow, report: &ExportReport) {
    let s = state(win);
    let warnings = report
        .warnings
        .iter()
        .map(|k| row("", "note", &message_text(k), true));
    let rows: Vec<ExportResultRow> = report
        .outputs
        .iter()
        .flat_map(|o| rows_of(&s, o))
        .chain(warnings)
        .collect();
    let reveal = report
        .outputs
        .iter()
        .find(|o| finished(o))
        .map(|o| o.path.clone());
    s.set_export_can_reveal(reveal.is_some());
    VIEW.with_borrow_mut(|v| v.reveal = reveal);
    s.set_export_results(ModelRc::new(VecModel::from(rows)));
    s.set_export_summary(summary(report).into());
    s.set_export_cancelling(false);
    s.set_export_done(true);
    s.set_export_progress_open(true);
}
