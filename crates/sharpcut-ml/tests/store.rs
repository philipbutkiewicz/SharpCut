use std::fs;
use std::path::PathBuf;

use sharpcut_ml::{Accel, Detector, MlError, ModelStore, Provider, testmodel};

struct Fixture {
    dir: tempfile::TempDir,
    store: ModelStore,
    source: PathBuf,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    testmodel::write(&source).unwrap();
    let store = ModelStore::new(dir.path().join("models"));
    Fixture { dir, store, source }
}

#[test]
fn the_test_model_detects_brightness() {
    let f = fixture();
    for accel in [Accel::Cpu, Accel::Auto] {
        let mut d = Detector::load(&f.source, accel).unwrap();
        let white = d.detect(&vec![255; 32 * 32 * 3], 32, 32, 0.5).unwrap();
        assert_eq!(white.len(), 1, "{:?}", d.provider());
        assert!(white[0].score > 0.99);
        let black = d.detect(&vec![0; 32 * 32 * 3], 32, 32, 0.5).unwrap();
        assert!(black.is_empty());
        if accel == Accel::Cpu {
            assert_eq!(d.provider(), Provider::Cpu);
        }
    }
}

#[test]
fn import_from_any_of_the_three_paths() {
    for pick in ["", "manifest.toml", "model.onnx"] {
        let f = fixture();
        let id = f.store.import(&f.source.join(pick)).unwrap();
        assert_eq!(id, "brightness-1");
        let list = f.store.list();
        assert_eq!(list.len(), 1);
        let m = list[0].manifest.as_ref().unwrap();
        assert_eq!(m.sha256.as_ref().map(String::len), Some(64));
        assert!(list[0].bytes > 0);
        f.store.verify(&id).unwrap();
    }
}

#[test]
fn importing_twice_is_refused() {
    let f = fixture();
    f.store.import(&f.source).unwrap();
    assert!(matches!(f.store.import(&f.source), Err(MlError::Exists)));
}

#[test]
fn a_failed_import_leaves_nothing() {
    let f = fixture();
    fs::write(f.source.join("model.onnx"), b"not a model").unwrap();
    assert!(f.store.import(&f.source).is_err());
    let left = fs::read_dir(f.dir.path().join("models")).map_or(0, Iterator::count);
    assert_eq!(left, 0);
}

#[test]
fn verify_notices_a_changed_file() {
    let f = fixture();
    let id = f.store.import(&f.source).unwrap();
    let file = f.store.path(&id).unwrap().join("model.onnx");
    let mut data = fs::read(&file).unwrap();
    data.push(0);
    fs::write(&file, data).unwrap();
    assert!(matches!(f.store.verify(&id), Err(MlError::Digest)));
}

#[test]
fn classes_must_match_the_output() {
    let f = fixture();
    let text = testmodel::MANIFEST.replace("\"other\"", "\"other\", \"third\"");
    fs::write(f.source.join("manifest.toml"), text).unwrap();
    assert!(matches!(f.store.import(&f.source), Err(MlError::Shape)));
}

#[test]
fn remove_takes_only_models_of_the_store() {
    let f = fixture();
    let id = f.store.import(&f.source).unwrap();
    for bad in ["..", "../source", "", "/", "a/b"] {
        assert!(f.store.remove(bad).is_err(), "{bad:?} removed");
    }
    f.store.remove(&id).unwrap();
    assert!(f.store.list().is_empty());
    assert!(f.source.join("model.onnx").exists());
}

#[test]
fn a_broken_folder_is_listed_so_it_can_be_removed() {
    let f = fixture();
    fs::create_dir_all(f.dir.path().join("models/broken")).unwrap();
    let list = f.store.list();
    assert_eq!(list[0].id, "broken");
    assert!(list[0].manifest.is_err());
    f.store.remove("broken").unwrap();
}

#[test]
fn unticked_classes_are_remembered_with_the_model() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("src");
    sharpcut_ml::testmodel::write(&source).unwrap();
    let store = sharpcut_ml::ModelStore::new(dir.path().join("models"));
    let id = store.import(&source).unwrap();
    assert!(store.excluded(&id).is_empty());
    store.set_excluded(&id, &["other".into()]).unwrap();
    assert_eq!(store.excluded(&id), ["other"]);
    store.set_excluded(&id, &[]).unwrap();
    assert!(store.excluded(&id).is_empty());
    assert!(store.set_excluded("nothing", &[]).is_err());
}
