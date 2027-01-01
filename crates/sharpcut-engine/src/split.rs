use std::collections::BTreeMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use sharpcut_media::export::index::{PacketIndex, Scan, scan_file};
use sharpcut_media::export::split::{SplitError, part_count, split_points};
use sharpcut_media::export::{CancelCheck, Container, CutMode, SnapMode, StreamType};
use sharpcut_media::{MediaError, Timestamp, remote};

use crate::export::location::resolve_dir;
use crate::export::planner::StreamParams;
use crate::export::same_source::{Resolved, container_of_source, resolve_params};
use crate::export::service::{ExportWork, Probed, analyzed, scan_source};
use crate::export::types::{
    ExportMode, ExportPlan, ExportRequest, OnExists, OutputLocation, OutputResult, SourcePlan,
    StreamAction, StreamKey,
};
use crate::export::{ExportExecutor, PlanInputs, plan};
use crate::folder::{by_name, file_name, files_under, is_video};
use crate::fs_detect::{profile_or_strictest, system_probe};
use crate::fs_profile::FsProfile;
use crate::job::{CancelToken, JobCtx};
use crate::jobs::{After, AfterMode, JobKind, JobSpec, Protected, TaskProgress, TaskReport, Work};
use crate::messages::{MessageKey, SOURCE_SHORT};
use crate::naming::sanitise;
use crate::project::MediaRef;
use crate::segments::{ClipId, Rgb, Segment, SegmentId};
use crate::settings::Settings;
use crate::store::MediaIdentity;
use crate::tools::remux::is_chapter_track;

const CLIP: ClipId = ClipId(0);

#[derive(Clone, Debug)]
pub struct SplitOptions {
    pub minutes: u32,
    pub location: OutputLocation,
    pub working_folder: Option<PathBuf>,
    pub after: AfterMode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitStatus {
    Ready,
    Unreadable,
    TooShort,
    PartsExist,
    SeveralVideoTracks,
}

#[derive(Clone, Debug)]
pub struct SplitItem {
    pub path: PathBuf,
    pub duration: Option<Timestamp>,
    pub parts: usize,
    pub status: SplitStatus,
}

#[derive(Clone, Debug)]
pub struct SplitPlan {
    pub items: Vec<SplitItem>,
    pub options: SplitOptions,
}

impl SplitPlan {
    pub fn ready(&self) -> usize {
        self.ready_items().count()
    }

    fn ready_items(&self) -> impl Iterator<Item = &SplitItem> {
        self.items.iter().filter(|i| i.status == SplitStatus::Ready)
    }
}

/// The bool tells that something could not be read.
pub(crate) fn list_videos(dir: &Path, subfolders: bool) -> (Vec<PathBuf>, bool) {
    files_under(dir, subfolders, is_video)
}

/// Picture and sound decide; other streams that do not fit are left out.
fn container_for(path: &Path, probed: &Probed) -> Resolved {
    let shown = StreamParams {
        other: Vec::new(),
        ..probed.params.clone()
    };
    resolve_params(container_of_source(path, &probed.info.container), &[&shown])
}

struct PartNames {
    dir: PathBuf,
    stem: String,
    ext: &'static str,
    fs: FsProfile,
}

impl PartNames {
    fn new(
        source: &Path,
        container: Container,
        options: &SplitOptions,
    ) -> Result<PartNames, MessageKey> {
        let dir = resolve_dir(options.location, options.working_folder.as_deref(), source)?;
        let stem = source.file_stem().ok_or(MessageKey::NamesSourceHasNoName)?;
        Ok(PartNames {
            fs: profile_or_strictest(&*system_probe(), &dir),
            stem: stem.to_string_lossy().into_owned(),
            ext: container.ext(),
            dir,
        })
    }

    fn name(&self, part: usize) -> String {
        let name = format!("{}_part{part}.{}", self.stem, self.ext);
        sanitise(&name, &self.fs)
    }

    /// A part of any number, from whatever run.
    fn existing(&self) -> Option<String> {
        let first = self.fs.name_key(&self.name(0));
        let end = format!(".{}", self.ext);
        let start = first.strip_suffix(&format!("0{end}"))?;
        let entries = std::fs::read_dir(&self.dir).ok()?;
        entries
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .find(|name| {
                let key = self.fs.name_key(name);
                key.strip_prefix(start)
                    .and_then(|rest| rest.strip_suffix(&end))
                    .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            })
    }
}

/// `None` when cancelled.
pub(crate) fn check(
    files: &[PathBuf],
    options: &SplitOptions,
    length_s: u32,
    cancel: &CancelToken,
) -> Option<SplitPlan> {
    let mut files = files.to_vec();
    files.sort_by(|a, b| by_name(a, b));
    files.dedup();
    let items = files
        .into_iter()
        .map(|path| (!cancel.is_cancelled()).then(|| check_file(path, options, length_s, cancel)))
        .collect::<Option<Vec<_>>>()?;
    (!cancel.is_cancelled()).then(|| SplitPlan {
        items,
        options: options.clone(),
    })
}

fn check_file(
    path: PathBuf,
    options: &SplitOptions,
    length_s: u32,
    cancel: &CancelToken,
) -> SplitItem {
    let mut item = SplitItem {
        path,
        duration: None,
        parts: 0,
        status: SplitStatus::Unreadable,
    };
    if remote::is_remote(&item.path) {
        return item;
    }
    let Ok(probed) = scan_source(&item.path, None, Vec::new(), cancel).map(|s| s.probed) else {
        return item;
    };
    let videos = probed.streams.iter();
    let videos = videos.filter(|s| s.kind == StreamType::Video).count();
    let Some(duration) = probed.info.duration.filter(|_| videos > 0) else {
        return item;
    };
    item.duration = Some(duration);
    item.parts = part_count(duration, length_s);
    let parts_exist = || {
        let container = container_for(&item.path, &probed).container;
        PartNames::new(&item.path, container, options).is_ok_and(|n| n.existing().is_some())
    };
    item.status = if videos > 1 {
        SplitStatus::SeveralVideoTracks
    } else if item.parts < 2 {
        SplitStatus::TooShort
    } else if parts_exist() {
        SplitStatus::PartsExist
    } else {
        SplitStatus::Ready
    };
    item
}

pub(crate) fn jobs(
    split: &SplitPlan,
    length_s: u32,
    settings: &Settings,
    executor: Arc<dyn ExportExecutor>,
) -> Vec<JobSpec> {
    split
        .ready_items()
        .map(|i| JobSpec {
            kind: JobKind::Split,
            title: file_name(&i.path),
            inputs: vec![i.path.clone()],
            after: After::new(split.options.after, vec![i.path.clone()]),
            work: Box::new(SplitWork {
                source: i.path.clone(),
                options: split.options.clone(),
                length_s,
                settings: settings.clone(),
                executor: executor.clone(),
            }),
        })
        .collect()
}

struct Cuts {
    scan: Scan,
    zero: Timestamp,
    /// Past the last packet, in segment time.
    end: Timestamp,
    points: Vec<Timestamp>,
}

fn read_cuts(
    path: &Path,
    probed: &Probed,
    length_s: u32,
    cancel: CancelCheck,
) -> Result<Cuts, MessageKey> {
    let changed = || MessageKey::ExportSourceChanged {
        clip: file_name(path),
    };
    let video = probed.params.video.as_ref().ok_or_else(changed)?.stream;
    let duration = probed.info.duration.ok_or_else(changed)?;
    let scan = scan_file(path, cancel)?;
    if scan.changes {
        return Err(MessageKey::SplitTracksChange);
    }
    let origin = probed.info.start;
    let v = scan.index.streams.iter().find(|s| s.stream == video);
    let v = v.ok_or(MediaError::NoVideo)?;
    let zero = Timestamp::new(0, v.time_base);
    let end = end_of(&scan.index, origin).ok_or(MediaError::NoVideo)?;
    // A cut off file states more, and MKV counts its length from 0, not from its start.
    let length = duration.min(end);
    if part_count(length, length_s) < 2 {
        return Err(match scan.source_short {
            true => MessageKey::MediaTruncated,
            false => MessageKey::SplitTooShort,
        });
    }
    let points = split_points(v, origin, length, length_s).map_err(|e| match e {
        SplitError::NoKeyframe => MessageKey::SplitNoKeyframe,
        SplitError::JumpsBack => MessageKey::SplitJumpsBack,
    })?;
    Ok(Cuts {
        scan,
        zero,
        end,
        points,
    })
}

pub(crate) fn points_of(
    path: &Path,
    length_s: u32,
    opened: Timestamp,
    cancel: &CancelToken,
    stop: CancelCheck,
) -> Result<Vec<Timestamp>, MessageKey> {
    let mut probed = scan_source(path, None, Vec::new(), cancel)?.probed;
    // A file that grew since it was opened gets the parts the dialog showed.
    probed.info.duration = probed.info.duration.map(|d| d.min(opened));
    Ok(read_cuts(path, &probed, length_s, stop)?.points)
}

struct SplitWork {
    source: PathBuf,
    options: SplitOptions,
    length_s: u32,
    settings: Settings,
    executor: Arc<dyn ExportExecutor>,
}

impl Work for SplitWork {
    fn run(self: Box<Self>, ctx: &JobCtx<TaskProgress>, protected: &Protected) -> TaskReport {
        let (plan, source) = match analyzed(ctx, || self.plan(ctx)) {
            Ok(planned) => planned,
            Err(report) => return *report,
        };
        let mut warnings = plan.warnings.clone();
        let work = Box::new(ExportWork {
            executor: self.executor,
            plan,
            _holds: Vec::new(),
            done: Arc::default(),
        });
        let mut report = work.run(ctx, protected);
        let written = report.export.take().map_or(Vec::new(), |e| e.outputs);
        let whole = written.iter().all(untouched) && holds_everything(&source, &written);
        if report.error.is_none() && !report.cancelled && !whole {
            report.error = Some(MessageKey::SplitIncomplete);
        }
        if report.error.is_some() || report.cancelled {
            remove_parts(&mut report.outputs, &written);
        }
        report.warnings.retain(|w| !warnings.contains(w));
        warnings.append(&mut report.warnings);
        report.warnings = warnings;
        report
    }
}

impl SplitWork {
    fn request(
        &self,
        container: Container,
        streams: BTreeMap<StreamKey, StreamAction>,
    ) -> ExportRequest {
        ExportRequest {
            request_id: 0,
            mode: ExportMode::Separate,
            cut_mode: CutMode::Keyframe,
            snap: SnapMode::Before,
            container,
            same_as_source: false,
            chapters: false,
            // Only for the planner's checks: the numbers here start at 1.
            template: "${FILENAME}_part${SEG_NUM}${EXT}".into(),
            location: self.options.location,
            working_folder: self.options.working_folder.clone(),
            on_exists: OnExists::AutoNumber,
            consent: Default::default(),
            streams,
            segments: None,
            write_log: false,
            after: AfterMode::Keep,
            reencode: None,
        }
    }

    fn plan(&self, ctx: &JobCtx<TaskProgress>) -> Result<(ExportPlan, SourcePlan), MessageKey> {
        let changed = || MessageKey::ExportSourceChanged {
            clip: file_name(&self.source),
        };
        let file = MediaIdentity::of(&self.source).map_err(|_| changed())?;
        let probed = scan_source(&file.path, None, Vec::new(), &ctx.token())?.probed;
        let duration = probed.info.duration.ok_or_else(changed)?;
        if part_count(duration, self.length_s) < 2 {
            return Err(changed());
        }
        let target = container_for(&self.source, &probed);
        let container = target.container;
        let names = PartNames::new(&self.source, container, &self.options)?;
        if let Some(name) = names.existing() {
            return Err(MessageKey::ExportSkippedExisting { name });
        }

        let Cuts {
            scan,
            zero,
            end,
            points,
        } = read_cuts(&file.path, &probed, self.length_s, &|| ctx.cancel_check())?;
        if scan.header_undoes && container.is_ts() {
            return Err(MessageKey::SplitTracksChange);
        }
        let start = start_of(&scan.index, probed.info.start).map_or(zero, |t| t.min(zero));
        let segments = touching(zero, &points, end);

        let mut left_out = BTreeMap::new();
        let mut warnings = Vec::new();
        let chapters = probed.info.chapters > 0;
        if chapters {
            warnings.push(MessageKey::ToolChaptersNotCarried {
                name: file_name(&self.source),
            });
        }
        for o in &probed.params.other {
            if o.unsupported_in.contains(&container) {
                let index = o.stream;
                left_out.insert(StreamKey { clip: CLIP, index }, StreamAction::Drop);
                let mut streams = probed.streams.iter();
                if !(chapters
                    && streams.any(|s| s.index == index && is_chapter_track(&probed.info, s)))
                {
                    warnings.push(MessageKey::ToolStreamDropped {
                        name: file_name(&self.source),
                        stream: format!("#{} {}", o.stream, o.codec),
                    });
                }
            }
        }
        if let Some(wanted) = target.changed_from {
            warnings.push(MessageKey::ExportContainerChanged {
                wanted: wanted.label().into(),
                used: container.label().into(),
            });
        }
        if scan.source_short {
            warnings.push(SOURCE_SHORT);
        }

        let request = self.request(container, left_out);
        let media = MediaRef {
            id: CLIP,
            path: file.path.clone(),
            size: file.size,
            mtime_unix_ms: file.mtime_unix_ms,
            duration: Some(duration),
        };
        let clip = probed.clip(CLIP, file, Arc::new(scan.index));
        let mut plan = plan(
            &request,
            &PlanInputs {
                clips: &[clip],
                segments: &segments,
                settings: &self.settings,
                probe: system_probe().as_ref(),
                now_ms: 0,
                media: &[media],
                project_file: None,
                encoders: &[],
            },
        );
        if let Some(blocker) = plan.blockers.first() {
            return Err(blocker.message.clone());
        }
        // Every packet keeps its time, so no sound moves.
        plan.warnings
            .retain(|w| !matches!(w, MessageKey::ExportAvOffset { .. }));
        warnings.append(&mut plan.warnings);
        plan.warnings = warnings;
        plan.all_or_none = true;
        for (i, output) in plan.outputs.iter_mut().enumerate() {
            output.file_name = names.name(i);
            output.path = names.dir.join(&output.file_name);
        }

        let mut parts = plan.outputs.iter_mut().flat_map(|o| &mut o.parts);
        let first = parts.next().ok_or(MessageKey::ExportNoSegments)?;
        // Whatever comes before the first keyframe belongs to the first part.
        first.actual_start = start;
        first.cut.actual_start = start;
        first.cut.first_pos = 0;
        first.cut.drop.clear();
        let last = parts.next_back().ok_or(MessageKey::SplitNoKeyframe)?;
        // Subtitles and data can outlast the picture.
        last.cut.display_end = end;
        let source = plan.sources.first().cloned().ok_or_else(changed)?;
        Ok((plan, source))
    }
}

/// Sound priming and early cues can lie before the origin; the audio cut keeps those below 0.
fn start_of(index: &PacketIndex, origin: Timestamp) -> Option<Timestamp> {
    index
        .streams
        .iter()
        .filter(|s| s.kind != StreamType::AttachedPic)
        .filter_map(|s| {
            let times = s.packets.iter().filter_map(|p| p.time());
            let o = origin.rescale(s.time_base).pts;
            let first = times.filter(|&t| t >= 0).min()?;
            Some(Timestamp::new(first.saturating_sub(o), s.time_base))
        })
        .min()
}

/// Past the last packet of every stream, in segment time.
fn end_of(index: &PacketIndex, origin: Timestamp) -> Option<Timestamp> {
    index
        .streams
        .iter()
        .filter(|s| s.kind != StreamType::AttachedPic)
        .filter_map(|s| {
            let ends = s.packets.iter().filter_map(|p| {
                let time = p.time()?;
                Some(time.saturating_add(p.duration.max(1)))
            });
            let o = origin.rescale(s.time_base).pts;
            Some(Timestamp::new(ends.max()?.saturating_sub(o), s.time_base))
        })
        .max()
}

fn touching(start: Timestamp, points: &[Timestamp], end: Timestamp) -> Vec<Segment> {
    let starts = [start].into_iter().chain(points.iter().copied());
    let ends = points.iter().copied().chain([end]);
    starts
        .zip(ends)
        .enumerate()
        .map(|(i, (start, end))| Segment {
            id: SegmentId(i as u64 + 1),
            clip: CLIP,
            start,
            end: Some(end),
            name: String::new(),
            color: Rgb(0, 0, 0),
        })
        .collect()
}

/// Still the file this job wrote. File systems round the time, FAT to two seconds.
fn untouched(part: &OutputResult) -> bool {
    let Ok(now) = std::fs::symlink_metadata(&part.path) else {
        return false;
    };
    let same_time = match (part.modified, now.modified().ok()) {
        (Some(a), Some(b)) => {
            let apart = a.duration_since(b).or_else(|_| b.duration_since(a));
            apart.is_ok_and(|d| d <= Duration::from_secs(2))
        }
        _ => false,
    };
    now.is_file() && now.len() == part.bytes && same_time
}

/// All parts or none. Keeps in `outputs` what could not be removed.
fn remove_parts(outputs: &mut Vec<PathBuf>, written: &[OutputResult]) {
    outputs.retain(|path| {
        let ours = written.iter().any(|p| p.path == *path && untouched(p));
        ours && std::fs::remove_file(path).is_err()
    });
}

/// Every scanned packet is in one part, a cue across a cut and an open keyframe in two.
fn holds_everything(source: &SourcePlan, parts: &[OutputResult]) -> bool {
    source.streams.iter().all(|&(stream, kind)| {
        if matches!(kind, StreamType::AttachedPic | StreamType::Attachment) {
            return true;
        }
        let Some(index) = source.index.streams.iter().find(|s| s.stream == stream) else {
            return false;
        };
        let mut ranges: Vec<&Range<usize>> = parts
            .iter()
            .flat_map(|p| &p.taken)
            .filter(|t| t.0 == stream)
            .flat_map(|t| &t.1)
            .collect();
        ranges.sort_by_key(|r| r.start);
        let mut held = 0;
        let mut twice = Vec::new();
        for r in &ranges {
            if r.start > held {
                break;
            }
            twice.extend(r.start..r.end.min(held));
            held = held.max(r.end);
        }
        let may_repeat = |&pos: &usize| match kind {
            StreamType::Video => !index.leading(pos).is_empty(),
            StreamType::Audio => false,
            _ => true,
        };
        held == index.packets.len() && twice.iter().all(may_repeat)
    })
}

#[cfg(test)]
mod tests {
    use sharpcut_testmedia::{Cont, Kind, generate};

    use super::*;
    use crate::export::types::{ExportProgress, ExportReport};

    struct Never;

    impl ExportExecutor for Never {
        fn run(&self, _: &ExportPlan, _: &JobCtx<ExportProgress>) -> ExportReport {
            panic!("nothing may be written")
        }
    }

    #[test]
    fn a_cancel_while_the_file_is_read_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("clip.mp4");
        std::fs::copy(&generate(Kind::ClosedGop, Cont::Mp4).path, &source).unwrap();
        let work = Box::new(SplitWork {
            source: source.clone(),
            options: SplitOptions {
                minutes: 60,
                location: OutputLocation::NextToSource,
                working_folder: None,
                after: AfterMode::Delete,
            },
            length_s: 4,
            settings: Settings::default(),
            executor: Arc::new(Never),
        });
        // Once per packet, of which the file has several hundred.
        let cancel = CancelToken::cancelling_at(100);
        let ctx = JobCtx::new(cancel.clone(), Box::new(|_| {}));
        let report = work.run(&ctx, &Protected::default());
        assert!(report.cancelled && report.error.is_none(), "{report:?}");
        // One more by the job itself: the scan stopped at once.
        assert_eq!(cancel.checks(), 101);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
