#![cfg(any(target_os = "macos", target_os = "windows"))]
mod support;

use std::process::Command;

use sharpcut_media::vdec::{DecodedVideo, VideoDecoder, VideoPicture};
use sharpcut_media::{Demuxer, HwFallback, HwPreference, StreamKind};
use support::{Sample, generate};

fn open(path: &std::path::Path, hw: HwPreference) -> (Demuxer, VideoDecoder) {
    let d = Demuxer::open(path, None).unwrap();
    let tb = d.info().video.as_ref().unwrap().time_base;
    let dec = VideoDecoder::new(d.video_parameters(), tb, hw).unwrap();
    (d, dec)
}

fn decode(d: &mut Demuxer, dec: &mut VideoDecoder, limit: usize) -> Vec<DecodedVideo> {
    let mut out = Vec::new();
    while let Some(p) = d.read().unwrap() {
        if p.kind != StreamKind::Video {
            continue;
        }
        dec.send(p).unwrap();
        while let Some(f) = dec.receive().unwrap() {
            out.push(f);
        }
        if out.len() >= limit {
            break;
        }
    }
    if out.len() < limit {
        dec.drain();
        while let Some(f) = dec.receive().unwrap() {
            out.push(f);
        }
    }
    out.truncate(limit);
    out
}

fn is_rgba(f: &DecodedVideo) -> bool {
    matches!(f.picture, VideoPicture::Rgba { .. })
}

fn rgba(p: &VideoPicture) -> &[u8] {
    match p {
        VideoPicture::Rgba { data, .. } => data,
        VideoPicture::Hardware(_) => panic!("expected rgba"),
    }
}

#[test]
fn auto_uses_hardware_and_yields_hardware_frames() {
    let s = generate(Sample::AvH264);
    let (mut d, mut dec) = open(&s.path, HwPreference::Auto);
    if cfg!(not(target_os = "macos")) && !dec.uses_hardware() {
        eprintln!(
            "SKIPPED auto_uses_hardware_and_yields_hardware_frames: no hardware device (fallback {:?})",
            dec.fallback_reason()
        );
        return;
    }
    assert!(dec.uses_hardware());
    assert_eq!(dec.fallback_reason(), None);
    let frames = decode(&mut d, &mut dec, 20);
    assert_eq!(frames.len(), 20);
    assert!(
        frames
            .iter()
            .all(|f| matches!(f.picture, VideoPicture::Hardware(_)))
    );
    assert!(dec.uses_hardware());
}

#[test]
fn download_matches_software_pts_and_pixels() {
    let s = generate(Sample::AvH264);
    let (mut d, mut sw) = open(&s.path, HwPreference::Off);
    assert!(!sw.uses_hardware());
    let soft = decode(&mut d, &mut sw, 20);
    let (mut d, mut hw) = open(&s.path, HwPreference::Auto);
    hw.set_download(true);
    let hard = decode(&mut d, &mut hw, 20);
    assert!(hw.uses_hardware());
    assert_eq!(soft.len(), 20);
    assert_eq!(hard.len(), 20);
    for (a, b) in soft.iter().zip(&hard) {
        assert_eq!(a.pts, b.pts);
        let (x, y) = (rgba(&a.picture), rgba(&b.picture));
        assert_eq!(x.len(), y.len());
        let sum: u64 = x.iter().zip(y).map(|(p, q)| p.abs_diff(*q) as u64).sum();
        let mean = sum as f64 / x.len() as f64;
        assert!(mean < 6.0, "mean abs diff {mean}");
    }
}

#[test]
fn off_does_not_use_hardware() {
    let s = generate(Sample::AvH264);
    let (mut d, mut dec) = open(&s.path, HwPreference::Off);
    assert!(!dec.uses_hardware());
    assert_eq!(dec.fallback_reason(), None);
    assert!(decode(&mut d, &mut dec, 5).iter().all(is_rgba));
}

#[test]
fn unsupported_stream_falls_back_and_still_decodes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("yuv444.mp4");
    let status = Command::new(support::ffmpeg())
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args([
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:rate=25:duration=2",
        ])
        .args(["-c:v", "libx264", "-pix_fmt", "yuv444p"])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    let (mut d, mut dec) = open(&path, HwPreference::Auto);
    assert!(!dec.uses_hardware());
    assert_eq!(dec.fallback_reason(), Some(HwFallback::Unsupported));
    let frames = decode(&mut d, &mut dec, 10);
    assert_eq!(frames.len(), 10);
    assert!(frames.iter().all(is_rgba));
}

#[test]
fn reopen_software_rebuilds_in_software() {
    let s = generate(Sample::AvH264);
    let (mut d, mut dec) = open(&s.path, HwPreference::Auto);
    assert!(dec.uses_hardware());
    dec.reopen_software(d.video_parameters()).unwrap();
    assert!(!dec.uses_hardware());
    assert!(decode(&mut d, &mut dec, 5).iter().all(is_rgba));
}
