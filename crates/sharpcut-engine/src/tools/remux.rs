//! Remux planner.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use sharpcut_media::MediaError;
use sharpcut_media::export::containers::{Compat, check_stream};
use sharpcut_media::export::remux::{remux, remux_reshaped};
use sharpcut_media::export::reshape::Reshape;
use sharpcut_media::export::streams::SourceStream;
use sharpcut_media::export::{Container, StreamType};
use sharpcut_media::remote::{self, RemoteError};

use super::common::{Writer, check_listed, check_space, check_unchanged, plan_names};
use super::{
    DroppedStream, InputInfo, Planned, ToolEnv, ToolIssue, ToolPreview, ToolRequest, ToolSpec,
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
    let ToolSpec::Remux {
        container,
        drop,
        skip,
    } = &req.spec
    else {
        return Planned {
            preview,
            jobs: Vec::new(),
        };
    };
    let container = *container;
    let listed: Vec<&InputInfo> = req
        .inputs
        .iter()
        .filter_map(|id| inputs.iter().find(|i| i.id == *id))
        .collect();

    preview.issues.extend(check_listed(req, &listed));
    let mut kept = Vec::new();
    let mut drops = Vec::new();
    for &input in &listed {
        let skipped = skip.contains(&input.id);
        let mut dropped = BTreeSet::new();
        let mut left = 0;
        let mut shape = false;
        let mut cropped = false;
        let issue = |message, blocks| ToolIssue {
            input: Some(input.id),
            message,
            blocks,
        };
        for s in &input.streams {
            if is_chapter_track(input, s) {
                continue;
            }
            let chosen = drop.get(&(input.id, s.index)) == Some(&true);
            let fits = check_stream(container, s.kind, &s.params) == Compat::Ok;
            let misshapen = fits
                && container.loses_rotation()
                && s.kind == StreamType::Video
                && loses_shape(input, s.index, container);
            if chosen || !fits || misshapen {
                preview.dropped.push(DroppedStream {
                    input: input.id,
                    stream: s.index,
                    kind: s.kind,
                    codec: s.codec.clone(),
                });
            }
            if chosen {
                dropped.insert(s.index);
            } else {
                left += 1;
            }
            if skipped {
                continue;
            }
            let stream = format!("#{} {}", s.index, s.codec);
            let name = input.name.clone();
            if chosen {
                preview
                    .issues
                    .push(issue(MessageKey::ToolStreamDropped { name, stream }, false));
            } else if !fits {
                preview.issues.push(issue(
                    MessageKey::ToolStreamUnsupported {
                        name,
                        stream,
                        container: label(container),
                    },
                    true,
                ));
            } else {
                shape |= misshapen;
                cropped |= container.loses_crop()
                    && s.kind == StreamType::Video
                    && s.display.crop != Default::default();
            }
        }
        if skipped {
            continue;
        }
        if shape {
            preview.issues.push(issue(
                MessageKey::ToolShapeUnsupported {
                    name: input.name.clone(),
                    container: label(container),
                },
                true,
            ));
        }
        if cropped {
            let name = input.name.clone();
            let container = container.label().into();
            preview
                .issues
                .push(issue(MessageKey::ToolCropShows { name, container }, false));
        }
        if left == 0 {
            preview.issues.push(issue(MessageKey::MediaNoStreams, true));
        }
        if container == Container::MpegTs {
            preview.issues.push(issue(
                MessageKey::ToolContainerLoses {
                    name: input.name.clone(),
                    container: label(container),
                },
                false,
            ));
        }
        kept.push(input);
        drops.push(dropped.into_iter().collect::<Vec<usize>>());
    }

    preview.est_bytes = kept.iter().map(|i| i.size).sum();
    match plan_names(&kept, &listed, req, container.ext(), env) {
        Ok(outputs) => preview.outputs = outputs,
        Err(issue) => preview.issues.push(issue),
    }
    // With streams dropped the input size is only an upper bound.
    preview.rough = drops.iter().any(|d| !d.is_empty());
    let sizes: Vec<(PathBuf, u64)> = preview
        .outputs
        .iter()
        .cloned()
        .zip(kept.iter().map(|i| i.size))
        .collect();
    preview
        .issues
        .extend(check_space(env, &sizes, preview.rough));

    let mut jobs = Vec::new();
    if !preview.issues.iter().any(|i| i.blocks) {
        let protect: Vec<PathBuf> = listed.iter().map(|i| i.path.clone()).collect();
        for ((input, drop), planned) in kept.into_iter().zip(drops).zip(&preview.outputs) {
            jobs.push(job(req, input, planned, container, drop, None, &protect));
        }
    }
    Planned { preview, jobs }
}

/// Copies one file. `change` turns or crops the video stream of that index.
pub(super) fn job(
    req: &ToolRequest,
    input: &InputInfo,
    planned: &Path,
    container: Container,
    drop: Vec<usize>,
    change: Option<(usize, Reshape)>,
    protect: &[PathBuf],
) -> JobSpec {
    JobSpec {
        kind: JobKind::Remux,
        title: input.name.clone(),
        inputs: protect.to_vec(),
        after: After::new(req.after, vec![input.path.clone()]),
        work: Box::new(RemuxWork {
            input: input.clone(),
            planned: planned.to_path_buf(),
            container,
            drop,
            change,
            on_exists: req.on_exists,
            write_log: req.write_log,
        }),
    }
}

fn label(container: Container) -> String {
    container.ext().to_uppercase()
}

/// MP4 and MOV list chapters as a text track too; `remux` writes them anew.
pub(super) fn is_chapter_track(input: &InputInfo, s: &SourceStream) -> bool {
    // SAFETY: only a field of the owned parameters is read.
    let tag = unsafe { (*s.params.as_ptr()).codec_tag };
    s.kind == StreamType::Data
        && s.codec == "bin_data"
        && tag == u32::from_le_bytes(*b"text")
        && input.media.container.contains("mov")
}

/// Whether `container` would lose the rotation or a container-only pixel aspect. The
/// bitstream's aspect is not in `SourceStream`, so `remux` is asked: it checks the video before
/// it creates the output, and an empty path cannot be created.
fn loses_shape(input: &InputInfo, video: usize, container: Container) -> bool {
    let others: Vec<usize> = input
        .streams
        .iter()
        .map(|s| s.index)
        .filter(|&i| i != video)
        .collect();
    let refused = remux(
        &input.path,
        Path::new(""),
        container,
        &others,
        &|_| {},
        &|| false,
    );
    matches!(refused, Err(MediaError::Unsupported))
}

struct RemuxWork {
    input: InputInfo,
    planned: PathBuf,
    container: Container,
    drop: Vec<usize>,
    change: Option<(usize, Reshape)>,
    on_exists: OnExists,
    write_log: bool,
}

enum Stop {
    Cancelled,
    Failed(MessageKey),
}

impl From<MessageKey> for Stop {
    fn from(key: MessageKey) -> Stop {
        Stop::Failed(key)
    }
}

impl Work for RemuxWork {
    fn run(self: Box<Self>, ctx: &JobCtx<TaskProgress>, protected: &Protected) -> TaskReport {
        let mut report = TaskReport::default();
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
        }
        report
    }
}

impl RemuxWork {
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
                let part = done as f32 / total.max(1) as f32;
                ctx.progress(progress(part, Stage::Downloading));
            };
            remote::fetch_all(src, &fetched, &cancel).map_err(|e| match e {
                RemoteError::Cancelled => Stop::Cancelled,
                e => Stop::Failed(e.into()),
            })?;
        }
        check_unchanged(&self.input)?;

        let mut writer = Writer::default();
        let part = writer.part(&self.planned).map_err(|e| {
            Stop::Failed(match e.kind() {
                io::ErrorKind::StorageFull => MessageKey::ExportDiskFull,
                _ => MessageKey::ExportMuxFailed,
            })
        })?;
        ctx.progress_now(progress(0.0, Stage::Copying));
        let copied = |f| ctx.progress(progress(f, Stage::Copying));
        let done = remux_reshaped(
            src,
            &part,
            self.container,
            &self.drop,
            self.change,
            &copied,
            &cancel,
        )
        .map_err(|e| match e {
            MediaError::Cancelled => Stop::Cancelled,
            e => Stop::Failed(remote::take_error().map_or_else(|| e.into(), MessageKey::from)),
        })?;
        ctx.progress_now(progress(1.0, Stage::Finalizing));
        check_unchanged(&self.input)?;
        if cancel() {
            return Err(Stop::Cancelled);
        }
        let path = writer.commit(&self.planned, self.on_exists, protected)?;
        Ok((path, done.source_short))
    }
}

/// `<output>.log`, never over an existing file.
fn log(work: &RemuxWork, output: &Path, protected: &Protected) -> io::Result<()> {
    let src = &work.input.path;
    let source = if remote::is_remote(src) {
        remote::display_url(src)
    } else {
        src.display().to_string()
    };
    let name = output.file_name().unwrap_or_default().to_string_lossy();
    let mut text = format!(
        "SharpCut remux log\nSharpCut {}\nSource: {source}\nOutput: {name}\nContainer: {}\n",
        env!("CARGO_PKG_VERSION"),
        label(work.container),
    );
    match work.change {
        Some((_, Reshape::Turn(turn))) => {
            let _ = writeln!(text, "Turned: {turn:?}");
        }
        Some((_, Reshape::Crop(c))) => {
            let _ = writeln!(
                text,
                "Hidden: left {}, right {}, top {}, bottom {}",
                c.left, c.right, c.top, c.bottom
            );
        }
        None => {}
    }
    for stream in &work.drop {
        // Writing into a String cannot fail.
        let _ = writeln!(text, "Dropped stream: #{stream}");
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
