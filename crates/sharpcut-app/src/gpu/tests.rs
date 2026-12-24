use sharpcut_media::{Demuxer, HwPreference, StreamKind, VideoDecoder, VideoPicture, hw};

use super::native::ENC;
use super::testing::*;
use super::{create_importer, open_gpu};

fn decode_all(clip: &std::path::Path, pref: HwPreference) -> (Vec<VideoPicture>, bool) {
    let mut demux = Demuxer::open(clip, None).unwrap();
    let tb = demux.info().video.as_ref().unwrap().time_base;
    let mut dec = VideoDecoder::new(demux.video_parameters(), tb, pref).unwrap();
    let mut out = Vec::new();
    while let Some(p) = demux.read().unwrap() {
        if p.kind != StreamKind::Video {
            continue;
        }
        dec.send(p).unwrap();
        while let Some(f) = dec.receive().unwrap() {
            out.push(f.picture);
        }
    }
    dec.drain();
    while let Some(f) = dec.receive().unwrap() {
        out.push(f.picture);
    }
    (out, dec.uses_hardware())
}

fn hardware_frames(clip: &std::path::Path) -> Vec<sharpcut_media::HwFrame> {
    let (pictures, hardware) = decode_all(clip, HwPreference::Auto);
    assert!(hardware, "the decoder fell back to software");
    pictures
        .into_iter()
        .map(|p| match p {
            VideoPicture::Hardware(f) => f,
            VideoPicture::Rgba { .. } => panic!("expected a hardware frame"),
        })
        .collect()
}

fn check(clip: &std::path::Path, ten_bit: bool) {
    let _gpu_lock = gpu_lock();
    let gpu = open_gpu().unwrap();
    let importer = create_importer(&gpu).unwrap();
    let frames = hardware_frames(clip);
    let frame = frames[0].as_ffmpeg();
    let tex = importer.import(frame).unwrap();
    let sw = hw::download(frame).unwrap();
    let got = read_back(&gpu.device, &gpu.queue, &tex, 320, 240);
    assert_matches_reference(&got, &reference_rgba(&sw, ten_bit));
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
#[test]
fn a_container_crop_leaves_no_trace_of_the_border() {
    if skip("a_container_crop_leaves_no_trace_of_the_border") {
        return;
    }
    use sharpcut_testmedia::{Cut, EVEN_CUT, assert_uncut, cropped_clip};
    let _gpu_lock = gpu_lock();
    let dir = tempfile::tempdir().unwrap();
    let gpu = open_gpu().unwrap();
    let importer = create_importer(&gpu).unwrap();
    let codec = ["-c:v", "libx264", "-crf", "4", "-pix_fmt", "yuv420p"];
    let corner = Cut {
        top: 30,
        bottom: 0,
        left: 16,
        right: 0,
    };
    for (name, cut) in [("a.mp4", EVEN_CUT), ("a.mkv", EVEN_CUT), ("b.mkv", corner)] {
        let clip = cropped_clip(&dir.path().join(name), (W as u32, H as u32), cut, &codec);
        let frames = hardware_frames(&clip);
        let tex = importer.import(frames[0].as_ffmpeg()).unwrap();
        assert_eq!((tex.width(), tex.height()), (W as u32, H as u32), "{name}");
        let got = read_back(&gpu.device, &gpu.queue, &tex, W as u32, H as u32);
        assert_uncut(&got, (W as u32, H as u32), 4, name);
    }
}

/// Cropping HD below 720 rows does not make it SD.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
#[test]
fn a_cropped_hd_picture_keeps_the_hd_matrix() {
    if skip("a_cropped_hd_picture_keeps_the_hd_matrix") {
        return;
    }
    let _gpu_lock = gpu_lock();
    let dir = tempfile::tempdir().unwrap();
    let clip = patch_clip(dir.path(), (1280, 720), false, false, ENC.patches_8);
    let cropped = dir.path().join("cropped.mkv");
    let cut = sharpcut_testmedia::Cut {
        top: 60,
        bottom: 60,
        left: 0,
        right: 0,
    };
    sharpcut_testmedia::set_crop(&clip, &cropped, cut);
    let gpu = open_gpu().unwrap();
    let importer = create_importer(&gpu).unwrap();
    let [whole, part] = [(&clip, 720), (&cropped, 600)].map(|(clip, rows)| {
        let frames = hardware_frames(clip);
        let tex = importer.import(frames[0].as_ffmpeg()).unwrap();
        assert_eq!((tex.width(), tex.height()), (1280, rows));
        read_back(&gpu.device, &gpu.queue, &tex, 1280, rows)
    });
    let row = 1280 * 4;
    let same = whole[60 * row..660 * row]
        .iter()
        .zip(&part)
        .all(|(a, b)| a.abs_diff(*b) <= 1);
    assert!(same, "the colours differ");
}

fn imported_patches(size: (usize, usize), ten_bit: bool) -> Vec<u8> {
    imported(size, ten_bit, false)
}

fn imported(size: (usize, usize), ten_bit: bool, full: bool) -> Vec<u8> {
    let _gpu_lock = gpu_lock();
    let dir = tempfile::tempdir().unwrap();
    let enc = if ten_bit {
        ENC.patches_10
    } else {
        ENC.patches_8
    };
    let clip = patch_clip(dir.path(), size, ten_bit, full, enc);
    let gpu = open_gpu().unwrap();
    let importer = create_importer(&gpu).unwrap();
    let frames = hardware_frames(&clip);
    let tex = importer.import(frames[0].as_ffmpeg()).unwrap();
    read_back(&gpu.device, &gpu.queue, &tex, size.0 as u32, size.1 as u32)
}

fn import_sequence(n: usize) -> Vec<Vec<u8>> {
    let _gpu_lock = gpu_lock();
    let dir = tempfile::tempdir().unwrap();
    let clip = sequence_clip(dir.path(), false, ENC.sequence, n);
    let gpu = open_gpu().unwrap();
    let importer = create_importer(&gpu).unwrap();
    let frames = hardware_frames(&clip);
    assert_eq!(frames.len(), n);
    let textures: Vec<_> = frames
        .iter()
        .map(|f| importer.import(f.as_ffmpeg()).unwrap())
        .collect();
    textures
        .iter()
        .map(|t| read_back(&gpu.device, &gpu.queue, t, W as u32, H as u32))
        .collect()
}

#[test]
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", windows)),
    ignore = "needs a GPU with zero-copy video import, which this platform lacks"
)]
fn consecutive_frames_each_match_their_own_source() {
    if skip("consecutive_frames_each_match_their_own_source") {
        return;
    }
    let pixels = import_sequence(12);
    for (i, got) in pixels.iter().enumerate() {
        assert_solid_frame(got, i);
    }
}

#[test]
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", windows)),
    ignore = "needs a GPU with zero-copy video import, which this platform lacks"
)]
fn solid_frame_assert_rejects_a_wrong_index() {
    if skip("solid_frame_assert_rejects_a_wrong_index") {
        return;
    }
    let pixels = import_sequence(3);
    let wrong = std::panic::catch_unwind(|| assert_solid_frame(&pixels[0], 1));
    assert!(wrong.is_err());
}

#[test]
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", windows)),
    ignore = "needs a GPU with zero-copy video import, which this platform lacks"
)]
fn frames_beyond_the_importer_ring_each_match_their_own_source() {
    if skip("frames_beyond_the_importer_ring_each_match_their_own_source") {
        return;
    }
    let pixels = import_sequence(3 * ENC.ring_hint);
    for (i, got) in pixels.iter().enumerate() {
        assert_solid_frame(got, i);
    }
}

#[test]
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", windows)),
    ignore = "needs a GPU with zero-copy video import, which this platform lacks"
)]
fn solid_patches_8bit() {
    if skip("solid_patches_8bit") {
        return;
    }
    assert_patches(&imported_patches((W, H), false), (W, H));
}

#[test]
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", windows)),
    ignore = "needs a GPU with zero-copy video import, which this platform lacks"
)]
fn solid_patches_10bit() {
    if skip("solid_patches_10bit") {
        return;
    }
    assert_patches(&imported_patches((W, H), true), (W, H));
}

#[test]
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", windows)),
    ignore = "needs a GPU with zero-copy video import, which this platform lacks"
)]
fn hd_patches_use_bt709() {
    if skip("hd_patches_use_bt709") {
        return;
    }
    assert_patches(&imported_patches((1280, 720), false), (1280, 720));
}

#[test]
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", windows)),
    ignore = "needs a GPU with zero-copy video import, which this platform lacks"
)]
fn the_matrix_follows_the_height_and_the_wrong_one_is_detected() {
    if skip("the_matrix_follows_the_height_and_the_wrong_one_is_detected") {
        return;
    }
    let sd = imported_patches((W, H), false);
    assert!(check_patches_with(&sd, (W, H), false).is_ok());
    assert!(check_patches_with(&sd, (W, H), true).is_err());
    let hd = imported_patches((1280, 720), false);
    assert!(check_patches_with(&hd, (1280, 720), true).is_ok());
    assert!(check_patches_with(&hd, (1280, 720), false).is_err());
}

#[test]
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", windows)),
    ignore = "needs a GPU with zero-copy video import, which this platform lacks"
)]
fn zero_copy_matches_reference_8bit() {
    if skip("zero_copy_matches_reference_8bit") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    check(&make_clip(dir.path(), "a.mp4", ENC.h264), false);
}

#[test]
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", windows)),
    ignore = "needs a GPU with zero-copy video import, which this platform lacks"
)]
fn zero_copy_matches_reference_10bit() {
    if skip("zero_copy_matches_reference_10bit") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    check(&make_clip(dir.path(), "b.mp4", ENC.hevc10), true);
}

#[test]
fn software_decode_yields_patch_colours_in_rgba() {
    let dir = tempfile::tempdir().unwrap();
    let clip = patch_clip(dir.path(), (W, H), false, false, ENC.patches_8);
    let (pictures, hardware) = decode_all(&clip, HwPreference::Off);
    assert!(!hardware);
    let VideoPicture::Rgba {
        width,
        height,
        data,
    } = &pictures[0]
    else {
        panic!("expected Rgba");
    };
    assert_eq!((*width, *height), (320, 240));
    assert_patches(data, (W, H));
}

#[test]
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", windows)),
    ignore = "needs a GPU with zero-copy video import, which this platform lacks"
)]
fn full_range_patches_keep_their_colours() {
    if skip("full_range_patches_keep_their_colours") {
        return;
    }
    for ten_bit in [false, true] {
        assert_full_range_patches(&imported((W, H), ten_bit, true), (W, H));
    }
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
#[test]
fn an_odd_sized_picture_in_an_even_texture_shows_no_padding_and_is_not_squeezed() {
    if skip("an_odd_sized_picture_in_an_even_texture_shows_no_padding_and_is_not_squeezed") {
        return;
    }
    use slint::wgpu_30::wgpu;
    let _gpu_lock = gpu_lock();
    let gpu = open_gpu().unwrap();
    let (w, h) = (7u32, 5u32);
    let (tw, th) = (8u32, 6u32);
    let luma = |x: u32, y: u32| (x * 30 + y * 7 + 20) as u8;
    let upload = |format, size: (u32, u32), bpp: u32, data: Vec<u8>| {
        let tex = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        gpu.queue.write_texture(
            tex.as_image_copy(),
            &data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(size.0 * bpp),
                rows_per_image: Some(size.1),
            },
            wgpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
        );
        tex.create_view(&Default::default())
    };
    // The padding row and column are white, which a wrong crop would blend into the picture.
    let y_data: Vec<u8> = (0..th)
        .flat_map(|y| (0..tw).map(move |x| if x < w && y < h { luma(x, y) } else { 255 }))
        .collect();
    let yv = upload(wgpu::TextureFormat::R8Unorm, (tw, th), 1, y_data);
    let cv = upload(
        wgpu::TextureFormat::Rg8Unorm,
        (tw / 2, th / 2),
        2,
        vec![128; (tw / 2 * th / 2 * 2) as usize],
    );
    let pass = super::yuv::YuvPass::new(gpu.device.clone(), gpu.queue.clone());
    let (out, _) = pass.convert(
        &yv,
        &cv,
        false,
        true,
        false,
        super::yuv::Extent {
            texture: (tw, th),
            picture: (w, h),
            offset: (0, 0),
        },
    );
    // Rows are padded to 256 bytes for the copy.
    let row = 256u32;
    let buf = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: (row * h) as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        out.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buf,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row),
                rows_per_image: Some(h),
            },
        },
        wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
    );
    gpu.queue.submit([enc.finish()]);
    buf.slice(..).map_async(wgpu::MapMode::Read, |r| r.unwrap());
    gpu.device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    let got = buf.slice(..).get_mapped_range().unwrap().to_vec();
    for y in 0..h {
        for x in 0..w {
            let at = (y * row + x * 4) as usize;
            let want = luma(x, y) as i32;
            for c in 0..3 {
                let v = got[at + c] as i32;
                assert!(
                    (v - want).abs() <= 1,
                    "pixel {x},{y} channel {c}: {v}, want {want}"
                );
            }
        }
    }
}

/// Decoded in hardware and in software, each frame through the app's own path.
#[cfg(target_os = "linux")]
#[test]
fn every_codec_looks_the_same_as_decoded_in_software() {
    if skip("every_codec_looks_the_same_as_decoded_in_software") {
        return;
    }
    let ten = "yuv420p10le";
    let x265 = ["-x265-params", "log-level=error"];
    let vpx = ["-deadline", "realtime", "-cpu-used", "8"];
    let mut used = 0;
    for (name, size, codec, format, more) in [
        ("h264.mp4", "1920x1080", "libx264", "yuv420p", &[][..]),
        ("h264_4k.mp4", "3840x2160", "libx264", "yuv420p", &[]),
        ("hevc.mp4", "1366x768", "libx265", "yuv420p", &x265),
        ("hevc10.mp4", "1920x1080", "libx265", ten, &x265),
        ("hevc10_4k.mp4", "3840x2160", "libx265", ten, &x265),
        ("vp9.webm", "1920x1080", "libvpx-vp9", "yuv420p", &vpx),
        ("vp9_odd.webm", "853x479", "libvpx-vp9", "yuv420p", &vpx),
        ("vp9_10.webm", "1920x1080", "libvpx-vp9", ten, &vpx),
        ("av1.mp4", "1920x1080", "libsvtav1", "yuv420p", &[]),
        ("av1_10.mkv", "1920x1080", "libsvtav1", ten, &[]),
    ] {
        let args = [&["-c:v", codec, "-pix_fmt", format, "-g", "12"], more].concat();
        used += u32::from(matches_software(name, size, &args));
    }
    assert!(used > 0, "no codec was decoded in hardware");
}

#[cfg(target_os = "linux")]
#[test]
fn only_the_picture_inside_the_cropping_is_shown() {
    if skip("only_the_picture_inside_the_cropping_is_shown") {
        return;
    }
    // Blurred, so that only a shifted picture differs, not the way chroma is scaled.
    let args = [
        "-vf",
        "gblur=sigma=6",
        "-x264-params",
        "crop-rect=64,32,16,8",
        "-pix_fmt",
        "yuv420p",
    ];
    assert!(matches_software("crop.mp4", "640x360", &args));
}

/// Sharp and without colour, so that being off by one pixel shows, and nothing else does.
#[cfg(target_os = "linux")]
#[test]
fn a_container_crop_is_exact_to_the_pixel() {
    use sharpcut_testmedia::{Cut, set_crop};
    if skip("a_container_crop_is_exact_to_the_pixel") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let grey = ["-vf", "hue=s=0"];
    let h264 = [&grey[..], &["-pix_fmt", "yuv420p"]].concat();
    let hevc = ["-c:v", "libx265", "-x265-params", "log-level=error"];
    let hevc10 = [&grey[..], &hevc, &["-pix_fmt", "yuv420p10le"]].concat();
    let coded = [&h264[..], &["-x264-params", "crop-rect=64,32,16,8"]].concat();
    let clips = [("h264", h264), ("hevc10", hevc10), ("coded", coded)];
    let clips = clips.map(|(name, args)| {
        let clip = make_clip_of(dir.path(), &format!("{name}.mkv"), "640x360", &args);
        (name, clip)
    });
    for (name, [top, bottom, left, right]) in [
        ("even", [4, 6, 8, 10]),
        ("odd", [3, 1, 5, 3]),
        ("left", [0, 0, 7, 0]),
        ("right and bottom", [0, 5, 0, 9]),
    ] {
        let cut = Cut {
            top,
            bottom,
            left,
            right,
        };
        for (codec, whole) in &clips {
            for container in ["mkv", "mp4"] {
                let clip = dir.path().join(format!("{codec} {name}.{container}"));
                set_crop(whole, &clip, cut);
                assert!(same_as_software(&clip, 1.0), "{codec} not in hardware");
            }
        }
    }
}

/// False when the GPU does not decode this stream.
#[cfg(target_os = "linux")]
fn matches_software(name: &str, size: &str, args: &[&str]) -> bool {
    let dir = tempfile::tempdir().unwrap();
    same_as_software(&make_clip_of(dir.path(), name, size, args), 1.5)
}

#[cfg(target_os = "linux")]
fn same_as_software(clip: &std::path::Path, limit: f64) -> bool {
    let _gpu_lock = gpu_lock();
    let name = clip.file_name().unwrap().to_string_lossy();
    let gpu = open_gpu().unwrap();
    let importer = create_importer(&gpu).unwrap();
    let (hard, hardware) = decode_all(clip, HwPreference::Auto);
    let (soft, _) = decode_all(clip, HwPreference::Off);
    assert_eq!(hard.len(), soft.len(), "{name}");
    let mut worst = 0.0f64;
    for (h, s) in hard.iter().zip(&soft) {
        let VideoPicture::Rgba {
            width,
            height,
            data,
        } = s
        else {
            panic!("expected Rgba");
        };
        let VideoPicture::Hardware(h) = h else {
            assert!(
                !hardware,
                "{name}: a hardware decoder gave a software picture"
            );
            eprintln!("{name}: not decoded in hardware");
            return false;
        };
        let tex = importer.import(h.as_ffmpeg()).unwrap();
        assert_eq!((tex.width(), tex.height()), (*width, *height), "{name}");
        let got = read_back(&gpu.device, &gpu.queue, &tex, *width, *height);
        let sum: u64 = got
            .iter()
            .zip(data)
            .map(|(a, b)| u64::from(a.abs_diff(*b)))
            .sum();
        worst = worst.max(sum as f64 / got.len() as f64);
    }
    eprintln!(
        "{name}: {} frames, worst mean difference {worst:.3}",
        hard.len()
    );
    assert!(worst < limit, "{name}: {worst}");
    true
}
