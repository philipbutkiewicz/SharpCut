//! Guesses a manifest for a bare `.onnx` file from its shapes and metadata.

use std::path::Path;

use ort::value::{Outlet, TensorElementType, TensorRef, ValueType};

use crate::manifest::{
    Background, Channels, Input, Layout, Manifest, Output, Resize, Scores, Thresholds,
};
use crate::session::{builder, failed};
use crate::{MANIFEST_FILE, MODEL_FILE, MlError};

const STRIDES: [u32; 3] = [8, 16, 32];
const DEFAULT_SIDE: u32 = 640;
/// Most boxes an export with built-in suppression returns.
const MAX_KEPT: i64 = 1000;

pub struct Draft {
    pub manifest: Manifest,
    /// The input size is not in the file.
    pub need_size: bool,
    /// The class names are not in the file.
    pub need_classes: bool,
}

/// Whether `path` comes with a `manifest.toml` of its own.
pub fn has_manifest(path: &Path) -> bool {
    let named = |name: &str| path.file_name().is_some_and(|n| n == name);
    path.is_dir()
        || named(MANIFEST_FILE)
        || (named(MODEL_FILE) && path.with_file_name(MANIFEST_FILE).is_file())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TensorInfo {
    pub name: String,
    /// -1 where the size is dynamic.
    pub dims: Vec<i64>,
    /// `float32`, `int64`, ...; `other` if not a tensor.
    pub kind: String,
}

/// What a model file says about itself.
#[derive(Clone, Debug)]
pub struct ModelInfo {
    pub inputs: Vec<TensorInfo>,
    pub outputs: Vec<TensorInfo>,
    pub metadata: Vec<(String, String)>,
}

fn info(o: &Outlet) -> TensorInfo {
    let (kind, dims) = match o.dtype() {
        ValueType::Tensor { ty, shape, .. } => {
            let kind = match ty {
                TensorElementType::Float32 => "float32".into(),
                other => other.to_string(),
            };
            (kind, shape.to_vec())
        }
        _ => ("other".into(), Vec::new()),
    };
    TensorInfo {
        name: o.name().into(),
        dims,
        kind,
    }
}

pub fn describe(model: &Path) -> Result<ModelInfo, MlError> {
    let session = builder()?.commit_from_file(model).map_err(failed)?;
    let meta = session.metadata().map_err(failed)?;
    let mut metadata: Vec<(String, String)> = meta
        .custom_keys()
        .map_err(failed)?
        .into_iter()
        .filter_map(|k| meta.custom(&k).map(|v| (k, v)))
        .collect();
    metadata.sort();
    drop(meta);
    Ok(ModelInfo {
        inputs: session.inputs().iter().map(info).collect(),
        outputs: session.outputs().iter().map(info).collect(),
        metadata,
    })
}

/// Class names, or numbered ones if the file does not have `count`.
fn classes(named: Vec<String>, count: usize) -> (Vec<String>, bool) {
    if named.len() == count {
        (named, false)
    } else {
        ((1..=count).map(|n| format!("class {n}")).collect(), true)
    }
}

/// The quoted values of `{0: 'a', 1: 'b'}`, as exporters write them.
fn names(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = text.chars();
    while let Some(quote) = chars.by_ref().find(|c| matches!(c, '\'' | '"')) {
        out.push(chars.by_ref().take_while(|&c| c != quote).collect());
    }
    out
}

/// `[height, width]`.
fn size(text: &str) -> Option<(u32, u32)> {
    let mut numbers = text
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|n| n.parse().ok());
    let h = numbers.next()?;
    Some((h, numbers.next().unwrap_or(h)))
}

pub fn inspect(model: &Path) -> Result<Draft, MlError> {
    let mut session = builder()?.commit_from_file(model).map_err(failed)?;
    let meta = session.metadata().map_err(failed)?;
    let named = meta.custom("names").map(|t| names(&t)).unwrap_or_default();
    let trained_at = meta.custom("imgsz").and_then(|t| size(&t));
    drop(meta);

    let [only] = session.inputs() else {
        return Err(MlError::Shape);
    };
    let ValueType::Tensor {
        ty: TensorElementType::Float32,
        shape,
        ..
    } = only.dtype()
    else {
        return Err(MlError::Shape);
    };
    let &[_, channels, h, w] = &shape[..] else {
        return Err(MlError::Shape);
    };
    if channels != 3 && channels > 0 {
        return Err(MlError::Shape);
    }
    let fixed = |d: i64| u32::try_from(d).ok().filter(|&d| d > 0 && d <= 4096);
    let found = fixed(h).zip(fixed(w)).or(trained_at);
    let need_size = found.is_none();
    let (height, width) = found.unwrap_or((DEFAULT_SIDE, DEFAULT_SIDE));
    if width.max(height) > 4096 || width.min(height) == 0 {
        return Err(MlError::Shape);
    }

    // Run once: output dimensions are often dynamic until then.
    let grey = vec![114.0f32; 3 * width as usize * height as usize];
    let input = [1, 3, height as usize, width as usize];
    let value = TensorRef::from_array_view((input, grey.as_slice())).map_err(failed)?;
    let names: Vec<String> = session.outputs().iter().map(|o| o.name().into()).collect();
    let outputs = session.run(ort::inputs![value]).map_err(failed)?;
    let floats: Vec<(&str, Vec<i64>, &[f32])> = names
        .iter()
        .enumerate()
        .filter_map(|(i, name)| {
            let (shape, values) = outputs[i].try_extract_tensor::<f32>().ok()?;
            Some((name.as_str(), shape.to_vec(), values))
        })
        .collect();
    let name = stem(model);
    let draft = |input: Input, output: Output, classes: Vec<String>, need_classes| {
        let manifest = Manifest {
            format: 1,
            name: name.clone(),
            version: "1".into(),
            licence: String::new(),
            task: "detect".into(),
            classes,
            source: None,
            sha256: None,
            input,
            output,
            thresholds: Thresholds::default(),
        };
        manifest.check().map_err(|_| MlError::Shape)?;
        Ok(Draft {
            manifest,
            need_size,
            need_classes,
        })
    };
    // Stretched RGB from 0 to 1, as most models outside the YOLO family take it.
    let plain = Input {
        width,
        height,
        channels: Channels::Rgb,
        scale: 1.0 / 255.0,
        mean: [0.0; 3],
        std: [1.0; 3],
        pad: 114,
        resize: Resize::Stretch,
    };

    if let Some((scores, boxes)) = pair(&floats) {
        let columns = scores.1[2] as usize;
        let n = scores.1[1];
        let detr = scores.0.contains("logits") || boxes.0 == "pred_boxes" || n <= MAX_KEPT;
        let inside = scores.2.iter().all(|v| (0.0..=1.0).contains(v));
        let kind = if detr {
            // 300 queries and more are the sigmoid kind (RT-DETR and the like).
            if named.len() + 1 == columns || (named.len() != columns && n < 300) {
                Scores::Softmax
            } else {
                Scores::Sigmoid
            }
        } else if inside {
            Scores::Probability
        } else {
            Scores::Softmax
        };
        let background = if named.len() == columns || kind == Scores::Sigmoid {
            Background::None
        } else if detr {
            Background::Last
        } else {
            Background::First
        };
        let count = columns - usize::from(background != Background::None);
        let (classes, need) = classes(named, count);
        let output = Output {
            layout: if detr { Layout::Detr } else { Layout::Ssd },
            scores: Some(kind),
            background: Some(background),
            normalized: Some(boxes.2.iter().all(|&v| v <= 2.0)),
            scores_name: Some(scores.0.into()),
            boxes_name: Some(boxes.0.into()),
            ..Output::default()
        };
        return draft(plain, output, classes, need);
    }

    let Some((_, shape, values)) = floats.first() else {
        return Err(MlError::Shape);
    };
    if let &[1, c] | &[1, c, 1, 1] = &shape[..] {
        let sum: f32 = values.iter().sum();
        let kind = if values.iter().all(|v| (0.0..=1.0).contains(v)) && sum > 0.0 {
            Scores::Probability
        } else if c == 1 {
            Scores::Sigmoid
        } else {
            Scores::Softmax
        };
        let (classes, need) = classes(named, c as usize);
        let output = Output {
            layout: Layout::Classify,
            scores: Some(kind),
            ..Output::default()
        };
        return draft(plain, output, classes, need);
    }
    let &[1, a, b] = &shape[..] else {
        return Err(MlError::Shape);
    };

    let cells: i64 = if STRIDES.iter().all(|&s| width % s == 0 && height % s == 0) {
        STRIDES
            .iter()
            .map(|&s| i64::from(width / s) * i64::from(height / s))
            .sum()
    } else {
        0
    };
    // (layout, classes, pixels as YOLOX takes them)
    let (layout, classes_in, yolox) = if b >= 6 && cells > 0 && a == cells {
        // The raw head holds logarithms of sizes, a decoded one pixels.
        let decoded = values
            .chunks_exact(b as usize)
            .any(|r| r[2] > 32.0 || r[3] > 32.0);
        let layout = if decoded {
            Layout::YoloxDecoded
        } else {
            Layout::Yolox
        };
        (layout, b - 5, true)
    } else if b >= 6 && cells > 0 && a == 3 * cells {
        (Layout::YoloxDecoded, b - 5, false)
    } else if b == 6 && a <= MAX_KEPT {
        (Layout::Boxes, 0, false)
    } else if a >= 5 && b > a {
        // Extra columns after the classes are masks or key points.
        if !named.is_empty() && a - 4 != named.len() as i64 {
            return Err(MlError::Shape);
        }
        (Layout::Yolov8, a - 4, false)
    } else if b >= 6 && a > b {
        (Layout::YoloxDecoded, b - 5, false)
    } else {
        return Err(MlError::Shape);
    };

    // The graph does not say how many classes a suppressed output has.
    let count = match layout {
        Layout::Boxes if named.is_empty() => 80,
        Layout::Boxes => named.len(),
        _ => classes_in as usize,
    };
    let (classes, need) = classes(named, count);
    let input = Input {
        width,
        height,
        channels: if yolox { Channels::Bgr } else { Channels::Rgb },
        scale: if yolox { 1.0 } else { 1.0 / 255.0 },
        mean: [0.0; 3],
        std: [1.0; 3],
        pad: 114,
        resize: Resize::Letterbox,
    };
    let output = Output {
        layout,
        ..Output::default()
    };
    draft(input, output, classes, need)
}

/// A draft for a picture model whose outputs `inspect` cannot place: the
/// layout is for the user to choose.
pub fn fallback(model: &Path) -> Result<Draft, MlError> {
    let found = describe(model)?;
    let [input] = &found.inputs[..] else {
        return Err(MlError::Shape);
    };
    let &[_, channels, h, w] = &input.dims[..] else {
        return Err(MlError::Shape);
    };
    if input.kind != "float32" || (channels != 3 && channels > 0) || found.outputs.is_empty() {
        return Err(MlError::Shape);
    }
    let fixed = |d: i64| u32::try_from(d).ok().filter(|&d| d > 0 && d <= 4096);
    let size = fixed(h).zip(fixed(w));
    let (height, width) = size.unwrap_or((DEFAULT_SIDE, DEFAULT_SIDE));
    let layout = if found.outputs.len() > 1 {
        Layout::Detr
    } else if found.outputs[0].dims.len() == 2 {
        Layout::Classify
    } else {
        Layout::Yolov8
    };
    Ok(Draft {
        manifest: Manifest {
            format: 1,
            name: stem(model),
            version: "1".into(),
            licence: String::new(),
            task: "detect".into(),
            classes: vec!["class 1".into()],
            source: None,
            sha256: None,
            input: Input {
                width,
                height,
                channels: Channels::Rgb,
                scale: 1.0 / 255.0,
                mean: [0.0; 3],
                std: [1.0; 3],
                pad: 114,
                resize: Resize::Letterbox,
            },
            output: Output {
                layout,
                ..Output::default()
            },
            thresholds: Thresholds::default(),
        },
        need_size: size.is_none(),
        need_classes: true,
    })
}

fn stem(model: &Path) -> String {
    let stem = model.file_stem().map(|s| s.to_string_lossy().into_owned());
    stem.filter(|s| s.chars().any(char::is_alphanumeric))
        .unwrap_or_else(|| "model".into())
}

type Float<'a> = (&'a str, Vec<i64>, &'a [f32]);

/// The scores and boxes of a two-output detector.
fn pair<'a, 'b>(floats: &'a [Float<'b>]) -> Option<(&'a Float<'b>, &'a Float<'b>)> {
    let three = || floats.iter().filter(|f| f.1.len() == 3 && f.1[0] == 1);
    let boxes = three()
        .find(|f| f.1[2] == 4 && f.0.contains("box"))
        .or_else(|| three().rfind(|f| f.1[2] == 4))?;
    let scores = three().find(|f| f.0 != boxes.0 && f.1[1] == boxes.1[1] && f.1[2] > 0)?;
    Some((scores, boxes))
}
