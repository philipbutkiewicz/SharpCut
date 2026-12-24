//! Rotate, Crop and Resize planner: copies where the file allows it, else re-encodes.

use std::path::PathBuf;
use std::slice;

use sharpcut_media::ContainerCrop;
use sharpcut_media::export::containers::{Compat, check_stream};
use sharpcut_media::export::reshape::Reshape;
use sharpcut_media::export::spscrop::{CropGrid, crop_grid};
use sharpcut_media::export::streams::SourceStream;
use sharpcut_media::export::{Container, StreamType};
use sharpcut_media::transcode::{
    AudioTarget, Crop, EncoderInfo, Filters, RateControl, Rotate, VideoCodec,
};

use super::common::{check_listed, check_space, plan_names_with};
use super::estimate::estimate;
use super::options::{
    codecs_for, even_size, has_profiles, has_rate, on_its_side, preset_size, ratio,
};
use super::remux::{self, is_chapter_track};
use super::transcode::{self, is_interlaced};
use super::{
    DroppedStream, InputInfo, Planned, ToolEnv, ToolIssue, ToolPreview, ToolRequest, ToolSpec,
    TranscodeOptions,
};
use crate::export::planner::VideoParams;
use crate::export::same_source::{container_of_source, fallbacks};
use crate::messages::MessageKey;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Change {
    /// Clockwise, on top of the rotation the file has.
    Rotate(Rotate),
    Crop(CropShare),
    Resize(Resize),
}

/// Shares of the picture as shown (upright, container crop applied), 0.0 to 1.0, from each side.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CropShare {
    pub left: f64,
    pub right: f64,
    pub top: f64,
    pub bottom: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resize {
    ShortSide(u32),
    Percent(u32),
    Size { width: u32, height: u32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// Files that do not allow it are re-encoded.
    Lossless,
    Reencode,
}

/// Sizes are in square pixels, upright. All zero for a file without video.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransformPlan {
    pub input: u64,
    /// This change can be done without re-encoding for this file.
    pub lossless: bool,
    /// It will be re-encoded, given the method.
    pub reencoded: bool,
    /// Size as shown before.
    pub shown: (u32, u32),
    /// Size as shown after.
    pub result: (u32, u32),
    /// Pixels as shown that will really be cut.
    pub crop: Crop,
}

/// `inputs` may hold more than the request lists.
pub fn plan(req: &ToolRequest, inputs: &[InputInfo], env: &ToolEnv) -> Planned {
    let mut preview = ToolPreview {
        request_id: req.request_id,
        ..Default::default()
    };
    let ToolSpec::Transform {
        change,
        method,
        quality,
    } = req.spec
    else {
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
    preview.issues.extend(check_listed(req, &listed));

    let mut named = Vec::with_capacity(listed.len());
    let mut sizes = Vec::with_capacity(listed.len());
    let mut works = Vec::with_capacity(listed.len());
    for &input in &listed {
        let work = Transform::new(input, &change, method);
        preview.transforms.push(work.plan);
        let (container, bytes, work) = if work.plan.reencoded {
            let options = options(input, &change, &work, quality, env.encoders);
            let mut check = {
                let planned = input.params.video.as_ref().map(|v| v.stream);
                transcode::check(input, &options, env, transcode::threads(), planned)
            };
            if let (Change::Resize(_), Some(job)) = (change, &mut check.job) {
                job.video.stretch = true;
            }
            changed_container(input, options.container, &mut preview);
            preview.issues.extend(check.issues.drain(..).map(own_words));
            preview.dropped.extend_from_slice(&check.dropped);
            let duration = input.media.duration.map_or(0.0, |d| d.to_seconds());
            preview.rough = true;
            let (bytes, _) = estimate(&options, input, (duration * 1e6) as i64);
            (options.container, bytes, Work::Encode(Box::new(check)))
        } else if let Some(copy) = work.copy {
            changed_container(input, copy.container, &mut preview);
            copy_issues(input, &copy, &mut preview);
            (copy.container, input.size, Work::Copy(input, copy))
        } else {
            preview.issues.push(ToolIssue {
                input: Some(input.id),
                message: MessageKey::ToolNoVideo {
                    name: input.name.clone(),
                },
                blocks: true,
            });
            let container = own_container(input).unwrap_or(Container::Mkv);
            (container, input.size, Work::Nothing)
        };
        named.push((input, container.ext()));
        sizes.push(bytes);
        works.push(work);
    }

    preview.est_bytes = sizes.iter().sum();
    match plan_names_with(&named, &listed, req, env) {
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
        for (work, planned) in works.into_iter().zip(&preview.outputs) {
            jobs.extend(match work {
                Work::Encode(check) => check.into_job(req, planned, &preview.issues, &protect),
                Work::Copy(input, copy) => Some(remux::job(
                    req,
                    input,
                    planned,
                    copy.container,
                    copy.drop,
                    Some(copy.change),
                    &protect,
                )),
                Work::Nothing => None,
            });
        }
    }
    Planned { preview, jobs }
}

enum Work<'a> {
    Encode(Box<transcode::Check<'a>>),
    Copy(&'a InputInfo, Copy),
    /// No video, which blocks.
    Nothing,
}

/// These dialogs have no Deinterlace to turn on.
fn own_words(mut issue: ToolIssue) -> ToolIssue {
    if let MessageKey::ToolInterlaced { name } = issue.message {
        issue.message = MessageKey::ToolTransformInterlaced { name };
    }
    issue
}

/// The plan for one file, without a look at the disk.
pub fn plan_input(input: &InputInfo, change: &Change, method: Method) -> TransformPlan {
    Transform::new(input, change, method).plan
}

/// Whether the quality matters to this file's re-encode. The codecs without one are encoded by
/// FFmpeg itself, so they are always there.
pub fn takes_quality(input: &InputInfo) -> bool {
    input
        .params
        .video
        .as_ref()
        .is_some_and(|v| has_rate(wanted_codec(v)))
}

/// Whether [`plan`] needs to know the encoders.
pub(super) fn encodes(spec: &ToolSpec, inputs: &[InputInfo]) -> bool {
    let ToolSpec::Transform { change, method, .. } = spec else {
        return false;
    };
    inputs
        .iter()
        .any(|i| Transform::new(i, change, *method).plan.reencoded)
}

/// How the streams are copied.
struct Copy {
    container: Container,
    drop: Vec<usize>,
    change: (usize, Reshape),
    /// A tested player that does not follow the container here.
    ignored_by: Option<&'static str>,
}

/// What happens to one file.
struct Transform {
    plan: TransformPlan,
    /// Set if the change can be done without re-encoding.
    copy: Option<Copy>,
    /// For the re-encode, in the upright picture's own pixels.
    cut: Crop,
}

impl Transform {
    fn new(input: &InputInfo, change: &Change, method: Method) -> Transform {
        let mut out = Transform {
            plan: TransformPlan {
                input: input.id,
                lossless: false,
                reencoded: false,
                shown: (0, 0),
                result: (0, 0),
                crop: Crop::default(),
            },
            copy: None,
            cut: Crop::default(),
        };
        let Some(video) = &input.params.video else {
            return out;
        };
        let stream = input.streams.iter().find(|s| s.index == video.stream);
        let picture = Picture::of(video);
        let mut copied_crop = Crop::default();
        out.copy = match *change {
            Change::Rotate(turn) => turned_copy(input, video, &picture, turn),
            Change::Crop(share) => stream
                .and_then(crop_grid)
                .filter(|_| picture.right_angled())
                .and_then(|grid| {
                    let cut = on_grid(picture.stored(share), grid, video);
                    copied_crop = picture.leave_some(cut);
                    cropped_copy(input, video, copied_crop, grid)
                }),
            Change::Resize(_) => None,
        };
        out.plan.lossless = out.copy.is_some();
        out.plan.reencoded = !out.plan.lossless || method == Method::Reencode;
        out.plan.shown = picture.shown();
        let reencoded = out.plan.reencoded;
        let made = |p: Picture| if reencoded { p.even() } else { p };
        out.plan.result = match *change {
            Change::Rotate(turn) => {
                let (w, h) = made(picture).shown();
                match turn {
                    Rotate::Quarter | Rotate::ThreeQuarters => (h, w),
                    Rotate::None | Rotate::Half => (w, h),
                }
            }
            Change::Crop(share) => {
                let cut = if reencoded {
                    let interlaced = stream.is_some_and(is_interlaced);
                    let rows = if interlaced { 4 } else { 2 };
                    // Rows as shown.
                    let (x, y) = if picture.turned() {
                        (rows, 2)
                    } else {
                        (2, rows)
                    };
                    picture.leave_some(floor(picture.stored(share), x, y))
                } else {
                    copied_crop
                };
                out.cut = picture.to_upright(cut);
                out.plan.crop = picture.crop_shown(cut);
                made(picture.without(cut)).shown()
            }
            Change::Resize(resize) => resized(resize, video, &picture),
        };
        out
    }
}

/// Not for a source in another container: that would be a change of container for the turn's sake.
fn turned_copy(
    input: &InputInfo,
    video: &VideoParams,
    picture: &Picture,
    turn: Rotate,
) -> Option<Copy> {
    let keeps = |c: Container| matches!(c, Container::Mp4 | Container::Mov | Container::Mkv);
    own_container(input).filter(|&c| keeps(c))?;
    let (container, drop) = streams_kept(input).filter(|c| keeps(c.0))?;
    // VLC 3 reads no rotation from MKV.
    let ignored = container == Container::Mkv && !picture.upright_after(turn);
    Some(Copy {
        container,
        drop,
        change: (video.stream, Reshape::Turn(turn)),
        ignored_by: ignored.then_some("VLC"),
    })
}

fn cropped_copy(input: &InputInfo, video: &VideoParams, cut: Crop, grid: CropGrid) -> Option<Copy> {
    let hidden = video.display.crop;
    let all = ContainerCrop {
        left: hidden.left + cut.left,
        right: hidden.right + cut.right,
        top: hidden.top + cut.top,
        bottom: hidden.bottom + cut.bottom,
    };
    let (container, drop) = streams_kept(input)?;
    let corner = (all.left, all.top, grid.left, grid.top) != (0, 0, 0, 0);
    if corner && !container.keeps_crop() {
        return None;
    }
    // Only a file with the wrong ending is turned and goes there.
    if container.loses_rotation() && video.display.is_turned() {
        return None;
    }
    // As tested with VLC 3.0.24 and Chrome 159.
    let ignores = if container == Container::Mkv {
        "Chrome"
    } else {
        "VLC"
    };
    Some(Copy {
        container,
        drop,
        change: (video.stream, Reshape::Crop(all)),
        ignored_by: corner.then_some(ignores),
    })
}

/// The stored picture without what the container crops, and how it is shown.
#[derive(Clone, Copy)]
struct Picture {
    size: (u32, u32),
    sar: (i32, i32),
    /// The 2x2 part of the display matrix.
    matrix: [i32; 4],
}

impl Picture {
    fn of(v: &VideoParams) -> Picture {
        let (num, den) = v.display.sar;
        Picture {
            size: (v.width, v.height),
            sar: if num > 0 && den > 0 {
                (num, den)
            } else {
                (1, 1)
            },
            matrix: v.display.rotation,
        }
    }

    /// The sides swap.
    fn turned(&self) -> bool {
        on_its_side(self.matrix)
    }

    fn right_angled(&self) -> bool {
        let [a, b, c, d] = self.matrix.map(|v| v == 0);
        (b && c && !a && !d) || (a && d && !b && !c)
    }

    fn shown(&self) -> (u32, u32) {
        let (w, h) = (self.wide(self.size.0), self.size.1);
        if self.turned() { (h, w) } else { (w, h) }
    }

    /// No rotation or flip is left after this turn.
    fn upright_after(&self, turn: Rotate) -> bool {
        let [a, b, c, d] = self.matrix;
        match turn {
            Rotate::None => a > 0 && d > 0,
            Rotate::Quarter => b < 0 && c > 0,
            Rotate::Half => a < 0 && d < 0,
            Rotate::ThreeQuarters => b > 0 && c < 0,
        }
    }

    /// `cut` leaves some, see `leave_some`.
    fn without(self, cut: Crop) -> Picture {
        let (w, h) = self.size;
        Picture {
            size: (w - cut.left - cut.right, h - cut.top - cut.bottom),
            ..self
        }
    }

    /// Stored columns in square pixels.
    fn wide(&self, columns: u32) -> u32 {
        (f64::from(columns) * f64::from(self.sar.0) / f64::from(self.sar.1)).round() as u32
    }

    /// As the re-encode makes it.
    fn even(self) -> Picture {
        let up = |v: u32| v.saturating_add(v % 2);
        Picture {
            size: (up(self.size.0), up(self.size.1)),
            ..self
        }
    }

    /// The same sides, named as shown.
    fn to_upright(self, c: Crop) -> Crop {
        let [a, b, cc, d] = self.matrix;
        let swap = |(x, y): (u32, u32), swap: bool| if swap { (y, x) } else { (x, y) };
        let (columns, rows) = ((c.left, c.right), (c.top, c.bottom));
        let ((left, right), (top, bottom)) = if self.turned() {
            (swap(rows, cc < 0), swap(columns, b < 0))
        } else {
            (swap(columns, a < 0), swap(rows, d < 0))
        };
        Crop {
            left,
            right,
            top,
            bottom,
        }
    }

    /// The stored pixels nearest to these shares.
    fn stored(&self, s: CropShare) -> Crop {
        let share = |v: f64| {
            if v.is_finite() {
                v.clamp(0.0, 1.0)
            } else {
                0.0
            }
        };
        let [a, b, c, d] = self.matrix;
        let swap = |(x, y): (f64, f64), swap: bool| if swap { (y, x) } else { (x, y) };
        let (columns, rows) = if self.turned() {
            (
                swap((s.top, s.bottom), b < 0),
                swap((s.left, s.right), c < 0),
            )
        } else {
            (
                swap((s.left, s.right), a < 0),
                swap((s.top, s.bottom), d < 0),
            )
        };
        let (w, h) = self.size;
        let px = |v: f64, of: u32| (share(v) * f64::from(of)).round() as u32;
        Crop {
            left: px(columns.0, w),
            right: px(columns.1, w),
            top: px(rows.0, h),
            bottom: px(rows.1, h),
        }
    }

    /// Stored pixels cut, in pixels as shown.
    fn crop_shown(&self, c: Crop) -> Crop {
        self.to_upright(Crop {
            left: self.wide(c.left),
            right: self.wide(c.right),
            ..c
        })
    }

    /// Nothing is cut in a direction in which no picture would be left.
    fn leave_some(&self, mut c: Crop) -> Crop {
        let gone = |a: u32, b: u32, of: u32| a.saturating_add(b).saturating_add(2) > of;
        if gone(c.left, c.right, self.size.0) {
            (c.left, c.right) = (0, 0);
        }
        if gone(c.top, c.bottom, self.size.1) {
            (c.top, c.bottom) = (0, 0);
        }
        c
    }
}

fn floor(c: Crop, x: u32, y: u32) -> Crop {
    Crop {
        left: c.left / x * x,
        right: c.right / x * x,
        top: c.top / y * y,
        bottom: c.bottom / y * y,
    }
}

/// What a crop in the video stream can cut. It takes over what the container crops, so the sum of
/// both is on the grid; a side that is not cut stays as it is.
fn on_grid(wanted: Crop, grid: CropGrid, v: &VideoParams) -> Crop {
    let hidden = v.display.crop;
    let side = |wanted: u32, hidden: u32, step: u32| {
        if wanted == 0 {
            return 0;
        }
        (hidden.saturating_add(wanted) / step * step).saturating_sub(hidden)
    };
    Crop {
        left: side(wanted.left, hidden.left, grid.x),
        right: side(wanted.right, hidden.right, grid.x),
        top: side(wanted.top, hidden.top, grid.y),
        bottom: side(wanted.bottom, hidden.bottom, grid.y),
    }
}

fn resized(resize: Resize, v: &VideoParams, picture: &Picture) -> (u32, u32) {
    match resize {
        Resize::ShortSide(short) => {
            let shape = ratio(v).unwrap_or(picture.shown());
            even_size(preset_size(short, shape))
        }
        Resize::Percent(percent) => {
            let (num, den) = picture.sar;
            let wide = f64::from(picture.size.0) * f64::from(num) / f64::from(den);
            let high = f64::from(picture.size.1);
            let (w, h) = if picture.turned() {
                (high, wide)
            } else {
                (wide, high)
            };
            let part = |v: f64| {
                let half = (v * f64::from(percent) / 200.0).round() as u32;
                half.clamp(1, u32::MAX / 2) * 2
            };
            (part(w), part(h))
        }
        Resize::Size { width, height } => even_size((width, height)),
    }
}

fn own_container(input: &InputInfo) -> Option<Container> {
    // Not among the containers a video is exported to.
    if input.media.container == "gif" {
        return Some(Container::Gif);
    }
    container_of_source(&input.path, &input.media.container)
}

/// The source's container first, then the nearest ones; MKV if it has none.
fn candidates(input: &InputInfo) -> Vec<Container> {
    match own_container(input) {
        Some(own) => [slice::from_ref(&own), fallbacks(own)].concat(),
        None => vec![Container::Mkv],
    }
}

fn fits(c: Container, s: &SourceStream) -> bool {
    check_stream(c, s.kind, &s.params) == Compat::Ok
}

/// A container that holds every picture, sound and subtitle, and the other streams that do not
/// fit it.
fn streams_kept(input: &InputInfo) -> Option<(Container, Vec<usize>)> {
    let container = candidates(input).into_iter().find(|&c| {
        input
            .streams
            .iter()
            .filter(|s| {
                matches!(
                    s.kind,
                    StreamType::Video | StreamType::Audio | StreamType::Subtitle
                )
            })
            .all(|s| fits(c, s))
    })?;
    let drop = input
        .streams
        .iter()
        .filter(|s| !is_chapter_track(input, s) && !fits(container, s))
        .map(|s| s.index)
        .collect();
    Some((container, drop))
}

fn changed_container(input: &InputInfo, used: Container, preview: &mut ToolPreview) {
    let Some(wanted) = own_container(input).filter(|&w| w != used) else {
        return;
    };
    preview.issues.push(ToolIssue {
        input: Some(input.id),
        message: MessageKey::ExportContainerChanged {
            wanted: wanted.label().into(),
            used: used.label().into(),
        },
        blocks: false,
    });
}

/// What the copy leaves behind, in the words of Transcode.
fn copy_issues(input: &InputInfo, copy: &Copy, preview: &mut ToolPreview) {
    let name = || input.name.clone();
    let mut push = |message| {
        let issue = ToolIssue {
            input: Some(input.id),
            message,
            blocks: false,
        };
        if !preview.issues.contains(&issue) {
            preview.issues.push(issue);
        }
    };
    for s in input
        .streams
        .iter()
        .filter(|s| copy.drop.contains(&s.index))
    {
        let message = if s.kind == StreamType::AttachedPic {
            MessageKey::ToolStreamDropped {
                name: name(),
                stream: format!("#{} {}", s.index, s.codec),
            }
        } else {
            MessageKey::ToolNotCarried { name: name() }
        };
        push(message);
    }
    if input.media.chapters > 0 && !copy.container.supports_chapters() {
        push(MessageKey::ToolChaptersNotCarried { name: name() });
    }
    if copy.container == Container::MpegTs {
        let container = copy.container.ext().to_uppercase();
        let name = name();
        push(MessageKey::ToolContainerLoses { name, container });
    }
    if let Some(player) = copy.ignored_by.map(String::from) {
        let name = name();
        push(match copy.change.1 {
            Reshape::Turn(_) => MessageKey::ToolRotationIgnored {
                name,
                container: copy.container.label().into(),
                player,
            },
            Reshape::Crop(_) => MessageKey::ToolCropIgnored { name, player },
        });
    }
    preview.dropped.extend(
        input
            .streams
            .iter()
            .filter(|s| copy.drop.contains(&s.index))
            .map(|s| DroppedStream {
                input: input.id,
                stream: s.index,
                kind: s.kind,
                codec: s.codec.clone(),
            }),
    );
}

/// The source's codec if the app can encode it. MPEG-2 it can for DVDs only.
fn wanted_codec(v: &VideoParams) -> VideoCodec {
    match v.codec.as_str() {
        "hevc" => VideoCodec::Hevc,
        "av1" => VideoCodec::Av1,
        "vp9" => VideoCodec::Vp9,
        "prores" => VideoCodec::ProRes,
        "dnxhd" => VideoCodec::DnxHr,
        "mpeg4" => VideoCodec::Mpeg4,
        "mjpeg" => VideoCodec::Mjpeg,
        "ffv1" => VideoCodec::Ffv1,
        "gif" => VideoCodec::Gif,
        _ => VideoCodec::H264,
    }
}

/// Where there is an encoder for it.
fn own_codec(v: &VideoParams, encoders: &[EncoderInfo]) -> VideoCodec {
    let codec = wanted_codec(v);
    if encoders.iter().any(|e| e.codec == codec) {
        codec
    } else {
        VideoCodec::H264
    }
}

fn options(
    input: &InputInfo,
    change: &Change,
    work: &Transform,
    quality: u8,
    encoders: &[EncoderInfo],
) -> TranscodeOptions {
    let mut out = TranscodeOptions {
        rate: RateControl::Quality(quality),
        audio: AudioTarget::Copy,
        ..Default::default()
    };
    let Some(video) = &input.params.video else {
        return out;
    };
    match *change {
        Change::Rotate(rotate) => {
            out.filters = Filters {
                rotate,
                ..Default::default()
            };
        }
        Change::Crop(_) => {
            out.filters = Filters {
                crop: work.cut,
                ..Default::default()
            };
        }
        Change::Resize(_) => out.size = Some(work.plan.result),
    }

    out.codec = own_codec(video, encoders);
    let holds = |c: Container, kinds: &[StreamType]| {
        codecs_for(c).0.contains(&out.codec)
            && input
                .streams
                .iter()
                .filter(|s| kinds.contains(&s.kind))
                .all(|s| fits(c, s))
    };
    let candidates = candidates(input);
    out.container = [
        &[StreamType::Audio, StreamType::Subtitle][..],
        &[StreamType::Audio],
    ]
    .into_iter()
    .find_map(|kinds| candidates.iter().copied().find(|&c| holds(c, kinds)))
    .unwrap_or(Container::Mkv);

    let stream = input.streams.iter().find(|s| s.index == video.stream);
    if has_profiles(out.codec) {
        // SAFETY: only a field of the owned parameters is read.
        let own = stream.map_or(-1, |s| unsafe { (*s.params.as_ptr()).profile });
        let deep = video.pix_fmt.contains("10");
        out.rate = RateControl::Profile(match (out.codec, own) {
            (VideoCodec::ProRes, 0..=5) | (VideoCodec::DnxHr, 1..=5) => own as u8,
            (VideoCodec::DnxHr, _) if deep => 4,
            _ => 3,
        });
    }
    // Hardware first, unless it would lose the bit depth or the fields.
    let deep = video.hdr || video.pix_fmt.ends_with("le") || video.pix_fmt.ends_with("be");
    let interlaced = stream.is_some_and(is_interlaced);
    out.encoder = encoders
        .iter()
        .find(|e| e.codec == out.codec && e.hardware && !interlaced && (e.ten_bit || !deep))
        .map(|e| e.name.clone());
    out
}
