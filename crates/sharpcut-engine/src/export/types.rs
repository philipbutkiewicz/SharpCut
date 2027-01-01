use std::collections::BTreeMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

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
    /// The planner reports it unavailable.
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
    /// `None` means all, in list order.
    pub segments: Option<Vec<SegmentId>>,
    pub write_log: bool,
    pub after: AfterMode,
    /// `None` cuts without re-encoding.
    pub reencode: Option<TranscodeOptions>,
}

impl ExportRequest {
    /// Touching segments then meet at a keyframe.
    pub(crate) fn shares_keyframes(&self) -> bool {
        self.cut_mode == CutMode::Keyframe && self.reencode.is_none()
    }
}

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
    pub requested_end: Timestamp,
    pub actual_start: Timestamp,
    /// Where the next part starts, if one joins on.
    pub end: Timestamp,
    /// The part before ends where this one starts.
    pub joins_before: bool,
    pub video: VideoMethod,
    pub cut: VideoCut,
    pub title: String,
    /// Relative to `actual_start`; per audio stream the max abs.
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
    pub chapters: bool,
    pub sources: Vec<SourcePlan>,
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
    pub log: Option<LogOptions>,
    /// Every packet is kept and accounted for; the first failed or taken output ends the run.
    pub all_or_none: bool,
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
    /// To tell the file from one that took its place.
    pub modified: Option<SystemTime>,
    /// Index positions written, by source stream; only with `all_or_none`.
    pub taken: Vec<(usize, Vec<Range<usize>>)>,
    pub parts: Vec<(SegmentId, PartResult)>,
}

#[derive(Clone, Debug)]
pub struct ExportReport {
    pub outputs: Vec<OutputResult>,
    pub cancelled: bool,
    pub error: Option<MessageKey>,
    pub warnings: Vec<MessageKey>,
}
