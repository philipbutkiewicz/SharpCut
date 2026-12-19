//! Real weights and the network: run with `cargo test -p sharpcut-ml -- --ignored`.
//! `SHARPCUT_DOG_RGB` is a 768x576 RGB24 dump of YOLOX's `assets/dog.jpg`.

use sharpcut_ml::{Accel, CATALOG, Detector, Finds, ModelStore, describe, download, fit, inspect};

fn scale(rgb: &[u8], (w, h): (u32, u32), (to_w, to_h): (u32, u32)) -> Vec<u8> {
    let mut out = Vec::new();
    for y in 0..to_h {
        for x in 0..to_w {
            let at = ((y * h / to_h) * w + x * w / to_w) as usize * 3;
            out.extend_from_slice(&rgb[at..at + 3]);
        }
    }
    out
}

#[test]
#[ignore = "downloads weights"]
fn downloaded_yolox_finds_the_dog() {
    let picture =
        std::fs::read(std::env::var_os("SHARPCUT_DOG_RGB").expect("set SHARPCUT_DOG_RGB")).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let store = ModelStore::new(dir.path().into());
    for model in &CATALOG[..6] {
        let id = download(&store, model, &|_| {}, &|| false).unwrap();
        store.verify(&id).unwrap();
        for accel in [Accel::Cpu, Accel::Auto] {
            let mut d = Detector::load(&store.path(&id).unwrap(), accel).unwrap();
            let side = d.manifest().input.width;
            let to = fit(768, 576, side, side);
            let small = scale(&picture, (768, 576), to);
            let start = std::time::Instant::now();
            let found = d.detect(&small, to.0, to.1, 0.4).unwrap();
            let names: Vec<(&str, f32)> = found
                .iter()
                .map(|f| (d.manifest().classes[f.class].as_str(), f.score))
                .collect();
            println!("{id} {:?} {:?} {names:?}", d.provider(), start.elapsed());
            assert!(names.iter().any(|n| n.0 == "dog"), "{names:?}");
            assert!(names.iter().any(|n| n.0 == "bicycle"), "{names:?}");
        }
    }
}

/// The others have no sample picture: they load and run on their real weights.
#[test]
#[ignore = "downloads weights"]
fn downloaded_extras_load_and_run() {
    let dir = tempfile::tempdir().unwrap();
    let store = ModelStore::new(dir.path().into());
    for model in CATALOG.iter().filter(|m| m.finds != Finds::Objects) {
        let id = download(&store, model, &|_| {}, &|| false).unwrap();
        store.verify(&id).unwrap();
        let path = store.path(&id).unwrap();
        let mut d = Detector::load(&path, Accel::Auto).unwrap();
        let grey = vec![127; 640 * 360 * 3];
        let found = d.detect_frame(&grey, 640, 360, 0.5).unwrap();
        assert!(found.is_empty(), "{found:?}");
        let info = describe(&path.join("model.onnx")).unwrap();
        println!(
            "{id} {:?} {:?} {:?}",
            d.provider(),
            info.inputs,
            info.outputs
        );
        let draft = inspect(&path.join("model.onnx")).unwrap().manifest;
        assert_eq!(draft.output.layout, d.manifest().output.layout);
        assert_eq!(draft.classes.len(), d.manifest().classes.len());
    }
}
