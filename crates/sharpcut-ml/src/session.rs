//! ONNX Runtime session with the platform's accelerator and a CPU fallback.

use std::path::Path;
use std::sync::OnceLock;

use ort::environment::Environment;
use ort::session::{Session, builder::SessionBuilder};
use ort::value::{TensorElementType, TensorRef, ValueType};

use crate::detect::{Detection, decode, scale, tensor};
use crate::manifest::{Layout, Manifest};
use crate::{MANIFEST_FILE, MODEL_FILE, MlError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Accel {
    Auto,
    Cpu,
}

/// What the session was created with. Operators the accelerator lacks still run on the CPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Cpu,
    CoreMl,
    DirectMl,
    WebGpu,
}

impl Provider {
    pub fn name(self) -> &'static str {
        match self {
            Provider::Cpu => "CPU",
            Provider::CoreMl => "CoreML",
            Provider::DirectMl => "DirectML",
            Provider::WebGpu => "WebGPU",
        }
    }
}

/// Whether [`Accel::Auto`] can mean a GPU in this build.
pub const HAS_ACCELERATOR: bool = cfg!(any(
    target_os = "macos",
    windows,
    all(target_os = "linux", target_arch = "x86_64")
));

pub struct Detector {
    session: Session,
    manifest: Manifest,
    provider: Provider,
    iou: f32,
    wanted: Option<Vec<usize>>,
}

/// A box with the name of its class.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub label: String,
    pub detection: Detection,
}

/// Loads the model with the spec and runs it once on black.
pub fn validate(model: &Path, spec: &Manifest) -> Result<(), MlError> {
    Detector::open(model, spec.clone(), Accel::Cpu).map(|_| ())
}

/// One frame of packed RGB of any size, at the spec's thresholds.
pub fn run(
    model: &Path,
    spec: &Manifest,
    rgb: &[u8],
    width: u32,
    height: u32,
) -> Result<Vec<Found>, MlError> {
    let mut detector = Detector::open(model, spec.clone(), Accel::Cpu)?;
    let found = detector.detect_frame(rgb, width, height, spec.thresholds.confidence)?;
    Ok(found
        .into_iter()
        .map(|detection| Found {
            label: spec.classes[detection.class].clone(),
            detection,
        })
        .collect())
}

pub(crate) fn failed(e: impl std::fmt::Display) -> MlError {
    MlError::Model(e.to_string())
}

pub(crate) fn builder() -> Result<SessionBuilder, MlError> {
    static ENV: OnceLock<Environment> = OnceLock::new();
    let env = match ENV.get() {
        Some(env) => env,
        None => {
            // ONNX Runtime collects usage events on Windows unless told not to.
            let env = ort::init()
                .with_name("sharpcut")
                .with_telemetry(false)
                .build()
                .map_err(failed)?;
            ENV.get_or_init(|| env)
        }
    };
    Session::builder(env).map_err(failed)
}

#[cfg(target_os = "macos")]
fn accelerate(builder: SessionBuilder) -> Option<(SessionBuilder, Provider)> {
    use ort::ep::{CoreML, coreml::ModelFormat};
    let ep = CoreML::default()
        .with_model_format(ModelFormat::MLProgram)
        .build()
        .error_on_failure();
    Some((
        builder.with_execution_providers([ep]).ok()?,
        Provider::CoreMl,
    ))
}

#[cfg(windows)]
fn accelerate(builder: SessionBuilder) -> Option<(SessionBuilder, Provider)> {
    let ep = ort::ep::DirectML::default().build().error_on_failure();
    // DirectML requires both.
    let builder = builder.with_memory_pattern(false).ok()?;
    let builder = builder.with_parallel_execution(false).ok()?;
    Some((
        builder.with_execution_providers([ep]).ok()?,
        Provider::DirectMl,
    ))
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn accelerate(builder: SessionBuilder) -> Option<(SessionBuilder, Provider)> {
    if !crate::dawn::usable() {
        return None;
    }
    let ep = ort::ep::WebGPU::default().build().error_on_failure();
    Some((
        builder.with_execution_providers([ep]).ok()?,
        Provider::WebGpu,
    ))
}

#[cfg(not(any(
    target_os = "macos",
    windows,
    all(target_os = "linux", target_arch = "x86_64")
)))]
fn accelerate(_: SessionBuilder) -> Option<(SessionBuilder, Provider)> {
    None
}

impl Detector {
    /// `folder` holds `manifest.toml` and `model.onnx`.
    pub fn load(folder: &Path, accel: Accel) -> Result<Detector, MlError> {
        let manifest = Manifest::read(&folder.join(MANIFEST_FILE))?;
        Detector::open(&folder.join(MODEL_FILE), manifest, accel)
    }

    /// A `.onnx` file with a spec that need not be saved.
    pub fn open(model: &Path, manifest: Manifest, accel: Accel) -> Result<Detector, MlError> {
        manifest.check().map_err(|e| MlError::Manifest(e.into()))?;
        let new = |session, provider| Detector {
            session,
            provider,
            iou: manifest.thresholds.iou,
            wanted: None,
            manifest: manifest.clone(),
        };
        if accel == Accel::Auto
            && let Ok(builder) = builder()
            && let Some((mut builder, provider)) = accelerate(builder)
            && let Ok(session) = builder.commit_from_file(model)
        {
            let mut detector = new(session, provider);
            // Some drivers only fail once something runs.
            if detector.probe().is_ok() {
                return Ok(detector);
            }
        }
        let session = builder()?.commit_from_file(model).map_err(failed)?;
        let mut detector = new(session, Provider::Cpu);
        detector.probe()?;
        Ok(detector)
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    pub fn provider(&self) -> Provider {
        self.provider
    }

    /// Only these classes are returned; `None` is all of them.
    pub fn set_classes(&mut self, wanted: Option<&[usize]>) {
        self.wanted = wanted.map(<[usize]>::to_vec);
    }

    /// Overlap above which the weaker of two boxes of a class is dropped.
    pub fn set_iou(&mut self, iou: f32) {
        self.iou = iou;
    }

    fn probe(&mut self) -> Result<(), MlError> {
        let size = (self.manifest.input.width, self.manifest.input.height);
        let black = vec![0; size.0 as usize * size.1 as usize * 3];
        self.detect(&black, size.0, size.1, 1.0).map(|_| ())
    }

    /// [`Detector::detect`] for a picture of any size.
    pub fn detect_frame(
        &mut self,
        rgb: &[u8],
        width: u32,
        height: u32,
        confidence: f32,
    ) -> Result<Vec<Detection>, MlError> {
        if width == 0 || height == 0 || rgb.len() < width as usize * height as usize * 3 {
            return Err(MlError::Shape);
        }
        let to = self.manifest.input.scaled(width, height);
        let small = scale(rgb, (width, height), to);
        self.detect(&small, to.0, to.1, confidence)
    }

    /// `rgb` is the picture already scaled to [`crate::Input::scaled`].
    pub fn detect(
        &mut self,
        rgb: &[u8],
        width: u32,
        height: u32,
        confidence: f32,
    ) -> Result<Vec<Detection>, MlError> {
        if rgb.len() < width as usize * height as usize * 3 {
            return Err(MlError::Shape);
        }
        let input = &self.manifest.input;
        let data = tensor(rgb, width, height, input);
        let shape = [1, 3, input.height as usize, input.width as usize];
        let value = TensorRef::from_array_view((shape, data.as_slice())).map_err(failed)?;
        let picked = self.picked()?;
        let outputs = self.session.run(ort::inputs![value]).map_err(failed)?;
        let mut tensors = Vec::new();
        for &index in &picked {
            let (shape, values) = outputs[index].try_extract_tensor::<f32>().map_err(failed)?;
            tensors.push((shape.to_vec(), values));
        }
        let classes = self.manifest.classes.len() as i64;
        let columns = self.manifest.columns() as i64;
        let shapes: Vec<&[i64]> = tensors.iter().map(|t| t.0.as_slice()).collect();
        let fits = match (self.manifest.output.layout, &shapes[..]) {
            (Layout::Yolox, &[&[1, n, c]]) => n == self.manifest.cells() as i64 && c == 5 + classes,
            (Layout::YoloxDecoded, &[&[1, _, c]]) => c == 5 + classes,
            (Layout::Yolov8, &[&[1, c, _]]) => c == 4 + classes,
            (Layout::Boxes, &[&[1, _, c]]) => c == 6,
            (Layout::Detr | Layout::Ssd, &[&[1, n, c], &[1, m, 4]]) => n == m && c == columns,
            (Layout::Classify, &[&[1, c] | &[1, c, 1, 1]]) => c == columns,
            _ => false,
        };
        if !fits {
            return Err(MlError::Shape);
        }
        let values: Vec<&[f32]> = tensors.iter().map(|t| t.1).collect();
        Ok(decode(
            &values,
            &self.manifest,
            (width, height),
            confidence,
            self.iou,
            self.wanted.as_deref(),
        ))
    }

    /// Indices of the outputs the layout reads, in the order [`decode`] takes them.
    fn picked(&self) -> Result<Vec<usize>, MlError> {
        let output = &self.manifest.output;
        if !matches!(output.layout, Layout::Detr | Layout::Ssd) {
            return Ok(vec![0]);
        }
        let all = self.session.outputs();
        let named = |name: &str| all.iter().position(|o| o.name() == name);
        let four: Vec<usize> = (0..all.len())
            .filter(|&i| {
                matches!(all[i].dtype(), ValueType::Tensor { shape, .. }
                    if shape.len() == 3 && shape.last() == Some(&4))
            })
            .collect();
        let scores_name = output.scores_name.as_deref().and_then(named);
        let boxes = match &output.boxes_name {
            Some(name) => named(name),
            None => four
                .iter()
                .find(|&&i| all[i].name().contains("box"))
                .or_else(|| four.iter().rfind(|&&i| Some(i) != scores_name))
                .copied(),
        }
        .ok_or(MlError::Shape)?;
        let scores = match &output.scores_name {
            Some(_) => scores_name,
            None => (0..all.len()).find(|&i| {
                i != boxes
                    && matches!(all[i].dtype(), ValueType::Tensor { ty, shape, .. }
                        if *ty == TensorElementType::Float32 && shape.len() == 3)
            }),
        }
        .ok_or(MlError::Shape)?;
        Ok(vec![scores, boxes])
    }
}
