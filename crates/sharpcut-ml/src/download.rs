//! Optional download of pretrained models from their authors' releases.
//! Licences checked 2026-12-18, see docs/THIRD_PARTY.md.

use std::fs;
use std::io::{Read, Write};
use std::time::Duration;

use ureq::Agent;

use crate::manifest::{Input, Layout, Manifest, Output, Resize, Thresholds};
use crate::models::hex;
use crate::{Channels, MANIFEST_FILE, MODEL_FILE, MlError, ModelStore};

macro_rules! yolox {
    ($file:literal) => {
        concat!(
            "https://github.com/Megvii-BaseDetection/YOLOX/releases/download/0.1.1rc0/",
            $file
        )
    };
}

/// What a model is for, for the UI to say in its own words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Finds {
    Objects,
    /// Exposed and covered body parts, to cut such scenes out.
    Nudity,
    Faces,
}

#[derive(Clone, Copy)]
enum Family {
    /// Input side.
    Yolox(u32),
    NudeNet,
    UltraFace,
}

/// The model inside a downloaded zip archive (a Python wheel).
struct Member {
    name: &'static str,
    bytes: u64,
    sha256: &'static str,
}

pub struct Pretrained {
    pub name: &'static str,
    pub finds: Finds,
    /// Of the download.
    pub bytes: u64,
    url: &'static str,
    sha256: &'static str,
    member: Option<Member>,
    family: Family,
}

impl Pretrained {
    /// The id it gets in the store.
    pub fn id(&self) -> String {
        self.manifest().id()
    }

    fn manifest(&self) -> Manifest {
        let mut input = Input {
            width: 0,
            height: 0,
            channels: Channels::Rgb,
            scale: 1.0 / 255.0,
            mean: [0.0; 3],
            std: [1.0; 3],
            pad: 114,
            resize: Resize::Letterbox,
        };
        let mut output = Output::default();
        let mut thresholds = Thresholds::default();
        let (version, licence, source, classes): (_, _, _, &[&str]) = match self.family {
            Family::Yolox(side) => {
                (input.width, input.height) = (side, side);
                input.channels = Channels::Bgr;
                input.scale = 1.0;
                (
                    "0.1.1",
                    "Apache-2.0",
                    "https://github.com/Megvii-BaseDetection/YOLOX",
                    &COCO,
                )
            }
            // As its nudenet.py prepares and filters.
            Family::NudeNet => {
                (input.width, input.height) = (320, 320);
                input.pad = 0;
                output.layout = Layout::Yolov8;
                thresholds.confidence = 0.25;
                (
                    "3.4.2",
                    "AGPL-3.0",
                    "https://pypi.org/project/nudenet/",
                    &NUDENET,
                )
            }
            // As in the model's README.
            Family::UltraFace => {
                (input.width, input.height) = (640, 480);
                input.scale = 1.0;
                input.mean = [127.0; 3];
                input.std = [128.0; 3];
                input.resize = Resize::Stretch;
                output.layout = Layout::Ssd;
                thresholds = Thresholds {
                    confidence: 0.7,
                    iou: 0.3,
                };
                (
                    "1",
                    "MIT",
                    "https://github.com/Linzaer/Ultra-Light-Fast-Generic-Face-Detector-1MB",
                    &["face"],
                )
            }
        };
        Manifest {
            format: 1,
            name: self.name.into(),
            version: version.into(),
            licence: licence.into(),
            task: "detect".into(),
            classes: classes.iter().map(|&c| c.into()).collect(),
            source: Some(source.into()),
            sha256: Some(
                self.member
                    .as_ref()
                    .map_or(self.sha256, |m| m.sha256)
                    .into(),
            ),
            input,
            output,
            thresholds,
        }
    }
}

const fn yolox(
    name: &'static str,
    url: &'static str,
    side: u32,
    bytes: u64,
    sha256: &'static str,
) -> Pretrained {
    Pretrained {
        name,
        finds: Finds::Objects,
        bytes,
        url,
        sha256,
        member: None,
        family: Family::Yolox(side),
    }
}

pub const CATALOG: &[Pretrained] = &[
    yolox(
        "YOLOX-Nano COCO",
        yolox!("yolox_nano.onnx"),
        416,
        3_659_407,
        "c789161ed43c8269fcd4e67c67eeeb4e80c622da2eb296a20bc6007bd18a0b7d",
    ),
    yolox(
        "YOLOX-Tiny COCO",
        yolox!("yolox_tiny.onnx"),
        416,
        20_219_662,
        "427cc366d34e27ff7a03e2899b5e3671425c262ea2291f88bb942bc1cc70b0f7",
    ),
    yolox(
        "YOLOX-S COCO",
        yolox!("yolox_s.onnx"),
        640,
        35_858_002,
        "c5c2d13e59ae883e6af3b45daea64af4833a4951c92d116ec270d9ddbe998063",
    ),
    yolox(
        "YOLOX-M COCO",
        yolox!("yolox_m.onnx"),
        640,
        101_259_744,
        "21ff6cfdeb53b013bac2249599e55f00bff3cfdfdab37ed7a4620818c1d15b3f",
    ),
    yolox(
        "YOLOX-L COCO",
        yolox!("yolox_l.onnx"),
        640,
        216_746_733,
        "7860ae79de6c89a3c1eb72ae9a2756c0ccfbe04b7791bb5880afabd97855a411",
    ),
    yolox(
        "YOLOX-X COCO",
        yolox!("yolox_x.onnx"),
        640,
        396_142_663,
        "c892d7aaf1c4746d8a4d675bec669a4db4f434b4ee1efb654bc9b353379c7c55",
    ),
    // GitHub asks for a login for the release assets; the authors' wheel does not.
    Pretrained {
        name: "NudeNet 320n",
        finds: Finds::Nudity,
        bytes: 10_595_223,
        url: "https://files.pythonhosted.org/packages/1c/ee/1aa02d44ba958cc77e16ff1e41a0aac5e721037db7bf62b9c9d124917f87/nudenet-3.4.2-py3-none-any.whl",
        sha256: "5937dbd84e5d8e5de038f08ffea5a1bb50a08475776bf2b4795914ce0eaf0331",
        member: Some(Member {
            name: "nudenet/320n.onnx",
            bytes: 12_150_158,
            sha256: "c15d8273adad2d0a92f014cc69ab2d6c311a06777a55545f2c4eb46f51911f0f",
        }),
        family: Family::NudeNet,
    },
    Pretrained {
        name: "UltraFace RFB-640",
        finds: Finds::Faces,
        bytes: 1_588_012,
        url: "https://raw.githubusercontent.com/Linzaer/Ultra-Light-Fast-Generic-Face-Detector-1MB/dffdddda9794a50607cba8f318507a28c1c27cab/models/onnx/version-RFB-640.onnx",
        sha256: "8f4c659275977e7a3bfbfa339a9c769ad793df50f9c0baa8c14b11baa1646430",
        member: None,
        family: Family::UltraFace,
    },
];

/// One file of a zip archive, at most `size` bytes of it.
fn unzip(zip: &[u8], name: &str, size: u64) -> Option<Vec<u8>> {
    let number = |at: usize, len: usize| {
        let bytes = zip.get(at..at.checked_add(len)?)?;
        Some(
            bytes
                .iter()
                .rev()
                .fold(0usize, |n, &b| n << 8 | usize::from(b)),
        )
    };
    let end = zip.windows(4).rposition(|w| w == b"PK\x05\x06")?;
    let mut entry = number(end + 16, 4)?;
    for _ in 0..number(end + 10, 2)? {
        let name_len = number(entry + 28, 2)?;
        if zip.get(entry + 46..entry + 46 + name_len)? == name.as_bytes() {
            let local = number(entry + 42, 4)?;
            let start = local + 30 + number(local + 26, 2)? + number(local + 28, 2)?;
            let packed = zip.get(start..start.checked_add(number(entry + 20, 4)?)?)?;
            let mut out = Vec::new();
            match number(entry + 10, 2)? {
                0 => out.extend_from_slice(packed),
                8 => {
                    flate2::read::DeflateDecoder::new(packed)
                        .take(size + 1)
                        .read_to_end(&mut out)
                        .ok()?;
                }
                _ => return None,
            }
            return (out.len() as u64 == size).then_some(out);
        }
        entry += 46 + name_len + number(entry + 30, 2)? + number(entry + 32, 2)?;
    }
    None
}

fn agent() -> Agent {
    Agent::new_with_config(
        sharpcut_net::config()
            .https_only(true)
            .timeout_connect(Some(Duration::from_secs(30)))
            .timeout_recv_response(Some(Duration::from_secs(30)))
            .timeout_recv_body(Some(Duration::from_secs(1800)))
            .build(),
    )
}

fn net(e: impl std::fmt::Display) -> MlError {
    MlError::Network(e.to_string())
}

/// Writes exactly the expected file or fails.
fn receive(
    mut from: impl Read,
    to: &mut impl Write,
    model: &Pretrained,
    progress: &dyn Fn(f32),
    cancelled: &dyn Fn() -> bool,
) -> Result<(), MlError> {
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = vec![0; 1 << 16];
    let mut got = 0u64;
    loop {
        if cancelled() {
            return Err(MlError::Cancelled);
        }
        let n = from.read(&mut buf).map_err(net)?;
        if n == 0 {
            break;
        }
        got += n as u64;
        if got > model.bytes {
            return Err(MlError::Digest);
        }
        hash.update(&buf[..n]);
        to.write_all(&buf[..n])?;
        progress(got as f32 / model.bytes as f32);
    }
    if got != model.bytes || hex(hash.finish().as_ref()) != model.sha256 {
        return Err(MlError::Digest);
    }
    Ok(())
}

/// Returns the id of the installed model.
pub fn download(
    store: &ModelStore,
    model: &Pretrained,
    progress: &dyn Fn(f32),
    cancelled: &dyn Fn() -> bool,
) -> Result<String, MlError> {
    if store.path(&model.id()).is_ok() {
        return Err(MlError::Exists);
    }
    let mut response = agent().get(model.url).call().map_err(net)?;
    let staging = store.staging()?;
    let target = staging.0.join(MODEL_FILE);
    let mut file = fs::File::create(&target)?;
    receive(
        response.body_mut().as_reader(),
        &mut file,
        model,
        progress,
        cancelled,
    )?;
    drop(file);
    if let Some(member) = &model.member {
        let archive = fs::read(&target)?;
        let data = unzip(&archive, member.name, member.bytes).ok_or(MlError::Digest)?;
        fs::write(&target, data)?;
    }
    fs::write(staging.0.join(MANIFEST_FILE), model.manifest().to_toml()?)?;
    store.import(&staging.0)
}

const COCO: [&str; 80] = [
    "person",
    "bicycle",
    "car",
    "motorcycle",
    "airplane",
    "bus",
    "train",
    "truck",
    "boat",
    "traffic light",
    "fire hydrant",
    "stop sign",
    "parking meter",
    "bench",
    "bird",
    "cat",
    "dog",
    "horse",
    "sheep",
    "cow",
    "elephant",
    "bear",
    "zebra",
    "giraffe",
    "backpack",
    "umbrella",
    "handbag",
    "tie",
    "suitcase",
    "frisbee",
    "skis",
    "snowboard",
    "sports ball",
    "kite",
    "baseball bat",
    "baseball glove",
    "skateboard",
    "surfboard",
    "tennis racket",
    "bottle",
    "wine glass",
    "cup",
    "fork",
    "knife",
    "spoon",
    "bowl",
    "banana",
    "apple",
    "sandwich",
    "orange",
    "broccoli",
    "carrot",
    "hot dog",
    "pizza",
    "donut",
    "cake",
    "chair",
    "couch",
    "potted plant",
    "bed",
    "dining table",
    "toilet",
    "tv",
    "laptop",
    "mouse",
    "remote",
    "keyboard",
    "cell phone",
    "microwave",
    "oven",
    "toaster",
    "sink",
    "refrigerator",
    "book",
    "clock",
    "vase",
    "scissors",
    "teddy bear",
    "hair drier",
    "toothbrush",
];

const NUDENET: [&str; 18] = [
    "female genitalia covered",
    "female face",
    "buttocks exposed",
    "female breast exposed",
    "female genitalia exposed",
    "male breast exposed",
    "anus exposed",
    "feet exposed",
    "belly covered",
    "feet covered",
    "armpits covered",
    "armpits exposed",
    "male face",
    "belly exposed",
    "male genitalia exposed",
    "anus covered",
    "female breast covered",
    "buttocks covered",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn model() -> Pretrained {
        yolox(
            "x",
            "x",
            32,
            3,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        )
    }

    fn take(data: &[u8], cancel: bool) -> Result<Vec<u8>, MlError> {
        let mut out = Vec::new();
        receive(data, &mut out, &model(), &|_| {}, &|| cancel).map(|_| out)
    }

    #[test]
    fn only_the_expected_bytes_are_accepted() {
        assert_eq!(take(b"abc", false).unwrap(), b"abc");
        for bad in [&b"abd"[..], b"ab", b"abcd", b""] {
            assert!(matches!(take(bad, false), Err(MlError::Digest)), "{bad:?}");
        }
        assert!(matches!(take(b"abc", true), Err(MlError::Cancelled)));
    }

    #[test]
    fn every_catalog_manifest_is_valid_and_distinct() {
        let mut ids = Vec::new();
        for m in CATALOG {
            Manifest::parse(&m.manifest().to_toml().unwrap()).unwrap();
            ids.push(m.id());
        }
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), CATALOG.len());
    }

    /// `a.bin` stored and `dir/b.bin` deflated, both holding "abcabcabc".
    fn archive() -> Vec<u8> {
        fn word(out: &mut Vec<u8>, v: usize, len: usize) {
            out.extend_from_slice(&v.to_le_bytes()[..len]);
        }
        let deflated: &[u8] = &[0x4b, 0x4c, 0x4a, 0x4e, 0x04, 0x23, 0x00];
        let mut zip = Vec::new();
        let mut central = Vec::new();
        for (name, method, data) in [("a.bin", 0, &b"abcabcabc"[..]), ("dir/b.bin", 8, deflated)] {
            let at = zip.len();
            zip.extend_from_slice(b"PK\x03\x04");
            zip.extend_from_slice(&[0; 22]);
            word(&mut zip, name.len(), 2);
            word(&mut zip, 0, 2);
            zip.extend_from_slice(name.as_bytes());
            zip.extend_from_slice(data);
            central.extend_from_slice(b"PK\x01\x02");
            central.extend_from_slice(&[0; 6]);
            word(&mut central, method, 2);
            central.extend_from_slice(&[0; 8]);
            word(&mut central, data.len(), 4);
            word(&mut central, 9, 4);
            word(&mut central, name.len(), 2);
            central.extend_from_slice(&[0; 12]);
            word(&mut central, at, 4);
            central.extend_from_slice(name.as_bytes());
        }
        let start = zip.len();
        zip.extend_from_slice(&central);
        zip.extend_from_slice(b"PK\x05\x06");
        zip.extend_from_slice(&[0; 6]);
        word(&mut zip, 2, 2);
        word(&mut zip, central.len(), 4);
        word(&mut zip, start, 4);
        word(&mut zip, 0, 2);
        zip
    }

    #[test]
    fn a_member_of_an_archive_is_extracted_at_its_exact_size() {
        let zip = archive();
        for name in ["a.bin", "dir/b.bin"] {
            assert_eq!(unzip(&zip, name, 9).unwrap(), b"abcabcabc", "{name}");
            assert_eq!(unzip(&zip, name, 8), None);
            assert_eq!(unzip(&zip, name, 10), None);
        }
        assert_eq!(unzip(&zip, "c.bin", 9), None);
        for cut in 0..zip.len() {
            unzip(&zip[cut..], "dir/b.bin", 9);
            unzip(&zip[..cut], "dir/b.bin", 9);
        }
    }
}
