//! Transcode planner.

use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::thread;

use sharpcut_media::MediaError;
use sharpcut_media::export::containers::{Compat, check_stream};
use sharpcut_media::export::join::JoinTrack;
use sharpcut_media::export::streams::{Beside, SourceStream};
use sharpcut_media::export::{Container, StreamType};
use sharpcut_media::remote::{self, RemoteError};
use sharpcut_media::transcode::{
    AudioTarget, HdrMode, InputSpec, RateControl, TranscodeError, TranscodeJob, VideoCodec,
    VideoTarget, can_tone_map, editing_format, keeps_alpha, transcode,
};

use super::common::{Writer, check_listed, check_space, check_unchanged, plan_names};
use super::estimate::estimate;
use super::options::{audio_limits, codec_label, codecs_for, conform, on_its_side, resolve};
use super::remux::is_chapter_track;
use super::{
    DroppedStream, InputInfo, Planned, ToolEnv, ToolIssue, ToolPreview, ToolRequest, ToolSpec,
    TranscodeOptions,
};
use crate::export::types::OnExists;
use crate::job::JobCtx;
use crate::jobs::{After, JobKind, JobSpec, Protected, Stage, TaskProgress, TaskReport, Work};
use crate::messages::{MessageKey, SOURCE_SHORT};

/// `inputs` may hold more than the request lists.
pub fn plan(req: &ToolRequest, inputs: &[InputInfo], env: &ToolEnv) -> Planned {
    let mut preview = ToolPreview {
        request_id: req.request_id,
        ..Default::default()
    };
    let ToolSpec::Transcode { options } = &req.spec else {
        return Planned {
            preview,
            jobs: Vec::new(),
        };
    };
    let listed: Vec<&InputInfo> = req
        .inputs
        .iter()
        .filter_map(|id| inputs.iter().find(|i| i.id == *id))
        .collect();
    let threads = threads();

    preview.issues.extend(check_listed(req, &listed));
    let mut checked = Vec::with_capacity(listed.len());
    for &input in &listed {
        let mut check = check(input, options, env, threads, None);
        preview.issues.append(&mut check.issues);
        preview.dropped.extend_from_slice(&check.dropped);
        checked.push(check);
    }
    let hdr = |i: &&InputInfo| i.params.video.as_ref().map(|v| v.hdr);
    if listed.iter().any(|i| hdr(i) == Some(true)) && listed.iter().any(|i| hdr(i) == Some(false)) {
        preview.issues.push(ToolIssue {
            input: None,
            message: MessageKey::ToolHdrMix,
            blocks: false,
        });
    }

    let sizes: Vec<u64> = listed
        .iter()
        .map(|i| {
            let duration_us = i
                .media
                .duration
                .map_or(0, |d| (d.to_seconds() * 1e6) as i64);
            let (bytes, rough) = estimate(options, i, duration_us);
            preview.rough |= rough;
            bytes
        })
        .collect();
    preview.est_bytes = sizes.iter().sum();
    match plan_names(&listed, &listed, req, options.container.ext(), env) {
        Ok(outputs) => preview.outputs = outputs,
        Err(issue) => preview.issues.push(issue),
    }
    let outputs: Vec<(PathBuf, u64)> = preview.outputs.iter().cloned().zip(sizes).collect();
    preview
        .issues
        .extend(check_space(env, &outputs, preview.rough));

    let mut jobs = Vec::new();
    if !preview.issues.iter().any(|i| i.blocks) {
        let protect: Vec<PathBuf> = listed.iter().map(|i| i.path.clone()).collect();
        for (check, planned) in checked.into_iter().zip(&preview.outputs) {
            jobs.extend(check.into_job(req, planned, &preview.issues, &protect));
        }
    }
    Planned { preview, jobs }
}

/// Room for the player; on Windows the low priority does not reach encoder threads.
pub(crate) fn threads() -> usize {
    thread::available_parallelism()
        .map_or(1, |n| n.get())
        .saturating_sub(2)
        .max(1)
}

/// Whether the re-encode of `input` drops its second view or transparency. `first` is the first
/// input of a join, whose pictures set the format.
pub(crate) fn loses_beside(input: &InputInfo, first: &InputInfo, target: &VideoTarget) -> bool {
    let video = |i: &InputInfo| {
        let v = i.params.video.as_ref()?;
        let s = i.streams.iter().find(|s| s.index == v.stream)?;
        Some((s.beside.clone(), v.pix_fmt.clone(), v.hdr))
    };
    let (Some((beside, _, hdr)), Some((_, format, _))) = (video(input), video(first)) else {
        return false;
    };
    // The tone map works without alpha.
    let toned = hdr && target.hdr == HdrMode::ToneMap;
    match beside {
        Beside::Nothing => false,
        Beside::Undecoded => true,
        Beside::Alpha(_) => toned || !keeps_alpha(target, &format),
    }
}

/// What re-encoding one input blocks, loses or changes. Export uses it too. `planned` is as in
/// `TranscodeJob`.
pub(crate) fn check<'a>(
    input: &'a InputInfo,
    options: &TranscodeOptions,
    env: &ToolEnv,
    threads: usize,
    planned: Option<usize>,
) -> Check<'a> {
    let options = &conform(options, input.params.video.as_ref());
    let mut check = Check::new(input, options.container, planned);
    check.streams(options);
    check.video(options, env, threads);
    check
}

/// What one input loses or changes, and the job it becomes.
pub(crate) struct Check<'a> {
    input: &'a InputInfo,
    container: Container,
    planned: Option<usize>,
    pub(crate) issues: Vec<ToolIssue>,
    pub(crate) dropped: Vec<DroppedStream>,
    tracks: Vec<JoinTrack>,
    pub(super) job: Option<TranscodeJob>,
    software: Option<String>,
}

impl<'a> Check<'a> {
    fn new(input: &'a InputInfo, container: Container, planned: Option<usize>) -> Self {
        Check {
            input,
            container,
            planned,
            issues: Vec::new(),
            dropped: Vec::new(),
            tracks: Vec::new(),
            job: None,
            software: None,
        }
    }

    /// `issues` are all of the preview, which the report repeats.
    pub(super) fn into_job(
        self,
        req: &ToolRequest,
        planned: &Path,
        issues: &[ToolIssue],
        protect: &[PathBuf],
    ) -> Option<JobSpec> {
        let mut job = self.job?;
        job.output = planned.to_path_buf();
        let input = self.input;
        Some(JobSpec {
            kind: JobKind::Transcode,
            title: input.name.clone(),
            inputs: protect.to_vec(),
            after: After::new(req.after, vec![input.path.clone()]),
            work: Box::new(TranscodeWork {
                input: input.clone(),
                job,
                software: self.software,
                dropped: self.dropped,
                warnings: issues
                    .iter()
                    .filter(|i| i.input == Some(input.id))
                    .map(|i| i.message.clone())
                    .collect(),
                on_exists: req.on_exists,
                write_log: req.write_log,
            }),
        })
    }

    fn issue(&mut self, message: MessageKey, blocks: bool) {
        let issue = ToolIssue {
            input: Some(self.input.id),
            message,
            blocks,
        };
        if !self.issues.contains(&issue) {
            self.issues.push(issue);
        }
    }

    fn name(&self) -> String {
        self.input.name.clone()
    }

    fn drop_stream(&mut self, s: &SourceStream) {
        self.dropped.push(DroppedStream {
            input: self.input.id,
            stream: s.index,
            kind: s.kind,
            codec: s.codec.clone(),
        });
    }

    fn unsupported(&mut self, stream: String) {
        let message = MessageKey::ToolStreamUnsupported {
            name: self.name(),
            stream,
            container: self.container.ext().to_uppercase(),
        };
        self.issue(message, true);
    }

    fn streams(&mut self, options: &TranscodeOptions) {
        let input = self.input;
        let first = input.streams.iter().find(|s| s.kind == StreamType::Video);
        let video = self.planned.or(first.map(|s| s.index));
        if video.is_none() {
            let name = self.name();
            self.issue(MessageKey::ToolNoVideo { name }, true);
        }
        for s in &input.streams {
            let fits = || check_stream(self.container, s.kind, &s.params) == Compat::Ok;
            let lost = MessageKey::ToolStreamDropped {
                name: self.name(),
                stream: format!("#{} {}", s.index, s.codec),
            };
            match s.kind {
                StreamType::Video if Some(s.index) == video => {}
                StreamType::Audio => match options.audio {
                    AudioTarget::Drop => self.drop_stream(s),
                    AudioTarget::Copy if !fits() => {
                        self.drop_stream(s);
                        self.unsupported(format!("#{} {}", s.index, s.codec));
                    }
                    _ => self.track(s),
                },
                StreamType::Subtitle if fits() => self.track(s),
                StreamType::Video | StreamType::Subtitle => {
                    self.drop_stream(s);
                    self.issue(lost, false);
                }
                StreamType::AttachedPic if !fits() => {
                    self.drop_stream(s);
                    self.issue(lost, false);
                }
                StreamType::Attachment if !fits() => self.not_carried(s),
                // Written anew from the chapters.
                StreamType::Data if is_chapter_track(input, s) => {}
                StreamType::Data => self.not_carried(s),
                StreamType::AttachedPic | StreamType::Attachment => {}
            }
        }
        if input.media.chapters > 0 && !self.container.supports_chapters() {
            let name = self.name();
            self.issue(MessageKey::ToolChaptersNotCarried { name }, false);
        }
        if self.container == Container::MpegTs {
            let message = MessageKey::ToolContainerLoses {
                name: self.name(),
                container: self.container.ext().to_uppercase(),
            };
            self.issue(message, false);
        }
        self.audio_encode(options);
    }

    fn track(&mut self, s: &SourceStream) {
        self.tracks.push(JoinTrack {
            kind: s.kind,
            sources: vec![Some(s.index)],
            tags_from: None,
        });
    }

    fn not_carried(&mut self, s: &SourceStream) {
        self.drop_stream(s);
        let name = self.name();
        self.issue(MessageKey::ToolNotCarried { name }, false);
    }

    fn audio_encode(&mut self, options: &TranscodeOptions) {
        let AudioTarget::Encode {
            codec,
            channels,
            sample_rate,
            ..
        } = options.audio
        else {
            return;
        };
        let input = self.input;
        if input.params.audio.is_empty() {
            return;
        }
        let (label, most, rates) = audio_limits(codec);
        if !codecs_for(self.container).1.contains(&codec) {
            self.unsupported(label.into());
        }
        for a in &input.params.audio {
            if channels.map_or(a.channels, u32::from) > most {
                let message = MessageKey::ToolTooManyChannels {
                    name: self.name(),
                    codec: label.into(),
                };
                self.issue(message, true);
            }
            let wanted = sample_rate.unwrap_or(a.sample_rate);
            if !rates.is_empty() && !rates.contains(&wanted) {
                let message = MessageKey::ToolAudioResampled {
                    name: self.name(),
                    rate: 48_000,
                };
                self.issue(message, false);
            }
        }
    }

    fn video(&mut self, options: &TranscodeOptions, env: &ToolEnv, threads: usize) {
        let input = self.input;
        let Some(source) = &input.params.video else {
            return;
        };
        let stream = input.streams.iter().find(|s| s.index == source.stream);
        if !codecs_for(self.container).0.contains(&options.codec) {
            self.unsupported(codec_label(options.codec).into());
        }
        let resized = options.size.is_some() || options.short_side.is_some();
        // Turned fields would be columns, whoever turns them.
        let quarter = options.filters.quarter_turn() || on_its_side(source.display.rotation);
        // A DVD raster kept as it is stays interlaced.
        let kept = self.container == Container::MpegPs
            && options.size == Some((source.width, source.height))
            && !quarter;
        let as_is = !options.deinterlaces() && !options.auto_deinterlace;
        if (resized || quarter) && !kept && as_is && stream.is_some_and(is_interlaced) {
            let name = self.name();
            self.issue(MessageKey::ToolInterlaced { name }, true);
        }
        if stream.is_some_and(has_dolby_vision) {
            let name = self.name();
            self.issue(MessageKey::ToolDolbyVisionLost { name }, false);
        }
        if source.hdr {
            match options.hdr {
                HdrMode::ToneMap if !can_tone_map() => {
                    self.issue(MessageKey::ToolToneMapUnavailable, true);
                    return;
                }
                HdrMode::ToneMap => {
                    let name = self.name();
                    self.issue(MessageKey::ToolToneMapped { name }, false);
                }
                HdrMode::Keep if self.container == Container::MpegTs => {
                    self.issue(MessageKey::ExportHdrNotice, false);
                }
                HdrMode::Keep => {}
            }
        }

        let (video, audio) = match resolve(options, input, env.encoders, threads) {
            Ok(targets) => targets,
            Err(issue) => {
                self.issues.push(issue);
                return;
            }
        };
        let Some(encoder) = env.encoders.iter().find(|e| e.name == video.encoder) else {
            return;
        };
        if !video.deinterlace
            && !video.filters.deinterlaces()
            && !video.auto_deinterlace
            && no_interlaced_coding(&encoder.name)
            && stream.is_some_and(is_interlaced)
        {
            let name = self.name();
            self.issue(MessageKey::ToolInterlaced { name }, true);
        }
        if matches!(video.rate, RateControl::Bitrate { two_pass: true, .. }) && !encoder.two_pass {
            let message = MessageKey::ToolNoTwoPass {
                encoder: encoder.name.clone(),
            };
            self.issue(message, true);
        }

        if loses_beside(input, input, &video) {
            let name = self.name();
            self.issue(MessageKey::ToolSecondViewLost { name }, false);
        }

        // Every format above 8 bits is named for its byte order.
        let deep = |f: &str| f.ends_with("le") || f.ends_with("be");
        let from = source.pix_fmt.as_str();
        // Tone-mapped H.264 is 8-bit.
        let sdr_h264 =
            source.hdr && video.hdr == HdrMode::ToneMap && options.codec == VideoCodec::H264;
        let own = editing_format(&encoder.name, &video.rate, from);
        let (to, same): (_, &[&str]) = if let Some(own) = own {
            (own, &[own])
        } else if deep(from) && encoder.ten_bit && !sdr_h264 {
            ("yuv420p10le", &["yuv420p10le", "p010le"])
        } else {
            ("yuv420p", &["yuv420p", "yuvj420p", "nv12"])
        };
        // Full range has names of its own.
        let alike = from.replace("yuvj", "yuv");
        if !from.is_empty() && !same.contains(&from) && !same.contains(&alike.as_str()) {
            let message = MessageKey::ToolPixelFormat {
                name: self.name(),
                from: from.into(),
                to: to.into(),
            };
            self.issue(message, false);
        }

        if encoder.hardware {
            self.software = env
                .encoders
                .iter()
                .find(|e| {
                    !e.hardware
                        && e.codec == encoder.codec
                        && (e.ten_bit || !(source.hdr && video.hdr == HdrMode::Keep))
                })
                .map(|e| e.name.clone());
        }
        self.job = Some(TranscodeJob {
            inputs: vec![InputSpec {
                path: input.path.clone(),
                range: None,
            }],
            output: PathBuf::new(),
            container: self.container,
            video,
            audio,
            subtitles: true,
            chapters: Vec::new(),
            threads,
            tracks: Some(self.tracks.clone()),
            extras: None,
            planned: self.planned,
        });
    }
}

// The engine has no FFmpeg bindings of its own, so the enums are matched by name.
/// VideoToolbox and VAAPI would code the fields as one progressive picture and tag it so.
pub(super) fn no_interlaced_coding(encoder: &str) -> bool {
    // DNxHR has no interlaced form.
    encoder.ends_with("_videotoolbox") || encoder.ends_with("_vaapi") || encoder == "dnxhd"
}

pub(super) fn is_interlaced(s: &SourceStream) -> bool {
    // SAFETY: only a field of the owned parameters is read.
    let order = format!("{:?}", unsafe { (*s.params.as_ptr()).field_order });
    ["_TT", "_BB", "_TB", "_BT"]
        .iter()
        .any(|o| order.ends_with(o))
}

fn has_dolby_vision(s: &SourceStream) -> bool {
    // SAFETY: the parameters own their side data array.
    unsafe {
        let p = &*s.params.as_ptr();
        (0..p.nb_coded_side_data.max(0) as usize)
            .any(|i| format!("{:?}", (*p.coded_side_data.add(i)).type_).ends_with("DOVI_CONF"))
    }
}

#[derive(Clone)]
struct TranscodeWork {
    input: InputInfo,
    /// `output` is the planned name; the transcode writes its part file.
    job: TranscodeJob,
    /// Set for a hardware encoder that has a software one to fall back on.
    software: Option<String>,
    dropped: Vec<DroppedStream>,
    warnings: Vec<MessageKey>,
    on_exists: OnExists,
    write_log: bool,
}

enum Stop {
    Cancelled,
    Failed(MessageKey),
    Encoder { name: String, hardware: bool },
}

impl From<MessageKey> for Stop {
    fn from(key: MessageKey) -> Stop {
        Stop::Failed(key)
    }
}

impl Work for TranscodeWork {
    fn run(self: Box<Self>, ctx: &JobCtx<TaskProgress>, protected: &Protected) -> TaskReport {
        let mut report = TaskReport {
            warnings: self.warnings.clone(),
            ..TaskReport::default()
        };
        match self.write(ctx, protected) {
            Ok((path, short)) => {
                report.warnings.extend(short.then_some(SOURCE_SHORT));
                if self.write_log && log(&self, &path, protected).is_err() {
                    let name = path.file_name().unwrap_or_default();
                    report.warnings.push(MessageKey::ExportLogFailed {
                        name: name.to_string_lossy().into_owned(),
                    });
                }
                report.outputs.push(path);
            }
            Err(Stop::Cancelled) => report.cancelled = true,
            Err(Stop::Failed(key)) => report.error = Some(key),
            Err(Stop::Encoder { name, hardware }) => {
                report.error = Some(MessageKey::ToolEncoderFailed { encoder: name });
                report.retry_software = hardware && self.software.is_some();
            }
        }
        report
    }

    fn software_retry(&self) -> Option<Box<dyn Work>> {
        let mut retry = self.clone();
        retry.job.video.encoder = retry.software.take()?;
        Some(Box::new(retry))
    }
}

impl TranscodeWork {
    /// The output, and whether the source is damaged or cut off.
    fn write(
        &self,
        ctx: &JobCtx<TaskProgress>,
        protected: &Protected,
    ) -> Result<(PathBuf, bool), Stop> {
        let src = &self.input.path;
        let cancel = || ctx.cancel_check();
        let progress = |fraction, stage| TaskProgress {
            transfer: None,
            fraction,
            stage,
            item: 0,
            items: 1,
        };
        if cancel() {
            return Err(Stop::Cancelled);
        }
        let _hold = remote::is_remote(src).then(|| remote::retain(src));
        if remote::is_remote(src) {
            ctx.progress_now(progress(0.0, Stage::Downloading));
            let fetched = |done: u64, total: u64| {
                let part = done as f32 / total.max(done).max(1) as f32;
                ctx.progress(progress(part, Stage::Downloading));
            };
            remote::fetch_all(src, &fetched, &cancel).map_err(|e| match e {
                RemoteError::Cancelled => Stop::Cancelled,
                e => Stop::Failed(e.into()),
            })?;
        }
        check_unchanged(&self.input)?;

        let planned = &self.job.output;
        let mut writer = Writer::default();
        let part = writer.part(planned).map_err(|e| {
            Stop::Failed(match e.kind() {
                io::ErrorKind::StorageFull => MessageKey::ExportDiskFull,
                _ => MessageKey::ExportMuxFailed,
            })
        })?;
        let job = TranscodeJob {
            output: part,
            ..self.job.clone()
        };
        ctx.progress_now(progress(0.0, Stage::Encoding));
        let encoded = |f| ctx.progress(progress(f, Stage::Encoding));
        let stats = transcode(&job, &encoded, &cancel).map_err(|e| self.failure(e))?;
        ctx.progress_now(progress(1.0, Stage::Finalizing));
        check_unchanged(&self.input)?;
        if cancel() {
            return Err(Stop::Cancelled);
        }
        let path = writer.commit(planned, self.on_exists, protected)?;
        Ok((path, stats.source_short))
    }

    fn failure(&self, e: TranscodeError) -> Stop {
        match e {
            TranscodeError::Media(MediaError::Cancelled) => Stop::Cancelled,
            TranscodeError::Media(MediaError::ClockRestart { .. }) => {
                Stop::Failed(MessageKey::ToolClockRestart {
                    name: self.input.name.clone(),
                })
            }
            TranscodeError::Media(e) => {
                Stop::Failed(remote::take_error().map_or_else(|| e.into(), MessageKey::from))
            }
            TranscodeError::Encoder { name, hardware } => Stop::Encoder { name, hardware },
            TranscodeError::ToneMapUnavailable => Stop::Failed(MessageKey::ToolToneMapUnavailable),
        }
    }
}

/// `<output>.log`, never over an existing file.
fn log(work: &TranscodeWork, output: &Path, protected: &Protected) -> io::Result<()> {
    let src = &work.input.path;
    let source = if remote::is_remote(src) {
        remote::display_url(src)
    } else {
        src.display().to_string()
    };
    let name = output.file_name().unwrap_or_default().to_string_lossy();
    let mut text = format!(
        "SharpCut transcode log\nSharpCut {}\nSource: {source}\nOutput: {name}\nContainer: {}\nEncoder: {}\n",
        env!("CARGO_PKG_VERSION"),
        work.job.container.ext().to_uppercase(),
        work.job.video.encoder,
    );
    for d in &work.dropped {
        // Writing into a String cannot fail.
        let _ = writeln!(text, "Dropped: #{} ({})", d.stream, d.codec);
    }
    for n in 0..1000 {
        let path = output.with_file_name(match n {
            0 => format!("{name}.log"),
            _ => format!("{name} ({n}).log"),
        });
        if protected.contains(&path) {
            continue;
        }
        match fs::File::create_new(&path) {
            Ok(mut f) => return f.write_all(text.as_bytes()),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}
