//! Starts the training script, follows it and packs the model folder.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;

use serde::{Deserialize, Serialize};

use crate::dataset::{Dataset, DatasetError, NotReady};
use crate::process::{self, ProcessError};
use crate::setup::{Env, WEIGHTS};

const SCRIPT: &str = include_str!("../python/train.py");
const PREFIX: &str = "@sc ";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelSize {
    Nano,
    Tiny,
    Small,
}

impl ModelSize {
    pub fn input(self) -> u32 {
        match self {
            ModelSize::Nano | ModelSize::Tiny => 416,
            ModelSize::Small => 640,
        }
    }

    /// Depth, width, depthwise, weights file.
    fn shape(self) -> (f64, f64, bool, &'static str) {
        match self {
            ModelSize::Nano => (0.33, 0.25, true, WEIGHTS[0].0),
            ModelSize::Tiny => (0.33, 0.375, false, WEIGHTS[1].0),
            ModelSize::Small => (0.33, 0.50, false, WEIGHTS[2].0),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub name: String,
    pub version: String,
    pub licence: String,
    pub size: ModelSize,
    pub epochs: u32,
    pub batch: u32,
    /// Start from the COCO weights.
    pub pretrained: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Device(String),
    Progress {
        epoch: u32,
        epochs: u32,
        iter: u32,
        iters: u32,
        loss: f32,
    },
    Exporting,
    Ap50 {
        value: f32,
        heldout: bool,
    },
    Error(String),
}

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "lowercase")]
enum Line {
    Device {
        name: String,
    },
    Progress {
        epoch: u32,
        epochs: u32,
        iter: u32,
        iters: u32,
        loss: f32,
    },
    Export,
    Ap50 {
        value: f32,
        heldout: bool,
    },
    Error {
        message: String,
    },
}

pub fn parse(line: &str) -> Option<Event> {
    Some(
        match serde_json::from_str(line.strip_prefix(PREFIX)?).ok()? {
            Line::Device { name } => Event::Device(name),
            Line::Progress {
                epoch,
                epochs,
                iter,
                iters,
                loss,
            } => Event::Progress {
                epoch,
                epochs,
                iter,
                iters,
                loss,
            },
            Line::Export => Event::Exporting,
            Line::Ap50 { value, heldout } => Event::Ap50 { value, heldout },
            Line::Error { message } => Event::Error(message),
        },
    )
}

/// `manifest.toml` as described in docs/MODELS.md.
pub fn manifest(config: &Config, classes: &[String]) -> String {
    #[derive(Serialize)]
    struct Manifest<'a> {
        format: u32,
        name: &'a str,
        version: &'a str,
        licence: &'a str,
        task: &'a str,
        classes: &'a [String],
        source: &'a str,
        input: Input<'a>,
        output: Output<'a>,
    }
    #[derive(Serialize)]
    struct Input<'a> {
        width: u32,
        height: u32,
        channels: &'a str,
        scale: f32,
        mean: [f32; 3],
        std: [f32; 3],
        pad: u8,
    }
    #[derive(Serialize)]
    struct Output<'a> {
        layout: &'a str,
        strides: [u32; 3],
    }
    let side = config.size.input();
    // The model manager needs a letter or digit in both, and a licence.
    let id = |text: &str| text.chars().any(char::is_alphanumeric);
    let name = if id(&config.name) {
        &config.name
    } else {
        "My model"
    };
    let version = if id(&config.version) {
        &config.version
    } else {
        "1"
    };
    let licence = match config.licence.trim() {
        "" => "Apache-2.0",
        licence => licence,
    };
    toml::to_string(&Manifest {
        format: 1,
        name,
        version,
        licence,
        task: "detect",
        classes,
        source: "https://github.com/Megvii-BaseDetection/YOLOX",
        input: Input {
            width: side,
            height: side,
            channels: "bgr",
            scale: 1.0,
            mean: [0.0; 3],
            std: [1.0; 3],
            pad: 114,
        },
        output: Output {
            layout: "yolox",
            strides: [8, 16, 32],
        },
    })
    // Only strings, numbers and arrays: nothing TOML cannot hold.
    .unwrap_or_default()
}

#[derive(Debug)]
pub enum TrainError {
    Cancelled,
    NotReady(NotReady),
    Dataset(DatasetError),
    /// The script's message, or the last line it printed.
    Failed(String),
    Io(io::Error),
}

impl From<io::Error> for TrainError {
    fn from(e: io::Error) -> TrainError {
        TrainError::Io(e)
    }
}

/// Blocks until the run ends. `run_dir` must not exist yet. Returns the folder
/// with `manifest.toml` and `model.onnx`.
pub fn train(
    env: &Env,
    dataset: &Path,
    run_dir: &Path,
    config: &Config,
    cancel: &AtomicBool,
    pause: &AtomicBool,
    on_event: &mut dyn FnMut(Event),
) -> Result<PathBuf, TrainError> {
    let data = Dataset::open(dataset).map_err(TrainError::Dataset)?;
    data.ready().map_err(TrainError::NotReady)?;
    if let Some(parent) = run_dir.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir(run_dir)?;
    let script = run_dir.join("train.py");
    fs::write(&script, SCRIPT)?;
    let (depth, width, depthwise, weights) = config.size.shape();
    let out = run_dir.join("out");
    let json = serde_json::json!({
        "dataset": dataset,
        "out": out,
        "yolox": env.yolox(),
        "input": config.size.input(),
        "depth": depth,
        "width": width,
        "depthwise": depthwise,
        "epochs": config.epochs.max(1),
        "batch": config.batch.max(1),
        "weights": config.pretrained.then(|| env.weights(weights)),
    });
    let config_path = run_dir.join("config.json");
    fs::write(&config_path, json.to_string())?;

    let mut log = io::BufWriter::new(fs::File::create(run_dir.join("log.txt"))?);
    let mut cmd = Command::new(env.python());
    cmd.args(["-I", "-u"]).arg(&script).arg(&config_path);
    let (mut said, mut last) = (None, String::new());
    let ran = process::run_pausable(cmd, cancel, pause, &mut |line| {
        let _ = writeln!(log, "{line}");
        match parse(line) {
            Some(Event::Error(message)) => said = Some(message),
            Some(event) => on_event(event),
            None if !line.trim().is_empty() && !line.starts_with(PREFIX) => {
                last = line.trim().to_owned();
            }
            None => {}
        }
    });
    log.flush()?;
    match ran {
        Ok(true) => {}
        Ok(false) => return Err(TrainError::Failed(said.unwrap_or(last))),
        Err(ProcessError::Cancelled) => return Err(TrainError::Cancelled),
        Err(ProcessError::Io(e)) => return Err(TrainError::Io(e)),
    }
    let model = run_dir.join("model");
    fs::create_dir(&model)?;
    fs::rename(out.join("model.onnx"), model.join("model.onnx"))?;
    fs::write(
        model.join("manifest.toml"),
        manifest(config, data.classes()),
    )?;
    Ok(model)
}
