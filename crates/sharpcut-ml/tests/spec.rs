//! The spec API over tiny synthetic models.

use std::fs;
use std::path::PathBuf;

use sharpcut_ml::testmodel::{self, constant, constants};
use sharpcut_ml::{
    Accel, Background, Detector, Layout, Manifest, MlError, Resize, Scores, describe, inspect, run,
    validate,
};

fn onnx(data: Vec<u8>) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("m.onnx");
    fs::write(&path, data).unwrap();
    (dir, path)
}

fn frame() -> Vec<u8> {
    vec![0; 64 * 48 * 3]
}

fn labels(path: &std::path::Path, spec: &Manifest) -> Vec<(String, f32, f32)> {
    run(path, spec, &frame(), 64, 48)
        .unwrap()
        .into_iter()
        .map(|f| (f.label, f.detection.x, f.detection.w))
        .collect()
}

#[test]
fn a_detr_model_is_drafted_and_run() {
    let mut logits = vec![0.0f32; 100 * 3];
    for row in logits.chunks_mut(3) {
        row[2] = 9.0;
    }
    logits[..3].copy_from_slice(&[0.0, 9.0, 0.0]);
    let mut boxes = vec![0.1f32; 100 * 4];
    boxes[..4].copy_from_slice(&[0.5, 0.5, 0.5, 0.5]);
    let (_dir, path) = onnx(constants(
        &[1, 3, 32, 32],
        &[
            ("logits", &[1, 100, 3], &logits),
            ("pred_boxes", &[1, 100, 4], &boxes),
        ],
        &[("names", "{0: 'cat', 1: 'dog'}")],
    ));
    let draft = inspect(&path).unwrap();
    let spec = draft.manifest;
    assert_eq!(spec.output.layout, Layout::Detr);
    assert_eq!(spec.input.resize, Resize::Stretch);
    assert_eq!(spec.output.scores(), Scores::Softmax);
    assert_eq!(spec.output.background(), Background::Last);
    assert!(!draft.need_classes && !draft.need_size);
    validate(&path, &spec).unwrap();
    assert_eq!(labels(&path, &spec), [("dog".into(), 0.25, 0.5)]);
}

#[test]
fn an_ssd_model_is_drafted_and_run() {
    let n = 2000;
    let mut scores = [1.0f32, 0.0].repeat(n);
    scores[..2].copy_from_slice(&[0.1, 0.9]);
    let mut boxes = vec![0.0f32; n * 4];
    boxes[..4].copy_from_slice(&[0.25, 0.0, 0.75, 1.0]);
    let (_dir, path) = onnx(constants(
        &[1, 3, 32, 32],
        &[
            ("scores", &[1, n as u64, 2], &scores),
            ("boxes", &[1, n as u64, 4], &boxes),
        ],
        &[],
    ));
    let draft = inspect(&path).unwrap();
    let mut spec = draft.manifest;
    assert_eq!(spec.output.layout, Layout::Ssd);
    assert_eq!(spec.output.background(), Background::First);
    assert_eq!(spec.output.scores(), Scores::Probability);
    assert_eq!(spec.classes, ["class 1"]);
    assert!(draft.need_classes);
    spec.classes = vec!["face".into()];
    assert_eq!(labels(&path, &spec), [("face".into(), 0.25, 0.5)]);
}

/// Boxes and scores both four wide: told apart by name.
#[test]
fn four_columns_do_not_confuse_boxes_with_scores() {
    let boxes = [0.0, 0.0, 0.5, 1.0];
    let scores = [0.0, 0.9, 0.0, 0.0];
    let (_dir, path) = onnx(constants(
        &[1, 3, 32, 32],
        &[("boxes", &[1, 1, 4], &boxes), ("conf", &[1, 1, 4], &scores)],
        &[],
    ));
    let mut spec = Manifest::parse(&testmodel::MANIFEST.replace("yolox-decoded", "ssd")).unwrap();
    spec.classes = vec!["a".into(), "b".into(), "c".into()];
    assert_eq!(labels(&path, &spec), [("a".into(), 0.0, 0.5)]);
}

#[test]
fn a_classifier_is_drafted_and_run() {
    let (_dir, path) = onnx(constant(
        &[1, 3, 32, 32],
        &[1, 2],
        &[-4.0, 4.0],
        &[("names", "['clean', 'smoke']")],
    ));
    let spec = inspect(&path).unwrap().manifest;
    assert_eq!(spec.output.layout, Layout::Classify);
    assert_eq!(spec.output.scores(), Scores::Softmax);
    assert_eq!(labels(&path, &spec), [("smoke".into(), 0.0, 1.0)]);
}

#[test]
fn a_spec_is_validated_against_the_model() {
    let (_dir, path) = onnx(testmodel::onnx());
    let mut spec = Manifest::parse(testmodel::MANIFEST).unwrap();
    validate(&path, &spec).unwrap();
    spec.output.layout = Layout::Classify;
    assert!(matches!(validate(&path, &spec), Err(MlError::Shape)));
    spec.output.layout = Layout::Detr;
    assert!(matches!(validate(&path, &spec), Err(MlError::Shape)));
    spec.output.layout = Layout::YoloxDecoded;
    spec.input.width = 64;
    assert!(matches!(validate(&path, &spec), Err(MlError::Model(_))));
    spec.input.width = 0;
    assert!(matches!(validate(&path, &spec), Err(MlError::Manifest(_))));
}

#[test]
fn a_model_is_described() {
    let (_dir, path) = onnx(constant(
        &[1, 3, -1, -1],
        &[1, 2],
        &[0.0, 0.0],
        &[("author", "someone")],
    ));
    let info = describe(&path).unwrap();
    assert_eq!(info.inputs[0].name, "images");
    assert_eq!(info.inputs[0].dims, [1, 3, -1, -1]);
    assert_eq!(info.outputs[0].dims, [1, 2]);
    assert_eq!(info.outputs[0].kind, "float32");
    assert_eq!(info.metadata, [("author".into(), "someone".into())]);
}

/// The test model's brightness is the whole input's mean: black padding halves it.
#[test]
fn frames_of_any_size_are_prepared_as_the_spec_says() {
    let (_dir, path) = onnx(testmodel::onnx());
    let mut spec = Manifest::parse(testmodel::MANIFEST).unwrap();
    let white = vec![255; 128 * 64 * 3];
    let score = |spec: &Manifest| {
        let mut d = Detector::open(&path, spec.clone(), Accel::Cpu).unwrap();
        d.detect_frame(&white, 128, 64, 0.1).unwrap()[0].score
    };
    assert!((score(&spec) - 0.5).abs() < 0.01);
    spec.input.resize = Resize::Stretch;
    assert!(score(&spec) > 0.99);
}
