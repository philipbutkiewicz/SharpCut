//! Picture to tensor and tensor to boxes.

use crate::manifest::{Background, BoxFormat, Channels, Input, Layout, Manifest, Scores};

pub const DEFAULT_IOU: f32 = 0.45;
/// Boxes of one picture that go into suppression.
const CANDIDATES: usize = 1000;

/// `x`, `y` (top left), `w` and `h` are fractions of the picture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Detection {
    pub class: usize,
    pub score: f32,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Size of a picture scaled into the input, keeping its aspect ratio.
pub fn fit(width: u32, height: u32, in_width: u32, in_height: u32) -> (u32, u32) {
    let r = f64::min(
        f64::from(in_width) / f64::from(width.max(1)),
        f64::from(in_height) / f64::from(height.max(1)),
    );
    let side = |v: u32, max: u32| ((f64::from(v) * r + 1e-6) as u32).clamp(1, max);
    (side(width, in_width), side(height, in_height))
}

/// Planar input from packed RGB already scaled by [`Input::scaled`]; at the top
/// left, padded.
pub fn tensor(rgb: &[u8], width: u32, height: u32, input: &Input) -> Vec<f32> {
    let (tw, th) = (input.width as usize, input.height as usize);
    let (w, h) = ((width as usize).min(tw), (height as usize).min(th));
    let mut out = vec![0.0; 3 * tw * th];
    for c in 0..3 {
        let from = match input.channels {
            Channels::Bgr => 2 - c,
            Channels::Rgb => c,
        };
        let norm = |v: u8| (f32::from(v) * input.scale - input.mean[c]) / input.std[c];
        let plane = &mut out[c * tw * th..(c + 1) * tw * th];
        plane.fill(norm(input.pad));
        for y in 0..h {
            for x in 0..w {
                plane[y * tw + x] = norm(rgb[(y * width as usize + x) * 3 + from]);
            }
        }
    }
    out
}

/// Packed RGB scaled by averaging the source pixels under each new one.
pub(crate) fn scale(rgb: &[u8], from: (u32, u32), to: (u32, u32)) -> Vec<u8> {
    let span = |at: u32, from: u32, to: u32| {
        let edge = |i: u32| (u64::from(i) * u64::from(from) / u64::from(to)) as usize;
        let start = edge(at);
        start..edge(at + 1).max(start + 1)
    };
    let mut out = Vec::with_capacity(to.0 as usize * to.1 as usize * 3);
    for y in 0..to.1 {
        for x in 0..to.0 {
            let mut sum = [0u64; 3];
            let mut n = 0;
            for row in span(y, from.1, to.1) {
                for column in span(x, from.0, to.0) {
                    let at = (row * from.0 as usize + column) * 3;
                    for (s, &v) in sum.iter_mut().zip(&rgb[at..at + 3]) {
                        *s += u64::from(v);
                    }
                    n += 1;
                }
            }
            out.extend(sum.map(|s| ((s + n / 2) / n) as u8));
        }
    }
    out
}

fn iou(a: &Detection, b: &Detection) -> f32 {
    let w = (a.x + a.w).min(b.x + b.w) - a.x.max(b.x);
    let h = (a.y + a.h).min(b.y + b.h) - a.y.max(b.y);
    let both = w.max(0.0) * h.max(0.0);
    let either = a.w * a.h + b.w * b.h - both;
    if either > 0.0 { both / either } else { 0.0 }
}

fn best(scores: impl Iterator<Item = f32>) -> (usize, f32) {
    let mut found = (0, 0.0);
    for (i, s) in scores.enumerate() {
        if s > found.1 {
            found = (i, s);
        }
    }
    found
}

/// A box in input pixels: class, score, centre and size.
type Raw = (usize, f32, [f32; 4]);

fn candidates(outputs: &[&[f32]], manifest: &Manifest, confidence: f32) -> Vec<Raw> {
    let classes = manifest.classes.len();
    let input = &manifest.input;
    let keep = |score: f32| score >= confidence && score > 0.0;
    let output = outputs.first().copied().unwrap_or_default();
    match manifest.output.layout {
        layout @ (Layout::Yolox | Layout::YoloxDecoded) => {
            let grid = layout == Layout::Yolox;
            let mut cells = manifest.output.strides.iter().flat_map(|&s| {
                let (w, h) = (input.width / s, input.height / s);
                (0..h).flat_map(move |y| (0..w).map(move |x| (x as f32, y as f32, s as f32)))
            });
            let mut found = Vec::new();
            for row in output.chunks_exact(5 + classes) {
                // Only the raw head has a cell per row.
                let cell = if grid {
                    let Some(cell) = cells.next() else { break };
                    Some(cell)
                } else {
                    None
                };
                let (class, top) = best(row[5..].iter().copied());
                let score = row[4] * top;
                if !keep(score) {
                    continue;
                }
                let at = match cell {
                    Some((gx, gy, stride)) => [
                        (row[0] + gx) * stride,
                        (row[1] + gy) * stride,
                        row[2].exp() * stride,
                        row[3].exp() * stride,
                    ],
                    None => [row[0], row[1], row[2], row[3]],
                };
                found.push((class, score, at));
            }
            found
        }
        Layout::Yolov8 => {
            let n = output.len() / (4 + classes);
            (0..n)
                .filter_map(|i| {
                    let (class, score) = best((0..classes).map(|c| output[(4 + c) * n + i]));
                    keep(score).then(|| {
                        let at = std::array::from_fn(|a| output[a * n + i]);
                        (class, score, at)
                    })
                })
                .collect()
        }
        Layout::Boxes => output
            .as_chunks::<6>()
            .0
            .iter()
            .filter_map(|&[x0, y0, x1, y1, score, class]| {
                let class = class.round();
                let known = class >= 0.0 && (class as usize) < classes;
                (keep(score) && known).then(|| {
                    let at = [(x0 + x1) / 2.0, (y0 + y1) / 2.0, x1 - x0, y1 - y0];
                    (class as usize, score, at)
                })
            })
            .collect(),
        Layout::Detr | Layout::Ssd => {
            let boxes = outputs.get(1).copied().unwrap_or_default();
            pairs(output, boxes, manifest, confidence)
        }
        Layout::Classify => {
            let (width, height) = (input.width as f32, input.height as f32);
            let whole = [width / 2.0, height / 2.0, width, height];
            probabilities(output, manifest)
                .into_iter()
                .enumerate()
                .filter(|&(_, score)| keep(score))
                .map(|(class, score)| (class, score, whole))
                .collect()
        }
    }
}

/// Score columns of one box as probabilities of the manifest's classes.
fn probabilities(row: &[f32], manifest: &Manifest) -> Vec<f32> {
    let mut row: Vec<f32> = match manifest.output.scores() {
        Scores::Probability => row.to_vec(),
        Scores::Sigmoid => row.iter().map(|v| 1.0 / (1.0 + (-v).exp())).collect(),
        Scores::Softmax => {
            let top = row.iter().copied().fold(f32::MIN, f32::max);
            let all: f32 = row.iter().map(|v| (v - top).exp()).sum();
            row.iter().map(|v| (v - top).exp() / all).collect()
        }
    };
    match manifest.output.background() {
        Background::None => {}
        Background::First => {
            row.remove(0);
        }
        Background::Last => {
            row.pop();
        }
    }
    row
}

/// Scores `[N, columns]` and boxes `[N, 4]`.
fn pairs(scores: &[f32], boxes: &[f32], manifest: &Manifest, confidence: f32) -> Vec<Raw> {
    let output = &manifest.output;
    let columns = manifest.columns();
    let (width, height) = if output.normalized() {
        (manifest.input.width as f32, manifest.input.height as f32)
    } else {
        (1.0, 1.0)
    };
    scores
        .chunks_exact(columns)
        .zip(boxes.as_chunks::<4>().0)
        .filter_map(|(row, &[a, b, c, d])| {
            let (class, score) = best(probabilities(row, manifest).into_iter());
            let [x, y, w, h] = match output.box_format() {
                BoxFormat::Cxcywh => [a, b, c, d],
                BoxFormat::Xyxy => [(a + c) / 2.0, (b + d) / 2.0, c - a, d - b],
            };
            (score >= confidence && score > 0.0).then(|| {
                let at = [x * width, y * height, w * width, h * height];
                (class, score, at)
            })
        })
        .collect()
}

/// Best class of each box at `confidence` or above, then suppression per class
/// of boxes overlapping more than `iou`. `outputs` are the model's, scores before
/// boxes for `detr` and `ssd`. `scaled` is the size [`Input::scaled`] gave; the
/// results are fractions of it. `wanted` limits the classes, `None` is all.
pub fn decode(
    outputs: &[&[f32]],
    manifest: &Manifest,
    scaled: (u32, u32),
    confidence: f32,
    iou_limit: f32,
    wanted: Option<&[usize]>,
) -> Vec<Detection> {
    let (sw, sh) = (scaled.0.max(1) as f32, scaled.1.max(1) as f32);
    let mut found = Vec::new();
    for (class, score, at) in candidates(outputs, manifest, confidence) {
        if wanted.is_some_and(|w| !w.contains(&class)) || !at.iter().all(|v| v.is_finite()) {
            continue;
        }
        let [cx, cy, w, h] = at;
        let x0 = ((cx - w / 2.0) / sw).clamp(0.0, 1.0);
        let y0 = ((cy - h / 2.0) / sh).clamp(0.0, 1.0);
        let x1 = ((cx + w / 2.0) / sw).clamp(0.0, 1.0);
        let y1 = ((cy + h / 2.0) / sh).clamp(0.0, 1.0);
        if x1 > x0 && y1 > y0 {
            found.push(Detection {
                class,
                score: score.min(1.0),
                x: x0,
                y: y0,
                w: x1 - x0,
                h: y1 - y0,
            });
        }
    }
    found.sort_by(|a, b| b.score.total_cmp(&a.score));
    found.truncate(CANDIDATES);
    let mut kept: Vec<Detection> = Vec::new();
    for d in found {
        if !kept
            .iter()
            .any(|k| k.class == d.class && iou(k, &d) > iou_limit)
        {
            kept.push(d);
        }
    }
    kept
}
