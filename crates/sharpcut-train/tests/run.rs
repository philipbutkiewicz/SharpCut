use sharpcut_train::run::{Config, Event, ModelSize, manifest, parse};

fn config() -> Config {
    Config {
        name: "Cats \"and\" dogs".into(),
        version: "1".into(),
        licence: "Apache-2.0".into(),
        size: ModelSize::Nano,
        epochs: 3,
        batch: 2,
        pretrained: false,
    }
}

#[test]
fn progress_lines() {
    assert_eq!(parse("loading..."), None);
    assert_eq!(parse("@sc not json"), None);
    assert_eq!(
        parse(r#"@sc {"event":"device","name":"mps"}"#),
        Some(Event::Device("mps".into()))
    );
    assert_eq!(
        parse(r#"@sc {"event":"progress","epoch":2,"epochs":10,"iter":1,"iters":4,"loss":3.5}"#),
        Some(Event::Progress {
            epoch: 2,
            epochs: 10,
            iter: 1,
            iters: 4,
            loss: 3.5
        })
    );
    assert_eq!(
        parse(r#"@sc {"event":"ap50","value":0.75,"heldout":false}"#),
        Some(Event::Ap50 {
            value: 0.75,
            heldout: false
        })
    );
    assert_eq!(parse(r#"@sc {"event":"export"}"#), Some(Event::Exporting));
    assert_eq!(
        parse(r#"@sc {"event":"error","message":"boom"}"#),
        Some(Event::Error("boom".into()))
    );
}

#[test]
fn manifest_follows_the_model_format() {
    let classes = vec!["cat".to_owned(), "dög".to_owned()];
    let v: toml::Table = toml::from_str(&manifest(&config(), &classes)).unwrap();
    assert_eq!(v["format"].as_integer(), Some(1));
    assert_eq!(v["name"].as_str(), Some("Cats \"and\" dogs"));
    assert_eq!(v["version"].as_str(), Some("1"));
    assert_eq!(v["licence"].as_str(), Some("Apache-2.0"));
    assert_eq!(v["task"].as_str(), Some("detect"));
    assert_eq!(v["classes"].as_array().unwrap().len(), 2);
    assert_eq!(v["classes"][1].as_str(), Some("dög"));
    let input = v["input"].as_table().unwrap();
    assert_eq!(input["width"].as_integer(), Some(416));
    assert_eq!(input["height"].as_integer(), Some(416));
    assert_eq!(input["channels"].as_str(), Some("bgr"));
    assert_eq!(input["pad"].as_integer(), Some(114));
    assert_eq!(input["scale"].as_float(), Some(1.0));
    assert_eq!(v["output"]["layout"].as_str(), Some("yolox"));
    assert_eq!(v["output"]["strides"].as_array().unwrap().len(), 3);
}

#[test]
fn a_name_or_version_the_model_manager_refuses_is_replaced() {
    let mut c = config();
    c.name = " -- ".into();
    c.version = ".".into();
    c.licence = " ".into();
    let v: toml::Table = toml::from_str(&manifest(&c, &["x".into()])).unwrap();
    assert_eq!(v["name"].as_str(), Some("My model"));
    assert_eq!(v["version"].as_str(), Some("1"));
    assert_eq!(v["licence"].as_str(), Some("Apache-2.0"));
}

#[test]
fn sizes() {
    assert_eq!(ModelSize::Nano.input(), 416);
    assert_eq!(ModelSize::Tiny.input(), 416);
    assert_eq!(ModelSize::Small.input(), 640);
}

#[cfg(unix)]
mod sidecar {
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::AtomicBool;

    use sharpcut_train::dataset::{BBox, Dataset};
    use sharpcut_train::run::{Event, TrainError, train};
    use sharpcut_train::setup::Env;

    use super::config;

    /// A shell script stands in for Python.
    fn env(root: &Path, script: &str) -> Env {
        let env = Env::new(root.join("env"));
        let python = env.python();
        std::fs::create_dir_all(python.parent().unwrap()).unwrap();
        std::fs::write(
            &python,
            format!("#!/bin/sh\nfor a; do last=\"$a\"; done\n{script}"),
        )
        .unwrap();
        std::fs::set_permissions(&python, std::fs::Permissions::from_mode(0o755)).unwrap();
        env
    }

    fn dataset(root: &Path) -> PathBuf {
        let dir = root.join("data");
        let mut d = Dataset::open(&dir).unwrap();
        d.add_class("cat").unwrap();
        let i = d.add_frame(&[0; 40 * 30 * 4], 40, 30).unwrap();
        d.add_box(
            i,
            BBox {
                class: 0,
                x: 0.0,
                y: 0.0,
                w: 9.0,
                h: 9.0,
            },
        )
        .unwrap();
        dir
    }

    #[test]
    fn a_run_leaves_a_model_folder() {
        let root = tempfile::tempdir().unwrap();
        let env = env(
            root.path(),
            r#"out="$(dirname "$last")/out"; mkdir -p "$out"; echo model > "$out/model.onnx"
echo noise; echo '@sc {"event":"device","name":"cpu"}'; echo '@sc {"event":"done"}'"#,
        );
        let data = dataset(root.path());
        let run = root.path().join("run");
        let mut events = Vec::new();
        let model = train(
            &env,
            &data,
            &run,
            &config(),
            &AtomicBool::new(false),
            &AtomicBool::new(false),
            &mut |e| events.push(e),
        )
        .unwrap();
        assert_eq!(model, run.join("model"));
        assert!(model.join("model.onnx").is_file());
        assert!(model.join("manifest.toml").is_file());
        assert_eq!(events[0], Event::Device("cpu".into()));
        assert!(
            std::fs::read_to_string(run.join("log.txt"))
                .unwrap()
                .contains("noise")
        );
        let sent: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(run.join("config.json")).unwrap())
                .unwrap();
        assert_eq!(sent["input"], 416);
        assert_eq!(sent["depth"], 0.33);
        assert_eq!(sent["depthwise"], true);
        assert!(sent["weights"].is_null());
    }

    #[test]
    fn the_scripts_own_message_is_kept() {
        let root = tempfile::tempdir().unwrap();
        let env = env(
            root.path(),
            r#"echo '@sc {"event":"error","message":"no labels"}'; exit 1"#,
        );
        let data = dataset(root.path());
        let run = root.path().join("run");
        let r = train(
            &env,
            &data,
            &run,
            &config(),
            &AtomicBool::new(false),
            &AtomicBool::new(false),
            &mut |_| {},
        );
        assert!(matches!(r, Err(TrainError::Failed(m)) if m == "no labels"));
        assert!(!run.join("model").exists());
    }

    #[test]
    fn a_crash_reports_the_last_line() {
        let root = tempfile::tempdir().unwrap();
        let env = env(root.path(), "echo 'MemoryError: out of memory' >&2; exit 1");
        let data = dataset(root.path());
        let r = train(
            &env,
            &data,
            &root.path().join("run"),
            &config(),
            &AtomicBool::new(false),
            &AtomicBool::new(false),
            &mut |_| {},
        );
        assert!(matches!(r, Err(TrainError::Failed(m)) if m == "MemoryError: out of memory"));
    }

    #[test]
    fn an_unlabelled_dataset_does_not_start() {
        let root = tempfile::tempdir().unwrap();
        let env = env(root.path(), "exit 0");
        let r = train(
            &env,
            &root.path().join("empty"),
            &root.path().join("run"),
            &config(),
            &AtomicBool::new(false),
            &AtomicBool::new(false),
            &mut |_| {},
        );
        assert!(matches!(r, Err(TrainError::NotReady(_))));
    }
}
