//! The model spec, `manifest.toml`, documented in docs/MODELS.md.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::MlError;
use crate::detect::{DEFAULT_IOU, fit};

const MAX_SIDE: u32 = 4096;
const MAX_CLASSES: usize = 4096;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    pub name: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub licence: String,
    pub task: String,
    pub classes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    pub input: Input,
    #[serde(default)]
    pub output: Output,
    #[serde(default)]
    pub thresholds: Thresholds,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Channels {
    #[default]
    Bgr,
    Rgb,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Resize {
    /// Aspect ratio kept, at the top left, the rest padded.
    #[default]
    Letterbox,
    Stretch,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Input {
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub channels: Channels,
    #[serde(default = "one")]
    pub scale: f32,
    #[serde(default)]
    pub mean: [f32; 3],
    #[serde(default = "ones")]
    pub std: [f32; 3],
    #[serde(default = "grey")]
    pub pad: u8,
    #[serde(default)]
    pub resize: Resize,
}

impl Input {
    /// The size a picture is scaled to before it goes into the input.
    pub fn scaled(&self, width: u32, height: u32) -> (u32, u32) {
        match self.resize {
            Resize::Letterbox => fit(width, height, self.width, self.height),
            Resize::Stretch => (self.width, self.height),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Layout {
    #[default]
    #[serde(rename = "yolox")]
    Yolox,
    #[serde(rename = "yolox-decoded")]
    YoloxDecoded,
    #[serde(rename = "yolov8")]
    Yolov8,
    /// Suppression already done in the graph.
    #[serde(rename = "xyxy-score-class")]
    Boxes,
    /// Class scores and boxes per query.
    #[serde(rename = "detr")]
    Detr,
    /// Class scores and boxes per anchor, anchors already applied.
    #[serde(rename = "ssd")]
    Ssd,
    /// One score per class for the whole frame.
    #[serde(rename = "classify")]
    Classify,
}

/// What turns the model's numbers into probabilities.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scores {
    Probability,
    Sigmoid,
    Softmax,
}

/// The score column that stands for no class.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Background {
    None,
    First,
    Last,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BoxFormat {
    Cxcywh,
    Xyxy,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Output {
    pub layout: Layout,
    pub strides: Vec<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scores: Option<Scores>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background: Option<Background>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub boxes: Option<BoxFormat>,
    /// Box values are fractions of the input, not pixels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub normalized: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scores_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub boxes_name: Option<String>,
}

impl Output {
    pub fn scores(&self) -> Scores {
        self.scores.unwrap_or(match self.layout {
            Layout::Detr | Layout::Classify => Scores::Softmax,
            _ => Scores::Probability,
        })
    }

    pub fn background(&self) -> Background {
        self.background.unwrap_or(match self.layout {
            Layout::Detr if self.scores() == Scores::Softmax => Background::Last,
            Layout::Ssd => Background::First,
            _ => Background::None,
        })
    }

    pub fn box_format(&self) -> BoxFormat {
        self.boxes.unwrap_or(match self.layout {
            Layout::Ssd => BoxFormat::Xyxy,
            _ => BoxFormat::Cxcywh,
        })
    }

    pub fn normalized(&self) -> bool {
        self.normalized.unwrap_or(true)
    }
}

impl Default for Output {
    fn default() -> Output {
        Output {
            layout: Layout::Yolox,
            strides: vec![8, 16, 32],
            scores: None,
            background: None,
            boxes: None,
            normalized: None,
            scores_name: None,
            boxes_name: None,
        }
    }
}

/// Defaults for detection.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Thresholds {
    pub confidence: f32,
    /// Overlap above which the weaker of two boxes of a class is dropped.
    pub iou: f32,
}

impl Default for Thresholds {
    fn default() -> Thresholds {
        Thresholds {
            confidence: 0.4,
            iou: DEFAULT_IOU,
        }
    }
}

fn one() -> f32 {
    1.0
}

fn ones() -> [f32; 3] {
    [1.0; 3]
}

fn grey() -> u8 {
    114
}

fn slug(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_end_matches('-').chars().take(60).collect()
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Manifest, MlError> {
        let m: Manifest = toml::from_str(text).map_err(|e| MlError::Manifest(e.to_string()))?;
        m.check().map_err(|e| MlError::Manifest(e.into()))?;
        Ok(m)
    }

    pub fn read(path: &Path) -> Result<Manifest, MlError> {
        Manifest::parse(&std::fs::read_to_string(path)?)
    }

    pub fn to_toml(&self) -> Result<String, MlError> {
        toml::to_string(self).map_err(|e| MlError::Manifest(e.to_string()))
    }

    pub fn save(&self, path: &Path) -> Result<(), MlError> {
        self.check().map_err(|e| MlError::Manifest(e.into()))?;
        std::fs::write(path, self.to_toml()?)?;
        Ok(())
    }

    /// Folder name in the store.
    pub fn id(&self) -> String {
        slug(&format!("{} {}", self.name, self.version))
    }

    /// Score columns of the `detr`, `ssd` and `classify` layouts.
    pub(crate) fn columns(&self) -> usize {
        self.classes.len() + usize::from(self.output.background() != Background::None)
    }

    /// Rows of the output tensor.
    pub(crate) fn cells(&self) -> usize {
        self.output
            .strides
            .iter()
            .map(|&s| (self.input.width / s) as usize * (self.input.height / s) as usize)
            .sum()
    }

    pub(crate) fn check(&self) -> Result<(), &'static str> {
        let i = &self.input;
        if self.format != 1 {
            return Err("unsupported format");
        }
        if self.task != "detect" {
            return Err("unsupported task");
        }
        if slug(&self.name).is_empty() || slug(&self.version).is_empty() {
            return Err("name and version need a letter or digit");
        }
        if self.classes.is_empty() || self.classes.len() > MAX_CLASSES {
            return Err("classes");
        }
        let strides = &self.output.strides;
        if strides.is_empty() || strides.len() > 8 || strides.contains(&0) {
            return Err("strides");
        }
        let grid = self.output.layout == Layout::Yolox;
        for side in [i.width, i.height] {
            if side == 0 || side > MAX_SIDE {
                return Err("input size");
            }
            if grid && strides.iter().any(|&s| side % s != 0) {
                return Err("input size must be a multiple of every stride");
            }
        }
        let numbers = i.mean.iter().chain(&i.std).chain([&i.scale]);
        if numbers.into_iter().any(|v| !v.is_finite()) || i.std.contains(&0.0) {
            return Err("scale, mean or std");
        }
        let t = &self.thresholds;
        if ![t.confidence, t.iou]
            .iter()
            .all(|v| (0.0..=1.0).contains(v))
        {
            return Err("thresholds");
        }
        if let Some(d) = &self.sha256
            && (d.len() != 64 || !d.chars().all(|c| c.is_ascii_hexdigit()))
        {
            return Err("sha256");
        }
        Ok(())
    }
}
