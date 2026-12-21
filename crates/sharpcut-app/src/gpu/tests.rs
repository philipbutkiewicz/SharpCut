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
    not(any(target_os = "macos", windows)),
    ignore = "needs a GPU with zero-copy video import, which this platform lacks"
)]
fn consecutive_frames_each_match_their_own_source() {
    let pixels = import_sequence(12);
    for (i, got) in pixels.iter().enumerate() {
        assert_solid_frame(got, i);
    }
}

#[test]
#[cfg_attr(
    not(any(target_os = "macos", windows)),
    ignore = "needs a GPU with zero-copy video import, which this platform lacks"
)]
#[should_panic(expected = "frame 1")]
fn solid_frame_assert_rejects_a_wrong_index() {
    let pixels = import_sequence(3);
    assert_solid_frame(&pixels[0], 1);
}

#[test]
#[cfg_attr(
    not(any(target_os = "macos", windows)),
    ignore = "needs a GPU with zero-copy video import, which this platform lacks"
)]
fn frames_beyond_the_importer_ring_each_match_their_own_source() {
    let pixels = import_sequence(3 * ENC.ring_hint);
    for (i, got) in pixels.iter().enumerate() {
        assert_solid_frame(got, i);
    }
}

#[test]
#[cfg_attr(
    not(any(target_os = "macos", windows)),
    ignore = "needs a GPU with zero-copy video import, which this platform lacks"
)]
fn solid_patches_8bit() {
    assert_patches(&imported_patches((W, H), false), (W, H));
}

#[test]
#[cfg_attr(
    not(any(target_os = "macos", windows)),
    ignore = "needs a GPU with zero-copy video import, which this platform lacks"
)]
fn solid_patches_10bit() {
    assert_patches(&imported_patches((W, H), true), (W, H));
}

#[test]
#[cfg_attr(
    not(any(target_os = "macos", windows)),
    ignore = "needs a GPU with zero-copy video import, which this platform lacks"
)]
fn hd_patches_use_bt709() {
    assert_patches(&imported_patches((1280, 720), false), (1280, 720));
}

#[test]
#[cfg_attr(
    not(any(target_os = "macos", windows)),
    ignore = "needs a GPU with zero-copy video import, which this platform lacks"
)]
fn the_matrix_follows_the_height_and_the_wrong_one_is_detected() {
    let sd = imported_patches((W, H), false);
    assert!(check_patches_with(&sd, (W, H), false).is_ok());
    assert!(check_patches_with(&sd, (W, H), true).is_err());
    let hd = imported_patches((1280, 720), false);
    assert!(check_patches_with(&hd, (1280, 720), true).is_ok());
    assert!(check_patches_with(&hd, (1280, 720), false).is_err());
}

#[test]
#[cfg_attr(
    not(any(target_os = "macos", windows)),
    ignore = "needs a GPU with zero-copy video import, which this platform lacks"
)]
fn zero_copy_matches_reference_8bit() {
    let dir = tempfile::tempdir().unwrap();
    check(&make_clip(dir.path(), "a.mp4", ENC.h264), false);
}

#[test]
#[cfg_attr(
    not(any(target_os = "macos", windows)),
    ignore = "needs a GPU with zero-copy video import, which this platform lacks"
)]
fn zero_copy_matches_reference_10bit() {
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
    not(any(target_os = "macos", windows)),
    ignore = "needs a GPU with zero-copy video import, which this platform lacks"
)]
fn full_range_patches_keep_their_colours() {
    for ten_bit in [false, true] {
        assert_full_range_patches(&imported((W, H), ten_bit, true), (W, H));
    }
}
