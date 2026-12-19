//! Blank, frozen, low-motion and quiet ranges.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sharpcut_media::analyze::{Reading, Wants, analyze};
use sharpcut_media::{MediaError, Rational, probe, remote};

use crate::job::JobCtx;
use crate::jobs::{Detected, JobKind, JobSpec, Protected, Stage, TaskProgress, TaskReport, Work};
use crate::markers::{Marker, MarkerKind};
use crate::messages::MessageKey;

/// A picture held this long is still, whatever came before it.
const HELD_SECS: f64 = 10.0;
/// Rounding slack when comparing times.
const SLACK: f64 = 0.001;
const QUIET_SPAN_DB: f64 = 30.0;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BlankOptions {
    /// Grey levels either side of the median.
    pub tolerance: u8,
    /// Share of pixels that must be within the tolerance.
    pub coverage: f32,
    pub min_secs: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrozenOptions {
    /// Grey levels a pixel must differ by to count as changed.
    pub pixel_delta: u8,
    /// Share of pixels that may change.
    pub max_changed: f32,
    pub min_secs: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LowMotionOptions {
    pub pixel_delta: u8,
    pub max_changed: f32,
    /// Pictures this far apart are compared.
    pub interval_secs: f32,
    pub min_secs: f32,
    pub max_gap_secs: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuietOptions {
    /// dBFS.
    pub threshold_db: f32,
    pub min_secs: f32,
    pub max_gap_secs: f32,
}

impl Default for BlankOptions {
    fn default() -> Self {
        BlankOptions {
            tolerance: 24,
            coverage: 0.98,
            min_secs: 0.2,
        }
    }
}

impl Default for FrozenOptions {
    fn default() -> Self {
        FrozenOptions {
            pixel_delta: 8,
            max_changed: 0.001,
            min_secs: 2.0,
        }
    }
}

impl Default for LowMotionOptions {
    fn default() -> Self {
        LowMotionOptions {
            pixel_delta: 8,
            max_changed: 0.02,
            interval_secs: 0.5,
            min_secs: 5.0,
            max_gap_secs: 1.0,
        }
    }
}

impl Default for QuietOptions {
    fn default() -> Self {
        QuietOptions {
            threshold_db: -50.0,
            min_secs: 1.0,
            max_gap_secs: 0.2,
        }
    }
}

/// `None` leaves a kind out.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DetectOptions {
    pub blank: Option<BlankOptions>,
    pub frozen: Option<FrozenOptions>,
    pub low_motion: Option<LowMotionOptions>,
    pub quiet: Option<QuietOptions>,
    /// The position in `MediaInfo::audio_tracks`, or the default track.
    pub audio_track: Option<usize>,
}

impl Default for DetectOptions {
    fn default() -> Self {
        DetectOptions {
            blank: Some(Default::default()),
            frozen: Some(Default::default()),
            low_motion: Some(Default::default()),
            quiet: Some(Default::default()),
            audio_track: None,
        }
    }
}

impl DetectOptions {
    pub fn none() -> DetectOptions {
        DetectOptions {
            blank: None,
            frozen: None,
            low_motion: None,
            quiet: None,
            audio_track: None,
        }
    }

    fn wants(&self) -> Wants {
        Wants {
            video: self.blank.is_some() || self.frozen.is_some() || self.low_motion.is_some(),
            audio: self.quiet.is_some().then_some(self.audio_track),
        }
    }
}

struct Open {
    start: f64,
    end: f64,
    /// Confidence times duration.
    weight: f64,
    covered: f64,
}

/// Joins the hits of one kind into ranges.
struct Ranges {
    kind: MarkerKind,
    min: f64,
    gap: f64,
    open: Option<Open>,
    done: Vec<Marker>,
}

impl Ranges {
    fn new(kind: MarkerKind, min: f32, gap: f32) -> Ranges {
        Ranges {
            kind,
            min: f64::from(min),
            gap: f64::from(gap),
            open: None,
            done: Vec::new(),
        }
    }

    /// Hits arrive in order of their end.
    fn hit(&mut self, start: f64, end: f64, confidence: f64) {
        if self
            .open
            .as_ref()
            .is_some_and(|o| start - o.end > self.gap + SLACK)
        {
            self.close();
        }
        let o = self.open.get_or_insert(Open {
            start,
            end: start,
            weight: 0.0,
            covered: 0.0,
        });
        o.start = o.start.min(start);
        o.end = o.end.max(end);
        o.weight += confidence * (end - start).max(SLACK);
        o.covered += (end - start).max(SLACK);
    }

    fn close(&mut self) {
        let Some(o) = self.open.take() else { return };
        if o.end - o.start + SLACK < self.min {
            return;
        }
        let at = |secs: f64| Rational::new((secs * 1000.0).round() as i32, 1000);
        self.done.push(Marker {
            kind: self.kind,
            start: at(o.start),
            end: at(o.end),
            label: String::new(),
            confidence: (o.weight / o.covered).clamp(0.0, 1.0) as f32,
        });
    }
}

/// 1 at nothing measured, 0.5 at the limit.
fn confidence(value: f64, limit: f64) -> f64 {
    if limit > 0.0 {
        1.0 - 0.5 * (value / limit).min(1.0)
    } else {
        1.0
    }
}

fn changed(a: &[u8], b: &[u8], delta: u8) -> f64 {
    let n = a.iter().zip(b).filter(|(a, b)| a.abs_diff(**b) > delta);
    n.count() as f64 / a.len().max(1) as f64
}

fn outliers(luma: &[u8], tolerance: u8) -> f64 {
    let mut histogram = [0usize; 256];
    for &v in luma {
        histogram[usize::from(v)] += 1;
    }
    let mut below = 0;
    let median = histogram.iter().position(|n| {
        below += n;
        below * 2 >= luma.len()
    });
    let median = median.unwrap_or(0) as u8;
    let far = luma.iter().filter(|v| v.abs_diff(median) > tolerance);
    far.count() as f64 / luma.len().max(1) as f64
}

struct Still {
    luma: Vec<u8>,
    start: f64,
    end: f64,
    weight: f64,
    matched: usize,
}

struct Scan {
    options: DetectOptions,
    blank: Option<Ranges>,
    frozen: Option<Ranges>,
    low_motion: Option<Ranges>,
    quiet: Option<Ranges>,
    /// Waiting for the next one to know how long it lasts.
    last: Option<(f64, Vec<u8>)>,
    step: f64,
    /// Recent pictures for the low-motion comparison.
    history: VecDeque<(f64, Vec<u8>)>,
    /// The picture the frozen run is compared with.
    still: Option<Still>,
}

impl Scan {
    fn new(options: &DetectOptions) -> Scan {
        let o = options.clone();
        let ranges = |kind, min, gap| Some(Ranges::new(kind, min, gap));
        Scan {
            blank: o
                .blank
                .as_ref()
                .and_then(|b| ranges(MarkerKind::Blank, b.min_secs, 0.0)),
            frozen: o
                .frozen
                .as_ref()
                .and_then(|f| ranges(MarkerKind::Frozen, f.min_secs, 0.0)),
            low_motion: o
                .low_motion
                .as_ref()
                .and_then(|l| ranges(MarkerKind::LowMotion, l.min_secs, l.max_gap_secs)),
            quiet: o
                .quiet
                .as_ref()
                .and_then(|q| ranges(MarkerKind::Quiet, q.min_secs, q.max_gap_secs)),
            options: o,
            last: None,
            step: 0.04,
            history: VecDeque::new(),
            still: None,
        }
    }

    fn read(&mut self, reading: Reading) {
        match reading {
            Reading::Picture { time, luma } => {
                let mut spare = Vec::new();
                if let Some((start, previous)) = self.last.take() {
                    if time > start {
                        self.step = time - start;
                    }
                    spare = self.picture(start, time.max(start), previous);
                }
                spare.clear();
                spare.extend_from_slice(luma);
                self.last = Some((time, spare));
            }
            Reading::Level { time, secs, rms } => {
                if let (Some(q), Some(ranges)) = (&self.options.quiet, &mut self.quiet) {
                    let db = 20.0 * rms.log10();
                    let below = f64::from(q.threshold_db) - db;
                    if below > 0.0 {
                        let confidence = 0.5 + 0.5 * (below / QUIET_SPAN_DB).min(1.0);
                        ranges.hit(time, time + secs, confidence);
                    }
                }
            }
        }
    }

    /// Returns a buffer to reuse.
    fn picture(&mut self, start: f64, end: f64, luma: Vec<u8>) -> Vec<u8> {
        if let (Some(b), Some(ranges)) = (&self.options.blank, &mut self.blank) {
            let limit = f64::from(1.0 - b.coverage);
            let far = outliers(&luma, b.tolerance);
            if far <= limit + 1e-6 {
                ranges.hit(start, end, confidence(far, limit));
            }
        }
        if let (Some(f), Some(ranges)) = (&self.options.frozen, &mut self.frozen) {
            let limit = f64::from(f.max_changed);
            let moved = self
                .still
                .as_ref()
                .map(|s| changed(&s.luma, &luma, f.pixel_delta));
            match (&mut self.still, moved) {
                (Some(s), Some(moved)) if moved <= limit => {
                    s.end = end;
                    s.weight += confidence(moved, limit);
                    s.matched += 1;
                }
                _ => {
                    if let Some(s) = self.still.take() {
                        ranges.still(&s);
                    }
                    self.still = Some(Still {
                        luma: luma.clone(),
                        start,
                        end,
                        weight: 0.0,
                        matched: 0,
                    });
                }
            }
        }
        let (Some(l), Some(ranges)) = (&self.options.low_motion, &mut self.low_motion) else {
            return luma;
        };
        let interval = f64::from(l.interval_secs);
        let limit = f64::from(l.max_changed);
        // Keep one picture that is old enough, and everything newer.
        while self
            .history
            .get(1)
            .is_some_and(|(at, _)| *at <= start - interval + SLACK)
        {
            self.history.pop_front();
        }
        if let Some((from, earlier)) = self.history.front() {
            let moved = changed(earlier, &luma, l.pixel_delta);
            if moved <= limit {
                ranges.hit(*from, end, confidence(moved, limit));
            }
        }
        if end - start > HELD_SECS {
            ranges.hit(start, end, 1.0);
        }
        self.history.push_back((start, luma));
        Vec::new()
    }

    fn finish(mut self) -> Vec<Marker> {
        if let Some((start, luma)) = self.last.take() {
            self.picture(start, start + self.step, luma);
        }
        if let (Some(s), Some(ranges)) = (self.still.take(), &mut self.frozen) {
            ranges.still(&s);
        }
        let mut markers: Vec<Marker> = [self.blank, self.frozen, self.low_motion, self.quiet]
            .into_iter()
            .flatten()
            .flat_map(|mut r| {
                r.close();
                r.done
            })
            .collect();
        markers.sort_by_key(|m| m.start.num);
        markers
    }
}

impl Ranges {
    fn still(&mut self, s: &Still) {
        // A lone picture has nothing to differ from.
        let confidence = if s.matched == 0 {
            1.0
        } else {
            s.weight / s.matched as f64
        };
        self.hit(s.start, s.end, confidence);
        self.close();
    }
}

/// The markers of one file, by start time. Kinds that need a stream the file
/// lacks find nothing; with no kind left that is an error.
pub fn detect(
    path: &Path,
    options: &DetectOptions,
    progress: &mut dyn FnMut(f32),
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<Marker>, MediaError> {
    let wants = options.wants();
    if !wants.video && wants.audio.is_none() {
        return Ok(Vec::new());
    }
    let mut scan = Scan::new(options);
    analyze(
        path,
        wants,
        &mut |reading| scan.read(reading),
        progress,
        cancelled,
    )?;
    Ok(scan.finish())
}

/// A queue job for one file.
pub fn job(path: PathBuf, options: DetectOptions) -> JobSpec {
    let name = remote::name(&path)
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    JobSpec {
        after: None,
        kind: JobKind::Detect,
        title: name.clone(),
        inputs: vec![path.clone()],
        work: Box::new(DetectWork {
            path,
            name,
            options,
        }),
    }
}

struct DetectWork {
    path: PathBuf,
    name: String,
    options: DetectOptions,
}

impl Work for DetectWork {
    fn run(self: Box<Self>, ctx: &JobCtx<TaskProgress>, _: &Protected) -> TaskReport {
        let mut report = TaskReport::default();
        let progress = |fraction| TaskProgress {
            transfer: None,
            fraction,
            stage: Stage::Analyzing,
            item: 0,
            items: 1,
        };
        ctx.progress_now(progress(0.0));
        let wants = self.options.wants();
        let token = ctx.token();
        let result = probe(&self.path).and_then(|info| {
            let no_video = wants.video && info.video.is_none();
            let track = self.options.audio_track.unwrap_or(0);
            let no_audio = wants.audio.is_some() && info.audio_tracks.get(track).is_none();
            let name = self.name.clone();
            let missing = match (no_video, no_audio) {
                (true, _) => Some(MessageKey::ToolNoVideo { name }),
                (_, true) => Some(MessageKey::DetectNoAudio { name }),
                _ => None,
            };
            let left = (wants.video && !no_video) || (wants.audio.is_some() && !no_audio);
            if let Some(missing) = missing {
                if !left {
                    report.error = Some(missing);
                    return Ok(None);
                }
                report.warnings.push(missing);
            }
            detect(
                &self.path,
                &self.options,
                &mut |p| ctx.progress(progress(p)),
                &|| token.checkpoint(),
            )
            .map(Some)
        });
        match result {
            Ok(Some(markers)) => {
                report.detected = Some(Box::new(Detected {
                    path: self.path,
                    markers,
                }));
            }
            Ok(None) => {}
            Err(MediaError::Cancelled) => report.cancelled = true,
            Err(_) if token.is_cancelled() => report.cancelled = true,
            Err(e) => report.error = Some(e.into()),
        }
        report
    }
}
