use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use sharpcut_media::Timestamp;
use sharpcut_media::export::cutplan::VideoCut;
use sharpcut_media::export::index::PacketIndex;
use sharpcut_media::export::{Container, CutMode, SnapMode, StreamType, VideoMethod};

use super::planner::VideoParams;
use crate::messages::MessageKey;
use crate::naming::TemplateIssue;
use crate::segments::{ClipId, SegmentId};
use crate::settings::AfterMode;
use crate::tools::TranscodeOptions;

/// Equal to the request id it answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlanId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ExportMode {
    #[default]
    Separate,
    Merge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum OnExists {
    #[default]
    AutoNumber,
    Overwrite,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputLocation {
    NextToSource,
    WorkingFolder,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Consent {
    Reencode,
    UseKeyframe,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamAction {
    Keep,
    Drop,
    /// Reserved for the Transcode engine; the planner reports it unavailable.
    Reencode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StreamKey {
    pub clip: ClipId,
    pub index: usize,
}

#[derive(Clone, Debug)]
pub struct ExportRequest {
    pub request_id: u64,
    pub mode: ExportMode,
    pub cut_mode: CutMode,
    pub snap: SnapMode,
    pub container: Container,
    /// The planner picks `container` from the source, falling back where its streams do not fit.
    pub same_as_source: bool,
    pub chapters: bool,
    pub template: String,
    pub location: OutputLocation,
    pub working_folder: Option<PathBuf>,
    pub on_exists: OnExists,
    /// Missing means undecided.
    pub consent: BTreeMap<SegmentId, Consent>,
    /// Missing means Keep.
    pub streams: BTreeMap<StreamKey, StreamAction>,
    /// None means all, in list order.
    pub segments: Option<Vec<SegmentId>>,
    pub write_log: bool,
    pub after: AfterMode,
    /// None cuts without re-encoding.
    pub reencode: Option<TranscodeOptions>,
}

/// What a log says that the plan does not otherwise keep.
#[derive(Clone, Copy, Debug)]
pub struct LogOptions {
    pub cut_mode: CutMode,
    pub snap: SnapMode,
}

#[derive(Clone, Debug)]
pub struct PartPlan {
    pub segment: SegmentId,
    pub clip: ClipId,
    pub requested_start: Timestamp,
    pub actual_start: Timestamp,
    pub end: Timestamp,
    pub video: VideoMethod,
    /// The packets to take; `cut.method` equals `video`.
    pub cut: VideoCut,
    /// Chapter title.
    pub title: String,
    /// First kept audio packet minus `actual_start`; per audio stream max abs.
    pub audio_offset_us: i64,
    pub est_bytes: u64,
}

#[derive(Clone, Debug)]
pub struct OutputPlan {
    pub file_name: String,
    pub path: PathBuf,
    pub parts: Vec<PartPlan>,
    pub est_bytes: u64,
    pub collides: bool,
}

#[derive(Clone, Debug)]
pub struct SourcePlan {
    pub clip: ClipId,
    pub path: PathBuf,
    /// As scanned; a different file must not be cut with this index.
    pub size: u64,
    pub mtime_unix_ms: i64,
    /// The container start time that segment time is relative to.
    pub origin: Timestamp,
    pub index: Arc<PacketIndex>,
    pub video_stream: usize,
    pub video: VideoParams,
    /// Kept streams with their kinds, video first.
    pub streams: Vec<(usize, StreamType)>,
}

#[derive(Clone, Debug)]
pub struct ConsentItem {
    pub segment: SegmentId,
    pub codec: String,
    pub encoder: String,
    pub frames: u32,
}

#[derive(Clone, Debug)]
pub struct StreamPlan {
    pub key: StreamKey,
    pub kind: StreamType,
    pub codec: String,
    pub action: StreamAction,
    pub compatible: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockerKind {
    NoSegments,
    OpenSegments,
    EmptySegment,
    TemplateInvalid,
    NamesInvalid,
    MergeIncompatible,
    StreamUnsupported,
    ConsentRequired,
    FileTooLarge,
    PathTooLong,
    NotEnoughSpace,
    ReadOnlyDestination,
    WorkingFolderUnset,
    SourceChanged,
    SegmentUnsupported,
}

#[derive(Clone, Debug)]
pub struct Blocker {
    pub kind: BlockerKind,
    pub message: MessageKey,
}

#[derive(Clone, Debug)]
pub struct DestInfo {
    pub dir: PathBuf,
    pub fs_label: String,
    pub free_bytes: u64,
    pub read_only: bool,
    pub max_file_bytes: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct ExportPlan {
    pub request_id: u64,
    pub mode: ExportMode,
    pub container: Container,
    pub on_exists: OnExists,
    /// Write chapters; false where the container has none.
    pub chapters: bool,
    pub sources: Vec<SourcePlan>,
    /// Project file and every clip source: never written over.
    pub protected: Vec<PathBuf>,
    pub outputs: Vec<OutputPlan>,
    pub streams: Vec<StreamPlan>,
    pub consent_needed: Vec<ConsentItem>,
    pub blockers: Vec<Blocker>,
    pub warnings: Vec<MessageKey>,
    pub template_issues: Vec<TemplateIssue>,
    pub dest: Option<DestInfo>,
    pub chapters_supported: bool,
    pub est_total_bytes: u64,
    /// None means no log files.
    pub log: Option<LogOptions>,
    pub reencode: Option<TranscodeOptions>,
}

impl ExportPlan {
    pub fn can_start(&self) -> bool {
        self.blockers.is_empty()
    }
}

#[derive(Clone, Debug)]
pub enum Phase {
    Copying,
    Reencoding,
    Finalizing,
}

#[derive(Clone, Debug)]
pub struct ExportProgress {
    pub output: usize,
    pub outputs_total: usize,
    pub fraction: f32,
    pub phase: Phase,
}

#[derive(Clone, Debug)]
pub enum PartResult {
    Done {
        method: VideoMethod,
        actual_start: Timestamp,
        audio_offset_us: i64,
    },
    Failed(MessageKey),
    Skipped,
}

#[derive(Clone, Debug)]
pub struct OutputResult {
    pub path: PathBuf,
    pub bytes: u64,
    pub parts: Vec<(SegmentId, PartResult)>,
}

#[derive(Clone, Debug)]
pub struct ExportReport {
    pub outputs: Vec<OutputResult>,
    pub cancelled: bool,
    pub error: Option<MessageKey>,
    /// Problems that did not fail any output.
    pub warnings: Vec<MessageKey>,
}
