use std::path::{Path, PathBuf};
use std::process::Command;

use sharpcut_media::analyze::{Reading, Wants, analyze};
use sharpcut_media::export::Container;
use sharpcut_media::export::remux::remux;
use sharpcut_media::export::streams::probe_streams;
use sharpcut_media::thumb::{ThumbDecoder, decode_jpeg};
use sharpcut_media::transcode::*;
use sharpcut_media::{
    ContainerCrop, Demuxer, HwPreference, Rational, StreamKind, Timestamp, VideoDecoder,
    VideoPicture, capture_at, decode_frame_at, picture_at, probe, sample_pictures,
};
use sharpcut_testmedia::{Cut, EVEN_CUT, assert_no_border, assert_uncut, cropped_clip, ffmpeg_bin};

const SIZE: (u32, u32) = (318, 240);
const X264: &[&str] = &["-c:v", "libx264", "-crf", "4", "-pix_fmt", "yuv420p"];
const VP9: &[&str] = &[
    "-c:v",
    "libvpx-vp9",
    "-crf",
    "4",
    "-b:v",
    "0",
    "-cpu-used",
    "8",
    "-pix_fmt",
    "yuv420p",
];

fn at(ms: i64) -> Timestamp {
    Timestamp::new(ms, Rational::new(1, 1000))
}

fn clip(dir: &Path, name: &str) -> PathBuf {
    let codec = if name.ends_with("webm") { VP9 } else { X264 };
    cropped_clip(&dir.join(name), SIZE, EVEN_CUT, codec)
}

fn first_packet(d: &mut Demuxer) -> sharpcut_media::Packet {
    loop {
        let p = d.read().unwrap().unwrap();
        if p.kind == StreamKind::Video {
            return p;
        }
    }
}

fn played(path: &Path, hw: HwPreference) -> (u32, u32, Vec<u8>) {
    let mut d = Demuxer::open(path, None).unwrap();
    let tb = d.info().video.as_ref().unwrap().time_base;
    let mut dec = VideoDecoder::new(d.video_parameters(), tb, hw).unwrap();
    dec.set_download(true);
    dec.send(first_packet(&mut d)).unwrap();
    dec.drain();
    let picture = dec.receive().unwrap().unwrap().picture;
    assert_eq!(dec.uses_hardware(), hw == HwPreference::Auto);
    match picture {
        VideoPicture::Rgba {
            width,
            height,
            data,
        } => (width, height, data),
        VideoPicture::Hardware(_) => panic!("expected rgba"),
    }
}

fn thumbnail(path: &Path, height: u32) -> (u32, u32, Vec<u8>) {
    let mut d = Demuxer::open(path, None).unwrap();
    let packet = first_packet(&mut d);
    let mut thumbs = ThumbDecoder::new(d.video_parameters(), height).unwrap();
    decode_jpeg(&thumbs.jpeg(packet).unwrap()).unwrap()
}

fn job(input: &Path, output: &Path, container: Container) -> TranscodeJob {
    TranscodeJob {
        inputs: vec![InputSpec {
            path: input.into(),
            range: None,
        }],
        output: output.into(),
        container,
        video: VideoTarget {
            encoder: "libx264".into(),
            size: None,
            fps: None,
            scaler: Scaler::Bicubic,
            speed: Speed::Fast,
            rate: RateControl::Quality(95),
            hdr: HdrMode::Keep,
            deinterlace: false,
            filters: Default::default(),
            auto_deinterlace: false,
            display: None,
            stretch: false,
        },
        audio: AudioTarget::Drop,
        subtitles: false,
        chapters: Vec::new(),
        threads: 4,
        tracks: None,
        extras: None,
        planned: None,
    }
}

fn crop_of(path: &Path) -> ContainerCrop {
    probe(path).unwrap().video.unwrap().crop
}

fn even() -> ContainerCrop {
    ContainerCrop {
        top: EVEN_CUT.top,
        bottom: EVEN_CUT.bottom,
        left: EVEN_CUT.left,
        right: EVEN_CUT.right,
    }
}

#[test]
fn every_reader_shows_only_what_the_container_leaves() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["a.mp4", "a.mov", "a.mkv", "a.webm"] {
        let path = clip(dir.path(), name);
        let v = probe(&path).unwrap().video.unwrap();
        assert_eq!((v.width, v.height), SIZE, "{name}");
        assert_eq!(v.crop, even(), "{name}");
        let s = &probe_streams(&path).unwrap()[0];
        assert_eq!((s.width, s.height), SIZE, "{name}");

        let (w, h, rgba) = played(&path, HwPreference::Off);
        assert_eq!((w, h), SIZE, "{name}");
        assert_uncut(&rgba, SIZE, 4, name);

        let f = decode_frame_at(&path, at(500)).unwrap();
        assert_eq!((f.width, f.height), SIZE, "{name}");
        assert_uncut(&f.rgba, SIZE, 4, name);

        let c = capture_at(&path, at(500)).unwrap();
        assert_eq!((c.width, c.height), SIZE, "{name}");
        assert_uncut(&c.rgb, SIZE, 3, name);

        let p = picture_at(&path, 500).unwrap();
        assert_eq!((p.width, p.height), SIZE, "{name}");
        assert_uncut(&p.rgb, SIZE, 3, name);

        let (w, h, rgba) = thumbnail(&path, 240);
        assert_eq!((w, h), SIZE, "{name}");
        assert_uncut(&rgba, SIZE, 4, name);

        let mut seen = 0;
        sample_pictures(&path, 500, &|w, h| (w, h), &|| false, &mut |p| {
            assert_eq!((p.width, p.height), SIZE, "{name}");
            assert_uncut(&p.rgb, SIZE, 3, name);
            seen += 1;
            true
        })
        .unwrap();
        assert!(seen > 1, "{name}");

        let wants = Wants {
            video: true,
            audio: None,
        };
        let mut check = |r: Reading| {
            let Reading::Picture { luma, .. } = r else {
                return;
            };
            assert_eq!(luma.len(), 160 * 120, "{name}");
            let first = &luma[..160];
            assert!(first[..70].iter().all(|&v| v > 180), "{name}: {first:?}");
            assert!(first[90..].iter().all(|&v| v < 80), "{name}: {first:?}");
        };
        analyze(&path, wants, &mut check, &mut |_| {}, &|| false).unwrap();
    }
}

#[test]
fn a_transcode_has_the_cropped_picture_and_no_crop_left_to_apply() {
    let dir = tempfile::tempdir().unwrap();
    for (name, container) in [("a.mp4", Container::Mp4), ("a.mkv", Container::Mkv)] {
        let path = clip(dir.path(), name);
        let out = dir.path().join(format!("out.{}", container.ext()));
        transcode(&job(&path, &out, container), &|_| {}, &|| false).unwrap();
        assert_eq!(crop_of(&out), ContainerCrop::default(), "{name}");
        let (w, h, rgba) = played(&out, HwPreference::Off);
        assert_eq!((w, h), SIZE, "{name}");
        assert_uncut(&rgba, SIZE, 4, name);
    }
}

#[test]
fn a_join_crops_each_input_by_its_own_container() {
    let dir = tempfile::tempdir().unwrap();
    let first = clip(dir.path(), "a.mp4");
    let cut = Cut {
        top: 20,
        bottom: 0,
        left: 0,
        right: 2,
    };
    let second = cropped_clip(&dir.path().join("b.mkv"), SIZE, cut, X264);
    let out = dir.path().join("out.mp4");
    let mut job = job(&first, &out, Container::Mp4);
    job.inputs.push(InputSpec {
        path: second,
        range: None,
    });
    transcode(&job, &|_| {}, &|| false).unwrap();
    for ms in [500, 2500] {
        let f = decode_frame_at(&out, at(ms)).unwrap();
        assert_eq!((f.width, f.height), SIZE, "{ms}");
        assert_uncut(&f.rgba, SIZE, 4, &format!("at {ms}"));
    }
}

#[test]
fn a_stream_copy_keeps_the_whole_picture_and_the_crop() {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), "a.mkv");
    for container in [Container::Mp4, Container::Mov, Container::Mkv] {
        let out = dir.path().join(format!("copy.{}", container.ext()));
        remux(&path, &out, container, &[], &|_| {}, &|| false).unwrap();
        assert_eq!(crop_of(&out), even(), "{container:?}");
        assert_eq!(coded_size(&out), (336, 250), "{container:?}");
        let (_, _, rgba) = played(&out, HwPreference::Off);
        assert_uncut(&rgba, SIZE, 4, &format!("{container:?}"));
    }
}

fn coded_size(path: &Path) -> (i32, i32) {
    let params = probe_streams(path).unwrap().remove(0).params;
    // SAFETY: plain field reads of parameters that live as long as `params`.
    unsafe {
        let p = params.as_ptr();
        ((*p).width, (*p).height)
    }
}

#[test]
fn a_copy_into_ts_loses_the_crop_of_the_container() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["a.mkv", "a.mov", "a.mp4"] {
        let path = clip(dir.path(), name);
        for container in [Container::MpegTs, Container::M2ts] {
            let out = dir.path().join(format!("copy.{}", container.ext()));
            remux(&path, &out, container, &[], &|_| {}, &|| false).unwrap();
            assert_eq!(crop_of(&out), ContainerCrop::default(), "{name}");
            let (w, h, _) = played(&out, HwPreference::Off);
            assert_eq!((w, h), (336, 250), "{name} {container:?}");
        }
    }
}

#[test]
fn which_copies_lose_the_crop_of_the_container() {
    use Container::*;
    let dir = tempfile::tempdir().unwrap();
    for (encoder, containers) in [
        ("libx264", &[Mp4, Mov, Mkv, MpegTs, M2ts, Flv, Asf][..]),
        ("libvpx-vp9", &[WebM, Avi]),
        ("mpeg2video", &[MpegPs]),
        ("libvpx", &[Ogg]),
    ] {
        let args = ["-c:v", encoder, "-b:v", "4M", "-pix_fmt", "yuv420p"];
        let path = cropped_clip(
            &dir.path().join(format!("{encoder}.mkv")),
            SIZE,
            EVEN_CUT,
            &args,
        );
        for &container in containers {
            let out = dir.path().join(format!("{encoder}.{}", container.ext()));
            remux(&path, &out, container, &[], &|_| {}, &|| false).unwrap();
            let v = probe(&out).unwrap().video.unwrap();
            let keeps = matches!(container, Mp4 | Mov | Mkv | WebM);
            let size = if keeps { SIZE } else { (336, 250) };
            assert_eq!((v.width, v.height), size, "{container:?}");
            assert_eq!(v.crop != ContainerCrop::default(), keeps, "{container:?}");
        }
    }
}

#[test]
fn a_copy_into_ts_keeps_the_crop_of_the_stream() {
    let dir = tempfile::tempdir().unwrap();
    let x265 = ["-c:v", "libx265", "-crf", "4", "-pix_fmt", "yuv420p"];
    for (codec, encode, filter) in [
        ("h264", X264, "h264_metadata"),
        ("hevc", &x265[..], "hevc_metadata"),
    ] {
        let path = cropped_in_stream(dir.path(), codec, encode, filter);
        for container in [Container::MpegTs, Container::M2ts] {
            let out = dir.path().join(format!("{codec}.{}", container.ext()));
            remux(&path, &out, container, &[], &|_| {}, &|| false).unwrap();
            let (w, h, rgba) = played(&out, HwPreference::Off);
            assert_eq!((w, h), SIZE, "{codec} {container:?}");
            assert_uncut(&rgba, SIZE, 4, codec);
        }
    }
}

#[test]
fn the_crop_comes_before_the_rotation() {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), "a.mp4");
    let turned = dir.path().join("turned.mp4");
    let status = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-display_rotation", "-90", "-i"])
        .arg(&path)
        .args(["-c", "copy"])
        .arg(&turned)
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(crop_of(&turned), even());
    let c = capture_at(&turned, at(500)).unwrap();
    assert_eq!((c.width, c.height), (SIZE.1, SIZE.0));
    assert_no_border(&c.rgb, (c.width, c.height), 3, "capture");
    let (w, h, rgba) = thumbnail(&turned, 318);
    assert_eq!((w, h), (SIZE.1, SIZE.0));
    assert_no_border(&rgba, (w, h), 4, "thumbnail");
    let out = dir.path().join("out.mp4");
    transcode(&job(&turned, &out, Container::Mp4), &|_| {}, &|| false).unwrap();
    let (w, h, rgba) = played(&out, HwPreference::Off);
    assert_eq!((w, h), (SIZE.1, SIZE.0));
    assert_no_border(&rgba, (w, h), 4, "transcode");
}

#[test]
fn an_odd_crop_is_kept_to_the_pixel() {
    let dir = tempfile::tempdir().unwrap();
    let cut = Cut {
        top: 3,
        bottom: 5,
        left: 1,
        right: 2,
    };
    let size = (333, 242);
    // 4:4:4 has no chroma shared between the border and the picture.
    let x264 = ["-c:v", "libx264", "-crf", "4", "-pix_fmt", "yuv444p"];
    for name in ["a.mp4", "a.mkv"] {
        let path = cropped_clip(&dir.path().join(name), size, cut, &x264);
        let v = probe(&path).unwrap().video.unwrap();
        assert_eq!((v.width, v.height), size, "{name}");
        let (w, h, rgba) = played(&path, HwPreference::Off);
        assert_eq!((w, h), size, "{name}");
        assert_uncut(&rgba, size, 4, name);
    }
    // With 4:2:0 the luma is still exact.
    let path = cropped_clip(&dir.path().join("b.mp4"), size, cut, X264);
    let (w, h, rgba) = played(&path, HwPreference::Off);
    assert_eq!((w, h), size);
    let green = |x: u32| rgba[((h / 2 * w + x) * 4 + 1) as usize];
    assert!(green(0) > 160, "the border's column is shown");
    assert!(green(w / 2 - 1) > 160 && green(w / 2) < 96, "shifted");
}

/// The same picture, but cropped by the video stream itself.
fn cropped_in_stream(dir: &Path, codec: &str, encode: &[&str], filter: &str) -> PathBuf {
    let boxed = cropped_clip(
        &dir.join(format!("{codec}-boxed.mkv")),
        SIZE,
        EVEN_CUT,
        encode,
    );
    let stream = dir.join(format!("{codec}-stream.mkv"));
    // 336x250 is coded as 336x256.
    let crop = format!("{filter}=crop_top=4:crop_bottom=12:crop_left=8:crop_right=10");
    let status = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-i"])
        .arg(&boxed)
        .args(["-c", "copy", "-bsf:v", &crop])
        .arg(&stream)
        .status()
        .unwrap();
    assert!(status.success());
    let none = Cut {
        top: 0,
        bottom: 0,
        left: 0,
        right: 0,
    };
    let path = dir.join(format!("{codec}.mkv"));
    sharpcut_testmedia::set_crop(&stream, &path, none);
    assert_eq!(crop_of(&path), ContainerCrop::default());
    path
}

/// libavcodec leaves columns on the left for the sake of alignment unless told not to.
#[test]
fn a_crop_inside_the_stream_is_cut_to_the_pixel() {
    let dir = tempfile::tempdir().unwrap();
    let x265 = [
        "-c:v",
        "libx265",
        "-crf",
        "4",
        "-pix_fmt",
        "yuv420p",
        "-x265-params",
        "log-level=error",
    ];
    for (codec, encode, filter) in [
        ("h264", X264, "h264_metadata"),
        ("hevc", &x265[..], "hevc_metadata"),
    ] {
        let path = cropped_in_stream(dir.path(), codec, encode, filter);
        let v = probe(&path).unwrap().video.unwrap();
        assert_eq!((v.width, v.height), SIZE, "{codec}");

        let (w, h, rgba) = played(&path, HwPreference::Off);
        assert_eq!((w, h), SIZE, "{codec}");
        assert_uncut(&rgba, SIZE, 4, codec);

        // Scrubbing sets decoder flags of its own.
        let mut d = Demuxer::open(&path, None).unwrap();
        let tb = d.info().video.as_ref().unwrap().time_base;
        let mut dec = VideoDecoder::new(d.video_parameters(), tb, HwPreference::Off).unwrap();
        dec.set_low_latency(true).unwrap();
        dec.send(first_packet(&mut d)).unwrap();
        dec.drain();
        let VideoPicture::Rgba { width, height, .. } = dec.receive().unwrap().unwrap().picture
        else {
            panic!("expected rgba");
        };
        assert_eq!((width, height), SIZE, "{codec} scrubbing");

        let c = capture_at(&path, at(500)).unwrap();
        assert_eq!((c.width, c.height), SIZE, "{codec}");
        assert_uncut(&c.rgb, SIZE, 3, codec);

        let out = dir.path().join(format!("{codec}-out.mp4"));
        transcode(&job(&path, &out, Container::Mp4), &|_| {}, &|| false).unwrap();
        let (w, h, rgba) = played(&out, HwPreference::Off);
        assert_eq!((w, h), SIZE, "{codec}");
        assert_uncut(&rgba, SIZE, 4, codec);
    }
}

/// QuickTime sizes the track like the clean aperture, and may leave out the pixel aspect.
#[test]
fn a_track_as_large_as_its_crop_has_square_pixels() {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), "a.mov");
    let mut bytes = std::fs::read(&path).unwrap();
    let find = |b: &[u8], name: &[u8]| b.windows(4).position(|w| w == name);
    if let Some(i) = find(&bytes, b"pasp") {
        bytes[i..i + 4].copy_from_slice(b"free");
    }
    let tkhd = find(&bytes, b"tkhd").unwrap();
    // Version 0: width and height are the last eight of its 92 bytes.
    let size = tkhd - 4 + 84;
    bytes[size..size + 4].copy_from_slice(&(SIZE.0 << 16).to_be_bytes());
    bytes[size + 4..size + 8].copy_from_slice(&(SIZE.1 << 16).to_be_bytes());
    std::fs::write(&path, bytes).unwrap();
    let s = &probe_streams(&path).unwrap()[0];
    assert_eq!((s.width, s.height), SIZE);
    assert_eq!(s.display.sar, (1, 1));
}

/// Cropping HD below 720 rows does not make it SD.
#[test]
fn the_colour_matrix_follows_the_whole_picture() {
    let dir = tempfile::tempdir().unwrap();
    let cut = Cut {
        top: 60,
        bottom: 60,
        left: 0,
        right: 0,
    };
    let none = Cut {
        top: 0,
        bottom: 0,
        ..cut
    };
    let source = dir.path().join("green.mkv");
    let status = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-f", "lavfi", "-i"])
        .arg("color=0x20a040:s=1280x720:d=1")
        .args(X264)
        .arg(&source)
        .status()
        .unwrap();
    assert!(status.success());
    let [whole, cropped] = [("whole.mkv", none), ("cropped.mkv", cut)].map(|(name, cut)| {
        let path = dir.path().join(name);
        sharpcut_testmedia::set_crop(&source, &path, cut);
        path
    });
    let mut decoders = vec![HwPreference::Off];
    if cfg!(target_os = "macos") {
        decoders.push(HwPreference::Auto);
    }
    for hw in decoders {
        let (a, b) = (played(&whole, hw), played(&cropped, hw));
        assert_eq!((a.1, b.1), (720, 600));
        assert_eq!(a.2[..4], b.2[..4], "{hw:?}");
    }
    let (a, b) = (
        capture_at(&whole, at(0)).unwrap(),
        capture_at(&cropped, at(0)).unwrap(),
    );
    assert_eq!(a.rgb[..3], b.rgb[..3]);
}

#[cfg(target_os = "macos")]
#[test]
fn a_downloaded_hardware_frame_is_cropped_too() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["a.mp4", "a.mkv"] {
        let (w, h, rgba) = played(&clip(dir.path(), name), HwPreference::Auto);
        assert_eq!((w, h), SIZE, "{name}");
        assert_uncut(&rgba, SIZE, 4, name);
    }
}

/// Without the frame's properties the copy passes for limited range, and grey 48 for 37.
#[cfg(target_os = "macos")]
#[test]
fn a_downloaded_hardware_frame_keeps_its_colour_range() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("full.mp4");
    let status = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-f", "lavfi", "-i"])
        .arg("color=0x303030:s=320x240:d=1,scale=out_range=pc,format=yuv420p")
        .args(X264)
        .args(["-color_range", "pc"])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    for hw in [HwPreference::Off, HwPreference::Auto] {
        let (_, _, rgba) = played(&path, hw);
        let grey = rgba[0];
        assert!(grey.abs_diff(48) <= 1, "{hw:?}: {grey}");
    }
}
