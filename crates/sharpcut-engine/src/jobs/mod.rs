//! One queue for every long task, one job at a time.

mod queue;

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

pub use crate::job::JobId;
pub(crate) use queue::same_place;
pub use queue::{EndedRun, Queue, QueueMsg};

use crate::detect::DetectResult;
use crate::export::types::ExportReport;
use crate::job::JobCtx;
use crate::markers::Marker;
use crate::messages::MessageKey;
pub use crate::settings::AfterMode;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Waiting,
    Downloading,
    Copying,
    Encoding,
    Finalizing,
    Analyzing,
}

#[derive(Clone, Debug)]
pub struct TaskProgress {
    pub fraction: f32,
    pub stage: Stage,
    pub item: usize,
    pub items: usize,
    /// For a download.
    pub transfer: Option<Transfer>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Transfer {
    pub done: u64,
    pub total: Option<u64>,
    pub per_second: u64,
}

#[derive(Clone, Debug, Default)]
pub struct TaskReport {
    pub outputs: Vec<PathBuf>,
    pub error: Option<MessageKey>,
    pub cancelled: bool,
    pub downloaded: Option<Box<Downloaded>>,
    pub warnings: Vec<MessageKey>,
    pub retry_software: bool,
    pub export: Option<Box<ExportReport>>,
    pub detected: Option<Box<Detected>>,
    pub objects: Option<Box<ObjectsFound>>,
}

/// A finished or failed download, for the session to go on with.
#[derive(Clone, Debug)]
pub struct Downloaded {
    pub url: PathBuf,
    pub error: Option<sharpcut_media::remote::RemoteError>,
}

/// What object detection saw; a stopped run keeps it.
#[derive(Clone, Debug)]
pub struct ObjectsFound {
    pub source: PathBuf,
    pub every_ms: u32,
    pub result: DetectResult,
}

#[derive(Clone, Debug)]
pub struct Detected {
    pub path: PathBuf,
    pub markers: Vec<Marker>,
}

/// Files no job may write over.
#[derive(Clone, Debug, Default)]
pub struct Protected(Arc<RwLock<Vec<PathBuf>>>, Arc<RwLock<Vec<PathBuf>>>);

impl Protected {
    pub fn set(&self, paths: Vec<PathBuf>) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = paths;
    }

    pub fn contains(&self, path: &Path) -> bool {
        holds(&self.0, path)
    }

    fn set_written(&self, paths: Vec<PathBuf>) {
        *self.1.write().unwrap_or_else(|e| e.into_inner()) = paths;
    }

    /// Written by a job that was still pending when this one was queued, so
    /// Overwrite was never meant for it.
    pub fn written(&self, path: &Path) -> bool {
        holds(&self.1, path)
    }
}

fn holds(list: &RwLock<Vec<PathBuf>>, path: &Path) -> bool {
    // Cloned: the checks touch the disk, and a writer must never wait for a slow volume.
    let paths = list.read().unwrap_or_else(|e| e.into_inner()).clone();
    paths.iter().any(|p| queue::same_place(p, path))
}

pub trait Work: Send + 'static {
    fn run(self: Box<Self>, ctx: &JobCtx<TaskProgress>, protected: &Protected) -> TaskReport;

    /// The same work with a software encoder.
    fn software_retry(&self) -> Option<Box<dyn Work>> {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobKind {
    Export,
    Remux,
    Merge,
    Transcode,
    Detect,
    Download,
}

pub struct JobSpec {
    pub kind: JobKind,
    pub title: String,
    /// Every listed file, skipped ones too: protected while the job is pending.
    pub inputs: Vec<PathBuf>,
    pub work: Box<dyn Work>,
    pub after: Option<After>,
}

/// What to do with a job's sources once all jobs of its run ended well.
#[derive(Clone, Debug)]
pub struct After {
    pub mode: AfterMode,
    /// The inputs the job turns into its outputs; skipped ones are not here.
    pub sources: Vec<PathBuf>,
}

impl After {
    pub fn new(mode: AfterMode, sources: Vec<PathBuf>) -> Option<After> {
        (mode != AfterMode::Keep).then_some(After { mode, sources })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobState {
    Queued,
    Running,
    Paused,
    Done,
    Failed,
    Cancelled,
}

impl JobState {
    /// Not ended yet.
    pub fn pending(self) -> bool {
        matches!(
            self,
            JobState::Queued | JobState::Running | JobState::Paused
        )
    }
}

#[derive(Clone, Debug)]
pub struct JobView {
    pub id: JobId,
    pub kind: JobKind,
    pub title: String,
    pub state: JobState,
    pub progress: Option<TaskProgress>,
    pub outputs: Vec<PathBuf>,
    pub error: Option<MessageKey>,
    pub warnings: Vec<MessageKey>,
    pub can_retry_software: bool,
}
