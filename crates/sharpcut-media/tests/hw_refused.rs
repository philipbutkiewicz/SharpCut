//! In a process of its own: only one renderer can be registered.
#![cfg(target_os = "linux")]
mod cuda;
mod support;

use cuda::has_cuda;
use sharpcut_media::{
    Demuxer, HwFallback, HwPreference, MediaError, StreamKind, VideoDecoder, VideoPicture, hw,
};
use support::{Sample, generate, register_renderer};

fn open(path: &std::path::Path) -> (Demuxer, VideoDecoder) {
    let d = Demuxer::open(path, None).unwrap();
    let tb = d.info().video.as_ref().unwrap().time_base;
    let dec = VideoDecoder::new(d.video_parameters(), tb, HwPreference::Auto).unwrap();
    (d, dec)
}

fn first(d: &mut Demuxer, dec: &mut VideoDecoder) -> Result<VideoPicture, MediaError> {
    while let Some(p) = d.read().unwrap() {
        if p.kind != StreamKind::Video {
            continue;
        }
        dec.send(p)?;
        if let Some(f) = dec.receive()? {
            return Ok(f.picture);
        }
    }
    panic!("no picture");
}

// One test, as the order matters: nothing is registered at first.
#[test]
fn frames_that_cannot_be_drawn_are_decoded_in_software() {
    let s = generate(Sample::AvH264);
    let (mut d, mut dec) = open(&s.path);
    // Nothing draws yet, and only NVIDIA pictures are copied.
    let nvidia = has_cuda();
    assert_eq!(dec.uses_hardware(), nvidia);
    let refused = (!nvidia).then_some(HwFallback::Unsupported);
    assert_eq!(dec.fallback_reason(), refused);
    let picture = match first(&mut d, &mut dec) {
        Err(MediaError::HwFailed) if nvidia => {
            let (mut d, _) = open(&s.path);
            dec.reopen_software(d.video_parameters()).unwrap();
            first(&mut d, &mut dec)
        }
        other => other,
    };
    assert!(matches!(picture.unwrap(), VideoPicture::Rgba { .. }));

    if !register_renderer(false) {
        eprintln!("SKIPPED frames_that_cannot_be_drawn_are_decoded_in_software: no VAAPI device");
        return;
    }
    let other = c"/dev/dri/none".to_owned();
    assert_eq!(hw::set_renderer(other.clone(), |_| true), Err(other));
    let (mut d, mut dec) = open(&s.path);
    assert!(dec.uses_hardware());
    assert_eq!(first(&mut d, &mut dec).err(), Some(MediaError::HwFailed));
    assert!(!dec.uses_hardware());
    assert_eq!(dec.fallback_reason(), Some(HwFallback::Unsupported));
    let (mut d, _) = open(&s.path);
    dec.reopen_software(d.video_parameters()).unwrap();
    let picture = first(&mut d, &mut dec).unwrap();
    assert!(matches!(picture, VideoPicture::Rgba { .. }));
}
