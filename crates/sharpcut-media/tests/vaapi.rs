//! Needs a GPU: passes with a note where no VAAPI encoder is found.
#![cfg(target_os = "linux")]

use std::path::Path;
use std::process::Command;

use sharpcut_media::export::Container;
use sharpcut_media::transcode::*;
use sharpcut_testmedia::{Kind, ffmpeg_bin, generate, inspect};

fn found() -> Vec<EncoderInfo> {
    let mut list = detect_encoders(true);
    list.retain(|e| e.name.ends_with("_vaapi"));
    if list.is_empty() {
        println!("SKIPPED: no VAAPI encoder");
    }
    list
}

fn ffmpeg(args: &[&str]) -> String {
    let out = Command::new(ffmpeg_bin())
        .args(["-hide_banner", "-y"])
        .args(args)
        .output()
        .expect("run ffmpeg");
    let log = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{args:?}: {log}");
    log
}

fn source(dir: &Path, name: &str, format: &str) -> String {
    let filter = format!("noise=alls=6:allf=t,format={format}");
    clip(dir, name, 4, &filter)
}

fn clip(dir: &Path, name: &str, secs: u32, filter: &str) -> String {
    let path = dir.join(name).to_str().unwrap().to_string();
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        &format!("testsrc2=s=1920x1080:r=30:d={secs}"),
        "-vf",
        filter,
        "-c:v",
        "ffv1",
        &path,
    ]);
    path
}

fn job(input: &str, output: &Path, encoder: &str, rate: RateControl) -> TranscodeJob {
    TranscodeJob {
        inputs: vec![InputSpec {
            path: input.into(),
            range: None,
        }],
        output: output.into(),
        container: Container::Mp4,
        video: VideoTarget {
            encoder: encoder.into(),
            size: None,
            fps: None,
            scaler: Scaler::Bicubic,
            speed: Speed::Medium,
            rate,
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

fn psnr(a: &Path, b: &str) -> f64 {
    compare(a, b, &[]).0
}

/// Average and worst picture. `seek` goes before both inputs; a file without an
/// index loses pictures even with `-ss 0`.
fn compare(a: &Path, b: &str, seek: &[&str]) -> (f64, f64) {
    let mut args = seek.to_vec();
    args.extend(["-i", a.to_str().unwrap()]);
    args.extend(seek);
    args.extend(["-i", b]);
    args.extend([
        "-lavfi",
        "[0:v]settb=1/30,setpts=N[a];[1:v]settb=1/30,setpts=N[b];[a][b]psnr",
        "-f",
        "null",
        "-",
    ]);
    let log = ffmpeg(&args);
    let line = &log[log.rfind("average:").expect("a result")..];
    let value = |key: &str| {
        let at = line.find(key).expect("a value") + key.len();
        let text = line[at..].split_whitespace().next().unwrap();
        text.parse::<f64>().unwrap()
    };
    (value("average:"), value("min:"))
}

fn key_frames(path: &Path) -> usize {
    let mut input = ffmpeg_next::format::input(path).unwrap();
    input.packets().filter(|(_, p)| p.is_key()).count()
}

/// A key frame every 5 s: the headers in the file must fit the later ones too.
#[test]
fn later_key_frames_decode_in_every_container() {
    let list = found();
    if list.is_empty() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let eight = clip(dir.path(), "8.mkv", 12, "format=yuv420p");
    let ten = clip(dir.path(), "10.mkv", 12, "format=yuv420p10le");
    for e in &list {
        let last = match e.codec {
            VideoCodec::Av1 => &[Container::WebM][..],
            VideoCodec::Hevc => &[Container::Mov, Container::MpegTs],
            _ => &[Container::Mov, Container::MpegTs, Container::Flv],
        };
        for (input, deep) in [(&eight, false), (&ten, true)] {
            if deep && !e.ten_bit {
                continue;
            }
            for &container in [Container::Mp4, Container::Mkv].iter().chain(last) {
                let what = format!("{} deep={deep} {container:?}", e.name);
                let ext = format!("{container:?}").to_lowercase();
                let out = dir.path().join(format!("out.{ext}"));
                let mut j = job(input, &out, &e.name, RateControl::Quality(70));
                j.container = container;
                let stats = transcode(&j, &|_| {}, &|| false)
                    .unwrap_or_else(|err| panic!("{what}: {err:?}"));
                assert_eq!(stats.frames, 360, "{what}");
                let f = inspect(&out);
                assert_eq!((f.decode_errors, f.dts_errors), (0, 0), "{what}");
                assert_eq!(f.video_pts_us.len(), 360, "{what}");
                assert_eq!(key_frames(&out), 3, "{what}");
                let (average, min) = compare(&out, input, &[]);
                println!("{what}: {average:.1} dB, worst picture {min:.1}");
                assert!(min > 30.0, "{what}: {min} dB");
                // These have no index to seek by.
                if !matches!(container, Container::MpegTs | Container::Flv) {
                    let (average, min) = compare(&out, input, &["-ss", "5"]);
                    println!("{what} from the second key frame: {average:.1} dB, {min:.1}");
                    assert!(min > 30.0, "{what}: {min} dB from 5 s");
                }
            }
        }
    }
}

#[test]
fn full_hd_comes_out_whole_and_close_to_the_source() {
    let dir = tempfile::tempdir().unwrap();
    let list = found();
    if list.is_empty() {
        return;
    }
    let eight = source(dir.path(), "8.mkv", "yuv420p");
    let ten = source(dir.path(), "10.mkv", "yuv420p10le");
    let rates = [
        RateControl::Quality(70),
        RateControl::Bitrate {
            kbps: 12_000,
            two_pass: false,
        },
    ];
    let mut software = Vec::new();
    for (name, codec) in [
        ("libx264", VideoCodec::H264),
        ("libx265", VideoCodec::Hevc),
        ("libsvtav1", VideoCodec::Av1),
    ] {
        if ffmpeg_next::encoder::find_by_name(name).is_some() {
            let out = dir.path().join("software.mp4");
            let j = job(&eight, &out, name, rates[0]);
            transcode(&j, &|_| {}, &|| false).unwrap_or_else(|err| panic!("{name}: {err:?}"));
            let db = psnr(&out, &eight);
            let kbps = std::fs::metadata(&out).unwrap().len() * 8 / 4000;
            println!("{name}: {db:.1} dB, {kbps} kbps");
            software.push((codec, db));
        }
    }
    for e in &list {
        for (input, deep) in [(&eight, false), (&ten, true)] {
            if deep && !e.ten_bit {
                continue;
            }
            for rate in rates {
                let what = format!("{} deep={deep} {rate:?}", e.name);
                let out = dir.path().join("out.mp4");
                let stats = transcode(&job(input, &out, &e.name, rate), &|_| {}, &|| false)
                    .unwrap_or_else(|err| panic!("{what}: {err:?}"));
                assert_eq!(stats.frames, 120, "{what}");
                let f = inspect(&out);
                assert_eq!((f.decode_errors, f.dts_errors), (0, 0), "{what}");
                assert_eq!(f.video_pts_us.len(), 120, "{what}");
                // Fails when the shown size is not the source's.
                let db = psnr(&out, input);
                let kbps = std::fs::metadata(&out).unwrap().len() * 8 / 4000;
                println!("{what}: {db:.1} dB, {kbps} kbps");
                let least = software
                    .iter()
                    .find(|(c, _)| *c == e.codec)
                    .map_or(30.0, |(_, db)| db - 3.0);
                assert!(db > least, "{what}: {db} dB, software less 3 is {least}");
            }
        }
    }
}

#[test]
fn hdr_keeps_its_tags() {
    let dir = tempfile::tempdir().unwrap();
    let src = generate(Kind::Hdr10Hevc10, sharpcut_testmedia::Cont::Mkv);
    for e in found().iter().filter(|e| e.ten_bit) {
        let out = dir.path().join("out.mp4");
        let input = src.path.to_str().unwrap();
        transcode(
            &job(input, &out, &e.name, RateControl::default()),
            &|_| {},
            &|| false,
        )
        .unwrap_or_else(|err| panic!("{}: {err:?}", e.name));
        let (from, to) = (inspect(&src.path), inspect(&out));
        assert_eq!(from.hdr, to.hdr, "{}", e.name);
        assert_eq!(from.video_pts_us.len(), to.video_pts_us.len(), "{}", e.name);
    }
}
