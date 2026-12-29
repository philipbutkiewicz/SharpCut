//! In a process of its own: the fallback concerns every decoder.
#![cfg(windows)]

use sharpcut_app::gpu::{Gpu, create_importer};
use sharpcut_media::{Demuxer, HwPreference, StreamKind, VideoDecoder, VideoPicture};
use slint::wgpu_30::wgpu;

fn first_picture(clip: &std::path::Path) -> VideoPicture {
    let mut demux = Demuxer::open(clip, None).unwrap();
    let tb = demux.info().video.as_ref().unwrap().time_base;
    let mut dec = VideoDecoder::new(demux.video_parameters(), tb, HwPreference::Auto).unwrap();
    loop {
        match demux.read().unwrap() {
            Some(p) if p.kind == StreamKind::Video => dec.send(p).unwrap(),
            Some(_) => continue,
            None => dec.drain(),
        }
        if let Some(f) = dec.receive().unwrap() {
            return f.picture;
        }
    }
}

#[test]
fn an_adapter_that_cannot_draw_hardware_frames_gets_software_pictures() {
    let dir = tempfile::tempdir().unwrap();
    let clip = dir.path().join("clip.mp4");
    let made = std::process::Command::new(sharpcut_testmedia::ffmpeg_bin())
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:rate=30",
        ])
        .args(["-t", "1", "-c:v", "libx264", "-pix_fmt", "yuv420p"])
        .arg(&clip)
        .status();
    assert!(made.unwrap().success());
    if matches!(first_picture(&clip), VideoPicture::Rgba { .. }) {
        eprintln!("no hardware decoder here: the fallback changes nothing");
    }

    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::DX12,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
    // Without the texture features that hardware frames need.
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
    create_importer(&Gpu {
        instance,
        adapter,
        device,
        queue,
    });
    assert!(matches!(first_picture(&clip), VideoPicture::Rgba { .. }));
}
