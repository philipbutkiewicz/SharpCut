//! In a process of its own: no renderer may be registered, or VAAPI is used.
#![cfg(target_os = "linux")]
mod cuda;
mod support;

use std::path::Path;
use std::process::Command;

use cuda::has_cuda;
use sharpcut_media::{
    DecodedVideo, Demuxer, HwPreference, MediaError, StreamKind, VideoDecoder, VideoPicture,
};

fn open(path: &Path, hw: HwPreference) -> (Demuxer, VideoDecoder) {
    let d = Demuxer::open(path, None).unwrap();
    let tb = d.info().video.as_ref().unwrap().time_base;
    let dec = VideoDecoder::new(d.video_parameters(), tb, hw).unwrap();
    (d, dec)
}

fn decode(d: &mut Demuxer, dec: &mut VideoDecoder) -> Result<Vec<DecodedVideo>, MediaError> {
    let mut out = Vec::new();
    loop {
        let packet = d.read()?;
        let end = packet.is_none();
        match packet {
            Some(p) if p.kind != StreamKind::Video => continue,
            Some(p) => dec.send(p)?,
            None => dec.drain(),
        }
        while let Some(f) = dec.receive()? {
            out.push(f);
        }
        if end {
            return Ok(out);
        }
    }
}

fn ffmpeg(args: &[&str], out: &Path) {
    let mut command = Command::new(support::ffmpeg());
    command.args(["-v", "error"]).args(args).arg(out);
    assert!(command.status().unwrap().success(), "{out:?}");
}

fn rgba(f: &DecodedVideo) -> ((u32, u32), &[u8]) {
    match &f.picture {
        VideoPicture::Rgba {
            width,
            height,
            data,
        } => ((*width, *height), data),
        VideoPicture::Hardware(_) => panic!("a frame that was not copied"),
    }
}

#[test]
fn nvdec_yields_the_pictures_of_software_decoding() {
    if !has_cuda() {
        eprintln!("SKIPPED nvdec_yields_the_pictures_of_software_decoding: no NVIDIA card");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (eight, ten) = ("yuv420p", "yuv420p10le");
    for (name, (w, h), codec, format) in [
        ("h264.mp4", (1920, 1080), "libx264", eight),
        ("hevc10.mp4", (1920, 1080), "libx265", ten),
        ("vp9.webm", (1280, 720), "libvpx-vp9", eight),
        ("vp9_odd_width.webm", (853, 480), "libvpx-vp9", eight),
        ("vp9_odd_height.webm", (640, 479), "libvpx-vp9", eight),
        ("av1.mp4", (1280, 720), "libsvtav1", eight),
    ] {
        let path = dir.path().join(name);
        let source = format!("testsrc2=size=1280x720:rate=25:duration=2,scale={w}:{h}");
        let input = ["-f", "lavfi", "-i", &source];
        ffmpeg(
            &[&input[..], &["-c:v", codec, "-pix_fmt", format]].concat(),
            &path,
        );
        let software = |path: &Path| {
            let (mut d, mut dec) = open(path, HwPreference::Off);
            decode(&mut d, &mut dec).unwrap()
        };
        let mut expected = software(&path);
        let times: Vec<_> = expected.iter().map(|f| f.pts).collect();
        if format == eight {
            // The card stores chroma as NV12, which swscale turns into slightly other colours.
            let nv12 = dir.path().join("nv12.nut");
            let input = ["-y", "-i", path.to_str().unwrap()];
            ffmpeg(
                &[&input[..], &["-c:v", "rawvideo", "-pix_fmt", "nv12"]].concat(),
                &nv12,
            );
            expected = software(&nv12);
        }
        assert_eq!((times.len(), expected.len()), (50, 50), "{name}");

        let even = w % 2 == 0 && h % 2 == 0;
        let (mut d, mut hw) = open(&path, HwPreference::Auto);
        assert_eq!(hw.uses_hardware(), even, "{name}");
        if !even {
            continue;
        }
        let hard = match decode(&mut d, &mut hw) {
            // Which codecs a card has depends on its age.
            Err(MediaError::HwFailed) if codec != "libx264" => {
                eprintln!("{name}: refused by the card");
                continue;
            }
            other => other.unwrap_or_else(|e| panic!("{name}: {e:?}")),
        };
        assert_eq!(hard.len(), 50, "{name}");
        for ((time, expected), hard) in times.iter().zip(&expected).zip(&hard) {
            assert_eq!(*time, hard.pts, "{name}");
            assert_eq!(rgba(hard).0, (w, h), "{name}");
            assert!(rgba(expected) == rgba(hard), "{name} at {:?}", hard.pts);
        }
        eprintln!("{name}: the same in hardware");
    }
}
