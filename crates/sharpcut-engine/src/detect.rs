//! Object detection over one clip, as a cancellable job.

use std::path::PathBuf;
use std::sync::Arc;

use sharpcut_media::{MediaError, Rational, remote, sample_pictures};

use crate::job::{CancelToken, Job, JobCtx};
use crate::jobs::{
    JobKind, JobSpec, ObjectsFound, Protected, Stage, TaskProgress, TaskReport, Work,
};
use crate::markers::{Marker, MarkerKind};
use crate::messages::MessageKey;
use crate::ml::{Accel, Detection, Detector, ModelStore, Provider};

#[derive(Clone, Debug)]
pub struct DetectRequest {
    pub source: PathBuf,
    pub models_dir: PathBuf,
    pub model: String,
    pub every_ms: u32,
    pub confidence: f32,
    /// Overlap above which the weaker of two boxes of a class is dropped; `None`
    /// takes the model's.
    pub iou: Option<f32>,
    /// Indices into the model's classes to detect and mark; `None` is all.
    pub classes: Option<Vec<usize>>,
    pub accel: Accel,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FrameBoxes {
    /// From the start of the clip.
    pub time_ms: i64,
    pub boxes: Vec<Detection>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetectError {
    Model,
    Media,
}

#[derive(Clone, Debug, Default)]
pub struct DetectResult {
    pub markers: Vec<Marker>,
    pub frames: Vec<FrameBoxes>,
    pub classes: Vec<String>,
    pub provider: Option<Provider>,
    pub cancelled: bool,
    pub error: Option<DetectError>,
}

/// Progress is the fraction of the clip done.
pub struct DetectJob(pub DetectRequest);

impl Job for DetectJob {
    type Progress = f32;
    type Output = DetectResult;

    fn run(self, ctx: &JobCtx<f32>) -> DetectResult {
        crate::priority::lower();
        run(&self.0, &ctx.token(), &|p| ctx.progress(p))
    }

    fn failed() -> DetectResult {
        DetectResult {
            error: Some(DetectError::Model),
            ..DetectResult::default()
        }
    }
}

fn run(request: &DetectRequest, job: &CancelToken, progress: &dyn Fn(f32)) -> DetectResult {
    let mut result = DetectResult::default();
    if let Err(e) = detect(request, job, progress, &mut result) {
        result.error = Some(e);
    }
    // A stopped read can also surface as a media error.
    if job.checkpoint() {
        result.cancelled = true;
        result.error = None;
    }
    result
}

/// A queue job for one file.
pub fn job(request: DetectRequest) -> JobSpec {
    let title = remote::name(&request.source)
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    JobSpec {
        after: None,
        kind: JobKind::Detect,
        title,
        inputs: vec![request.source.clone()],
        work: Box::new(ObjectsWork(request)),
    }
}

struct ObjectsWork(DetectRequest);

impl Work for ObjectsWork {
    fn run(self: Box<Self>, ctx: &JobCtx<TaskProgress>, _: &Protected) -> TaskReport {
        let progress = |fraction| TaskProgress {
            transfer: None,
            fraction,
            stage: Stage::Analyzing,
            item: 0,
            items: 1,
        };
        ctx.progress_now(progress(0.0));
        let result = run(&self.0, &ctx.token(), &|p| ctx.progress(progress(p)));
        TaskReport {
            cancelled: result.cancelled,
            error: result.error.map(|e| match e {
                DetectError::Model => MessageKey::ObjectsModel,
                DetectError::Media => MessageKey::ObjectsMedia,
            }),
            objects: Some(Box::new(ObjectsFound {
                source: self.0.source,
                every_ms: self.0.every_ms,
                result,
            })),
            ..TaskReport::default()
        }
    }
}

fn detect(
    request: &DetectRequest,
    job: &CancelToken,
    progress: &dyn Fn(f32),
    result: &mut DetectResult,
) -> Result<(), DetectError> {
    let folder = ModelStore::new(request.models_dir.clone())
        .path(&request.model)
        .map_err(|_| DetectError::Model)?;
    let mut detector = Detector::load(&folder, request.accel).map_err(|_| DetectError::Model)?;
    if let Some(iou) = request.iou {
        detector.set_iou(iou);
    }
    detector.set_classes(request.classes.as_deref());
    result.provider = Some(detector.provider());
    result.classes = detector.manifest().classes.clone();
    let input = detector.manifest().input.clone();

    let _hold = remote::is_remote(&request.source).then(|| remote::retain(&request.source));
    let token = job.clone();
    let mut duration = 0;
    let mut broken = false;
    let read = remote::with_cancel(Arc::new(move || token.is_cancelled()), || {
        sample_pictures(
            &request.source,
            request.every_ms,
            &|w, h| input.scaled(w, h),
            &|| job.checkpoint(),
            &mut |picture| {
                let found = detector.detect(
                    &picture.rgb,
                    picture.width,
                    picture.height,
                    request.confidence,
                );
                let Ok(boxes) = found else {
                    broken = true;
                    return false;
                };
                duration = picture.duration_ms;
                if duration > 0 {
                    progress((picture.time_ms as f32 / duration as f32).clamp(0.0, 1.0));
                }
                result.frames.push(FrameBoxes {
                    time_ms: picture.time_ms,
                    boxes,
                });
                true
            },
        )
    });
    // What was found before a stop or a damaged end is kept.
    result.markers = markers(&result.frames, &result.classes, request.every_ms, duration);
    if broken {
        return Err(DetectError::Model);
    }
    match read {
        Ok(()) | Err(MediaError::Cancelled) => Ok(()),
        Err(_) => Err(DetectError::Media),
    }
}

fn at(ms: i64) -> Rational {
    Rational::new(i32::try_from(ms).unwrap_or(i32::MAX), 1000)
}

/// One marker per class and run of hits, bridging a single missed sample.
/// `duration_ms` of 0 means unknown.
pub fn markers(
    frames: &[FrameBoxes],
    classes: &[String],
    every_ms: u32,
    duration_ms: i64,
) -> Vec<Marker> {
    let every = i64::from(every_ms);
    // Per class: first hit, last hit, best score.
    let mut runs: Vec<Option<(i64, i64, f32)>> = vec![None; classes.len()];
    let mut done = Vec::new();
    for frame in frames {
        for hit in &frame.boxes {
            let Some(run) = runs.get_mut(hit.class) else {
                continue;
            };
            match run {
                // Half an interval of slack: samples fall on real frames.
                Some((_, last, best)) if frame.time_ms - *last <= every * 5 / 2 => {
                    *last = frame.time_ms;
                    *best = best.max(hit.score);
                }
                _ => {
                    if let Some(old) = run.replace((frame.time_ms, frame.time_ms, hit.score)) {
                        done.push((hit.class, old));
                    }
                }
            }
        }
    }
    done.extend(
        runs.into_iter()
            .enumerate()
            .filter_map(|(i, r)| Some((i, r?))),
    );
    done.sort_by_key(|&(class, (start, ..))| (start, class));
    done.into_iter()
        .map(|(class, (start, last, confidence))| {
            let mut end = last + every;
            if duration_ms > last {
                end = end.min(duration_ms);
            }
            Marker {
                kind: MarkerKind::Object,
                start: at(start),
                end: at(end),
                label: classes[class].clone(),
                confidence,
            }
        })
        .collect()
}
