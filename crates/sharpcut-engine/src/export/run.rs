use sharpcut_media::remote;
use std::io;
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use sharpcut_media::export::chapters::Chapter;
use sharpcut_media::export::copy::{PartCopy, PartStats, SourceReader, StreamClock, copy_part};
use sharpcut_media::export::cutplan::plan_audio_cut;
use sharpcut_media::export::editlist::trim_edit_list;
use sharpcut_media::export::join::JoinTrack;
use sharpcut_media::export::mux::{Muxer, OutputStreamSpec};
use sharpcut_media::export::splice::{EncoderChoice, add_parameter_sets, tail_cut, write_boundary};
use sharpcut_media::export::streams::{probe_metadata, probe_streams};
use sharpcut_media::export::{CancelCheck, StreamType, VideoMethod};
use sharpcut_media::transcode::{InputSpec, TranscodeError, TranscodeJob, VideoTarget, transcode};
use sharpcut_media::{MediaError, Rational, Timestamp};

use super::ExportExecutor;
use super::log::{self, Outcome};
use super::outputs::OutputSet;
use super::types::*;
use crate::job::JobCtx;
use crate::jobs::Protected;
use crate::messages::{MessageKey, SOURCE_SHORT};
use crate::store::MediaIdentity;
use crate::tools::TranscodeOptions;
use crate::tools::options::size_for;
use crate::tools::transcode::threads;

const US: Rational = Rational::new(1, 1_000_000);

pub struct MediaExecutor;

impl ExportExecutor for MediaExecutor {
    fn run(&self, plan: &ExportPlan, ctx: &JobCtx<ExportProgress>) -> ExportReport {
        self.run_protected(plan, ctx, &Protected::default())
    }

    fn run_protected(
        &self,
        plan: &ExportPlan,
        ctx: &JobCtx<ExportProgress>,
        protected: &Protected,
    ) -> ExportReport {
        let mut report = ExportReport {
            outputs: Vec::new(),
            cancelled: false,
            error: None,
            warnings: Vec::new(),
        };
        let mut meter = Meter {
            ctx,
            outputs_total: plan.outputs.len(),
            total: plan.est_total_bytes.max(1),
            base: 0,
            output: 0,
            est: 0,
            written: 0,
        };
        let mut abort = false;
        for (i, output) in plan.outputs.iter().enumerate() {
            report.cancelled |= ctx.cancel_check();
            let mut result = OutputResult {
                path: output.path.clone(),
                bytes: 0,
                modified: None,
                taken: Vec::new(),
                parts: Vec::new(),
            };
            if report.cancelled || abort {
                result.parts = skipped(output);
                let outcome = match &report.error {
                    Some(key) if abort => Outcome::Failed(key.clone()),
                    _ => Outcome::Cancelled,
                };
                add_log(plan, output, &result, &outcome, &mut report.warnings);
                report.outputs.push(result);
                continue;
            }
            meter.start(i, output.est_bytes);
            let written = catch_unwind(AssertUnwindSafe(|| match &plan.reencode {
                Some(options) => write_reencoded(plan, options, output, protected, &mut meter),
                None => write_output(plan, output, protected, &mut meter),
            }))
            .unwrap_or_else(|_| Err(MediaError::Mux.into()));
            // Whatever went wrong, a replaced source is the better explanation.
            let written = written.map_err(|f| match unchanged(plan, output) {
                Err(error) if !matches!(f.error, Error::Media(MediaError::Cancelled)) => Failure {
                    part: f.part,
                    error,
                },
                _ => f,
            });
            let mut outcome = Outcome::Done;
            match written {
                Ok(written) => {
                    result.path = written.path;
                    if written.short && !report.warnings.contains(&SOURCE_SHORT) {
                        report.warnings.push(SOURCE_SHORT);
                    }
                    result.bytes = written.bytes;
                    result.modified = written.modified;
                    result.taken = written.taken;
                    result.parts = output
                        .parts
                        .iter()
                        .zip(written.offsets)
                        .map(|(p, offset)| {
                            let done = PartResult::Done {
                                method: p.video.clone(),
                                actual_start: p.actual_start,
                                audio_offset_us: offset,
                            };
                            (p.segment, done)
                        })
                        .collect();
                }
                Err(Failure {
                    error: Error::Media(MediaError::Cancelled),
                    ..
                }) => {
                    report.cancelled = true;
                    result.parts = skipped(output);
                    outcome = Outcome::Cancelled;
                }
                Err(Failure { part, error }) => {
                    let name = output.file_name.clone();
                    let full = matches!(
                        error,
                        Error::Media(MediaError::DiskFull)
                            | Error::Io(io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded)
                    );
                    let key = match error {
                        _ if full => MessageKey::ExportDiskFull,
                        Error::Media(e) => e.into(),
                        Error::Changed(clip) => MessageKey::ExportSourceChanged { clip },
                        Error::Key(key) => key,
                        Error::Io(io::ErrorKind::AlreadyExists) if plan.all_or_none => {
                            MessageKey::ExportSkippedExisting { name: name.clone() }
                        }
                        Error::Io(_) => MessageKey::ExportFailed { name: name.clone() },
                    };
                    result.parts = skipped(output);
                    outcome = Outcome::Failed(key.clone());
                    // A failure outside any part (header, trailer, rename) fails them all.
                    for (n, p) in result.parts.iter_mut().enumerate() {
                        if part.is_none_or(|at| at == n) {
                            p.1 = PartResult::Failed(key.clone());
                        }
                    }
                    if full || plan.all_or_none {
                        abort = true;
                        report.error = Some(key);
                    } else if plan.mode == ExportMode::Merge {
                        report.error = Some(MessageKey::ExportFailed { name });
                    }
                }
            }
            add_log(plan, output, &result, &outcome, &mut report.warnings);
            report.outputs.push(result);
        }
        if !report.cancelled && !abort {
            meter.end();
        }
        report
    }
}

fn add_log(
    plan: &ExportPlan,
    output: &OutputPlan,
    result: &OutputResult,
    outcome: &Outcome,
    warnings: &mut Vec<MessageKey>,
) {
    let Some(options) = &plan.log else { return };
    if log::write(plan, options, output, result, outcome).is_err() {
        let name = output.file_name.clone();
        warnings.push(MessageKey::ExportLogFailed { name });
    }
}

fn skipped(output: &OutputPlan) -> Vec<(crate::segments::SegmentId, PartResult)> {
    output
        .parts
        .iter()
        .map(|p| (p.segment, PartResult::Skipped))
        .collect()
}

struct Meter<'a> {
    ctx: &'a JobCtx<ExportProgress>,
    outputs_total: usize,
    total: u64,
    base: u64,
    output: usize,
    est: u64,
    written: u64,
}

impl Meter<'_> {
    fn start(&mut self, output: usize, est: u64) {
        self.base += self.est;
        (self.output, self.est, self.written) = (output, est, 0);
        self.ctx.progress_now(self.report(Phase::Copying));
    }

    fn report(&self, phase: Phase) -> ExportProgress {
        let done = self.base + self.written.min(self.est);
        ExportProgress {
            output: self.output,
            outputs_total: self.outputs_total,
            fraction: (done as f64 / self.total as f64).min(0.99) as f32,
            phase,
        }
    }

    fn encoded(&mut self, fraction: f32) {
        self.written = (f64::from(fraction) * self.est as f64) as u64;
        self.ctx.progress(self.report(Phase::Reencoding));
    }

    fn add(&mut self, bytes: u64) {
        self.written += bytes;
        self.ctx.progress(self.report(Phase::Copying));
    }

    fn phase(&self, phase: Phase) {
        self.ctx.progress_now(self.report(phase));
    }

    fn end(&self) {
        let mut p = self.report(Phase::Finalizing);
        p.fraction = 1.0;
        self.ctx.progress_now(p);
    }
}

#[derive(Debug)]
enum Error {
    Changed(String),
    Key(MessageKey),
    Media(MediaError),
    Io(io::ErrorKind),
}

impl From<MediaError> for Error {
    fn from(e: MediaError) -> Error {
        Error::Media(e)
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Error {
        Error::Io(e.kind())
    }
}

struct Failure {
    part: Option<usize>,
    error: Error,
}

impl<E: Into<Error>> From<E> for Failure {
    fn from(e: E) -> Failure {
        Failure {
            part: None,
            error: e.into(),
        }
    }
}

struct Written {
    path: PathBuf,
    bytes: u64,
    modified: Option<SystemTime>,
    taken: Vec<(usize, Vec<Range<usize>>)>,
    offsets: Vec<i64>,
    short: bool,
}

fn source(plan: &ExportPlan, part: &PartPlan) -> Result<SourcePlan, MediaError> {
    plan.sources
        .iter()
        .find(|s| s.clip == part.clip)
        .cloned()
        .ok_or(MediaError::Unsupported)
}

fn unchanged_source(src: &SourcePlan) -> Result<(), Error> {
    let same = MediaIdentity::of(&src.path)
        .is_ok_and(|id| (id.size, id.mtime_unix_ms) == (src.size, src.mtime_unix_ms));
    if same {
        return Ok(());
    }
    Err(changed(src))
}

fn changed(src: &SourcePlan) -> Error {
    let path = remote::name(&src.path);
    let name = path.file_name().unwrap_or(path.as_os_str());
    Error::Changed(name.to_string_lossy().into_owned())
}

fn stamps<'a>(plan: &'a ExportPlan, output: &OutputPlan) -> Vec<(&'a SourcePlan, remote::Stamp)> {
    plan.sources
        .iter()
        .filter(|s| output.parts.iter().any(|p| p.clip == s.clip))
        .filter_map(|s| Some((s, remote::stamp(&s.path)?)))
        .collect()
}

/// Asks each server again: the size and mtime of an open URL do not move.
fn revalidate(stamps: &[(&SourcePlan, remote::Stamp)]) -> Result<(), Error> {
    for (src, stamp) in stamps {
        remote::revalidate(&src.path, stamp).map_err(|e| match e {
            remote::RemoteError::Changed => changed(src),
            remote::RemoteError::Cancelled => Error::Media(MediaError::Cancelled),
            e => Error::Key(e.into()),
        })?;
    }
    Ok(())
}

fn unchanged(plan: &ExportPlan, output: &OutputPlan) -> Result<(), Error> {
    output
        .parts
        .iter()
        .filter_map(|p| plan.sources.iter().find(|s| s.clip == p.clip))
        .try_for_each(unchanged_source)
}

/// Video first: the edit list is trimmed on track 1.
fn specs(source: &SourcePlan) -> Result<Vec<OutputStreamSpec>, MediaError> {
    let mut all = probe_streams(&source.path)?;
    source
        .streams
        .iter()
        .map(|&(index, kind)| {
            let at = all
                .iter()
                .position(|s| s.index == index)
                .ok_or(MediaError::Unsupported)?;
            let s = all.swap_remove(at);
            Ok(OutputStreamSpec {
                source_index: index,
                kind,
                params: s.params,
                src_tb: s.time_base,
                metadata: s.metadata,
                attached_pic: s.attached_pic,
                disposition: s.disposition,
            })
        })
        .collect()
}

/// The sample entry has to know the parameter sets of the re-encoded frames.
fn boundary_headers(
    plan: &ExportPlan,
    output: &OutputPlan,
    specs: &mut [OutputStreamSpec],
    cancel: CancelCheck,
) -> Result<(), MediaError> {
    let Some(spec) = specs.iter_mut().find(|s| s.kind == StreamType::Video) else {
        return Ok(());
    };
    for part in &output.parts {
        let VideoMethod::BoundaryReencode { codec, encoder, .. } = &part.video else {
            continue;
        };
        let src = source(plan, part)?;
        let v = src
            .index
            .streams
            .iter()
            .find(|s| s.stream == src.video_stream);
        let choice = EncoderChoice {
            codec: codec.clone(),
            encoder: encoder.clone(),
        };
        let v = v.ok_or(MediaError::Unsupported)?;
        add_parameter_sets(&src.path, v, &part.cut, &choice, &mut spec.params, cancel)?;
    }
    Ok(())
}

fn duration_us(p: &PartPlan) -> i64 {
    p.cut.display_end.rescale(US).pts - p.cut.actual_start.rescale(US).pts
}

fn chapters(output: &OutputPlan) -> Vec<Chapter> {
    let mut at = 0;
    output
        .parts
        .iter()
        .map(|p| {
            let start = at;
            at += duration_us(p).max(0);
            Chapter {
                start: Timestamp::new(start, US),
                end: Timestamp::new(at, US),
                title: p.title.clone(),
            }
        })
        .collect()
}

/// `copy_part` puts reference frames past the end 1 ms apart: the edit list must stop before them.
fn tail_us(src: &SourcePlan, part: &PartPlan) -> i64 {
    let Some(v) = src
        .index
        .streams
        .iter()
        .find(|s| s.stream == src.video_stream)
    else {
        return 0;
    };
    let tb = v.time_base;
    let end = src.origin.rescale(tb).pts + part.cut.display_end.rescale(tb).pts;
    // After a re-encode only the copied rest can hold such frames.
    let copied = match part.video {
        VideoMethod::BoundaryReencode { .. } => tail_cut(v, src.origin, &part.cut),
        _ => part.cut.clone(),
    };
    let frames = (copied.first_pos..copied.end_pos.min(v.packets.len()))
        .filter(|i| !copied.drop.contains(i))
        .filter(|&i| v.packets[i].time().is_some_and(|t| t >= end))
        .count() as i64;
    let ms = (tb.den as u64).div_ceil(1000 * tb.num as u64).max(1) as i64;
    let us = (frames * ms * tb.num as i64 * 1_000_000) as u64;
    us.div_ceil(tb.den as u64) as i64
}

fn write_part(
    plan: &ExportPlan,
    part: &PartPlan,
    muxer: &mut Muxer,
    clock: &mut StreamClock,
    meter: &mut Meter,
) -> Result<PartStats, Error> {
    let src = source(plan, part)?;
    unchanged_source(&src)?;
    let stream = |i: usize| {
        src.index
            .streams
            .iter()
            .find(|s| s.stream == i)
            .ok_or(MediaError::Unsupported)
    };
    let v = stream(src.video_stream)?;
    let ids: Vec<usize> = src
        .streams
        .iter()
        .filter(|(_, k)| !matches!(k, StreamType::AttachedPic | StreamType::Attachment))
        .map(|s| s.0)
        .collect();
    let mut reader = SourceReader::open(&src.path, &ids)?;
    let mut audio = Vec::new();
    let mut passthrough = Vec::new();
    for &(i, kind) in &src.streams {
        match kind {
            StreamType::Audio => {
                let cut = plan_audio_cut(
                    stream(i)?,
                    src.origin,
                    part.cut.actual_start,
                    part.end,
                    part.joins_before,
                );
                audio.push((i, cut));
            }
            StreamType::Subtitle | StreamType::Data => passthrough.push(i),
            _ => {}
        }
    }
    let ctx = meter.ctx;
    let cancel = move || ctx.cancel_check();
    let tail;
    let video = match &part.video {
        VideoMethod::BoundaryReencode { codec, encoder, .. } => {
            meter.phase(Phase::Reencoding);
            let choice = EncoderChoice {
                codec: codec.clone(),
                encoder: encoder.clone(),
            };
            let bytes = write_boundary(
                &src.path,
                v,
                src.origin,
                &part.cut,
                &choice,
                muxer,
                clock.position(),
                &cancel,
            )?;
            meter.add(bytes);
            tail = tail_cut(v, src.origin, &part.cut);
            &tail
        }
        VideoMethod::Reencode { .. } | VideoMethod::Unsupported(_) => {
            return Err(MediaError::Unsupported.into());
        }
        _ => &part.cut,
    };
    let copy = PartCopy {
        video_stream: src.video_stream,
        video,
        audio,
        passthrough,
        index: &src.index,
        start: part.cut.actual_start,
        end: part.end,
        every_packet: plan.all_or_none,
    };
    Ok(copy_part(
        &mut reader,
        &copy,
        muxer,
        clock,
        &cancel,
        &mut |n| meter.add(n),
    )?)
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

fn may_write(
    plan: &ExportPlan,
    output: &OutputPlan,
    protected: &Protected,
) -> Result<bool, Failure> {
    if is_protected(&output.path, &plan.protected) {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied).into());
    }
    // What an earlier queued job wrote is kept: Overwrite was not meant for it.
    let replace = plan.on_exists == OnExists::Overwrite && !protected.written(&output.path);
    if replace && protected.contains(&output.path) {
        return Err(taken(output));
    }
    Ok(replace)
}

fn taken(output: &OutputPlan) -> Failure {
    Failure::from(Error::Key(MessageKey::ToolOutputIsSource {
        name: output.file_name.clone(),
    }))
}

fn write_output(
    plan: &ExportPlan,
    output: &OutputPlan,
    protected: &Protected,
    meter: &mut Meter,
) -> Result<Written, Failure> {
    let replace = may_write(plan, output, protected)?;
    let stamps = stamps(plan, output);
    let first = output.parts.first().ok_or(MediaError::Unsupported)?;
    let last = output.parts.last().ok_or(MediaError::Unsupported)?;
    let head = source(plan, first)?;
    let mut specs = specs(&head)?;
    let ctx = meter.ctx;
    boundary_headers(plan, output, &mut specs, &move || ctx.cancel_check())?;
    let metadata = probe_metadata(&head.path)?;
    let chapters = if plan.chapters {
        chapters(output)
    } else {
        Vec::new()
    };
    // Dropped on every early return, which removes the part file.
    let mut files = OutputSet::new();
    let part_path = files.part_path(&output.path)?;
    let mut offsets = Vec::with_capacity(output.parts.len());
    let mut short = false;
    let mut taken = Vec::new();
    let bytes;
    let length;
    {
        let mut muxer =
            Muxer::create_with_metadata(&part_path, plan.container, &specs, &chapters, &metadata)?;
        let mut clock = StreamClock::default();
        for (n, part) in output.parts.iter().enumerate() {
            let stats =
                write_part(plan, part, &mut muxer, &mut clock, meter).map_err(|error| Failure {
                    part: Some(n),
                    error,
                })?;
            let offsets_us = stats.audio_offset_us.iter().map(|o| o.1);
            offsets.push(offsets_us.max_by_key(|o| o.unsigned_abs()).unwrap_or(0));
            short |= stats.source_short;
            taken.extend(stats.taken);
        }
        meter.phase(Phase::Finalizing);
        length = clock.position();
        bytes = muxer.finish()?;
    }
    let tail = tail_us(&source(plan, last)?, last);
    if plan.container.supports_edit_list()
        && (tail > 0 || matches!(first.video, VideoMethod::EditList { .. }))
    {
        let shown = length.rescale(US).pts - tail;
        trim_edit_list(&part_path, 1, Timestamp::new(shown, US))?;
    }
    let path = finish(
        plan, output, protected, meter, &mut files, &part_path, &stamps, replace,
    )?;
    Ok(Written {
        bytes,
        modified: modified(&path),
        path,
        taken,
        offsets,
        short,
    })
}

#[allow(clippy::too_many_arguments)]
fn finish(
    plan: &ExportPlan,
    output: &OutputPlan,
    protected: &Protected,
    meter: &Meter,
    files: &mut OutputSet,
    part_path: &Path,
    stamps: &[(&SourcePlan, remote::Stamp)],
    replace: bool,
) -> Result<PathBuf, Failure> {
    if meter.ctx.cancel_check() {
        return Err(MediaError::Cancelled.into());
    }
    unchanged(plan, output)?;
    revalidate(stamps)?;
    // A job queued meanwhile may read the old file.
    if replace && protected.contains(&output.path) {
        return Err(taken(output));
    }
    if replace {
        // The old file goes away: the new one must be on disk first.
        std::fs::OpenOptions::new()
            .write(true)
            .open(part_path)?
            .sync_all()?;
    }
    Ok(commit(
        files,
        &output.path,
        replace,
        !plan.all_or_none,
        &plan.protected,
        protected,
    )?)
}

/// The n-th audio or subtitle stream of every part.
fn tracks(sources: &[SourcePlan]) -> Vec<JoinTrack> {
    let mut tracks = Vec::new();
    for kind in [StreamType::Audio, StreamType::Subtitle] {
        let of: Vec<Vec<usize>> = sources
            .iter()
            .map(|s| {
                s.streams
                    .iter()
                    .filter(|s| s.1 == kind)
                    .map(|s| s.0)
                    .collect()
            })
            .collect();
        tracks.extend((0..of.first().map_or(0, Vec::len)).map(|n| JoinTrack {
            kind,
            sources: of.iter().map(|p| p.get(n).copied()).collect(),
            tags_from: None,
        }));
    }
    tracks
}

/// A single input takes real times; a join times the titles of empty ones itself.
fn reencoded_chapters(output: &OutputPlan) -> Vec<Chapter> {
    let zero = Timestamp::new(0, US);
    let single = output.parts.len() == 1;
    output
        .parts
        .iter()
        .map(|p| Chapter {
            start: zero,
            end: if single {
                Timestamp::new(duration_us(p).max(0), US)
            } else {
                zero
            },
            title: p.title.clone(),
        })
        .collect()
}

fn write_reencoded(
    plan: &ExportPlan,
    options: &TranscodeOptions,
    output: &OutputPlan,
    protected: &Protected,
    meter: &mut Meter,
) -> Result<Written, Failure> {
    let replace = may_write(plan, output, protected)?;
    let stamps = stamps(plan, output);
    let sources = output
        .parts
        .iter()
        .map(|p| source(plan, p))
        .collect::<Result<Vec<_>, _>>()?;
    for src in &sources {
        unchanged_source(src)?;
    }
    let encoder = options.encoder.clone().ok_or(MediaError::Unsupported)?;
    // A join has one size; separate files each keep their own shape.
    let size = match plan.mode {
        ExportMode::Separate => size_for(options, &sources[0].video),
        ExportMode::Merge => options.size,
    };
    let mut files = OutputSet::new();
    let part_path = files.part_path(&output.path)?;
    let job = TranscodeJob {
        inputs: sources
            .iter()
            .zip(&output.parts)
            .map(|(s, p)| InputSpec {
                path: s.path.clone(),
                range: Some((p.requested_start, p.end)),
            })
            .collect(),
        output: part_path.clone(),
        container: plan.container,
        video: VideoTarget {
            encoder,
            size,
            fps: options.fps,
            scaler: options.scaler,
            speed: options.speed,
            rate: options.rate,
            hdr: options.hdr,
            deinterlace: options.deinterlace,
            filters: options.filters.clone(),
            auto_deinterlace: options.auto_deinterlace,
            display: options.display,
            stretch: false,
        },
        audio: options.audio.clone(),
        subtitles: true,
        chapters: if plan.chapters {
            reencoded_chapters(output)
        } else {
            Vec::new()
        },
        threads: threads(),
        tracks: Some(tracks(&sources)),
        extras: Some(
            sources[0]
                .streams
                .iter()
                .filter(|(_, k)| matches!(k, StreamType::Attachment | StreamType::AttachedPic))
                .map(|s| s.0)
                .collect(),
        ),
        planned: None,
    };
    meter.phase(Phase::Reencoding);
    let ctx = meter.ctx;
    let cancel = move || ctx.cancel_check();
    // The encoder reports through a shared closure.
    let shared = std::cell::RefCell::new(&mut *meter);
    let result = transcode(&job, &|f| shared.borrow_mut().encoded(f), &cancel);
    let stats = result.map_err(|e| match e {
        TranscodeError::Encoder { name, .. } => {
            Error::Key(MessageKey::ToolEncoderFailed { encoder: name })
        }
        TranscodeError::ToneMapUnavailable => Error::Key(MessageKey::ToolToneMapUnavailable),
        TranscodeError::Media(e @ MediaError::Cancelled) => Error::Media(e),
        TranscodeError::Media(e) => {
            remote::take_error().map_or(Error::Media(e), |e| Error::Key(e.into()))
        }
    })?;
    meter.phase(Phase::Finalizing);
    let bytes = std::fs::metadata(&part_path)?.len();
    let path = finish(
        plan, output, protected, meter, &mut files, &part_path, &stamps, replace,
    )?;
    Ok(Written {
        path,
        bytes,
        modified: None,
        taken: Vec::new(),
        offsets: vec![0; output.parts.len()],
        short: stats.source_short,
    })
}

fn commit(
    files: &mut OutputSet,
    planned: &Path,
    replace: bool,
    renumber: bool,
    sources: &[PathBuf],
    queued: &Protected,
) -> io::Result<PathBuf> {
    let mut path = planned.to_path_buf();
    let tries = if renumber { 1000 } else { 2 };
    for n in 1..tries {
        if !is_protected(&path, sources) && !queued.contains(&path) {
            match files.commit_to(planned, &path, replace) {
                Ok(()) => return Ok(path),
                Err(e) if !replace && e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        let stem = planned.file_stem().unwrap_or_default().to_string_lossy();
        let ext = planned.extension().unwrap_or_default().to_string_lossy();
        path = planned.with_file_name(format!("{stem} ({n}).{ext}"));
    }
    Err(io::Error::from(io::ErrorKind::AlreadyExists))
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
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// The planner already refuses these names; this guards the rename itself.
fn is_protected(path: &Path, protected: &[PathBuf]) -> bool {
    protected.iter().any(|p| p == path || same_file(p, path))
}
