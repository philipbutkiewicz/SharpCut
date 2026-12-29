pub mod location;
mod log;
pub mod names;
pub mod outputs;
pub mod planner;
pub mod run;
pub mod same_source;
pub mod service;
#[doc(hidden)]
pub mod testing;
pub mod types;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use sharpcut_media::MediaInfo;
use sharpcut_media::export::Container;
use sharpcut_media::export::index::PacketIndex;
use sharpcut_media::export::streams::SourceStream;
use sharpcut_media::transcode::EncoderInfo;

use crate::fs_detect::VolumeProbe;
use crate::job::JobCtx;
use crate::jobs::Protected;
use crate::project::MediaRef;
use crate::segments::{ClipId, Segment};
use crate::settings::Settings;
use planner::StreamParams;
use types::{ExportPlan, ExportProgress, ExportReport};

pub trait ExportExecutor: Send + Sync {
    fn run(&self, plan: &ExportPlan, ctx: &JobCtx<ExportProgress>) -> ExportReport;

    fn run_protected(
        &self,
        plan: &ExportPlan,
        ctx: &JobCtx<ExportProgress>,
        _protected: &Protected,
    ) -> ExportReport {
        self.run(plan, ctx)
    }
}

pub struct ClipInput {
    pub id: ClipId,
    pub path: PathBuf,
    pub info: MediaInfo,
    pub index: Arc<PacketIndex>,
    pub params: StreamParams,
    pub streams: Vec<SourceStream>,
    pub size: u64,
    pub mtime_unix_ms: i64,
}

pub struct PlanInputs<'a> {
    pub clips: &'a [ClipInput],
    pub segments: &'a [Segment],
    pub settings: &'a Settings,
    pub probe: &'a dyn VolumeProbe,
    pub now_ms: u64,
    pub media: &'a [MediaRef],
    pub project_file: Option<&'a Path>,
    pub encoders: &'a [EncoderInfo],
}

pub use planner::plan;

pub fn source_container(path: &Path) -> Container {
    same_source::container_of_source(path, "").unwrap_or(Container::Mkv)
}
