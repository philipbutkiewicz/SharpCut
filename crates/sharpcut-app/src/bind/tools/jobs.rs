use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;

use sharpcut_engine::job::JobId;
use sharpcut_engine::jobs::{JobState, JobView, Stage, Transfer};
use sharpcut_engine::session::UiCommand;
use sharpcut_engine::tools::{ToolCommand, ToolEvent};
use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::app::AppHandle;
use crate::bind::export_progress::reveal;
use crate::bind::tools::options::size_text;
use crate::bind::{state, status};
use crate::message_text::message_text;
use crate::{
    BatchState, ChaptersState, JobRow, JobsState, MainWindow, MergeState, ModelsState,
    ObjectsState, PrecacheState, RemuxState, TranscodeState, TransformState, WorkingFolderState,
};

#[derive(Default)]
struct View {
    rows: Rc<VecModel<JobRow>>,
    outputs: HashMap<i32, PathBuf>,
    cancelling: HashSet<i32>,
    retried: HashSet<i32>,
    /// Seen queued or running since the queue last drained.
    batch: HashSet<i32>,
    /// The queue as last reported, to rebuild the rows in another language.
    views: Vec<JobView>,
}

thread_local! {
    static VIEW: RefCell<View> = RefCell::new(View::default());
}

pub fn bind(win: &MainWindow, app: &AppHandle) {
    let s = win.global::<JobsState>();
    s.set_rows(ModelRc::from(VIEW.with_borrow(|v| v.rows.clone())));
    let send = |c| UiCommand::Tools(c);

    let a = app.clone();
    s.on_cancel(move |id| {
        if VIEW.with_borrow_mut(|v| v.cancelling.insert(id)) {
            update_row(id, |r| r.cancelling = true);
            a.send(send(ToolCommand::CancelJob(JobId(id as u64))));
        }
    });

    let a = app.clone();
    s.on_pause(move |id| a.send(send(ToolCommand::PauseJob(JobId(id as u64)))));
    let a = app.clone();
    s.on_resume(move |id| a.send(send(ToolCommand::ResumeJob(JobId(id as u64)))));
    let a = app.clone();
    s.on_pause_all(move || a.send(send(ToolCommand::PauseAllJobs)));
    let a = app.clone();
    s.on_resume_all(move || a.send(send(ToolCommand::ResumeAllJobs)));
    let a = app.clone();
    s.on_abort_all(move || a.send(send(ToolCommand::CancelAllJobs)));

    let a = app.clone();
    s.on_retry(move |id| {
        if VIEW.with_borrow_mut(|v| v.retried.insert(id)) {
            update_row(id, |r| r.can_retry = false);
            a.send(send(ToolCommand::RetrySoftware(JobId(id as u64))));
        }
    });

    s.on_reveal(|id| {
        if let Some(path) = VIEW.with_borrow(|v| v.outputs.get(&id).cloned()) {
            reveal(&path);
        }
    });

    let a = app.clone();
    s.on_clear_finished(move || a.send(send(ToolCommand::ClearFinished)));

    let (a, weak) = (app.clone(), win.as_weak());
    s.on_quit_confirmed(move || {
        if let Some(win) = weak.upgrade() {
            close_question(&win);
        }
        a.send(send(ToolCommand::CancelAllJobs));
        if weak
            .upgrade()
            .is_none_or(|w| crate::bind::training::may_quit(&w))
        {
            crate::bind::project::leave();
        }
    });

    let weak = win.as_weak();
    s.on_quit_dismissed(move || {
        if let Some(win) = weak.upgrade() {
            close_question(&win);
        }
    });
}

fn close_question(win: &MainWindow) {
    win.global::<JobsState>().set_quit_confirm(false);
    // Asked anew: a dialog may have closed while the question was up.
    let open = win.global::<ChaptersState>().get_shown()
        || win.global::<RemuxState>().get_shown()
        || win.global::<MergeState>().get_shown()
        || win.global::<TranscodeState>().get_shown()
        || win.global::<TransformState>().get_shown()
        || win.global::<crate::DetectState>().get_shown()
        || win.global::<ObjectsState>().get_shown()
        || win.global::<ModelsState>().get_shown()
        || win.global::<PrecacheState>().get_shown()
        || win.global::<WorkingFolderState>().get_shown()
        || win.global::<BatchState>().get_shown();
    state(win).set_tool_dialog_open(open);
}

pub fn retranslate() {
    let (rows, new) = VIEW.with_borrow(|v| {
        let new: Vec<JobRow> = v.views.iter().map(|j| v.row(j)).collect();
        (v.rows.clone(), new)
    });
    merge(&rows, new);
}

fn update_row(id: i32, change: impl Fn(&mut JobRow)) {
    let rows = VIEW.with_borrow(|v| v.rows.clone());
    for (i, mut row) in rows.iter().enumerate() {
        if row.id == id {
            change(&mut row);
            rows.set_row_data(i, row);
        }
    }
}

pub fn on_event(win: &MainWindow, event: &ToolEvent) {
    let ToolEvent::Jobs(views) = event else {
        return;
    };
    let (rows, new) = VIEW.with_borrow_mut(|v| {
        let new: Vec<JobRow> = views.iter().map(|j| v.row(j)).collect();
        v.views = views.clone();
        v.outputs = views
            .iter()
            .filter_map(|j| Some((j.id.0 as i32, j.outputs.first()?.clone())))
            .collect();
        let ids: HashSet<i32> = new.iter().map(|r| r.id).collect();
        v.cancelling.retain(|id| ids.contains(id));
        v.retried.retain(|id| ids.contains(id));
        (v.rows.clone(), new)
    });
    merge(&rows, new);

    let s = win.global::<JobsState>();
    let pending = || views.iter().filter(|j| j.state.pending());
    let active = pending().count();
    s.set_paused(active > 0 && pending().all(|j| j.state == JobState::Paused));
    let percent = views
        .iter()
        .find(|j| matches!(j.state, JobState::Running | JobState::Paused))
        .and_then(|j| j.progress.as_ref())
        .map_or(0.0, |p| p.fraction);
    s.set_active(active as i32);
    s.set_percent((percent.clamp(0.0, 1.0) * 100.0) as i32);
    s.set_has_finished(active < views.len());
    s.set_failed(failed_in(views.iter()));
    let drained = VIEW.with_borrow_mut(|v| {
        v.batch.extend(
            views
                .iter()
                .filter(|j| j.state.pending())
                .map(|j| j.id.0 as i32),
        );
        if active > 0 {
            HashSet::new()
        } else {
            std::mem::take(&mut v.batch)
        }
    });
    let ended = || views.iter().filter(|j| drained.contains(&(j.id.0 as i32)));
    // A run that was only cancelled is no news to the one who cancelled it.
    if ended().any(|j| j.state != JobState::Cancelled) {
        let failed = failed_in(ended());
        status::toast(
            win,
            move |win| win.global::<JobsState>().invoke_finished_text(failed),
            failed > 0,
        );
    }
}

fn failed_in<'a>(views: impl Iterator<Item = &'a JobView>) -> i32 {
    views.filter(|j| j.state == JobState::Failed).count() as i32
}

// The model is changed in place so the list keeps its scroll position.
fn merge(rows: &VecModel<JobRow>, new: Vec<JobRow>) {
    for i in (0..rows.row_count()).rev() {
        let id = rows.row_data(i).map(|r| r.id);
        if !new.iter().any(|r| Some(r.id) == id) {
            rows.remove(i);
        }
    }
    for (i, row) in new.into_iter().enumerate() {
        match rows.row_data(i) {
            Some(old) if old.id == row.id => {
                if old != row {
                    rows.set_row_data(i, row);
                }
            }
            _ => {
                if let Some(j) = rows.iter().position(|r| r.id == row.id) {
                    rows.remove(j);
                }
                rows.insert(i, row);
            }
        }
    }
}

impl View {
    fn row(&self, job: &JobView) -> JobRow {
        let id = job.id.0 as i32;
        let progress = job.progress.as_ref();
        let warnings: Vec<String> = job
            .warnings
            .iter()
            .map(|k| message_text(k).to_string())
            .collect();
        JobRow {
            id,
            title: job.title.as_str().into(),
            state: match job.state {
                JobState::Queued => 0,
                JobState::Running => 1,
                JobState::Done => 2,
                JobState::Failed => 3,
                JobState::Cancelled => 4,
                JobState::Paused => 5,
            },
            stage: progress.map_or(0, |p| match p.stage {
                Stage::Waiting => 0,
                Stage::Downloading => 1,
                Stage::Copying => 2,
                Stage::Encoding => 3,
                Stage::Finalizing => 4,
                Stage::Analyzing => 5,
            }),
            progress: progress.map_or(0.0, |p| p.fraction),
            items: progress
                .filter(|p| p.items > 1)
                .map(|p| format!("{} / {}", (p.item + 1).min(p.items), p.items))
                .unwrap_or_default()
                .into(),
            detail: progress
                .and_then(|p| p.transfer)
                .map(transfer_text)
                .unwrap_or_default()
                .into(),
            error: job.error.as_ref().map(message_text).unwrap_or_default(),
            warnings: warnings.join("\n").into(),
            cancelling: job.state.pending() && self.cancelling.contains(&id),
            can_reveal: !job.state.pending() && !job.outputs.is_empty(),
            can_retry: job.can_retry_software && !self.retried.contains(&id),
        }
    }
}

fn transfer_text(t: Transfer) -> String {
    let done = size_text(t.done);
    let of = match t.total {
        Some(total) => format!("{done} / {}", size_text(total)),
        None => done,
    };
    if t.per_second == 0 {
        of
    } else {
        format!("{of}, {}/s", size_text(t.per_second))
    }
}

/// False keeps the app open.
pub fn may_quit(win: &MainWindow) -> bool {
    let s = win.global::<JobsState>();
    if s.get_active() == 0 {
        return true;
    }
    if !s.get_quit_confirm() {
        state(win).set_tool_dialog_open(true);
        s.set_quit_confirm(true);
    }
    false
}
