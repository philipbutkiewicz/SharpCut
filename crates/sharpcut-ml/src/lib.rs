//! ONNX object detection: manifest, installed models, inference and downloads.

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod dawn;
mod detect;
mod download;
mod inspect;
mod manifest;
mod models;
mod session;
#[doc(hidden)]
pub mod testmodel;

pub use detect::{DEFAULT_IOU, Detection, decode, fit, tensor};
pub use download::{CATALOG, Finds, Pretrained, download};
pub use inspect::{Draft, ModelInfo, TensorInfo, describe, fallback, has_manifest, inspect};
pub use manifest::{
    Background, BoxFormat, Channels, Input, Layout, Manifest, Output, Resize, Scores, Thresholds,
};
pub use models::{ModelEntry, ModelStore};
pub use session::{Accel, Detector, Found, HAS_ACCELERATOR, Provider, run, validate};

pub const MANIFEST_FILE: &str = "manifest.toml";
pub const MODEL_FILE: &str = "model.onnx";

#[derive(Debug)]
pub enum MlError {
    Manifest(String),
    Io(std::io::Error),
    /// The runtime could not load or run the model.
    Model(String),
    /// Tensor shapes do not match the manifest.
    Shape,
    Digest,
    Exists,
    NotFound,
    Network(String),
    Cancelled,
}

impl std::fmt::Display for MlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MlError::Manifest(s) => write!(f, "manifest: {s}"),
            MlError::Io(e) => write!(f, "{e}"),
            MlError::Model(s) => write!(f, "model: {s}"),
            MlError::Shape => f.write_str("tensor shapes do not match the manifest"),
            MlError::Digest => f.write_str("digest mismatch"),
            MlError::Exists => f.write_str("already installed"),
            MlError::NotFound => f.write_str("not found"),
            MlError::Network(s) => write!(f, "download: {s}"),
            MlError::Cancelled => f.write_str("cancelled"),
        }
    }
}

impl std::error::Error for MlError {}

impl From<std::io::Error> for MlError {
    fn from(e: std::io::Error) -> MlError {
        MlError::Io(e)
    }
}
