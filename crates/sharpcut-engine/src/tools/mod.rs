pub mod builtin;
pub mod chapters;
pub mod common;
pub mod detect;
pub mod estimate;
pub mod inspect;
pub mod merge;
pub mod options;
pub mod presets;
pub mod remux;
pub mod service;
pub mod transcode;
pub mod transform;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use sharpcut_media::MediaInfo;
use sharpcut_media::export::streams::SourceStream;
use sharpcut_media::export::{Container, StreamType};
use sharpcut_media::remote::{Credentials, Stamp};
use sharpcut_media::transcode::EncoderInfo;

pub use options::TranscodeOptions;
pub use transform::{Change, CropShare, Method, Resize, TransformPlan};

use crate::export::planner::StreamParams;
use crate::export::types::OnExists;
use crate::fs_detect::VolumeProbe;
use crate::jobs::{AfterMode, JobId, JobSpec, JobView, ObjectsFound};
use crate::markers::Marker;
use crate::messages::MessageKey;
use crate::settings::Settings;

#[derive(Clone, Debug)]
pub struct InputInfo {
    pub id: u64,
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    pub mtime_ms: i64,
    pub stamp: Option<Stamp>,
    pub media: MediaInfo,
    pub streams: Vec<SourceStream>,
    pub params: StreamParams,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InspectError {
    Login { failed: bool },
    Confirm,
    Failed(MessageKey),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Destination {
    NextToSource,
    Folder(PathBuf),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrackLayout {
    Follow(u64),
    KeepAll,
    Custom(Vec<OutputTrack>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputTrack {
    pub kind: StreamType,
    pub sources: BTreeMap<u64, usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackCell {
    Stream(usize),
    Silence,
    Nothing,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedTrack {
    pub kind: StreamType,
    pub codec: String,
    pub language: Option<String>,
    pub channels: u32,
    pub cells: Vec<TrackCell>,
}

#[derive(Clone, Debug)]
pub enum ToolSpec {
    Remux {
        container: Container,
        drop: BTreeMap<(u64, usize), bool>,
        skip: BTreeSet<u64>,
    },
    Merge {
        container: Container,
        reencode: Option<TranscodeOptions>,
        chapters: bool,
        layout: TrackLayout,
    },
    Transcode {
        options: TranscodeOptions,
    },
    Transform {
        change: Change,
        method: Method,
        quality: u8,
    },
}

#[derive(Clone, Debug)]
pub struct ToolRequest {
    pub request_id: u64,
    pub inputs: Vec<u64>,
    pub spec: ToolSpec,
    pub dest: Destination,
    pub template: String,
    pub on_exists: OnExists,
    pub write_log: bool,
    pub after: AfterMode,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolIssue {
    pub input: Option<u64>,
    pub message: MessageKey,
    pub blocks: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DroppedStream {
    pub input: u64,
    pub stream: usize,
    pub kind: StreamType,
    pub codec: String,
}

#[derive(Clone, Debug, Default)]
pub struct ToolPreview {
    pub request_id: u64,
    pub outputs: Vec<PathBuf>,
    pub issues: Vec<ToolIssue>,
    pub dropped: Vec<DroppedStream>,
    pub tracks: Vec<PlannedTrack>,
    pub tracks_differ: bool,
    pub est_bytes: u64,
    pub rough: bool,
    pub can_reencode: bool,
    /// One per listed input, in list order.
    pub transforms: Vec<TransformPlan>,
}

pub struct Planned {
    pub preview: ToolPreview,
    pub jobs: Vec<JobSpec>,
}

pub struct ToolEnv<'a> {
    pub settings: &'a Settings,
    pub probe: &'a dyn VolumeProbe,
    pub encoders: &'a [EncoderInfo],
    pub now_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChapterFormat {
    YouTube,
    Csv,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimeBasis {
    Source,
    Merged,
}

#[derive(Clone, Debug)]
pub struct ChapterRequest {
    pub format: ChapterFormat,
    pub basis: TimeBasis,
    pub leading: Option<String>,
    pub default_name: String,
}

#[derive(Clone, Debug)]
pub struct ChapterResult {
    pub text: String,
    pub basis: TimeBasis,
    pub warnings: Vec<MessageKey>,
    pub needs_leading: bool,
}

#[derive(Clone, Debug)]
pub enum ToolCommand {
    Inspect {
        id: u64,
        path: PathBuf,
        login: Option<Credentials>,
    },
    Forget(u64),
    Preview(ToolRequest),
    Enqueue(ToolRequest),
    CancelPending,
    DetectEncoders,
    SavePreset(String, TranscodeOptions),
    DeletePreset(String),
    Chapters(ChapterRequest),
    CancelJob(JobId),
    PauseJob(JobId),
    ResumeJob(JobId),
    PauseAllJobs,
    ResumeAllJobs,
    DetectObjects(crate::detect::DetectRequest),
    CancelAllJobs,
    ClearFinished,
    RetrySoftware(JobId),
    Detect {
        inputs: Vec<PathBuf>,
        options: detect::DetectOptions,
    },
}

#[derive(Clone, Debug)]
pub enum ToolEvent {
    Inspected(u64, Result<Box<InputInfo>, InspectError>),
    Preview(ToolPreview),
    Enqueued(Vec<JobId>),
    Encoders {
        list: Vec<EncoderInfo>,
        tone_map: bool,
    },
    Presets(Vec<(String, TranscodeOptions)>),
    Chapters(ChapterResult),
    Jobs(Vec<JobView>),
    DetectQueued(Vec<JobId>),
    Detected {
        job: JobId,
        path: PathBuf,
        markers: Vec<Marker>,
    },
    Objects {
        job: JobId,
        found: Box<ObjectsFound>,
    },
}
