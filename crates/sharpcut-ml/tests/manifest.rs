use sharpcut_ml::testmodel::MANIFEST;
use sharpcut_ml::{Channels, Layout, Manifest, MlError};

fn with(from: &str, to: &str) -> Result<Manifest, MlError> {
    Manifest::parse(&MANIFEST.replace(from, to))
}

#[test]
fn parses_with_defaults() {
    let m = Manifest::parse(MANIFEST).unwrap();
    assert_eq!(m.id(), "brightness-1");
    assert_eq!(m.licence, "CC0-1.0");
    assert_eq!(m.input.channels, Channels::Bgr);
    assert_eq!((m.input.scale, m.input.std), (1.0, [1.0; 3]));
    assert_eq!(m.output.layout, Layout::YoloxDecoded);
}

#[test]
fn rejects_what_it_cannot_run() {
    for (from, to) in [
        ("format = 1", "format = 2"),
        ("\"detect\"", "\"segment\""),
        ("[\"bright\", \"other\"]", "[]"),
        ("width = 32", "width = 100000"),
        ("strides = [16]", "strides = []"),
        ("strides = [16]", "strides = [0]"),
        ("pad = 0", "std = [0.0, 1.0, 1.0]"),
        ("name = \"Brightness\"", "name = \"//\""),
        ("version = \"1\"", "version = \"1\"\nsha256 = \"abc\""),
    ] {
        assert!(
            matches!(with(from, to), Err(MlError::Manifest(_))),
            "{to:?} accepted"
        );
    }
}

#[test]
fn ids_cannot_leave_the_store() {
    let m = with("name = \"Brightness\"", "name = \"../My Model (v2)!\"").unwrap();
    assert_eq!(m.id(), "my-model-v2-1");
}

#[test]
fn a_licence_is_optional() {
    assert_eq!(with("licence = \"CC0-1.0\"\n", "").unwrap().licence, "");
}

#[test]
fn other_layouts_need_no_grid() {
    for layout in ["yolov8", "xyxy-score-class", "yolox-decoded"] {
        let text = MANIFEST
            .replace("yolox-decoded", layout)
            .replace("width = 32", "width = 33");
        Manifest::parse(&text).unwrap();
    }
    assert!(
        Manifest::parse(
            &MANIFEST
                .replace("yolox-decoded", "yolox")
                .replace("width = 32", "width = 33")
        )
        .is_err()
    );
}

#[test]
fn thresholds_and_output_keys_are_read_and_saved() {
    let text = MANIFEST.replace(
        "strides = [16]",
        "strides = [16]\n\n[thresholds]\nconfidence = 0.7\niou = 0.3",
    );
    let m = Manifest::parse(&text).unwrap();
    assert_eq!((m.thresholds.confidence, m.thresholds.iou), (0.7, 0.3));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("m.toml");
    m.save(&path).unwrap();
    assert_eq!(Manifest::read(&path).unwrap().thresholds.iou, 0.3);

    let plain = Manifest::parse(MANIFEST).unwrap();
    assert_eq!(
        (plain.thresholds.confidence, plain.thresholds.iou),
        (0.4, 0.45)
    );
    for bad in ["confidence = 2.0", "iou = -1.0", "iou = nan"] {
        assert!(Manifest::parse(&format!("{MANIFEST}\n[thresholds]\n{bad}\n")).is_err());
    }
}
