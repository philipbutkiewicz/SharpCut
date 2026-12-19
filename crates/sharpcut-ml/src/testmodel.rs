//! A tiny detector for tests: 32x32 input, stride 16, classes "bright" and "other".
//! One box covers the top left quarter; its objectness is the mean pixel over 255.

use std::path::Path;

fn varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let byte = (v & 0x7f) as u8;
        v >>= 7;
        out.push(byte | if v > 0 { 0x80 } else { 0 });
        if v == 0 {
            return;
        }
    }
}

fn int(field: u64, v: u64) -> Vec<u8> {
    let mut out = Vec::new();
    varint(&mut out, field << 3);
    varint(&mut out, v);
    out
}

fn bytes(field: u64, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    varint(&mut out, field << 3 | 2);
    varint(&mut out, data.len() as u64);
    out.extend_from_slice(data);
    out
}

fn tensor(name: &str, dims: &[u64], values: &[f32]) -> Vec<u8> {
    let mut out: Vec<u8> = dims.iter().flat_map(|&d| int(1, d)).collect();
    out.extend(int(2, 1)); // float
    out.extend(bytes(8, name.as_bytes()));
    let raw: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
    out.extend(bytes(9, &raw));
    out
}

fn value(name: &str, dims: &[u64]) -> Vec<u8> {
    let shape: Vec<u8> = dims.iter().flat_map(|&d| bytes(1, &int(1, d))).collect();
    let mut kind = int(1, 1);
    kind.extend(bytes(2, &shape));
    let mut out = bytes(1, name.as_bytes());
    out.extend(bytes(2, &bytes(1, &kind)));
    out
}

fn node(op: &str, inputs: &[&str], output: &str, attrs: &[Vec<u8>]) -> Vec<u8> {
    let mut out: Vec<u8> = inputs.iter().flat_map(|i| bytes(1, i.as_bytes())).collect();
    out.extend(bytes(2, output.as_bytes()));
    out.extend(bytes(4, op.as_bytes()));
    for a in attrs {
        out.extend(bytes(5, a));
    }
    out
}

pub fn onnx() -> Vec<u8> {
    let mut base = [0.0f32; 28];
    let mut mask = [0.0f32; 28];
    // Row 0: centre (8, 8), size 16x16, objectness from the picture, class "bright".
    base[..7].copy_from_slice(&[8.0, 8.0, 16.0, 16.0, 0.0, 1.0, 0.0]);
    mask[4] = 1.0;
    let mut keepdims = bytes(1, b"keepdims");
    keepdims.extend(int(3, 0));
    keepdims.extend(int(20, 2));
    let mut graph = Vec::new();
    for n in [
        node("ReduceMean", &["images"], "mean", &[keepdims]),
        node("Mul", &["mean", "gain"], "level", &[]),
        node("Mul", &["mask", "level"], "scored", &[]),
        node("Add", &["base", "scored"], "output", &[]),
    ] {
        graph.extend(bytes(1, &n));
    }
    graph.extend(bytes(2, b"test"));
    graph.extend(bytes(5, &tensor("gain", &[], &[1.0 / 255.0])));
    graph.extend(bytes(5, &tensor("mask", &[1, 4, 7], &mask)));
    graph.extend(bytes(5, &tensor("base", &[1, 4, 7], &base)));
    graph.extend(bytes(11, &value("images", &[1, 3, 32, 32])));
    graph.extend(bytes(12, &value("output", &[1, 4, 7])));
    let mut model = int(1, 8);
    model.extend(bytes(7, &graph));
    model.extend(bytes(8, &int(2, 13)));
    model
}

pub const MANIFEST: &str = r#"format = 1
name = "Brightness"
version = "1"
licence = "CC0-1.0"
task = "detect"
classes = ["bright", "other"]

[input]
width = 32
height = 32
pad = 0

[output]
layout = "yolox-decoded"
strides = [16]
"#;

fn shaped(name: &str, dims: &[i64]) -> Vec<u8> {
    let shape: Vec<u8> = dims
        .iter()
        .flat_map(|&d| match u64::try_from(d) {
            Ok(d) => bytes(1, &int(1, d)),
            Err(_) => bytes(1, &bytes(2, b"dynamic")),
        })
        .collect();
    let mut kind = int(1, 1);
    kind.extend(bytes(2, &shape));
    let mut out = bytes(1, name.as_bytes());
    out.extend(bytes(2, &bytes(1, &kind)));
    out
}

/// A model that always answers `values`. A negative input dimension is dynamic;
/// `meta` becomes the model's custom metadata.
pub fn constant(input: &[i64], dims: &[u64], values: &[f32], meta: &[(&str, &str)]) -> Vec<u8> {
    constants(input, &[("output", dims, values)], meta)
}

/// [`constant`] with several outputs, each `(name, dims, values)`.
pub fn constants(
    input: &[i64],
    outputs: &[(&str, &[u64], &[f32])],
    meta: &[(&str, &str)],
) -> Vec<u8> {
    let mut graph = Vec::new();
    for (name, _, _) in outputs {
        let base = format!("{name}_base");
        graph.extend(bytes(1, &node("Identity", &[&base], name, &[])));
    }
    graph.extend(bytes(2, b"test"));
    for (name, dims, values) in outputs {
        graph.extend(bytes(5, &tensor(&format!("{name}_base"), dims, values)));
    }
    graph.extend(bytes(11, &shaped("images", input)));
    for (name, dims, _) in outputs {
        let dims: Vec<i64> = dims.iter().map(|&d| d as i64).collect();
        graph.extend(bytes(12, &shaped(name, &dims)));
    }
    let mut model = int(1, 8);
    model.extend(bytes(7, &graph));
    model.extend(bytes(8, &int(2, 13)));
    for (k, v) in meta {
        let mut entry = bytes(1, k.as_bytes());
        entry.extend(bytes(2, v.as_bytes()));
        model.extend(bytes(14, &entry));
    }
    model
}

/// Writes `manifest.toml` and `model.onnx` into `dir`.
pub fn write(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join("manifest.toml"), MANIFEST)?;
    std::fs::write(dir.join("model.onnx"), onnx())
}
