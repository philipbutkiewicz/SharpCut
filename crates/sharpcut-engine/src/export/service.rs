//! Every method is called on the controller thread.

use std::collections::{HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sharpcut_media::export::VideoMethod;
use sharpcut_media::export::index::{PacketIndex, index_segment, merge_indexes};
use sharpcut_media::export::streams::{SourceStream, probe_streams};
use sharpcut_media::transcode::{EncoderInfo, detect_encoders};
use sharpcut_media::{MediaError, MediaInfo, Timestamp, probe, remote};

use super::planner::StreamParams;
use super::types::*;
use super::{ClipInput, ExportExecutor, PlanInputs, plan};
use crate::fs_detect::VolumeProbe;
use crate::job::{CancelToken, JobCtx, JobId};
use crate::jobs::{
    After, AfterMode, JobKind, JobSpec, JobState, JobView, Protected, Queue, Stage, TaskProgress,
    TaskReport, Work,
};
use crate::messages::MessageKey;
use crate::project::MediaRef;
use crate::segments::{ClipId, Segment};
use crate::session::SessionEvent;
use crate::settings::Settings;
use crate::store::MediaIdentity;
use crate::tools::inspect::stream_params;
use crate::tools::options::software_encoder;

#[derive(Clone)]
pub struct ExportContext {
    pub media: Vec<MediaRef>,
    pub segments: Vec<Segment>,
    pub settings: Settings,
    pub project_file: Option<PathBuf>,
}

pub enum ExportMsg {
    Scanned {
        key: Key,
        scan: u64,
        result: Result<Box<Scanned>, MessageKey>,
    },
    Encoders {
        hardware: bool,
        list: Vec<EncoderInfo>,
    },
    Slow(u64),
}

pub struct ExportDeps {
    pub emit: Arc<dyn Fn(SessionEvent) + Send + Sync>,
    pub post: Arc<dyn Fn(ExportMsg) + Send + Sync>,
    pub probe: Box<dyn VolumeProbe>,
    pub executor: Arc<dyn ExportExecutor>,
}

const BUSY_AFTER: Duration = Duration::from_millis(300);

/// Path, size and mtime: a changed file is read again.
type Key = (PathBuf, u64, i64);

/// A segment's start and end.
type Span = (Timestamp, Timestamp);

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Read {
    span: Span,
    /// Its end can move to the keyframe a touching segment starts at.
    end_moves: bool,
}

/// `spans` are all the exported segments of one clip.
pub(crate) fn reads(spans: &[Span], shares_keyframes: bool) -> Vec<Read> {
    spans
        .iter()
        .map(|&span| Read {
            span,
            end_moves: shares_keyframes && spans.iter().any(|next| next.0 == span.1),
        })
        .collect()
}

#[derive(Clone)]
pub(crate) struct Probed {
    pub(crate) info: MediaInfo,
    pub(crate) params: StreamParams,
    pub(crate) streams: Vec<SourceStream>,
}

impl Probed {
    pub(crate) fn clip(
        self,
        id: ClipId,
        file: MediaIdentity,
        index: Arc<PacketIndex>,
    ) -> ClipInput {
        ClipInput {
            id,
            path: file.path,
            info: self.info,
            index,
            params: self.params,
            streams: self.streams,
            size: file.size,
            mtime_unix_ms: file.mtime_unix_ms,
        }
    }
}

pub struct Scanned {
    pub(crate) probed: Probed,
    pub(crate) windows: Vec<(Read, PacketIndex)>,
}

struct Source {
    probed: Probed,
    windows: Vec<(Read, Arc<PacketIndex>)>,
}

impl Source {
    fn window(&self, read: Read) -> Option<&Arc<PacketIndex>> {
        let mut windows = self.windows.iter();
        windows
            .find(|w| w.0.span == read.span && (w.0.end_moves || !read.end_moves))
            .map(|w| &w.1)
    }

    fn index(&self, reads: &[Read]) -> Arc<PacketIndex> {
        let found: Vec<&Arc<PacketIndex>> = reads.iter().filter_map(|&r| self.window(r)).collect();
        match found[..] {
            [one] => one.clone(),
            _ => Arc::new(merge_indexes(
                &found.iter().map(|w| w.as_ref()).collect::<Vec<_>>(),
            )),
        }
    }
}

struct Waiting {
    req: ExportRequest,
    context: ExportContext,
    announced: bool,
    /// Keeps URL sources open even if the project is closed meanwhile.
    holds: Vec<remote::RemoteHold>,
}

pub(crate) struct ExportWork {
    pub(crate) executor: Arc<dyn ExportExecutor>,
    pub(crate) plan: ExportPlan,
    pub(crate) _holds: Vec<remote::RemoteHold>,
    /// A software retry leaves these alone.
    pub(crate) done: Arc<Mutex<Vec<PathBuf>>>,
}

impl Work for ExportWork {
    fn run(mut self: Box<Self>, ctx: &JobCtx<TaskProgress>, protected: &Protected) -> TaskReport {
        {
            let done = self.done.lock().unwrap_or_else(|e| e.into_inner());
            self.plan.outputs.retain(|o| !done.contains(&o.path));
        }
        let _sources: Vec<remote::RemoteHold> = self
            .plan
            .sources
            .iter()
            .filter(|s| remote::is_remote(&s.path))
            .map(|s| remote::retain(&s.path))
            .collect();
        let report = thread::scope(|s| {
            let (tx, rx) = mpsc::channel::<ExportProgress>();
            s.spawn(move || forward(rx, ctx));
            let inner = JobCtx::new(
                ctx.token(),
                Box::new(move |p| {
                    let _ = tx.send(p);
                }),
            );
            let token = ctx.token();
            catch_unwind(AssertUnwindSafe(|| {
                remote::with_cancel(Arc::new(move || token.is_cancelled()), || {
                    self.executor.run_protected(&self.plan, &inner, protected)
                })
            }))
            .unwrap_or_else(|_| ended(false, Some(MessageKey::ExportMuxFailed)))
        });
        let finished_paths = report
            .outputs
            .iter()
            .zip(&self.plan.outputs)
            .filter(|(result, _)| finished(result))
            .map(|(_, planned)| planned.path.clone());
        self.done
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend(finished_paths);
        let mut task = task_report(report);
        task.retry_software &= hardware(&self.plan).is_some();
        task
    }

    fn software_retry(&self) -> Option<Box<dyn Work>> {
        let software = hardware(&self.plan)?;
        let mut plan = self.plan.clone();
        plan.reencode.as_mut()?.encoder = Some(software.into());
        for part in plan.outputs.iter_mut().flat_map(|o| &mut o.parts) {
            part.video = VideoMethod::Reencode {
                encoder: software.into(),
            };
            part.cut.method = part.video.clone();
        }
        Some(Box::new(ExportWork {
            executor: self.executor.clone(),
            plan,
            _holds: Vec::new(),
            done: self.done.clone(),
        }))
    }
}

fn hardware(plan: &ExportPlan) -> Option<&'static str> {
    let options = plan.reencode.as_ref()?;
    let software = software_encoder(options.codec);
    let name = options.encoder.as_deref()?;
    (!name.starts_with("lib") && name != software).then_some(software)
}

/// The report is what the job ends with instead.
pub(crate) fn analyzed<T>(
    ctx: &JobCtx<TaskProgress>,
    plan: impl FnOnce() -> Result<T, MessageKey>,
) -> Result<T, Box<TaskReport>> {
    ctx.progress_now(TaskProgress {
        transfer: None,
        fraction: 0.0,
        stage: Stage::Analyzing,
        item: 0,
        items: 1,
    });
    let planned = plan();
    let cancelled = ctx.cancel_check();
    if cancelled {
        return Err(Box::new(TaskReport {
            cancelled,
            ..TaskReport::default()
        }));
    }
    planned.map_err(|error| {
        Box::new(TaskReport {
            error: Some(error),
            ..TaskReport::default()
        })
    })
}

/// A new output or phase must not be throttled.
fn forward(rx: mpsc::Receiver<ExportProgress>, ctx: &JobCtx<TaskProgress>) {
    let mut last = None;
    for p in rx {
        let stage = match p.phase {
            Phase::Copying => Stage::Copying,
            Phase::Reencoding => Stage::Encoding,
            Phase::Finalizing => Stage::Finalizing,
        };
        let now = Some((p.output, stage));
        let task = TaskProgress {
            transfer: None,
            fraction: p.fraction,
            stage,
            item: p.output,
            items: p.outputs_total,
        };
        if now != last || p.fraction >= 1.0 {
            ctx.progress_now(task);
        } else {
            ctx.progress(task);
        }
        last = now;
    }
}

fn finished(o: &OutputResult) -> bool {
    !o.parts.is_empty()
        && o.parts
            .iter()
            .all(|(_, r)| matches!(r, PartResult::Done { .. }))
}

fn task_report(report: ExportReport) -> TaskReport {
    let part_error = || {
        report
            .outputs
            .iter()
            .flat_map(|o| &o.parts)
            .find_map(|(_, r)| match r {
                PartResult::Failed(key) => Some(key.clone()),
                _ => None,
            })
    };
    TaskReport {
        outputs: report
            .outputs
            .iter()
            .filter(|o| finished(o))
            .map(|o| o.path.clone())
            .collect(),
        error: report.error.clone().or_else(part_error),
        cancelled: report.cancelled,
        downloaded: None,
        warnings: report.warnings.clone(),
        retry_software: report
            .outputs
            .iter()
            .flat_map(|o| &o.parts)
            .any(|(_, r)| matches!(r, PartResult::Failed(MessageKey::ToolEncoderFailed { .. }))),
        export: Some(Box::new(report)),
        detected: None,
        objects: None,
    }
}

fn ended(cancelled: bool, error: Option<MessageKey>) -> ExportReport {
    ExportReport {
        outputs: Vec::new(),
        cancelled,
        error,
        warnings: Vec::new(),
    }
}

pub struct ExportService {
    deps: ExportDeps,
    cache: HashMap<Key, Result<Source, MessageKey>>,
    scans: HashMap<Key, (u64, CancelToken)>,
    next_scan: u64,
    encoders: Option<(bool, Vec<EncoderInfo>)>,
    detecting: Option<bool>,
    busy_after: Duration,
    wait: u64,
    prepare: Option<Waiting>,
    starts: VecDeque<Waiting>,
    jobs: Vec<JobId>,
    pushed: bool,
    /// Start writes the names the preview showed.
    previewed: Option<(u64, u64)>,
}

impl ExportService {
    pub fn new(deps: ExportDeps) -> ExportService {
        ExportService {
            deps,
            cache: HashMap::new(),
            scans: HashMap::new(),
            next_scan: 0,
            encoders: None,
            detecting: None,
            busy_after: BUSY_AFTER,
            wait: 0,
            prepare: None,
            starts: VecDeque::new(),
            jobs: Vec::new(),
            pushed: false,
            previewed: None,
        }
    }

    pub(crate) fn executor(&self) -> Arc<dyn ExportExecutor> {
        self.deps.executor.clone()
    }

    #[doc(hidden)]
    pub fn set_busy_after(&mut self, delay: Duration) {
        self.busy_after = delay;
    }

    #[doc(hidden)]
    pub fn set_executor(&mut self, executor: Arc<dyn ExportExecutor>) {
        self.deps.executor = executor;
    }

    pub fn prepare(&mut self, req: ExportRequest, context: ExportContext, queue: &mut Queue) {
        // Reading is announced once, however often the request changes meanwhile.
        let announced = self.prepare.take().is_some_and(|w| w.announced);
        self.prepare = Some(Waiting {
            req,
            context,
            announced,
            holds: Vec::new(),
        });
        self.advance(queue);
    }

    pub fn start(&mut self, req: ExportRequest, context: ExportContext, queue: &mut Queue) {
        let holds = context
            .media
            .iter()
            .filter(|m| remote::is_remote(&m.path))
            .filter(|m| {
                context.segments.iter().any(|s| {
                    s.clip == m.id && req.segments.as_ref().is_none_or(|ids| ids.contains(&s.id))
                })
            })
            .map(|m| remote::retain(&m.path))
            .collect();
        self.starts.push_back(Waiting {
            req,
            context,
            announced: false,
            holds,
        });
        self.advance(queue);
    }

    pub fn refuse(&self, reason: MessageKey) {
        self.emit(SessionEvent::Rejected(reason.clone()));
        self.emit(SessionEvent::ExportDone(None, ended(false, Some(reason))));
    }

    pub fn cancel(&mut self, queue: &mut Queue) {
        if self.starts.pop_back().is_some() {
            self.emit(SessionEvent::ExportDone(None, ended(true, None)));
            self.advance(queue);
        } else if let Some(&id) = self.jobs.last() {
            queue.cancel(id);
        }
    }

    pub fn close(&mut self) {
        self.prepare = None;
        if self.starts.is_empty() {
            for (_, (_, token)) in self.scans.drain() {
                token.cancel();
            }
            self.cache.clear();
        }
    }

    pub fn take_pushed(&mut self) -> bool {
        std::mem::take(&mut self.pushed)
    }

    pub fn jobs_changed(
        &mut self,
        views: &[JobView],
        progressed: Option<JobId>,
        finished: Option<(JobId, TaskReport)>,
    ) {
        if let Some(id) = progressed.filter(|id| self.jobs.contains(id))
            && let Some(p) = views
                .iter()
                .find(|j| j.id == id)
                .and_then(|j| j.progress.as_ref())
        {
            let phase = match p.stage {
                Stage::Encoding => Phase::Reencoding,
                Stage::Finalizing => Phase::Finalizing,
                Stage::Waiting | Stage::Downloading | Stage::Copying | Stage::Analyzing => {
                    Phase::Copying
                }
            };
            self.emit(SessionEvent::ExportProgress(
                id,
                ExportProgress {
                    output: p.item,
                    outputs_total: p.items,
                    fraction: p.fraction,
                    phase,
                },
            ));
        }
        if let Some((id, report)) = finished
            && self.forget_job(id)
        {
            let export = report
                .export
                .map_or_else(|| ended(report.cancelled, report.error), |r| *r);
            self.emit(SessionEvent::ExportDone(Some(id), export));
        }
        // Ended without a report: cancelled while queued, or never started.
        let silent: Vec<(JobId, ExportReport)> = views
            .iter()
            .filter(|j| !j.state.pending())
            .filter(|j| self.jobs.contains(&j.id))
            .map(|j| {
                let cancelled = j.state == JobState::Cancelled;
                (j.id, ended(cancelled, j.error.clone()))
            })
            .collect();
        for (id, report) in silent {
            self.forget_job(id);
            self.emit(SessionEvent::ExportDone(Some(id), report));
        }
    }

    fn forget_job(&mut self, id: JobId) -> bool {
        let before = self.jobs.len();
        self.jobs.retain(|&j| j != id);
        self.jobs.len() != before
    }

    pub fn on_msg(&mut self, msg: ExportMsg, queue: &mut Queue) {
        match msg {
            ExportMsg::Scanned { key, scan, result } => {
                if self.scans.get(&key).is_none_or(|s| s.0 != scan) {
                    return;
                }
                self.scans.remove(&key);
                self.store(key, result);
                self.advance(queue);
            }
            ExportMsg::Encoders { hardware, list } => {
                if self.detecting == Some(hardware) {
                    self.detecting = None;
                }
                self.encoders = Some((hardware, list));
                self.advance(queue);
            }
            ExportMsg::Slow(wait) => {
                if wait == self.wait && (self.prepare.is_some() || !self.starts.is_empty()) {
                    self.emit(SessionEvent::ExportScanning);
                }
            }
        }
    }

    fn store(&mut self, key: Key, result: Result<Box<Scanned>, MessageKey>) {
        let scanned = match result {
            Ok(scanned) => *scanned,
            Err(e) => {
                self.cache.insert(key, Err(e));
                return;
            }
        };
        let entry = self.cache.entry(key).or_insert_with(|| {
            Ok(Source {
                probed: scanned.probed,
                windows: Vec::new(),
            })
        });
        if let Ok(source) = entry {
            let windows = scanned.windows.into_iter();
            source
                .windows
                .extend(windows.map(|(s, w)| (s, Arc::new(w))));
        }
    }

    fn announce_later(&mut self) {
        self.wait += 1;
        if self.busy_after.is_zero() {
            return self.emit(SessionEvent::ExportScanning);
        }
        let (post, delay, wait) = (self.deps.post.clone(), self.busy_after, self.wait);
        thread::spawn(move || {
            thread::sleep(delay);
            post(ExportMsg::Slow(wait));
        });
    }

    fn emit(&self, e: SessionEvent) {
        (self.deps.emit)(e);
    }

    fn advance(&mut self, queue: &mut Queue) {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        while let Some(mut waiting) = self.starts.pop_front() {
            let previewed = self.previewed.filter(|p| p.0 == waiting.req.request_id);
            match self.try_plan(&mut waiting, previewed.map_or(now_ms, |p| p.1)) {
                Some(plan) => {
                    self.previewed = None;
                    self.launch(plan, waiting.holds, waiting.req.after, queue)
                }
                None => {
                    self.starts.push_front(waiting);
                    break;
                }
            }
        }
        if let Some(mut waiting) = self.prepare.take() {
            match self.try_plan(&mut waiting, now_ms) {
                Some(plan) => {
                    self.previewed = Some((plan.request_id, now_ms));
                    self.emit(SessionEvent::ExportPlan(Box::new(plan)))
                }
                None => self.prepare = Some(waiting),
            }
        }
        if self.starts.is_empty() && self.prepare.is_none() {
            // A failed scan is tried again by the next request.
            self.cache.retain(|_, r| r.is_ok());
        }
    }

    fn try_plan(&mut self, waiting: &mut Waiting, now_ms: u64) -> Option<ExportPlan> {
        let Waiting { req, context, .. } = waiting;
        let mut clips = Vec::new();
        let mut failed = Vec::new();
        let mut missing = false;
        let mut encoders = Vec::new();
        if req.reencode.is_some() {
            let hardware = context.settings.hardware_encode;
            match &self.encoders {
                Some((of, list)) if *of == hardware => encoders.clone_from(list),
                _ => {
                    missing = true;
                    self.detect(hardware);
                }
            }
        }
        for media in &context.media {
            let wanted = context.segments.iter().any(|s| {
                s.clip == media.id && req.segments.as_ref().is_none_or(|ids| ids.contains(&s.id))
            });
            if !wanted {
                continue;
            }
            // A missing file has no clip input, which the planner reports.
            let Ok(id) = MediaIdentity::of(&media.path) else {
                continue;
            };
            let key = (id.path.clone(), id.size, id.mtime_unix_ms);
            let spans: Vec<Span> = context
                .segments
                .iter()
                .filter(|s| {
                    s.clip == media.id
                        && req.segments.as_ref().is_none_or(|ids| ids.contains(&s.id))
                })
                .filter_map(|s| s.end.filter(|&e| e > s.start).map(|e| (s.start, e)))
                .collect();
            let reads = reads(&spans, req.shares_keyframes());
            match self.cache.get(&key) {
                Some(Ok(source)) => {
                    let unread: Vec<Read> = reads
                        .iter()
                        .copied()
                        .filter(|&r| source.window(r).is_none())
                        .collect();
                    if unread.is_empty() {
                        let probed = source.probed.clone();
                        clips.push(probed.clip(media.id, id, source.index(&reads)));
                    } else {
                        missing = true;
                        let probed = source.probed.clone();
                        self.scan(key, Some(probed), unread);
                    }
                }
                Some(Err(e)) => failed.push(e.clone()),
                None => {
                    missing = true;
                    self.scan(key, None, reads);
                }
            }
        }
        if missing {
            if !waiting.announced {
                waiting.announced = true;
                self.announce_later();
            }
            return None;
        }
        for reason in failed {
            self.emit(SessionEvent::Rejected(reason));
        }
        Some(plan(
            &waiting.req,
            &PlanInputs {
                clips: &clips,
                segments: &waiting.context.segments,
                settings: &waiting.context.settings,
                probe: self.deps.probe.as_ref(),
                now_ms,
                media: &waiting.context.media,
                project_file: waiting.context.project_file.as_deref(),
                encoders: &encoders,
            },
        ))
    }

    /// The first detection encodes test frames: never on this thread.
    fn detect(&mut self, hardware: bool) {
        if self.detecting == Some(hardware) {
            return;
        }
        self.detecting = Some(hardware);
        let post = self.deps.post.clone();
        thread::spawn(move || {
            let list = detect_encoders(hardware);
            post(ExportMsg::Encoders { hardware, list });
        });
    }

    fn scan(&mut self, key: Key, probed: Option<Probed>, reads: Vec<Read>) {
        if self.scans.contains_key(&key) {
            return;
        }
        self.next_scan += 1;
        let scan = self.next_scan;
        let token = CancelToken::new();
        self.scans.insert(key.clone(), (scan, token.clone()));
        let post = self.deps.post.clone();
        thread::spawn(move || {
            let stop = token.clone();
            let read = || {
                remote::with_cancel(Arc::new(move || stop.is_cancelled()), || {
                    scan_source(&key.0, probed, reads, &token)
                })
            };
            let result = catch_unwind(AssertUnwindSafe(read))
                .unwrap_or(Err(MessageKey::ExportUnsupportedMedia))
                .map(Box::new);
            post(ExportMsg::Scanned { key, scan, result });
        });
    }

    fn launch(
        &mut self,
        plan: ExportPlan,
        holds: Vec<remote::RemoteHold>,
        after: AfterMode,
        queue: &mut Queue,
    ) {
        if let Some(blocker) = plan.blockers.first() {
            let reason = blocker.message.clone();
            self.emit(SessionEvent::ExportPlan(Box::new(plan)));
            return self.refuse(reason);
        }
        let title = plan
            .outputs
            .first()
            .map(|o| o.file_name.clone())
            .unwrap_or_default();
        let inputs: Vec<PathBuf> = plan.sources.iter().map(|s| s.path.clone()).collect();
        let work = ExportWork {
            executor: self.deps.executor.clone(),
            plan,
            _holds: holds,
            done: Arc::default(),
        };
        let id = queue.push(JobSpec {
            kind: JobKind::Export,
            title,
            after: After::new(after, inputs.clone()),
            inputs,
            work: Box::new(work),
        });
        self.jobs.push(id);
        self.pushed = true;
        self.emit(SessionEvent::ExportQueued(id));
    }
}

pub(crate) fn scan_source(
    path: &Path,
    probed: Option<Probed>,
    reads: Vec<Read>,
    cancel: &CancelToken,
) -> Result<Scanned, MessageKey> {
    let probed = match probed {
        Some(probed) => probed,
        None => {
            let info = probe(path)?;
            let video = info.video.as_ref().ok_or(MediaError::NoVideo)?.index;
            let streams = probe_streams(path)?;
            let params = stream_params(Some(video), &streams);
            Probed {
                info,
                params,
                streams,
            }
        }
    };
    let cancelled = || cancel.is_cancelled();
    let origin = probed.info.start;
    let windows = reads
        .into_iter()
        .map(|read| {
            let (start, end) = read.span;
            let window = index_segment(path, origin, start, end, read.end_moves, &cancelled)?;
            Ok((read, window.index))
        })
        .collect::<Result<_, MediaError>>()?;
    Ok(Scanned { probed, windows })
}

#[cfg(test)]
mod tests {
    use sharpcut_media::Rational;

    use super::*;

    #[test]
    fn only_an_end_that_touches_a_start_can_move() {
        let at = |s, scale: i32| Timestamp::new(s * i64::from(scale), Rational::new(1, scale));
        let spans = [
            (at(0, 1), at(5, 1)),
            (at(5, 1000), at(9, 1000)),
            (at(10, 1), at(12, 1)),
            (at(3, 1), at(10, 90)),
        ];
        let moves = |shares| -> Vec<bool> {
            let reads = reads(&spans, shares);
            reads.iter().map(|r| r.end_moves).collect()
        };
        assert_eq!(moves(true), [true, false, false, true]);
        assert_eq!(moves(false), [false; 4]);
    }
}
