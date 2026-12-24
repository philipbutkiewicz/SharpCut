//! Downloads about 250 MB (370 MB with the weights; 120 MB more on Linux) into `SHARPCUT_TRAIN_E2E`,
//! then trains on drawn pictures. `SHARPCUT_TRAIN_E2E_WEIGHTS=1` starts from COCO.

use std::sync::atomic::AtomicBool;

use sharpcut_train::dataset::{BBox, Dataset};
use sharpcut_train::run::{Config, Event, ModelSize, train};
use sharpcut_train::setup::{Env, Platform, Torch};

const W: u32 = 320;
const H: u32 = 240;

/// A red square or a blue bar on grey noise.
fn picture(n: u32) -> (Vec<u8>, BBox) {
    let class = (n % 2) as usize;
    let (bw, bh) = if class == 0 { (60, 60) } else { (110, 34) };
    let (x, y) = (20 + (n * 53) % (W - bw - 40), 15 + (n * 37) % (H - bh - 30));
    let mut data = Vec::new();
    for py in 0..H {
        for px in 0..W {
            let inside = px >= x && px < x + bw && py >= y && py < y + bh;
            let noise = 90 + ((px * 7 + py * 13 + n * 29) % 50) as u8;
            data.extend_from_slice(&match (inside, class) {
                (true, 0) => [220, 30, 30, 255],
                (true, _) => [30, 60, 230, 255],
                _ => [noise, noise, noise, 255],
            });
        }
    }
    let b = BBox {
        class,
        x: x as f32,
        y: y as f32,
        w: bw as f32,
        h: bh as f32,
    };
    (data, b)
}

#[test]
#[ignore = "needs the network; set SHARPCUT_TRAIN_E2E to a folder"]
fn set_up_and_train_for_real() {
    let root = std::path::PathBuf::from(
        std::env::var("SHARPCUT_TRAIN_E2E").expect("set SHARPCUT_TRAIN_E2E to a folder"),
    );
    let weights = std::env::var("SHARPCUT_TRAIN_E2E_WEIGHTS").is_ok();
    let env = Env::new(root.join("env"));
    let off = AtomicBool::new(false);
    env.install(
        Platform::current(),
        Torch::pick(Platform::current(), false),
        weights,
        &off,
        &mut |step, bytes| {
            if bytes == 0 {
                println!("step {step:?}");
            }
        },
        &mut |line| println!("  {line}"),
    )
    .unwrap();
    assert!(env.ready());

    let data = root.join("dataset");
    let mut d = Dataset::open(&data).unwrap();
    if d.frames().is_empty() {
        d.add_class("square").unwrap();
        d.add_class("bar").unwrap();
        for n in 0..24 {
            let (pixels, b) = picture(n);
            let i = d.add_frame(&pixels, W, H).unwrap();
            d.add_box(i, b).unwrap();
        }
    }
    let number = |name: &str, or: u32| {
        std::env::var(name)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(or)
    };
    let config = Config {
        name: "Shapes".into(),
        version: "1".into(),
        licence: "Apache-2.0".into(),
        size: ModelSize::Nano,
        epochs: number("SHARPCUT_TRAIN_E2E_EPOCHS", 20),
        batch: 8,
        pretrained: weights,
    };
    let run = root.join(format!("run-{}", std::process::id()));
    let start = std::time::Instant::now();
    let mut ap = None;
    let model = train(&env, &data, &run, &config, &off, &off, &mut |e| match e {
        Event::Progress {
            epoch,
            iter: 1,
            loss,
            ..
        } => println!("epoch {epoch} loss {loss}"),
        Event::Progress { .. } => {}
        other => {
            if let Event::Ap50 { value, .. } = other {
                ap = Some(value);
            }
            println!("{other:?}");
        }
    })
    .unwrap();
    println!(
        "model {} in {:?}, AP50 {ap:?}",
        model.display(),
        start.elapsed()
    );
    assert!(model.join("model.onnx").metadata().unwrap().len() > 1_000_000);
    assert!(model.join("manifest.toml").is_file());
}
