//! Used only by the controller thread.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{
    AfterMode, JobId, JobKind, JobSpec, JobState, JobView, Protected, TaskProgress, TaskReport,
    Work,
};
use crate::disposal::{Outcome, World};
use crate::export::types::PartResult;
use crate::fs_detect::system_probe;
use crate::fs_profile::FsProfile;
use crate::job::{Job, JobCtx, JobEvent, JobHandle, JobRunner};
use crate::messages::{MessageKey, SOURCE_SHORT};

pub enum QueueMsg {
    Job(JobEvent<TaskProgress, TaskReport>),
}

type Post = Arc<dyn Fn(QueueMsg) + Send + Sync>;

struct QueuedJob {
    work: Box<dyn Work>,
    title: String,
    protected: Protected,
}

impl Job for QueuedJob {
    type Progress = TaskProgress;
    type Output = TaskReport;

    fn run(self, ctx: &JobCtx<TaskProgress>) -> TaskReport {
        crate::priority::lower();
        let (work, protected) = (self.work, self.protected);
        // Caught here because `failed` cannot name the job.
        catch_unwind(AssertUnwindSafe(|| work.run(ctx, &protected))).unwrap_or_else(|_| {
            TaskReport {
                error: Some(MessageKey::JobFailed { name: self.title }),
                ..TaskReport::default()
            }
        })
    }

    fn failed() -> TaskReport {
        TaskReport {
            error: Some(MessageKey::JobFailed {
                name: String::new(),
            }),
            ..TaskReport::default()
        }
    }
}

struct Entry {
    id: JobId,
    kind: JobKind,
    title: String,
    inputs: Vec<PathBuf>,
    /// Jobs pending when this one was queued.
    ahead: Vec<JobId>,
    state: JobState,
    progress: Option<TaskProgress>,
    report: TaskReport,
    /// Until it starts.
    work: Option<Box<dyn Work>>,
    /// Taken before `work` is consumed by running it.
    retry: Option<Box<dyn Work>>,
}

impl Entry {
    fn pending(&self) -> bool {
        self.state.pending()
    }

    fn can_retry(&self) -> bool {
        self.state == JobState::Failed && self.report.retry_software && self.retry.is_some()
    }
}

/// Jobs queued together whose sources are judged together.
struct Run {
    mode: AfterMode,
    jobs: Vec<RunJob>,
}

struct RunJob {
    id: JobId,
    title: String,
    sources: Vec<PathBuf>,
    outcome: Option<Outcome>,
}

/// A run whose jobs all ended.
#[derive(Debug)]
pub struct EndedRun {
    pub mode: AfterMode,
    /// The first job's title, or a count of them.
    pub title: String,
    pub outcomes: Vec<Outcome>,
}

impl EndedRun {
    pub fn outputs(&self) -> Vec<PathBuf> {
        self.outcomes
            .iter()
            .flat_map(|o| o.outputs.iter().cloned())
            .collect()
    }
}

pub struct Queue {
    runs: Vec<Run>,
    post: Post,
    runner: JobRunner,
    /// The runner numbers its jobs itself, so its handle is matched to ours here.
    running: Option<(JobId, JobHandle)>,
    cancelling: bool,
    /// The queue is paused: new jobs arrive paused.
    held: bool,
    jobs: Vec<Entry>,
    open_sources: Vec<PathBuf>,
    /// Outputs of this session's jobs.
    written: Vec<(JobId, PathBuf)>,
    protected: Protected,
    last_id: u64,
}

impl Queue {
    /// `post` must not block: `shutdown` joins the thread that calls it.
    pub fn new(post: Arc<dyn Fn(QueueMsg) + Send + Sync>) -> Queue {
        Queue {
            runs: Vec::new(),
            post,
            runner: JobRunner::new(),
            running: None,
            cancelling: false,
            held: false,
            jobs: Vec::new(),
            open_sources: Vec::new(),
            written: Vec::new(),
            protected: Protected::default(),
            last_id: 0,
        }
    }

    pub fn push(&mut self, spec: JobSpec) -> JobId {
        self.push_run(vec![spec])[0]
    }

    /// The specs form one run: their sources are judged when the last one ended.
    pub fn push_run(&mut self, specs: Vec<JobSpec>) -> Vec<JobId> {
        let mut run = Run {
            mode: AfterMode::Keep,
            jobs: Vec::new(),
        };
        let ids = specs
            .into_iter()
            .map(|mut spec| {
                let after = spec.after.take();
                let title = spec.title.clone();
                let id = self.push_after(spec, Vec::new());
                if let Some(after) = after {
                    run.mode = after.mode;
                    run.jobs.push(RunJob {
                        id,
                        title,
                        sources: after.sources,
                        outcome: None,
                    });
                }
                id
            })
            .collect();
        if !run.jobs.is_empty() {
            self.runs.push(run);
        }
        ids
    }

    fn push_after(&mut self, spec: JobSpec, mut ahead: Vec<JobId>) -> JobId {
        ahead.extend(self.jobs.iter().filter(|e| e.pending()).map(|e| e.id));
        self.last_id += 1;
        let id = JobId(self.last_id);
        self.jobs.push(Entry {
            id,
            kind: spec.kind,
            title: spec.title,
            inputs: spec.inputs,
            ahead,
            state: if self.held {
                JobState::Paused
            } else {
                JobState::Queued
            },
            progress: None,
            report: TaskReport::default(),
            work: Some(spec.work),
            retry: None,
        });
        self.refresh_protected();
        self.start_next();
        id
    }

    /// `Some` when a job progressed or, with a report, finished.
    pub fn on_msg(&mut self, msg: QueueMsg) -> Option<(JobId, Option<TaskReport>)> {
        let QueueMsg::Job(event) = msg;
        let (id, handle) = self.running.as_ref()?;
        let (id, runner_id) = (*id, handle.id);
        match event {
            JobEvent::Progress(from, p) if from == runner_id => {
                self.entry(id)?.progress = Some(p);
                Some((id, None))
            }
            JobEvent::Finished(from, report) if from == runner_id => {
                if let Some((_, handle)) = self.running.take() {
                    handle.join();
                }
                let report = self.finish(id, report)?;
                self.start_next();
                Some((id, Some(report)))
            }
            _ => None,
        }
    }

    /// A queued job ends here and now, a running one with its report.
    pub fn cancel(&mut self, id: JobId) {
        if let Some((running, handle)) = &self.running
            && *running == id
        {
            self.cancelling = true;
            handle.cancel();
            if let Some(e) = self.entry(id) {
                e.state = JobState::Running;
            }
            return;
        }
        if let Some(e) = self.entry(id)
            && matches!(e.state, JobState::Queued | JobState::Paused)
        {
            e.state = JobState::Cancelled;
            e.work = None;
            self.release_hold();
            self.refresh_protected();
        }
    }

    pub fn cancel_all(&mut self) {
        self.held = false;
        // The running one last: nothing may start in between.
        let running = self.running.as_ref().map(|r| r.0);
        let ids: Vec<JobId> = self.jobs.iter().map(|e| e.id).collect();
        for id in ids.into_iter().filter(|&id| Some(id) != running) {
            self.cancel(id);
        }
        if let Some(id) = running {
            self.cancel(id);
        }
    }

    /// A running job stops at its next checkpoint and keeps its place; a
    /// waiting one is passed over.
    pub fn pause(&mut self, id: JobId) {
        let running = self.running.as_ref().filter(|r| r.0 == id);
        if running.is_some() && self.cancelling {
            return;
        }
        if let Some((_, handle)) = running {
            handle.set_paused(true);
        }
        if let Some(e) = self.entry(id).filter(|e| e.pending()) {
            e.state = JobState::Paused;
        }
    }

    pub fn resume(&mut self, id: JobId) {
        let running = self.running.as_ref().filter(|r| r.0 == id);
        let state = if running.is_some() {
            JobState::Running
        } else {
            JobState::Queued
        };
        if let Some((_, handle)) = running {
            handle.set_paused(false);
        }
        if let Some(e) = self.entry(id).filter(|e| e.state == JobState::Paused) {
            e.state = state;
        }
        self.release_hold();
        self.start_next();
    }

    pub fn pause_all(&mut self) {
        self.held = true;
        let ids: Vec<JobId> = self.jobs.iter().map(|e| e.id).collect();
        for id in ids {
            self.pause(id);
        }
    }

    pub fn resume_all(&mut self) {
        self.held = false;
        // In order, so that the first one starts.
        let ids: Vec<JobId> = self.jobs.iter().map(|e| e.id).collect();
        for id in ids {
            self.resume(id);
        }
    }

    pub fn retry_software(&mut self, id: JobId) -> Option<JobId> {
        let e = self.entry(id).filter(|e| e.can_retry())?;
        let spec = JobSpec {
            kind: e.kind,
            title: e.title.clone(),
            inputs: e.inputs.clone(),
            work: e.retry.take()?,
            after: None,
        };
        let ahead = self.entry(id)?.ahead.clone();
        Some(self.push_after(spec, ahead))
    }

    pub fn clear_finished(&mut self) {
        self.settle_runs();
        self.jobs.retain(Entry::pending);
    }

    /// The open project's clips, always protected.
    pub fn set_open_sources(&mut self, paths: Vec<PathBuf>) {
        self.open_sources = paths;
        self.refresh_protected();
    }

    pub fn views(&self) -> Vec<JobView> {
        self.jobs
            .iter()
            .map(|e| JobView {
                id: e.id,
                kind: e.kind,
                title: e.title.clone(),
                state: e.state,
                progress: e.progress.clone(),
                outputs: e.report.outputs.clone(),
                error: e.report.error.clone(),
                warnings: e.report.warnings.clone(),
                can_retry_software: e.can_retry(),
            })
            .collect()
    }

    /// Runs whose jobs all ended, each once.
    pub fn take_ended_runs(&mut self) -> Vec<EndedRun> {
        self.settle_runs();
        let (ended, open): (Vec<Run>, Vec<Run>) = std::mem::take(&mut self.runs)
            .into_iter()
            .partition(|r| r.jobs.iter().all(|j| j.outcome.is_some()));
        self.runs = open;
        ended
            .into_iter()
            .map(|run| EndedRun {
                mode: run.mode,
                title: match run.jobs.as_slice() {
                    [one] => one.title.clone(),
                    [first, ..] => first.title.clone(),
                    [] => String::new(),
                },
                outcomes: run.jobs.into_iter().filter_map(|j| j.outcome).collect(),
            })
            .collect()
    }

    /// What the files of a finished run are judged against.
    pub fn world(&self) -> World {
        World {
            open: self.open_sources.clone(),
            busy: self
                .jobs
                .iter()
                .filter(|e| e.pending())
                .flat_map(|e| e.inputs.iter().cloned())
                .collect(),
            written: self.written.iter().map(|(_, p)| p.clone()).collect(),
        }
    }

    fn settle_runs(&mut self) {
        for job in self.runs.iter_mut().flat_map(|r| &mut r.jobs) {
            if job.outcome.is_some() {
                continue;
            }
            let Some(e) = self.jobs.iter().find(|e| e.id == job.id) else {
                continue;
            };
            if !e.pending() {
                job.outcome = Some(Outcome {
                    sources: job.sources.clone(),
                    outputs: e.report.outputs.clone(),
                    ok: clean(e),
                    damaged: e.report.warnings.contains(&SOURCE_SHORT),
                });
            }
        }
    }

    pub fn busy(&self) -> bool {
        self.jobs.iter().any(Entry::pending)
    }

    /// Cancels everything and joins.
    pub fn shutdown(&mut self) {
        self.cancel_all();
        if let Some((id, handle)) = self.running.take() {
            handle.join();
            if let Some(e) = self.entry(id) {
                e.state = JobState::Cancelled;
            }
            self.cancelling = false;
            self.refresh_protected();
        }
    }

    /// A queue with nothing left paused is not paused.
    fn release_hold(&mut self) {
        self.held &= self.jobs.iter().any(|e| e.state == JobState::Paused);
    }

    fn entry(&mut self, id: JobId) -> Option<&mut Entry> {
        self.jobs.iter_mut().find(|e| e.id == id)
    }

    fn finish(&mut self, id: JobId, mut report: TaskReport) -> Option<TaskReport> {
        // Work that finished despite a cancel stays done: its outputs exist.
        report.cancelled |= std::mem::take(&mut self.cancelling) && report.error.is_some();
        self.written
            .extend(report.outputs.iter().map(|p| (id, p.clone())));
        let e = self.entry(id)?;
        e.state = if report.cancelled {
            JobState::Cancelled
        } else if report.error.is_some() {
            JobState::Failed
        } else {
            JobState::Done
        };
        e.report = report.clone();
        self.release_hold();
        self.refresh_protected();
        Some(report)
    }

    fn start_next(&mut self) {
        while self.running.is_none() {
            let Some(e) = self.jobs.iter_mut().find(|e| e.state == JobState::Queued) else {
                return;
            };
            let Some(work) = e.work.take() else {
                return;
            };
            e.retry = work.software_retry();
            e.state = JobState::Running;
            let id = e.id;
            // A job queued later can have run first, around a paused one.
            let earlier = self
                .written
                .iter()
                .filter(|(by, _)| e.ahead.contains(by) || *by > id);
            self.protected
                .set_written(earlier.map(|(_, p)| p.clone()).collect());
            let job = QueuedJob {
                work,
                title: e.title.clone(),
                protected: self.protected.clone(),
            };
            let post = self.post.clone();
            let sink = Arc::new(move |event| post(QueueMsg::Job(event)));
            match self.runner.spawn(job, sink) {
                Ok(handle) => self.running = Some((id, handle)),
                // No thread to be had.
                Err(_) => {
                    self.finish(id, QueuedJob::failed());
                }
            }
        }
    }

    fn refresh_protected(&self) {
        let mut paths = self.open_sources.clone();
        for e in self.jobs.iter().filter(|e| e.pending()) {
            paths.extend(e.inputs.iter().cloned());
        }
        self.protected.set(paths);
    }
}

/// Done with no failed, skipped or cancelled part.
fn clean(e: &Entry) -> bool {
    let parts_done = e.report.export.as_ref().is_none_or(|x| {
        x.error.is_none()
            && !x.cancelled
            && x.outputs
                .iter()
                .flat_map(|o| &o.parts)
                .all(|(_, r)| matches!(r, PartResult::Done { .. }))
    });
    e.state == JobState::Done && e.report.error.is_none() && !e.report.cancelled && parts_done
}

/// True when writing `b` would write over `a`.
pub(crate) fn same_place(a: &Path, b: &Path) -> bool {
    if a == b || same_file(a, b) {
        return true;
    }
    let (a, b) = (resolved(a), resolved(b));
    let (x, y) = (a.to_string_lossy(), b.to_string_lossy());
    // Probing costs file system calls, so only names that differ in case or form get one.
    let loose = FsProfile::hfs_plus(false);
    if loose.name_key(&x) != loose.name_key(&y) {
        return false;
    }
    match system_probe().probe(b.parent().unwrap_or(&b)) {
        Ok(v) => v.profile.name_key(&x) == v.profile.name_key(&y),
        // Unknown volume: refusing is the safe side.
        Err(_) => true,
    }
}

/// Canonical spelling, also for a path whose tail does not exist.
fn resolved(path: &Path) -> PathBuf {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    if let Ok(c) = std::fs::canonicalize(&abs) {
        return c;
    }
    match (abs.parent(), abs.file_name()) {
        (Some(p), Some(n)) => resolved(p).join(n),
        _ => abs,
    }
}

#[cfg(unix)]
fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(a), Ok(b)) => (a.dev(), a.ino()) == (b.dev(), b.ino()),
        _ => false,
    }
}

#[cfg(not(unix))]
fn same_file(a: &Path, b: &Path) -> bool {
    matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}
