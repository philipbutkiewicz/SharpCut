use std::fs;
use std::path::PathBuf;

use sharpcut_ml::testmodel::{self, constant};
use sharpcut_ml::{Accel, Channels, Detector, Layout, MlError, ModelStore, has_manifest, inspect};

struct Fixture {
    dir: tempfile::TempDir,
    store: ModelStore,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let store = ModelStore::new(dir.path().join("models"));
    Fixture { dir, store }
}

impl Fixture {
    fn onnx(&self, name: &str, data: Vec<u8>) -> PathBuf {
        let path = self.dir.path().join(name);
        fs::write(&path, data).unwrap();
        path
    }
}

/// An export with 18 classes and 2100 boxes.
fn yolo_like(input: &[i64], meta: &[(&str, &str)]) -> Vec<u8> {
    let mut values = vec![0.0f32; 22 * 2100];
    for (attr, v) in [(0, 80.0), (1, 80.0), (2, 160.0), (3, 160.0), (4 + 3, 0.9)] {
        values[attr * 2100] = v;
    }
    constant(input, &[1, 22, 2100], &values, meta)
}

#[test]
fn a_yolov8_model_installs_and_detects() {
    let f = fixture();
    let names: Vec<String> = (0..18).map(|i| format!("{i}: 'THING_{i}'")).collect();
    let names = format!("{{{}}}", names.join(", "));
    let path = f.onnx(
        "320n.onnx",
        yolo_like(&[1, 3, 320, 320], &[("names", &names)]),
    );
    assert!(!has_manifest(&path));

    let draft = inspect(&path).unwrap();
    assert!(!draft.need_size && !draft.need_classes);
    let m = &draft.manifest;
    assert_eq!(m.name, "320n");
    assert_eq!(m.output.layout, Layout::Yolov8);
    assert_eq!((m.input.width, m.input.height), (320, 320));
    assert_eq!(m.input.channels, Channels::Rgb);
    assert!((m.input.scale - 1.0 / 255.0).abs() < 1e-6);
    assert_eq!(m.classes.len(), 18);
    assert_eq!(m.classes[3], "THING_3");

    let id = f.store.install(&path, draft.manifest).unwrap();
    f.store.verify(&id).unwrap();
    let mut d = Detector::load(&f.store.path(&id).unwrap(), Accel::Cpu).unwrap();
    let found = d.detect(&vec![0; 320 * 320 * 3], 320, 320, 0.5).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].class, found[0].x, found[0].w), (3, 0.0, 0.5));
}

#[test]
fn what_cannot_be_read_from_the_file_is_asked_for() {
    let f = fixture();
    let path = f.onnx("n.onnx", yolo_like(&[1, 3, -1, -1], &[]));
    let draft = inspect(&path).unwrap();
    assert!(draft.need_size && draft.need_classes);
    assert_eq!(draft.manifest.input.width, 640);
    assert_eq!(draft.manifest.classes.len(), 18);

    let path = f.onnx(
        "m.onnx",
        yolo_like(&[1, 3, -1, -1], &[("imgsz", "[320, 320]")]),
    );
    let draft = inspect(&path).unwrap();
    assert!(!draft.need_size);
    assert_eq!(draft.manifest.input.height, 320);
}

#[test]
fn other_common_shapes_are_recognised() {
    let f = fixture();
    let cases: [(&[u64], Layout, usize); 4] = [
        // 2100 cells at 320.
        (&[1, 2100, 7], Layout::Yolox, 2),
        (&[1, 6300, 7], Layout::YoloxDecoded, 2),
        (&[1, 300, 6], Layout::Boxes, 80),
        (&[1, 6, 2100], Layout::Yolov8, 2),
    ];
    for (dims, layout, classes) in cases {
        let size = dims.iter().product::<u64>() as usize;
        let path = f.onnx(
            "x.onnx",
            constant(&[1, 3, 320, 320], dims, &vec![0.0; size], &[]),
        );
        let m = inspect(&path).unwrap().manifest;
        assert_eq!(
            (m.output.layout, m.classes.len()),
            (layout, classes),
            "{dims:?}"
        );
        fs::remove_file(path).unwrap();
    }
    // Raw YOLOX holds logarithms; large sizes mean the graph already decoded them.
    let mut values = vec![0.0f32; 2100 * 7];
    values[2] = 160.0;
    let path = f.onnx(
        "d.onnx",
        constant(&[1, 3, 320, 320], &[1, 2100, 7], &values, &[]),
    );
    assert_eq!(
        inspect(&path).unwrap().manifest.output.layout,
        Layout::YoloxDecoded
    );
}

#[test]
fn a_model_that_is_no_detector_is_refused() {
    let f = fixture();
    // A mask per pixel.
    let path = f.onnx(
        "c.onnx",
        constant(&[1, 3, 32, 32], &[1, 1, 8, 8], &[0.0; 64], &[]),
    );
    assert!(matches!(inspect(&path), Err(MlError::Shape)));
    let path = f.onnx("junk.onnx", b"junk".to_vec());
    assert!(matches!(inspect(&path), Err(MlError::Model(_))));
}

#[test]
fn installing_the_same_name_again_gets_its_own_folder() {
    let f = fixture();
    let path = f.onnx("n.onnx", yolo_like(&[1, 3, 320, 320], &[]));
    let manifest = inspect(&path).unwrap().manifest;
    let first = f.store.install(&path, manifest.clone()).unwrap();
    let second = f.store.install(&path, manifest).unwrap();
    assert_ne!(first, second);
    assert_eq!(f.store.list().len(), 2);
}

#[test]
fn a_manifest_beside_the_model_is_used_only_for_its_own_file() {
    let f = fixture();
    let folder = f.dir.path().join("src");
    testmodel::write(&folder).unwrap();
    for name in ["", "manifest.toml", "model.onnx"] {
        assert!(has_manifest(&folder.join(name)), "{name:?}");
    }
    fs::copy(folder.join("model.onnx"), folder.join("other.onnx")).unwrap();
    assert!(!has_manifest(&folder.join("other.onnx")));
}

#[test]
fn editing_is_checked_against_the_model() {
    let f = fixture();
    let folder = f.dir.path().join("src");
    testmodel::write(&folder).unwrap();
    let id = f.store.import(&folder).unwrap();
    let entry = f.store.list().remove(0);
    let mut manifest = entry.manifest.unwrap();
    manifest.name = "Lamp".into();
    f.store.update(&id, manifest.clone()).unwrap();
    assert_eq!(f.store.list()[0].manifest.as_ref().unwrap().name, "Lamp");
    f.store.verify(&id).unwrap();

    manifest.classes.push("third".into());
    assert!(matches!(
        f.store.update(&id, manifest.clone()),
        Err(MlError::Shape)
    ));
    manifest.classes.pop();
    manifest.name = " ".into();
    assert!(matches!(
        f.store.update(&id, manifest),
        Err(MlError::Manifest(_))
    ));
    assert_eq!(f.store.list()[0].manifest.as_ref().unwrap().name, "Lamp");
}

#[test]
fn a_file_the_draft_cannot_place_still_gets_one_to_correct() {
    let f = fixture();
    // Two outputs no layout takes.
    let path = f.onnx(
        "odd.onnx",
        testmodel::constants(
            &[1, 3, 32, 32],
            &[
                ("a", &[1, 2, 2, 2], &[0.0; 8]),
                ("b", &[1, 3, 2, 2], &[0.0; 12]),
            ],
            &[],
        ),
    );
    assert!(inspect(&path).is_err());
    let draft = sharpcut_ml::fallback(&path).unwrap();
    assert!(draft.need_classes && !draft.need_size);
    assert_eq!(draft.manifest.input.width, 32);
    assert_eq!(draft.manifest.name, "odd");
    // Not a picture model.
    let path = f.onnx("flat.onnx", constant(&[1, 10], &[1, 2], &[0.0; 2], &[]));
    assert!(sharpcut_ml::fallback(&path).is_err());
    assert!(sharpcut_ml::fallback(&f.onnx("junk.onnx", b"junk".to_vec())).is_err());
}
