use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use sharpcut_engine::export::types::OnExists;
use sharpcut_engine::fs_detect::{VolumeInfo, VolumeProbe};
use sharpcut_engine::fs_profile::FsProfile;
use sharpcut_engine::job::{CancelToken, JobCtx};
use sharpcut_engine::jobs::Protected;
use sharpcut_engine::messages::MessageKey;
use sharpcut_engine::naming::{
    DEFAULT_CROP_TEMPLATE, DEFAULT_RESIZE_TEMPLATE, DEFAULT_ROTATE_TEMPLATE,
};
use sharpcut_engine::settings::{AfterMode, Settings};
use sharpcut_engine::tools::inspect::inspect;
use sharpcut_engine::tools::transform::plan;
use sharpcut_engine::tools::{
    Change, CropShare, Destination, InputInfo, Method, Planned, Resize, ToolEnv, ToolRequest,
    ToolSpec, TransformPlan,
};
use sharpcut_media::transcode::{Crop, EncoderInfo, Rotate, VideoCodec, detect_encoders};
use sharpcut_media::{SampledPicture, probe, sample_pictures};
use sharpcut_testmedia::{Cut, ffmpeg_bin, ffprobe_bin, set_crop, spatial_clip, x264_or_skip};

struct Roomy;

impl VolumeProbe for Roomy {
    fn probe(&self, _dir: &Path) -> io::Result<VolumeInfo> {
        Ok(VolumeInfo {
            profile: FsProfile::apfs(true),
            label: "v".into(),
            read_only: false,
            free_bytes: 1 << 40,
            total_bytes: 1 << 50,
            long_paths: false,
        })
    }
}

fn run_ffmpeg(args: &[&str], out: &Path) {
    let result = Command::new(ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .arg(out)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}: {}",
        out.display(),
        String::from_utf8_lossy(&result.stderr)
    );
}

const X264: &[&str] = &["-c:v", "libx264", "-pix_fmt", "yuv420p"];

/// Ten pictures of moving detail.
fn clip(dir: &Path, name: &str, (w, h): (u32, u32), codec: &[&str]) -> PathBuf {
    let out = dir.join(name);
    let source = format!("testsrc2=s={w}x{h}:r=25:d=0.4");
    let mut args = vec!["-f", "lavfi", "-i", &source];
    args.extend_from_slice(codec);
    run_ffmpeg(&args, &out);
    out
}

/// A stream copy that is shown turned clockwise.
fn turned(src: &Path, name: &str, degrees: i32) -> PathBuf {
    let out = src.with_file_name(name);
    let angle = (-degrees).to_string();
    let args = ["-display_rotation", &angle, "-i", src.to_str().unwrap()];
    run_ffmpeg(&[&args[..], &["-c", "copy"]].concat(), &out);
    out
}

fn open(id: u64, path: &Path) -> InputInfo {
    inspect(id, path, None).unwrap()
}

fn encoder(name: &str, codec: VideoCodec, hardware: bool, ten_bit: bool) -> EncoderInfo {
    EncoderInfo {
        name: name.into(),
        codec,
        hardware,
        ten_bit,
        two_pass: !hardware,
    }
}

fn software() -> Vec<EncoderInfo> {
    vec![
        encoder("libx264", VideoCodec::H264, false, true),
        encoder("libx265", VideoCodec::Hevc, false, true),
        encoder("libvpx-vp9", VideoCodec::Vp9, false, true),
        encoder("mpeg4", VideoCodec::Mpeg4, false, false),
        encoder("mpeg2video", VideoCodec::Mpeg2, false, false),
    ]
}

fn request(inputs: &[InputInfo], change: Change, method: Method) -> ToolRequest {
    ToolRequest {
        request_id: 7,
        inputs: inputs.iter().map(|i| i.id).collect(),
        spec: ToolSpec::Transform {
            change,
            method,
            quality: 70,
        },
        dest: Destination::NextToSource,
        template: match change {
            Change::Rotate(_) => DEFAULT_ROTATE_TEMPLATE,
            Change::Crop(_) => DEFAULT_CROP_TEMPLATE,
            Change::Resize(_) => DEFAULT_RESIZE_TEMPLATE,
        }
        .into(),
        on_exists: OnExists::AutoNumber,
        write_log: false,
        after: AfterMode::Keep,
    }
}

fn planned(inputs: &[InputInfo], change: Change, method: Method) -> Planned {
    planned_with(inputs, change, method, &software())
}

fn planned_with(
    inputs: &[InputInfo],
    change: Change,
    method: Method,
    encoders: &[EncoderInfo],
) -> Planned {
    let settings = Settings::default();
    let env = ToolEnv {
        settings: &settings,
        probe: &Roomy,
        encoders,
        now_ms: 1_700_000_000_000,
    };
    plan(&request(inputs, change, method), inputs, &env)
}

fn transform(path: &Path, change: Change, method: Method) -> TransformPlan {
    let p = planned(&[open(1, path)], change, method);
    assert!(
        p.preview.issues.iter().all(|i| !i.blocks),
        "{:?}",
        p.preview.issues
    );
    assert_eq!(p.preview.transforms.len(), 1);
    p.preview.transforms[0]
}

/// The shares of `cut` in a picture of `size`, as the dialog sends them.
fn shares(cut: Crop, (w, h): (u32, u32)) -> Change {
    Change::Crop(CropShare {
        left: f64::from(cut.left) / f64::from(w),
        right: f64::from(cut.right) / f64::from(w),
        top: f64::from(cut.top) / f64::from(h),
        bottom: f64::from(cut.bottom) / f64::from(h),
    })
}

const fn cut(left: u32, right: u32, top: u32, bottom: u32) -> Crop {
    Crop {
        left,
        right,
        top,
        bottom,
    }
}

const QUARTER: Change = Change::Rotate(Rotate::Quarter);

/// A copy goes into the container that the name says.
#[test]
fn a_turned_file_with_the_wrong_ending_is_not_copied_where_the_rotation_is_lost() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let flat = clip(d.path(), "a.mp4", (320, 192), X264);
    let turned = turned(&flat, "r.mp4", 90);
    let bottom = shares(cut(0, 0, 0, 16), (192, 320));
    for (from, lossless) in [(&flat, true), (&turned, false)] {
        let named = d.path().join("wrong.ts");
        fs::copy(from, &named).unwrap();
        let plan = transform(&named, bottom, Method::Lossless);
        assert_eq!(plan.lossless, lossless, "{from:?}");
    }
}

#[test]
fn containers_that_keep_a_rotation_are_not_reencoded() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let mpeg4: &[&str] = &["-c:v", "mpeg4"];
    let vp9: &[&str] = &["-c:v", "libvpx-vp9", "-deadline", "realtime"];
    for (name, codec, lossless) in [
        ("a.mp4", X264, true),
        ("a.mov", X264, true),
        ("a.mkv", X264, true),
        ("v.mkv", vp9, true),
        ("v.webm", vp9, false),
        ("a.ts", X264, false),
        ("a.m2ts", X264, false),
        ("a.flv", X264, false),
        ("a.avi", mpeg4, false),
    ] {
        let path = clip(d.path(), name, (64, 48), codec);
        for (method, reencoded) in [(Method::Lossless, !lossless), (Method::Reencode, true)] {
            let t = transform(&path, QUARTER, method);
            assert_eq!((t.lossless, t.reencoded), (lossless, reencoded), "{name}");
            assert_eq!((t.shown, t.result), ((64, 48), (48, 64)), "{name}");
            assert_eq!(t.crop, Crop::default(), "{name}");
        }
        let half = transform(&path, Change::Rotate(Rotate::Half), Method::Lossless);
        assert_eq!(half.result, (64, 48), "{name}");
    }
}

#[test]
fn a_crop_without_reencoding_needs_h264_or_hevc() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let x265: &[&str] = &["-c:v", "libx265", "-pix_fmt", "yuv420p"];
    let mpeg4: &[&str] = &["-c:v", "mpeg4"];
    for (name, codec, lossless) in [
        ("a.mp4", X264, true),
        ("a.mov", X264, true),
        ("a.mkv", X264, true),
        ("a.ts", X264, true),
        ("a.m2ts", X264, true),
        ("a.flv", X264, true),
        ("a.avi", X264, true),
        ("h.mp4", x265, true),
        ("h.ts", x265, true),
        ("m.mp4", mpeg4, false),
    ] {
        let path = clip(d.path(), name, (320, 192), codec);
        let (far, near) = (cut(0, 21, 0, 7), cut(11, 0, 5, 0));
        // Without a crop of its own, the container cannot take the left and top.
        let holds = lossless && ["mp4", "mov", "mkv"].contains(&&name[2..]);
        for (asked, really, lossless) in [
            (far, cut(0, 20, 0, 6), lossless),
            (near, cut(10, 0, 4, 0), holds),
        ] {
            let t = transform(&path, shares(asked, (320, 192)), Method::Lossless);
            assert_eq!((t.lossless, t.reencoded), (lossless, !lossless), "{name}");
            assert_eq!(t.crop, really, "{name}");
            let result = (
                320 - really.left - really.right,
                192 - really.top - really.bottom,
            );
            assert_eq!((t.shown, t.result), ((320, 192), result), "{name}");
        }
    }
}

#[test]
fn the_grid_is_the_codecs() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let interlaced = ["-flags", "+ildct+ilme", "-vf", "setfield=tff"];
    let codec = |format: &'static str, more: &[&'static str]| {
        [&["-c:v", "libx264", "-pix_fmt", format], more].concat()
    };
    for (name, codec, lossless, reencoded) in [
        (
            "p420",
            codec("yuv420p", &[]),
            cut(6, 6, 6, 6),
            cut(6, 6, 6, 6),
        ),
        (
            "p422",
            codec("yuv422p", &[]),
            cut(6, 6, 7, 7),
            cut(6, 6, 6, 6),
        ),
        (
            "p444",
            codec("yuv444p", &[]),
            cut(7, 7, 7, 7),
            cut(6, 6, 6, 6),
        ),
        (
            "p10",
            codec("yuv420p10le", &[]),
            cut(6, 6, 6, 6),
            cut(6, 6, 6, 6),
        ),
        (
            "i420",
            codec("yuv420p", &interlaced),
            cut(6, 6, 4, 4),
            cut(6, 6, 4, 4),
        ),
        (
            "i422",
            codec("yuv422p", &interlaced),
            cut(6, 6, 6, 6),
            cut(6, 6, 4, 4),
        ),
    ] {
        let path = clip(d.path(), &format!("{name}.mkv"), (320, 192), &codec);
        let change = shares(cut(7, 7, 7, 7), (320, 192));
        for (method, wanted) in [(Method::Lossless, lossless), (Method::Reencode, reencoded)] {
            let t = transform(&path, change, method);
            assert!(t.lossless, "{name}");
            assert_eq!(t.crop, wanted, "{name} {method:?}");
        }
    }
}

#[test]
fn a_rotated_file_is_measured_upright() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let flat = clip(d.path(), "flat.mp4", (320, 192), X264);
    for (degrees, size) in [(90, (192, 320)), (180, (320, 192)), (270, (192, 320))] {
        let path = turned(&flat, &format!("{degrees}.mp4"), degrees);
        let t = transform(&path, shares(cut(10, 4, 30, 2), size), Method::Lossless);
        assert_eq!(t.shown, size, "{degrees}");
        assert_eq!(t.crop, cut(10, 4, 30, 2), "{degrees}");
        assert_eq!(t.result, (size.0 - 14, size.1 - 32), "{degrees}");
        let t = transform(&path, QUARTER, Method::Lossless);
        assert_eq!((t.shown, t.result), (size, (size.1, size.0)), "{degrees}");
        let t = transform(&path, Change::Resize(Resize::Percent(50)), Method::Lossless);
        assert_eq!(t.result, (size.0 / 2, size.1 / 2), "{degrees}");
    }
}

#[test]
fn a_crop_of_the_container_is_not_part_of_the_picture() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let whole = clip(d.path(), "whole.mkv", (320, 192), X264);
    let odd = Cut {
        top: 3,
        bottom: 4,
        left: 5,
        right: 6,
    };
    for name in ["c.mp4", "c.mov", "c.mkv"] {
        let path = d.path().join(name);
        set_crop(&whole, &path, odd);
        let size = (309, 185);
        let t = transform(&path, shares(cut(0, 10, 10, 11), size), Method::Lossless);
        assert_eq!(t.shown, size, "{name}");
        // Together with what the container hides: 0 (left alone), 16, 12 and 14.
        assert_eq!(t.crop, cut(0, 10, 9, 10), "{name}");
        assert_eq!(t.result, (299, 166), "{name}");
        // The re-encode pads to even sizes, as Transcode does.
        let t = transform(&path, shares(cut(0, 10, 10, 11), size), Method::Reencode);
        assert_eq!(
            (t.crop, t.result),
            (cut(0, 10, 10, 10), (300, 166)),
            "{name}"
        );
    }
}

#[test]
fn sizes_are_in_square_pixels() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let wide = [X264, &["-vf", "setsar=64/45"]].concat();
    let path = clip(d.path(), "dv.mkv", (720, 576), &wide);
    let of = |path: &Path, change| transform(path, change, Method::Lossless);
    assert_eq!(of(&path, QUARTER).shown, (1024, 576));
    assert_eq!(of(&path, QUARTER).result, (576, 1024));
    let t = of(&path, shares(cut(128, 0, 0, 76), (1024, 576)));
    assert_eq!((t.crop, t.result), (cut(128, 0, 0, 76), (896, 500)));
    let resize = |r| of(&path, Change::Resize(r)).result;
    assert_eq!(resize(Resize::ShortSide(288)), (512, 288));
    assert_eq!(resize(Resize::Percent(50)), (512, 288));
    assert_eq!(
        resize(Resize::Size {
            width: 641,
            height: 361
        }),
        (640, 360)
    );
    let path = turned(&path, "turned.mkv", 90);
    assert_eq!(of(&path, QUARTER).shown, (576, 1024));
    let t = of(&path, shares(cut(0, 76, 128, 0), (576, 1024)));
    assert_eq!((t.crop, t.result), (cut(0, 76, 128, 0), (500, 896)));
}

#[test]
fn a_resize_keeps_the_shape_and_always_reencodes() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let path = clip(d.path(), "a.mp4", (1918, 1078), X264);
    for (resize, result) in [
        (Resize::ShortSide(720), (1282, 720)),
        (Resize::ShortSide(2160), (3844, 2160)),
        (Resize::Percent(50), (960, 540)),
        (Resize::Percent(100), (1918, 1078)),
        (Resize::Percent(200), (3836, 2156)),
        (Resize::Percent(0), (2, 2)),
    ] {
        let t = transform(&path, Change::Resize(resize), Method::Lossless);
        assert_eq!((t.lossless, t.reencoded), (false, true));
        assert_eq!(t.result, result, "{resize:?}");
    }
}

#[test]
fn every_listed_file_has_its_own_plan_in_list_order() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let mut inputs = vec![
        open(5, &clip(d.path(), "a.mp4", (640, 360), X264)),
        open(3, &clip(d.path(), "b.ts", (320, 192), X264)),
        open(
            9,
            &clip(d.path(), "c.webm", (64, 48), &["-c:v", "libvpx-vp9"]),
        ),
    ];
    let change = Change::Crop(CropShare {
        right: 0.25,
        ..Default::default()
    });
    let p = planned(&inputs, change, Method::Lossless);
    let got: Vec<_> = p
        .preview
        .transforms
        .iter()
        .map(|t| (t.input, t.reencoded, t.shown, t.result))
        .collect();
    assert_eq!(
        got,
        [
            (5, false, (640, 360), (480, 360)),
            (3, false, (320, 192), (240, 192)),
            (9, true, (64, 48), (48, 48)),
        ]
    );
    let names: Vec<_> = p
        .preview
        .outputs
        .iter()
        .map(|o| o.file_name().unwrap().to_str().unwrap())
        .collect();
    assert_eq!(names, ["a-cropped.mp4", "b-cropped.ts", "c-cropped.webm"]);
    assert!(p.preview.est_bytes > 0 && p.preview.rough);

    let sound = d.path().join("sound.m4a");
    run_ffmpeg(&["-f", "lavfi", "-i", "sine=d=0.2"], &sound);
    inputs.insert(1, open(4, &sound));
    let p = planned(&inputs, change, Method::Lossless);
    let t = p.preview.transforms[1];
    assert_eq!((t.input, t.lossless, t.reencoded), (4, false, false));
    assert_eq!((t.shown, t.result), ((0, 0), (0, 0)));
    let blocks: Vec<_> = p.preview.issues.iter().filter(|i| i.blocks).collect();
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].input, Some(4));
    assert!(matches!(blocks[0].message, MessageKey::ToolNoVideo { .. }));
}

#[test]
fn a_crop_that_leaves_nothing_cuts_nothing() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let path = clip(d.path(), "a.mp4", (64, 48), X264);
    for share in [
        CropShare {
            left: 0.5,
            right: 0.5,
            ..Default::default()
        },
        CropShare {
            left: 7.0,
            top: f64::NAN,
            bottom: -3.0,
            ..Default::default()
        },
    ] {
        for method in [Method::Lossless, Method::Reencode] {
            let t = transform(&path, Change::Crop(share), method);
            assert_eq!((t.crop, t.result), (Crop::default(), (64, 48)));
        }
    }
}

#[test]
fn a_container_that_cannot_hold_the_result_is_changed_and_named() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let changed = |wanted: &str, used: &str| MessageKey::ExportContainerChanged {
        wanted: wanted.into(),
        used: used.into(),
    };
    let mpeg2: &[&str] = &["-c:v", "mpeg2video"];
    for (name, codec, output, message) in [
        (
            "a.webm",
            &["-c:v", "libvpx"][..],
            "a-resized.mkv",
            Some(changed("WebM", "MKV")),
        ),
        (
            "b.wmv",
            &["-c:v", "wmv2"],
            "b-resized.mkv",
            Some(changed("WMV", "MKV")),
        ),
        // MPEG-2 is only encoded for DVDs.
        (
            "c.mpg",
            mpeg2,
            "c-resized.ts",
            Some(changed("MPG", "MPEG-TS")),
        ),
        ("d.ts", mpeg2, "d-resized.ts", None),
        ("e.avi", &["-c:v", "mpeg4"], "e-resized.avi", None),
        ("f.mov", X264, "f-resized.mov", None),
    ] {
        let path = clip(d.path(), name, (320, 192), codec);
        let change = Change::Resize(Resize::Percent(50));
        let p = planned(&[open(1, &path)], change, Method::Lossless);
        assert_eq!(p.preview.outputs, [d.path().join(output)]);
        let said: Vec<_> = p
            .preview
            .issues
            .iter()
            .filter(|i| matches!(i.message, MessageKey::ExportContainerChanged { .. }))
            .map(|i| (i.input, i.blocks, i.message.clone()))
            .collect();
        let wanted: Vec<_> = message.into_iter().map(|m| (Some(1), false, m)).collect();
        assert_eq!(said, wanted, "{name}");
        assert!(p.preview.issues.iter().all(|i| !i.blocks), "{name}");
    }
}

fn said(p: &Planned, blocks: bool) -> Vec<MessageKey> {
    let of = p.preview.issues.iter().filter(|i| i.blocks == blocks);
    of.map(|i| i.message.clone()).collect()
}

#[test]
fn players_that_do_not_follow_the_container_are_named() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let name = |n: &str| n.to_string();
    let rotation = |n: &str| MessageKey::ToolRotationIgnored {
        name: name(n),
        container: "MKV".into(),
        player: "VLC".into(),
    };
    let cropped = |n: &str, player: &str| MessageKey::ToolCropIgnored {
        name: name(n),
        player: player.into(),
    };
    let ask = |path: &Path, change, method| {
        let p = planned(&[open(1, path)], change, method);
        assert_eq!(said(&p, true), []);
        said(&p, false)
    };
    let mkv = clip(d.path(), "a.mkv", (320, 192), X264);
    let mp4 = clip(d.path(), "a.mp4", (320, 192), X264);
    let back = turned(&mkv, "back.mkv", 270);
    let lossless = Method::Lossless;
    assert_eq!(ask(&mkv, QUARTER, lossless), [rotation("a.mkv")]);
    assert_eq!(ask(&mkv, QUARTER, Method::Reencode), []);
    assert_eq!(ask(&mp4, QUARTER, lossless), []);
    // Upright again.
    assert_eq!(ask(&back, QUARTER, lossless), []);

    let size = (320, 192);
    let (left, top) = (
        shares(cut(10, 0, 0, 0), size),
        shares(cut(0, 0, 10, 0), size),
    );
    let far = shares(cut(0, 10, 0, 10), size);
    assert_eq!(ask(&mkv, left, lossless), [cropped("a.mkv", "Chrome")]);
    assert_eq!(ask(&mp4, top, lossless), [cropped("a.mp4", "VLC")]);
    assert_eq!(ask(&mp4, top, Method::Reencode), []);
    assert_eq!(ask(&mp4, far, lossless), []);
    assert_eq!(ask(&mkv, far, lossless), []);

    // The sides are those of the stored picture: its top is on the right at a quarter turn.
    let quarter = turned(&mp4, "quarter.mp4", 90);
    let size = (192, 320);
    let (right, left) = (
        shares(cut(0, 10, 0, 0), size),
        shares(cut(10, 0, 0, 0), size),
    );
    assert_eq!(
        ask(&quarter, right, lossless),
        [cropped("quarter.mp4", "VLC")]
    );
    assert_eq!(ask(&quarter, left, lossless), []);
}

#[test]
fn an_interlaced_file_is_sent_to_transcode_where_it_would_need_deinterlacing() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let interlaced = [X264, &["-flags", "+ildct+ilme", "-vf", "setfield=tff"]].concat();
    let path = clip(d.path(), "i.mkv", (320, 192), &interlaced);
    let input = [open(1, &path)];
    let refused = [MessageKey::ToolTransformInterlaced {
        name: "i.mkv".into(),
    }];
    let half = Change::Resize(Resize::Percent(50));
    let bars = shares(cut(0, 0, 16, 16), (320, 192));
    for (change, method, wanted) in [
        (QUARTER, Method::Reencode, &refused[..]),
        (QUARTER, Method::Lossless, &[]),
        (half, Method::Lossless, &refused),
        (Change::Rotate(Rotate::Half), Method::Reencode, &[]),
        (bars, Method::Reencode, &[]),
    ] {
        let p = planned(&input, change, method);
        assert_eq!(said(&p, true), wanted, "{change:?} {method:?}");
        assert_eq!(p.jobs.is_empty(), !wanted.is_empty());
    }
}

#[test]
fn the_encoder_is_hardware_unless_it_would_lose_something() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let mut encoders = software();
    encoders.push(encoder("h264_nvenc", VideoCodec::H264, true, false));
    let interlaced = [X264, &["-flags", "+ildct+ilme", "-vf", "setfield=tff"]].concat();
    let deep: &[&str] = &["-c:v", "libx264", "-pix_fmt", "yuv420p10le"];
    for (name, codec, hardware) in [
        ("p.mkv", X264, true),
        ("i.mkv", &interlaced, false),
        ("d.mkv", deep, false),
    ] {
        let path = clip(d.path(), name, (320, 192), codec);
        let bars = shares(cut(0, 0, 16, 16), (320, 192));
        let p = planned_with(&[open(1, &path)], bars, Method::Reencode, &encoders);
        assert_eq!(said(&p, true), [], "{name}");
        // Only a hardware job can be tried again in software.
        let retry = p.jobs[0].work.software_retry().is_some();
        assert_eq!(retry, hardware, "{name}");
    }
}

/// Runs the only job and answers its output.
fn done(input: &InputInfo, change: Change, method: Method) -> (TransformPlan, PathBuf) {
    let mut p = planned_with(
        std::slice::from_ref(input),
        change,
        method,
        &detect_encoders(false),
    );
    assert_eq!(said(&p, true), [], "{}", input.name);
    assert_eq!(p.jobs.len(), 1);
    let ctx = JobCtx::new(CancelToken::new(), Box::new(|_| {}));
    let report = p.jobs.remove(0).work.run(&ctx, &Protected::default());
    assert_eq!(report.error, None, "{}", input.name);
    assert_eq!(report.outputs, p.preview.outputs, "{}", input.name);
    (p.preview.transforms[0], report.outputs[0].clone())
}

/// The pictures as the ffmpeg CLI shows them, upright and cropped as the container says.
fn shown(path: &Path, filter: &str) -> Vec<u8> {
    let out = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-i", path.to_str().unwrap()])
        .args(["-map", "0:v:0", "-vf", filter, "-fps_mode", "passthrough"])
        .args(["-f", "rawvideo", "-"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

/// As the app shows it.
fn first_picture(path: &Path) -> SampledPicture {
    let mut first = None;
    sample_pictures(path, 1000, &|w, h| (w, h), &|| false, &mut |p| {
        first = Some(p);
        false
    })
    .unwrap();
    first.unwrap()
}

/// The mean difference of two pictures of this size.
fn differs(a: &[u8], b: &[u8], what: &str) -> f64 {
    assert_eq!(a.len(), b.len(), "{what}");
    let sum: u64 = a
        .iter()
        .zip(b)
        .map(|(a, b)| u64::from(a.abs_diff(*b)))
        .sum();
    sum as f64 / a.len() as f64
}

/// `rgb` without what `c` cuts.
fn part(p: &SampledPicture, c: Crop) -> Vec<u8> {
    let (w, h) = (p.width as usize, p.height as usize);
    let columns = c.left as usize * 3..(w - c.right as usize) * 3;
    p.rgb
        .chunks_exact(w * 3)
        .take(h - c.bottom as usize)
        .skip(c.top as usize)
        .flat_map(|row| row[columns.clone()].to_vec())
        .collect()
}

#[test]
fn what_is_shown_afterwards_is_what_the_plan_says() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let flat = clip(d.path(), "flat.mkv", (326, 198), X264);
    let boxed = Cut {
        top: 6,
        bottom: 4,
        left: 2,
        right: 8,
    };
    let mut done_count = 0;
    for ext in ["mp4", "mov", "mkv"] {
        for degrees in [0, 90, 180, 270] {
            for hidden in [false, true] {
                let mut src = turned(&flat, &format!("t.{ext}"), degrees);
                if hidden {
                    let to = d.path().join(format!("c.{ext}"));
                    set_crop(&src, &to, boxed);
                    src = to;
                }
                let input = open(1, &src);
                let before = first_picture(&src);
                let size = (before.width, before.height);
                let what = format!("{ext} {degrees} {hidden}");
                for method in [Method::Lossless, Method::Reencode] {
                    // The sides all differ, so that none can stand in for another.
                    let wanted = cut(12, 30, 22, 48);
                    let (t, out) = done(&input, shares(wanted, size), method);
                    assert_eq!((t.shown, t.crop), (size, wanted), "{what}");
                    assert_eq!(t.reencoded, method == Method::Reencode, "{what}");
                    let after = first_picture(&out);
                    assert_eq!((after.width, after.height), t.result, "{what}");
                    let most: f64 = if t.reencoded { 5.0 } else { 0.0 };
                    let app = differs(&after.rgb, &part(&before, wanted), &what);
                    // The conversion to RGB rounds differently in another width.
                    assert!(app < most.max(1.0), "{what} {method:?}: {app}");
                    let filter = format!("crop={}:{}:12:22:exact=1", t.result.0, t.result.1);
                    let cli = differs(&shown(&out, "null"), &shown(&src, &filter), &what);
                    assert!(cli <= most, "{what} {method:?}: {cli}");

                    for (turn, filter) in [
                        (Rotate::Quarter, "transpose=clock"),
                        (Rotate::Half, "hflip,vflip"),
                        (Rotate::ThreeQuarters, "transpose=cclock"),
                    ] {
                        let (t, out) = done(&input, Change::Rotate(turn), method);
                        let after = first_picture(&out);
                        assert_eq!((after.width, after.height), t.result, "{what} {turn:?}");
                        let cli = differs(&shown(&out, "null"), &shown(&src, filter), &what);
                        assert!(cli <= most, "{what} {turn:?} {method:?}: {cli}");
                        let rotation = probe(&out).unwrap().video.unwrap().rotation;
                        if t.reencoded {
                            assert_eq!(rotation, 0, "{what} {turn:?}");
                        }
                        done_count += 1;
                    }
                }
            }
        }
    }
    assert_eq!(done_count, 3 * 4 * 2 * 2 * 3);
}

#[test]
fn a_resize_makes_the_size_typed_without_black_bars() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    // White to every edge.
    let args = [
        "-f",
        "lavfi",
        "-i",
        "color=white:s=320x192:r=25:d=0.2",
        "-pix_fmt",
        "yuv420p",
    ];
    let src = d.path().join("w.mkv");
    run_ffmpeg(&[&args[..], &["-vf", "setsar=4/3"]].concat(), &src);
    for (from, name) in [(0, "a.mkv"), (90, "b.mkv")] {
        let src = turned(&src, name, from);
        for (width, height) in [(200, 200), (400, 100), (100, 301)] {
            let change = Change::Resize(Resize::Size { width, height });
            let (t, out) = done(&open(1, &src), change, Method::Lossless);
            assert_eq!(t.result, (width & !1, height & !1));
            let p = first_picture(&out);
            assert_eq!((p.width, p.height), t.result, "square pixels");
            let dark = p.rgb.iter().filter(|&&v| v < 230).count();
            assert_eq!(dark, 0, "{name} {width}x{height}");
        }
    }
}

#[test]
fn sound_subtitles_chapters_and_tags_come_along() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let write = |name: &str, text: &str| {
        let path = d.path().join(name);
        std::fs::write(&path, text).unwrap();
        path.to_str().unwrap().to_string()
    };
    let meta = write(
        "meta.txt",
        ";FFMETADATA1\ntitle=Holiday\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=500\ntitle=One\n",
    );
    let srt = write("s.srt", "1\n00:00:00,100 --> 00:00:00,300\nHello\n");
    let src = d.path().join("a.mkv");
    run_ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=320x192:r=25:d=0.6",
            "-f",
            "lavfi",
            "-i",
            "sine=d=0.6",
            "-i",
            &srt,
            "-i",
            &meta,
            "-map",
            "0",
            "-map",
            "1",
            "-map",
            "2",
            "-map_metadata",
            "3",
            "-map_chapters",
            "3",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "flac",
            "-c:s",
            "srt",
            "-metadata:s:a:0",
            "language=pol",
        ],
        &src,
    );
    let input = open(1, &src);
    let bars = shares(cut(0, 0, 20, 20), (320, 192));
    let half = Change::Resize(Resize::Percent(50));
    for (change, method) in [
        (QUARTER, Method::Lossless),
        (QUARTER, Method::Reencode),
        (bars, Method::Lossless),
        (bars, Method::Reencode),
        (half, Method::Reencode),
    ] {
        let (_, out) = done(&input, change, method);
        let after = open(2, &out);
        let codecs: Vec<_> = after.streams.iter().map(|s| s.codec.as_str()).collect();
        assert_eq!(codecs, ["h264", "flac", "subrip"], "{change:?} {method:?}");
        assert_eq!(after.media.chapters, 1);
        let language = after.media.audio_tracks[0].language.as_deref();
        assert_eq!(language, Some("pol"));
        let tags = sharpcut_media::export::streams::probe_metadata(&out).unwrap();
        assert!(
            tags.iter()
                .any(|(k, v)| k.eq_ignore_ascii_case("title") && v == "Holiday")
        );
    }
}

#[test]
fn deep_and_wide_formats_come_out_as_planned() {
    if !x264_or_skip() || !sharpcut_testmedia::x265_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let interlaced = ["-flags", "+ildct+ilme", "-vf", "setfield=tff"];
    let x264 = |format: &'static str, more: &[&'static str]| {
        [&["-c:v", "libx264", "-pix_fmt", format], more].concat()
    };
    for (name, codec, after) in [
        ("p422.mkv", x264("yuv422p", &[]), "yuv420p"),
        ("p10.mp4", x264("yuv420p10le", &[]), "yuv420p10le"),
        ("i420.ts", x264("yuv420p", &interlaced), "yuv420p"),
        (
            "h10.mp4",
            vec![
                "-c:v",
                "libx265",
                "-pix_fmt",
                "yuv420p10le",
                "-tag:v",
                "hvc1",
            ],
            "yuv420p10le",
        ),
        (
            "h8.ts",
            vec!["-c:v", "libx265", "-pix_fmt", "yuv420p"],
            "yuv420p",
        ),
    ] {
        let src = clip(d.path(), name, (320, 180), &codec);
        let input = open(1, &src);
        let size = (320, 180);
        let format = |path: &Path| probe(path).unwrap().video.unwrap().pix_fmt;
        for method in [Method::Lossless, Method::Reencode] {
            let (t, out) = done(&input, shares(cut(0, 30, 0, 24), size), method);
            assert_eq!(
                (t.crop, t.result),
                (cut(0, 30, 0, 24), (290, 156)),
                "{name}"
            );
            let wanted = if t.reencoded {
                after.to_string()
            } else {
                format(&src)
            };
            assert_eq!(format(&out), wanted, "{name}");
            let filter = "crop=290:156:0:0:exact=1,format=gray";
            let off = differs(&shown(&out, "format=gray"), &shown(&src, filter), name);
            let most = if t.reencoded { 4.0 } else { 0.0 };
            assert!(off <= most, "{name} {method:?}: {off}");
            let fields = |path: &Path| {
                let args = ["-v", "error", "-select_streams", "v", "-show_entries"];
                let probe = Command::new(ffprobe_bin())
                    .args(args)
                    .args(["frame=interlaced_frame,top_field_first", "-of", "csv=p=0"])
                    .arg(path)
                    .output()
                    .unwrap();
                String::from_utf8(probe.stdout).unwrap()
            };
            assert_eq!(fields(&out), fields(&src), "{name} {method:?}");
        }
    }
}

#[test]
fn a_timecode_track_does_not_stand_in_the_way() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let codec = [X264, &["-timecode", "01:00:00:00"]].concat();
    let input = open(1, &clip(d.path(), "a.mov", (320, 192), &codec));
    let (t, out) = done(&input, QUARTER, Method::Lossless);
    assert!(t.lossless);
    let after = open(2, &out);
    let timecode = |i: &InputInfo| {
        let mut tags = i.streams.iter().flat_map(|s| &s.metadata);
        tags.find(|(k, _)| k == "timecode").map(|t| t.1.clone())
    };
    assert_eq!(timecode(&after).as_deref(), Some("01:00:00:00"));
}

#[test]
fn of_two_video_tracks_the_planned_one_is_encoded() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let small = clip(d.path(), "small.mkv", (64, 48), X264);
    let main = clip(d.path(), "main.mkv", (320, 192), X264);
    let src = d.path().join("two.mov");
    run_ffmpeg(
        &[
            "-i",
            small.to_str().unwrap(),
            "-i",
            main.to_str().unwrap(),
            "-map",
            "0",
            "-map",
            "1",
            "-c",
            "copy",
            "-disposition:v:0",
            "0",
            "-disposition:v:1",
            "default",
        ],
        &src,
    );
    let input = open(1, &src);
    assert_eq!(input.params.video.as_ref().unwrap().stream, 1);
    let far = shares(cut(0, 20, 0, 12), (320, 192));
    let half = Change::Resize(Resize::Percent(50));
    for (change, filter) in [
        (QUARTER, "transpose=clock"),
        (far, "crop=300:180:0:0"),
        (half, "scale=160:96"),
    ] {
        let (t, out) = done(&input, change, Method::Reencode);
        assert_eq!(t.shown, (320, 192));
        let p = first_picture(&out);
        assert_eq!((p.width, p.height), t.result, "{change:?}");
        let off = differs(&shown(&out, "null"), &shown(&main, filter), filter);
        assert!(off < 5.0, "{change:?}: {off}");
        let p = planned(std::slice::from_ref(&input), change, Method::Reencode);
        let dropped: Vec<_> = p.preview.dropped.iter().map(|d| d.stream).collect();
        assert_eq!(dropped, [0], "{change:?}");
    }
}

#[test]
fn a_rotation_inside_the_video_does_not_turn_the_result() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let flat = clip(d.path(), "flat.mkv", (320, 192), X264);
    // Followed by the ffmpeg CLI, but not by the app, VLC, QuickTime and Chrome.
    let sei = "h264_metadata=rotate=90:display_orientation=insert";
    let args = ["-i", flat.to_str().unwrap(), "-c", "copy", "-bsf:v", sei];
    let ts = d.path().join("s.ts");
    run_ffmpeg(&args, &ts);
    let mp4 = d.path().join("s.mp4");
    run_ffmpeg(&["-i", ts.to_str().unwrap(), "-c", "copy"], &mp4);
    let back = turned(&mp4, "back.mp4", 270);
    let size = (320, 192);
    let (left, far) = (
        shares(cut(80, 0, 0, 0), size),
        shares(cut(0, 80, 0, 0), size),
    );
    for (src, change, method) in [
        (&ts, left, Method::Reencode),
        (&ts, far, Method::Lossless),
        (&ts, QUARTER, Method::Reencode),
        (&mp4, left, Method::Lossless),
        (&mp4, QUARTER, Method::Lossless),
        (&mp4, Change::Resize(Resize::Percent(50)), Method::Reencode),
        // No matrix is left that would hide the one inside.
        (&back, QUARTER, Method::Lossless),
        (&back, QUARTER, Method::Reencode),
    ] {
        let what = format!("{} {change:?} {method:?}", src.display());
        let (t, out) = done(&open(1, src), change, method);
        assert_eq!(t.reencoded, method == Method::Reencode, "{what}");
        let app = first_picture(&out);
        assert_eq!((app.width, app.height), t.result, "{what}");
        let png = d.path().join("cli.png");
        run_ffmpeg(&["-i", out.to_str().unwrap(), "-frames:v", "1"], &png);
        let v = probe(&png).unwrap().video.unwrap();
        assert_eq!((v.width, v.height), t.result, "{what}");
        if change == left || change == far {
            let before = first_picture(src);
            let wanted = part(&before, t.crop);
            assert!(differs(&app.rgb, &wanted, &what) < 5.0, "{what}");
        }
    }
}

#[test]
fn an_interlaced_file_its_container_turns_is_only_copied() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let interlaced = [X264, &["-flags", "+ildct+ilme", "-vf", "setfield=tff"]].concat();
    let flat = clip(d.path(), "i.mp4", (320, 192), &interlaced);
    let refused = [MessageKey::ToolTransformInterlaced {
        name: "t.mp4".into(),
    }];
    for degrees in [90, 270] {
        let input = open(1, &turned(&flat, "t.mp4", degrees));
        let far = shares(cut(16, 16, 16, 16), (192, 320));
        for change in [far, Change::Rotate(Rotate::Half), QUARTER] {
            let p = planned(std::slice::from_ref(&input), change, Method::Reencode);
            assert_eq!(said(&p, true), refused, "{degrees} {change:?}");
            assert!(p.jobs.is_empty());
            let (t, _) = done(&input, change, Method::Lossless);
            assert!(!t.reencoded, "{degrees} {change:?}");
        }
    }
}

#[test]
fn a_second_view_is_only_lost_by_a_reencode() {
    let d = tempfile::tempdir().unwrap();
    let inputs = [open(1, &spatial_clip(d.path()))];
    let warned = |change, method| {
        let name = inputs[0].name.clone();
        said(&planned(&inputs, change, method), false)
            .contains(&MessageKey::ToolSecondViewLost { name })
    };
    let size = Change::Resize(Resize::ShortSide(120));
    let crop = shares(cut(16, 16, 16, 16), (320, 240));
    assert!(!warned(QUARTER, Method::Lossless));
    for change in [QUARTER, crop, size] {
        assert!(warned(change, Method::Reencode), "{change:?}");
    }
    let plain = [open(
        1,
        &clip(d.path(), "a.mp4", (320, 240), &["-c:v", "mpeg4"]),
    )];
    let p = planned(&plain, QUARTER, Method::Reencode);
    let name = plain[0].name.clone();
    assert!(!said(&p, false).contains(&MessageKey::ToolSecondViewLost { name }));
}
