//! Batch export: many project files, each cut and joined into one file.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use sharpcut_media::export::{Container, CutMode};
use sharpcut_media::{Rational, Timestamp, remote};

use crate::export::location::resolve_dir;
use crate::export::names::{NameInputs, NameItem, is_protected, name_outputs};
use crate::export::planner::copy_losses;
use crate::export::same_source::{container_of_source, resolve_params};
use crate::export::service::{ExportWork, Probed, scan_source};
use crate::export::types::{Consent, ExportMode, ExportRequest, OnExists, OutputLocation};
use crate::export::{ClipInput, ExportExecutor, PlanInputs, plan, source_container};
use crate::folder::{is_hidden, natural_cmp};
use crate::fs_detect::{profile_or_strictest, system_probe};
use crate::job::{CancelToken, JobCtx};
use crate::jobs::{
    After, AfterMode, JobKind, JobSpec, Protected, Stage, TaskProgress, TaskReport, Work,
};
use crate::messages::MessageKey;
use crate::naming::{DEFAULT_CUT_MERGED_TEMPLATE, ExportCounters, SegNameInfo};
use crate::project::{EndSpec, Project};
use crate::segments::{ClipId, ClipInfo, Editor, FrameIndex};
use crate::settings::{ExportSettings, Settings};
use crate::store::MediaIdentity;

/// The default merged template without its time stamp: a name that changes on
/// every run can never be recognised as done.
pub const TEMPLATE: &str = "${FILENAME}-cut-merged${EXT}";

/// True when the same project gets another name on every run.
pub fn changes_every_run(template: &str) -> bool {
    template.contains("${EPOCH_MS}") || template.contains("$(Timestamp)")
}

/// What the dialog chooses; everything else comes from the Export settings.
#[derive(Clone, Debug)]
pub struct BatchOptions {
    pub location: OutputLocation,
    pub working_folder: Option<PathBuf>,
    /// None means each source's container.
    pub container: Option<Container>,
    pub cut_mode: CutMode,
    /// The merged name template.
    pub template: String,
    /// Exports projects whose output already exists.
    pub again: bool,
    pub after: AfterMode,
}

impl BatchOptions {
    pub fn from_settings(e: &ExportSettings) -> BatchOptions {
        BatchOptions {
            location: e.location,
            working_folder: e.working_folder.clone(),
            container: e.container,
            cut_mode: e.cut_mode,
            template: if e.template_cut_merged == DEFAULT_CUT_MERGED_TEMPLATE {
                TEMPLATE.into()
            } else {
                e.template_cut_merged.clone()
            },
            again: false,
            after: AfterMode::Keep,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BatchStatus {
    Ready,
    Unreadable,
    MissingVideo,
    ChangedVideo,
    NoSegments,
    /// A segment has a start and no end.
    Unfinished,
    Exported,
    /// No output can be named.
    Blocked(MessageKey),
}

#[derive(Clone, Debug)]
pub struct BatchItem {
    pub project: PathBuf,
    pub status: BatchStatus,
    pub output: Option<PathBuf>,
    sources: Vec<PathBuf>,
    /// The videos the segments use, the first segment's first.
    used: Vec<PathBuf>,
}

/// The checked list, which is exactly what gets queued.
#[derive(Clone, Debug)]
pub struct BatchPlan {
    pub items: Vec<BatchItem>,
    pub options: BatchOptions,
}

impl BatchPlan {
    pub fn ready(&self) -> usize {
        let ready = |i: &&BatchItem| i.status == BatchStatus::Ready;
        self.items.iter().filter(ready).count()
    }
}

fn is_project(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("sharpcut"))
}

fn by_name(a: &Path, b: &Path) -> std::cmp::Ordering {
    natural_cmp(&a.to_string_lossy(), &b.to_string_lossy())
}

#[derive(Clone, Debug, Default)]
pub struct Listing {
    pub projects: Vec<PathBuf>,
    /// Something could not be read, so projects may be missing.
    pub incomplete: bool,
}

/// The project files of a folder in natural order. Hidden files and folders and
/// linked folders are left out.
pub fn list_projects(dir: &Path, subfolders: bool) -> Listing {
    let mut out = Listing::default();
    let mut folders = vec![(dir.to_path_buf(), 0)];
    while let Some((folder, depth)) = folders.pop() {
        // One unreadable folder must not hide the rest.
        let Ok(entries) = std::fs::read_dir(&folder) else {
            out.incomplete = true;
            continue;
        };
        for entry in entries {
            let Ok(entry) = entry else {
                out.incomplete = true;
                continue;
            };
            if is_hidden(&entry) {
                continue;
            }
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                out.incomplete = true;
                continue;
            };
            if kind.is_dir() {
                if subfolders && depth < 64 {
                    folders.push((path, depth + 1));
                } else {
                    out.incomplete |= subfolders;
                }
            } else if is_project(&path) {
                match std::fs::metadata(&path) {
                    Ok(m) if m.is_file() => out.projects.push(path),
                    Ok(_) => {}
                    Err(_) => out.incomplete = true,
                }
            }
        }
    }
    out.projects.sort_by(|a, b| by_name(a, b));
    out
}

/// The project with its videos found, as opening it would.
fn read(path: &Path) -> Option<Project> {
    let mut project = Project::read(path).ok()?;
    if project.clips.is_empty() {
        return None;
    }
    let dir = path.parent().unwrap_or(Path::new(""));
    for c in &mut project.clips {
        if !remote::is_remote(&c.path)
            && !c.path.exists()
            && let Some(found) = crate::session::beside(dir, c)
        {
            c.path = found;
        }
    }
    let known = |id: ClipId| project.clips.iter().any(|c| c.id == id);
    if !project.segments.iter().all(|s| known(s.clip)) {
        return None;
    }
    Some(project)
}

/// Problems that do not need the output name.
fn problem(project: &Project) -> Option<BatchStatus> {
    let complete = project.segments.iter().filter(|s| s.end != EndSpec::Open);
    if complete.count() == 0 {
        return Some(BatchStatus::NoSegments);
    }
    if project.segments.iter().any(|s| s.end == EndSpec::Open) {
        return Some(BatchStatus::Unfinished);
    }
    let mut changed = false;
    for clip in &project.clips {
        if !project.segments.iter().any(|s| s.clip == clip.id) {
            continue;
        }
        // A URL has no file to look at without opening it.
        if remote::is_remote(&clip.path) {
            return Some(BatchStatus::MissingVideo);
        }
        match MediaIdentity::of(&clip.path) {
            Ok(id) => changed |= (id.size, id.mtime_unix_ms) != (clip.size, clip.mtime_unix_ms),
            Err(_) => return Some(BatchStatus::MissingVideo),
        }
    }
    changed.then_some(BatchStatus::ChangedVideo)
}

/// The name the planner would give the joined file. Without a complete segment
/// the first video stands in, so the project keeps its name until it gets one.
/// The project's own working folder, else the batch's.
fn folder_for(options: &BatchOptions, project: &Project) -> Option<PathBuf> {
    crate::working_folder::resolve(
        project.working_folder.as_deref(),
        options.working_folder.as_deref(),
    )
    .path
}

fn planned_name(
    project: &Project,
    options: &BatchOptions,
    sources: &[PathBuf],
    now_ms: u64,
) -> Option<Result<PathBuf, MessageKey>> {
    let clip_of = |id: ClipId| project.clips.iter().find(|c| c.id == id);
    let folder = folder_for(options, project);
    let mut items = Vec::new();
    for (i, s) in project.segments.iter().enumerate() {
        let clip = clip_of(s.clip)?;
        let to = match s.end {
            EndSpec::At(end) => end,
            EndSpec::Open => continue,
            EndSpec::ToMediaEnd => clip
                .duration
                .or_else(|| sharpcut_media::probe(&clip.path).ok()?.duration)
                .unwrap_or(s.start),
        };
        let dir = match resolve_dir(options.location, folder.as_deref(), &clip.path) {
            Ok(dir) => dir,
            Err(e) => return Some(Err(e)),
        };
        items.push(NameItem {
            clip_path: remote::name(&clip.path),
            info: SegNameInfo {
                from: s.start,
                to,
                number: i + 1,
                total: project.segments.len(),
                selected_number: items.len() + 1,
                label: s.name.trim().to_string(),
            },
            dir,
        });
    }
    if items.is_empty() {
        let clip = project.clips.first()?;
        let zero = Timestamp::new(0, Rational::new(1, 1));
        let dir = match resolve_dir(options.location, folder.as_deref(), &clip.path) {
            Ok(dir) => dir,
            Err(e) => return Some(Err(e)),
        };
        items.push(NameItem {
            clip_path: remote::name(&clip.path),
            info: SegNameInfo {
                from: zero,
                to: zero,
                number: 1,
                total: 1,
                selected_number: 1,
                label: String::new(),
            },
            dir,
        });
    }
    let first = items.first()?;
    let container = options
        .container
        .unwrap_or_else(|| source_container(&first.clip_path));
    let probe = system_probe();
    let fs_for = |dir: &Path| profile_or_strictest(&*probe, dir);
    let named = name_outputs(
        &NameInputs {
            mode: ExportMode::Merge,
            template: &options.template,
            ext: &format!(".{}", container.ext()),
            items: &items,
            epoch_ms: now_ms,
            counter: ExportCounters::default(),
            protected: sources,
        },
        &fs_for,
    );
    Some(match named {
        Ok(outputs) => outputs
            .into_iter()
            .next()
            .map(|o| o.path)
            .ok_or(MessageKey::ExportNoSegments),
        Err(e) => Err(e.into()),
    })
}

/// Gives every project a name of its own, the same one on every run over the same list.
struct Names<'a> {
    claimed: HashSet<String>,
    sources: &'a [PathBuf],
}

impl Names<'_> {
    /// The first of `name`, `name (1)`, ... that no earlier project has and `free` allows.
    fn claim(&mut self, planned: &Path, free: impl Fn(&Path) -> bool) -> PathBuf {
        let dir = planned.parent().unwrap_or(Path::new(""));
        let fs = profile_or_strictest(&*system_probe(), dir);
        let name = planned.file_name().unwrap_or_default().to_string_lossy();
        let (stem, ext) = match name.rfind('.') {
            Some(i) if i > 0 => name.split_at(i),
            _ => (&*name, ""),
        };
        // The same folder reached through a link must not look like another one.
        let real = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        let mut n = 0u32;
        loop {
            let path = if n == 0 {
                planned.to_path_buf()
            } else {
                let suffix = format!(" ({n})");
                let mut stem = stem.to_string();
                while !fs.fits_name(&format!("{stem}{suffix}{ext}")) && stem.pop().is_some() {}
                dir.join(format!("{stem}{suffix}{ext}"))
            };
            n += 1;
            let same = real.join(path.file_name().unwrap_or_default());
            let key = fs.name_key(&same.to_string_lossy());
            if !self.claimed.contains(&key)
                && !is_protected(&path, self.sources, &fs)
                && free(&path)
            {
                self.claimed.insert(key);
                return path;
            }
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// The first segment's video first: "Same as source" goes by it.
fn used_videos(project: &Project) -> Vec<PathBuf> {
    let mut videos = Vec::new();
    for s in &project.segments {
        let clip = project.clips.iter().find(|c| c.id == s.clip);
        if let Some(c) = clip
            && !videos.contains(&c.path)
        {
            videos.push(c.path.clone());
        }
    }
    videos
}

/// The pre-flight. Reads the project files and looks at their videos; writes nothing.
pub fn check(projects: &[PathBuf], options: &BatchOptions, settings: &ExportSettings) -> BatchPlan {
    check_until(projects, options, settings, &CancelToken::new())
        .expect("a new token is never cancelled")
}

/// `None` when cancelled before it finished.
pub fn check_until(
    projects: &[PathBuf],
    options: &BatchOptions,
    settings: &ExportSettings,
    cancel: &CancelToken,
) -> Option<BatchPlan> {
    let mut projects = projects.to_vec();
    projects.sort_by(|a, b| by_name(a, b));
    projects.dedup();
    let read: Vec<Option<Project>> = projects
        .iter()
        .map(|p| if cancel.is_cancelled() { None } else { read(p) })
        .collect();
    let sources: Vec<PathBuf> = read
        .iter()
        .flatten()
        .flat_map(|p| p.clips.iter().map(|c| c.path.clone()))
        .collect();
    let now = now_ms();
    let mut names = Names {
        claimed: HashSet::new(),
        sources: &sources,
    };
    let number_new = options.again && settings.on_exists == OnExists::AutoNumber;
    let items = projects
        .into_iter()
        .zip(read)
        .map(|(path, project)| {
            let mut item = BatchItem {
                project: path,
                status: BatchStatus::Unreadable,
                output: None,
                sources: Vec::new(),
                used: Vec::new(),
            };
            let Some(project) = project else {
                return item;
            };
            if cancel.is_cancelled() {
                return item;
            }
            item.sources = project.clips.iter().map(|c| c.path.clone()).collect();
            item.used = used_videos(&project);
            let problem = problem(&project);
            // A flagged project still holds its name, or the next one would take it.
            let planned = match planned_name(&project, options, &sources, now) {
                Some(Ok(planned)) => planned,
                Some(Err(e)) => {
                    item.status = problem.unwrap_or(BatchStatus::Blocked(e));
                    return item;
                }
                None => {
                    item.status = problem.unwrap_or(BatchStatus::NoSegments);
                    return item;
                }
            };
            let ready = problem.is_none();
            let output = names.claim(&planned, |p| {
                !(ready && number_new) || p.symlink_metadata().is_err()
            });
            item.status = match problem {
                Some(p) => p,
                None if !options.again && output.is_file() => BatchStatus::Exported,
                None => BatchStatus::Ready,
            };
            item.output = Some(output);
            item
        })
        .collect();
    if cancel.is_cancelled() {
        return None;
    }
    Some(BatchPlan {
        items,
        options: options.clone(),
    })
}

/// The videos whose streams must be read to know what a copy of them loses.
pub struct LossReading {
    projects: Vec<Vec<PathBuf>>,
    container: Option<Container>,
}

/// Reads nothing: the list waits for this.
pub fn loss_reading(batch: &BatchPlan) -> LossReading {
    let container = batch.options.container;
    let projects = batch
        .items
        .iter()
        .filter(|i| i.status == BatchStatus::Ready)
        .filter_map(|i| videos_to_read(i, container))
        .collect();
    LossReading {
        projects,
        container,
    }
}

/// A warning for each crop or rotation that the copies of the ready projects lose.
pub fn losses(batch: &BatchPlan, cancel: &CancelToken) -> Vec<MessageKey> {
    loss_reading(batch).read(cancel)
}

impl LossReading {
    pub fn is_empty(&self) -> bool {
        self.projects.is_empty()
    }

    pub fn read(&self, cancel: &CancelToken) -> Vec<MessageKey> {
        let mut found = Vec::new();
        // One container chosen for all: each loss once said is enough.
        let most = self.container.map_or(usize::MAX, |c| {
            usize::from(c.loses_crop()) + usize::from(c.loses_rotation())
        });
        for videos in &self.projects {
            if found.len() >= most {
                break;
            }
            let scan = |p: &Path| scan_source(p, None, Vec::new(), cancel).map(|s| s.probed);
            let Some(probed) = scan_videos(videos, cancel, scan) else {
                continue;
            };
            let target = self.container.unwrap_or_else(|| {
                let wanted = container_of_source(&videos[0], &probed[0].info.container);
                let params: Vec<_> = probed.iter().map(|p| &p.params).collect();
                resolve_params(wanted, &params).container
            });
            for video in probed.iter().filter_map(|p| p.params.video.as_ref()) {
                for loss in copy_losses(target, video) {
                    if !found.contains(&loss) {
                        found.push(loss);
                    }
                }
            }
        }
        found
    }
}

/// `None` when one cannot be read, or once cancelled.
fn scan_videos<T, E>(
    videos: &[PathBuf],
    cancel: &CancelToken,
    scan: impl Fn(&Path) -> Result<T, E>,
) -> Option<Vec<T>> {
    videos
        .iter()
        .map(|p| {
            if cancel.is_cancelled() {
                return None;
            }
            scan(p).ok()
        })
        .collect()
}

fn videos_to_read(item: &BatchItem, container: Option<Container>) -> Option<Vec<PathBuf>> {
    // Whatever loses a crop loses a rotation too.
    if container.is_some_and(|c| !c.loses_rotation()) {
        return None;
    }
    let videos = &item.used;
    let first = videos.first()?;
    if container.is_none() {
        // These sources carry neither.
        let bare = |p: &PathBuf| {
            !matches!(
                container_of_source(p, ""),
                None | Some(Container::Mp4 | Container::Mov | Container::Mkv | Container::WebM)
            )
        };
        // Only they, and a name that says nothing, can end up where something is lost.
        let may_lose = container_of_source(first, "").is_none_or(Container::loses_rotation);
        if !may_lose || videos.iter().all(bare) {
            return None;
        }
    }
    Some(videos.clone())
}

/// One job per ready project.
pub(crate) fn jobs(
    batch: &BatchPlan,
    settings: &Settings,
    executor: Arc<dyn ExportExecutor>,
) -> Vec<JobSpec> {
    let sources: Arc<Vec<PathBuf>> = Arc::new(
        batch
            .items
            .iter()
            .flat_map(|i| i.sources.iter().cloned())
            .collect(),
    );
    batch
        .items
        .iter()
        .filter(|i| i.status == BatchStatus::Ready)
        .filter_map(|i| {
            let title = i.project.file_name()?.to_string_lossy().into_owned();
            Some(JobSpec {
                kind: JobKind::Export,
                title,
                inputs: i.sources.clone(),
                after: After::new(batch.options.after, i.sources.clone()),
                work: Box::new(BatchWork {
                    project: i.project.clone(),
                    output: i.output.clone()?,
                    options: batch.options.clone(),
                    settings: settings.clone(),
                    sources: sources.clone(),
                    executor: executor.clone(),
                }),
            })
        })
        .collect()
}

/// Reads and plans when its turn comes, so a large batch starts at once.
struct BatchWork {
    project: PathBuf,
    output: PathBuf,
    options: BatchOptions,
    settings: Settings,
    /// Every video of the batch: none may be written over.
    sources: Arc<Vec<PathBuf>>,
    executor: Arc<dyn ExportExecutor>,
}

impl Work for BatchWork {
    fn run(self: Box<Self>, ctx: &JobCtx<TaskProgress>, protected: &Protected) -> TaskReport {
        if !self.options.again && self.output.is_file() {
            let name = file_name(&self.output);
            return TaskReport {
                warnings: vec![MessageKey::ExportSkippedExisting { name }],
                ..TaskReport::default()
            };
        }
        ctx.progress_now(TaskProgress {
            transfer: None,
            fraction: 0.0,
            stage: Stage::Analyzing,
            item: 0,
            items: 1,
        });
        let planned = self.plan(ctx);
        if ctx.cancel_check() {
            return TaskReport {
                cancelled: true,
                ..TaskReport::default()
            };
        }
        let plan = match planned {
            Ok(plan) => plan,
            Err(error) => {
                return TaskReport {
                    error: Some(error),
                    ..TaskReport::default()
                };
            }
        };
        let warnings = plan.warnings.clone();
        let work = Box::new(ExportWork {
            executor: self.executor,
            plan,
            _holds: Vec::new(),
            done: Arc::default(),
        });
        let mut report = work.run(ctx, protected);
        report.warnings.splice(0..0, warnings);
        report
    }
}

impl BatchWork {
    fn plan(
        &self,
        ctx: &JobCtx<TaskProgress>,
    ) -> Result<crate::export::types::ExportPlan, MessageKey> {
        let unreadable = || MessageKey::SessionProjectUnreadable;
        let project = read(&self.project).ok_or_else(unreadable)?;
        let token = ctx.token();
        let mut scanned: Vec<(ClipId, MediaIdentity, Probed, Vec<_>)> = Vec::new();
        let mut durations = Vec::new();
        for media in &project.clips {
            let spans: Vec<(Timestamp, Option<Timestamp>)> = project
                .segments
                .iter()
                .filter(|s| s.clip == media.id)
                .map(|s| {
                    let end = match s.end {
                        EndSpec::At(end) => Some(end),
                        _ => None,
                    };
                    (s.start, end)
                })
                .collect();
            let mut duration = media.duration;
            if !spans.is_empty() {
                let id = MediaIdentity::of(&media.path).map_err(|_| {
                    MessageKey::ExportSourceChanged {
                        clip: file_name(&media.path),
                    }
                })?;
                let head = scan_source(&id.path, None, Vec::new(), &token)?;
                let probed = head.probed;
                duration = probed.info.duration.or(duration);
                let end = duration.ok_or_else(unreadable)?;
                let spans: Vec<_> = spans
                    .iter()
                    .map(|&(start, to)| (start, to.unwrap_or(end)))
                    .filter(|&(start, to)| to > start)
                    .collect();
                let windows = scan_source(&id.path, Some(probed.clone()), spans, &token)?.windows;
                scanned.push((media.id, id, probed, windows));
            }
            durations.push(duration.unwrap_or(Timestamp::new(0, Rational::new(1, 1))));
        }
        let mut editor = Editor::with_clips(
            project
                .clips
                .iter()
                .zip(durations)
                .map(|(c, duration)| ClipInfo {
                    id: c.id,
                    name: String::new(),
                    duration,
                    frames: FrameIndex::new(Vec::new(), Rational::new(1, 1_000_000)),
                })
                .collect(),
        );
        let rejected = project.apply_to(&mut editor).len();
        if rejected > 0 {
            return Err(MessageKey::SessionSegmentsSkipped { count: rejected });
        }
        let segments = editor.segments().to_vec();
        let clips: Vec<ClipInput> = scanned
            .into_iter()
            .map(|(id, file, probed, windows)| {
                let parts: Vec<_> = windows.iter().map(|w| &w.1).collect();
                ClipInput {
                    id,
                    path: file.path,
                    info: probed.info,
                    index: Arc::new(sharpcut_media::export::index::merge_indexes(&parts)),
                    params: probed.params,
                    streams: probed.streams,
                    size: file.size,
                    mtime_unix_ms: file.mtime_unix_ms,
                }
            })
            .collect();
        let e = &self.settings.export;
        let first = segments
            .first()
            .and_then(|s| project.clips.iter().find(|c| c.id == s.clip))
            .ok_or(MessageKey::ExportNoSegments)?;
        let container = self
            .options
            .container
            .unwrap_or_else(|| source_container(&first.path));
        let same_as_source = self.options.container.is_none();
        let request = ExportRequest {
            request_id: 0,
            mode: ExportMode::Merge,
            cut_mode: self.options.cut_mode,
            snap: e.snap,
            container,
            same_as_source,
            chapters: e.chapters_merge,
            template: self.options.template.clone(),
            location: self.options.location,
            working_folder: folder_for(&self.options, &project),
            on_exists: if self.options.again {
                e.on_exists
            } else {
                OnExists::AutoNumber
            },
            // Asked once for the whole batch.
            consent: segments.iter().map(|s| (s.id, Consent::Reencode)).collect(),
            streams: Default::default(),
            segments: None,
            write_log: e.write_log,
            after: AfterMode::Keep,
            reencode: None,
        };
        let probe = system_probe();
        let mut out = plan(
            &request,
            &PlanInputs {
                clips: &clips,
                segments: &segments,
                settings: &self.settings,
                probe: probe.as_ref(),
                now_ms: now_ms(),
                media: &project.clips,
                project_file: Some(&self.project),
                encoders: &[],
            },
        );
        if let Some(blocker) = out.blockers.first() {
            return Err(blocker.message.clone());
        }
        out.protected.extend(self.sources.iter().cloned());
        let output = out
            .outputs
            .first_mut()
            .ok_or(MessageKey::ExportNoSegments)?;
        let mut path = self.output.clone();
        if same_as_source && out.container != container {
            // The name was claimed for the source's container.
            path.set_extension(out.container.ext());
            if path.symlink_metadata().is_ok() {
                return Err(MessageKey::ExportSkippedExisting {
                    name: file_name(&path),
                });
            }
        }
        output.file_name = file_name(&path);
        output.path = path;
        Ok(out)
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cancel_stops_the_reading_between_videos() {
        let cancel = CancelToken::new();
        let read = std::cell::Cell::new(0);
        let videos = [PathBuf::from("a"), PathBuf::from("b")];
        let got = scan_videos(&videos, &cancel, |_| {
            read.set(read.get() + 1);
            cancel.cancel();
            Ok::<_, ()>(())
        });
        assert!(got.is_none());
        assert_eq!(read.get(), 1);
    }
}
