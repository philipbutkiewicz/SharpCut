mod support;

use sharpcut_media::vdec::{DecodedVideo, VideoDecoder, VideoPicture};
use sharpcut_media::{Demuxer, HwPreference, StreamKind, Timestamp};
use support::{Sample, generate};

fn decoder_for(d: &Demuxer) -> VideoDecoder {
    let tb = d.info().video.as_ref().unwrap().time_base;
    VideoDecoder::new(d.video_parameters(), tb, HwPreference::Off).unwrap()
}

fn pump(dec: &mut VideoDecoder, out: &mut Vec<DecodedVideo>) {
    while let Some(f) = dec.receive().unwrap() {
        out.push(f);
    }
}

fn decode_all(
    d: &mut Demuxer,
    dec: &mut VideoDecoder,
    mutate: impl Fn(usize, &mut sharpcut_media::Packet),
) -> Vec<DecodedVideo> {
    let mut out = Vec::new();
    let mut n = 0;
    while let Some(mut p) = d.read().unwrap() {
        if p.kind != StreamKind::Video {
            continue;
        }
        mutate(n, &mut p);
        n += 1;
        dec.send(p).unwrap();
        pump(dec, &mut out);
    }
    dec.drain();
    pump(dec, &mut out);
    out
}

#[test]
fn sequential_decode_yields_150_frames_with_increasing_pts() {
    let s = generate(Sample::AvH264);
    let mut d = Demuxer::open(&s.path, None).unwrap();
    let mut dec = decoder_for(&d);
    let frames = decode_all(&mut d, &mut dec, |_, _| {});
    assert_eq!(frames.len(), 150);
    assert!(frames.windows(2).all(|w| w[0].pts < w[1].pts));
    assert_eq!(dec.skipped(), 0);
    match &frames[0].picture {
        VideoPicture::Rgba {
            width,
            height,
            data,
        } => {
            assert_eq!(data.len(), (*width * *height * 4) as usize);
        }
        _ => panic!("expected rgba"),
    }
}

#[test]
fn flush_then_seek_decodes_keyframe_first() {
    let s = generate(Sample::AvH264);
    let mut d = Demuxer::open(&s.path, None).unwrap();
    let mut dec = decoder_for(&d);
    let mut out = Vec::new();
    for _ in 0..40 {
        let p = d.read().unwrap().unwrap();
        if p.kind == StreamKind::Video {
            dec.send(p).unwrap();
            pump(&mut dec, &mut out);
        }
    }
    dec.flush();
    let target = Timestamp::new(3, sharpcut_media::Rational::new(1, 1));
    d.seek_to_keyframe(target).unwrap();
    let mut first_key = None;
    let mut got = Vec::new();
    while got.is_empty() {
        let p = d.read().unwrap().expect("packet");
        if p.kind != StreamKind::Video {
            continue;
        }
        if first_key.is_none() {
            assert!(p.keyframe);
            first_key = p.pts;
        }
        dec.send(p).unwrap();
        pump(&mut dec, &mut got);
    }
    dec.drain();
    pump(&mut dec, &mut got);
    assert_eq!(got[0].pts, first_key.unwrap());
}

#[test]
fn vfr_frames_come_in_presentation_order() {
    let s = generate(Sample::Vfr);
    let mut d = Demuxer::open(&s.path, None).unwrap();
    let mut dec = decoder_for(&d);
    let frames = decode_all(&mut d, &mut dec, |_, _| {});
    assert!(frames.len() > 10);
    assert!(frames.windows(2).all(|w| w[0].pts < w[1].pts));
}

#[test]
fn a_frame_without_timestamps_is_kept_in_order() {
    let s = generate(Sample::AvH264);
    let mut d = Demuxer::open(&s.path, None).unwrap();
    let mut dec = decoder_for(&d);
    let frames = decode_all(&mut d, &mut dec, |n, p| {
        if n == 60 {
            p.pts = None;
            p.dts = None;
        }
    });
    assert_eq!(dec.skipped(), 0);
    assert_eq!(frames.len(), 150);
    assert!(frames.windows(2).all(|w| w[0].pts < w[1].pts));
}

fn solid_yuv_clip(dir: &std::path::Path, w: u32, h: u32) -> std::path::PathBuf {
    let out = dir.join(format!("solid{h}.mp4"));
    let src = format!("nullsrc=s={w}x{h}:r=25,format=yuv420p,geq=lum=81:cb=90:cr=240");
    let status = std::process::Command::new(support::ffmpeg())
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
        ])
        .arg(src)
        .args(["-frames:v", "3", "-c:v", "libx264", "-pix_fmt", "yuv420p"])
        .arg(&out)
        .status()
        .unwrap();
    assert!(status.success());
    out
}

fn centre_pixel(path: &std::path::Path) -> [u8; 4] {
    let mut d = Demuxer::open(path, None).unwrap();
    let mut dec = decoder_for(&d);
    let frames = decode_all(&mut d, &mut dec, |_, _| {});
    match &frames[0].picture {
        VideoPicture::Rgba {
            width,
            height,
            data,
        } => {
            let i = ((height / 2 * width + width / 2) * 4) as usize;
            [data[i], data[i + 1], data[i + 2], data[i + 3]]
        }
        _ => panic!("expected rgba"),
    }
}

fn expected(kr: f64, kb: f64) -> [f64; 3] {
    let y = (81.0 - 16.0) * 255.0 / 219.0;
    let cb = (90.0 - 128.0) * 255.0 / 224.0;
    let cr = (240.0 - 128.0) * 255.0 / 224.0;
    let r = y + 2.0 * (1.0 - kr) * cr;
    let b = y + 2.0 * (1.0 - kb) * cb;
    let g = (y - kr * r - kb * b) / (1.0 - kr - kb);
    [r, g, b].map(|v| v.clamp(0.0, 255.0))
}

fn assert_close(px: [u8; 4], want: [f64; 3], label: &str) {
    for c in 0..3 {
        assert!(
            (px[c] as f64 - want[c]).abs() <= 3.0,
            "{label}: got {px:?}, want {want:?}"
        );
    }
    assert_eq!(px[3], 255);
}

#[test]
fn colourspace_follows_height_rule() {
    let dir = tempfile::tempdir().unwrap();
    let hd = centre_pixel(&solid_yuv_clip(dir.path(), 1280, 720));
    let sd = centre_pixel(&solid_yuv_clip(dir.path(), 640, 360));
    assert_close(hd, expected(0.2126, 0.0722), "720p is bt709");
    assert_close(sd, expected(0.299, 0.114), "360p is bt601");
}

#[test]
fn receive_after_drain_stays_none() {
    let s = generate(Sample::AvH264);
    let mut d = Demuxer::open(&s.path, None).unwrap();
    let mut dec = decoder_for(&d);
    decode_all(&mut d, &mut dec, |_, _| {});
    assert!(dec.receive().unwrap().is_none());
    assert!(dec.receive().unwrap().is_none());
}

fn packets_until_first_frame(d: &mut Demuxer, dec: &mut VideoDecoder) -> usize {
    let mut sent = 0;
    loop {
        let p = d.read().unwrap().expect("packet");
        if p.kind != StreamKind::Video {
            continue;
        }
        dec.send(p).unwrap();
        sent += 1;
        if dec.receive().unwrap().is_some() {
            return sent;
        }
        assert!(sent < 40, "no frame after {sent} packets");
    }
}

#[test]
fn low_latency_needs_fewer_packets_for_the_first_frame() {
    let s = generate(Sample::AvH264);
    let first_frame = |low: bool| {
        let mut d = Demuxer::open(&s.path, None).unwrap();
        let mut dec = decoder_for(&d);
        dec.set_low_latency(low).unwrap();
        d.seek_to_keyframe(Timestamp::new(3, sharpcut_media::Rational::new(1, 1)))
            .unwrap();
        packets_until_first_frame(&mut d, &mut dec)
    };
    let (normal, low) = (first_frame(false), first_frame(true));
    println!("packets to first frame: normal {normal}, low latency {low}");
    assert!(low < normal, "{low} vs {normal}");
}

#[test]
fn leaving_low_latency_restores_ordered_decoding_of_the_whole_clip() {
    let s = generate(Sample::AvH264);
    let mut d = Demuxer::open(&s.path, None).unwrap();
    let mut dec = decoder_for(&d);
    dec.set_low_latency(true).unwrap();
    dec.set_low_latency(false).unwrap();
    dec.set_low_latency(false).unwrap();
    let frames = decode_all(&mut d, &mut dec, |_, _| {});
    assert_eq!(frames.len(), 150);
    assert!(frames.windows(2).all(|w| w[0].pts < w[1].pts));
}

#[test]
fn low_latency_keeps_the_colour_conversion() {
    let s = generate(Sample::AvH264);
    let centre = |low: bool| {
        let mut d = Demuxer::open(&s.path, None).unwrap();
        let mut dec = decoder_for(&d);
        dec.set_low_latency(low).unwrap();
        let frames = decode_all(&mut d, &mut dec, |_, _| {});
        match &frames[10].picture {
            VideoPicture::Rgba { data, .. } => data[..64].to_vec(),
            _ => panic!("expected rgba"),
        }
    };
    assert_eq!(centre(false), centre(true));
}

#[test]
fn low_latency_toggle_keeps_the_scaler_and_flush_state() {
    let s = generate(Sample::AvH264);
    let mut d = Demuxer::open(&s.path, None).unwrap();
    let mut dec = decoder_for(&d);
    let mut out = Vec::new();
    for _ in 0..30 {
        let p = d.read().unwrap().unwrap();
        if p.kind == StreamKind::Video {
            dec.send(p).unwrap();
            pump(&mut dec, &mut out);
        }
    }
    dec.set_low_latency(true).unwrap();
    assert!(
        dec.receive().unwrap().is_none(),
        "frames survived the switch"
    );
    d.seek_to_keyframe(Timestamp::new(2, sharpcut_media::Rational::new(1, 1)))
        .unwrap();
    let n = packets_until_first_frame(&mut d, &mut dec);
    assert!(n <= 3, "{n} packets");
}

#[test]
fn a_frame_with_only_a_decode_time_is_kept() {
    let s = generate(Sample::AvH264);
    let mut d = Demuxer::open(&s.path, None).unwrap();
    let mut dec = decoder_for(&d);
    let frames = decode_all(&mut d, &mut dec, |n, p| {
        if n == 60 {
            p.pts = None;
        }
    });
    assert_eq!(frames.len(), 150);
}

#[test]
fn packets_that_stay_invalid_are_an_error() {
    let s = generate(Sample::AvH264);
    let mut d = Demuxer::open(&s.path, None).unwrap();
    let mut dec = decoder_for(&d);
    let mut failed = false;
    while let Some(p) = d.read().unwrap() {
        if p.kind == StreamKind::Audio && dec.send(p).is_err() {
            failed = true;
            break;
        }
    }
    assert!(failed);
}
