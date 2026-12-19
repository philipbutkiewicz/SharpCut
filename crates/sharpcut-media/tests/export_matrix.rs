//! `check_stream` must agree with what muxing and reading back really does.

use sharpcut_testmedia::ffmpeg_bin;
use std::path::{Path, PathBuf};
use std::process::Command;

use ffmpeg_next as ff;
use sharpcut_media::export::containers::{Compat, check_stream, offered_containers};
use sharpcut_media::export::mux::{Muxer, OutputStreamSpec};
use sharpcut_media::export::{Container, StreamType};
use sharpcut_media::{MediaError, Rational};

/// A minimal PGS track, the only way to get the CLI to produce bitmap subtitles.
fn pgs() -> Vec<u8> {
    fn seg(out: &mut Vec<u8>, pts: u32, kind: u8, body: &[u8]) {
        out.extend_from_slice(b"PG");
        out.extend_from_slice(&pts.to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes());
        out.push(kind);
        out.extend_from_slice(&(body.len() as u16).to_be_bytes());
        out.extend_from_slice(body);
    }
    let mut out = Vec::new();
    let (w, h) = (320u16.to_be_bytes(), 180u16.to_be_bytes());
    for (n, pts) in [(0u8, 45_000u32), (2, 135_000)] {
        let show = n == 0;
        let mut pcs = [&w[..], &h[..], &[0x10, 0, n, 0x80, 0, 0, u8::from(show)]].concat();
        if show {
            pcs.extend_from_slice(&[0, 0, 0, 0, 0, 10, 0, 10]);
        }
        seg(&mut out, pts, 0x16, &pcs);
        seg(&mut out, pts, 0x17, &[1, 0, 0, 10, 0, 10, 0, 16, 0, 2]);
        if show {
            seg(&mut out, pts, 0x14, &[0, 0, 1, 235, 128, 128, 255]);
            let mut rle = Vec::new();
            for _ in 0..2 {
                rle.extend_from_slice(&[1; 16]);
                rle.extend_from_slice(&[0, 0]);
            }
            let len = (rle.len() + 4) as u32;
            let mut ods = vec![0, 0, 0, 0xC0];
            ods.extend_from_slice(&len.to_be_bytes()[1..]);
            ods.extend_from_slice(&[0, 16, 0, 2]);
            ods.extend_from_slice(&rle);
            seg(&mut out, pts, 0x15, &ods);
        }
        seg(&mut out, pts, 0x80, &[]);
    }
    out
}

const VIDEO: &str = "testsrc2=size=320x180:rate=25:duration=1";
const AUDIO: &str = "sine=frequency=440:sample_rate=48000:duration=1";

/// (kind, file name, encoder args)
const SOURCES: &[(StreamType, &str, &[&str])] = &[
    (StreamType::Video, "h264.mkv", &["libx264"]),
    (StreamType::Video, "h264.ts", &["libx264"]),
    (StreamType::Video, "hevc.mkv", &["libx265"]),
    (StreamType::Video, "mpeg1.mkv", &["mpeg1video"]),
    (StreamType::Video, "mpeg2.mkv", &["mpeg2video"]),
    (StreamType::Video, "mpeg4.mkv", &["mpeg4"]),
    (StreamType::Video, "vp8.mkv", &["libvpx"]),
    (StreamType::Video, "vp9.mkv", &["libvpx-vp9"]),
    (StreamType::Video, "av1.mkv", &["libsvtav1"]),
    (StreamType::Video, "prores.mkv", &["prores_ks"]),
    (StreamType::Video, "ffv1.mkv", &["ffv1"]),
    (StreamType::Video, "mjpeg.mkv", &["mjpeg"]),
    (StreamType::Video, "png.mkv", &["png"]),
    (StreamType::Video, "wmv2.mkv", &["wmv2"]),
    (StreamType::Video, "flv1.mkv", &["flv"]),
    (StreamType::Audio, "aac.mkv", &["aac"]),
    (StreamType::Audio, "aac.ts", &["aac"]),
    (StreamType::Audio, "ac3.mkv", &["ac3"]),
    (StreamType::Audio, "eac3.mkv", &["eac3"]),
    (StreamType::Audio, "mp2.mkv", &["mp2"]),
    (StreamType::Audio, "mp3.mkv", &["libmp3lame"]),
    (StreamType::Audio, "opus.mkv", &["libopus"]),
    (StreamType::Audio, "vorbis.mkv", &["vorbis"]),
    (StreamType::Audio, "flac.mkv", &["flac"]),
    (StreamType::Audio, "alac.mkv", &["alac"]),
    (StreamType::Audio, "truehd.mkv", &["truehd"]),
    (StreamType::Audio, "truehd.ts", &["truehd"]),
    (StreamType::Audio, "mlp.mkv", &["mlp"]),
    (StreamType::Audio, "dts.mkv", &["dca"]),
    (StreamType::Audio, "s16le.mkv", &["pcm_s16le"]),
    (StreamType::Audio, "s24le.mkv", &["pcm_s24le"]),
    (StreamType::Audio, "wmav2.mkv", &["wmav2"]),
    (StreamType::Subtitle, "srt.mkv", &["srt"]),
    (StreamType::Subtitle, "ass.mkv", &["ass"]),
    (StreamType::Subtitle, "webvtt.mkv", &["webvtt"]),
    (StreamType::Subtitle, "movtext.mp4", &["mov_text"]),
    (StreamType::Subtitle, "pgs.mkv", &["copy"]),
    (StreamType::Subtitle, "dvdsub.mkv", &["dvdsub"]),
    (StreamType::Subtitle, "dvbsub.mkv", &["dvbsub"]),
];

fn generate(bin: &Path, dir: &Path, kind: StreamType, name: &str, enc: &str) -> Option<PathBuf> {
    let out = dir.join(name);
    let mut cmd = Command::new(bin);
    cmd.args(["-hide_banner", "-loglevel", "error", "-y"]);
    match kind {
        StreamType::Video => cmd.args(["-f", "lavfi", "-i", VIDEO, "-c:v", enc]),
        StreamType::Audio => cmd.args(["-f", "lavfi", "-i", AUDIO, "-ac", "2", "-c:a", enc]),
        _ => {
            let (input, text) = if matches!(enc, "copy" | "dvdsub" | "dvbsub") {
                let p = dir.join("in.sup");
                std::fs::write(&p, pgs()).unwrap();
                (p, false)
            } else {
                let p = dir.join("in.srt");
                std::fs::write(&p, "1\n00:00:00,200 --> 00:00:00,800\nhello\n\n").unwrap();
                (p, true)
            };
            if !text && enc != "copy" {
                cmd.arg("-fix_sub_duration");
            }
            cmd.arg("-i").arg(input).args(["-c:s", enc])
        }
    };
    cmd.args(["-strict", "-2"]).arg(&out);
    let o = cmd.output().expect("run ffmpeg");
    if !o.status.success() {
        eprintln!(
            "SKIPPED {name}: {}",
            String::from_utf8_lossy(&o.stderr)
                .lines()
                .next()
                .unwrap_or("")
        );
        return None;
    }
    Some(out)
}

/// Muxes the only stream of `src` into `dst`, then reads the codec back.
fn mux_and_reopen(src: &Path, dst: &Path, c: Container, kind: StreamType) -> Result<(), String> {
    let mut input = ff::format::input(src).map_err(|e| e.to_string())?;
    let (params, tb, id) = {
        let st = input.stream(0).ok_or("no source stream")?;
        let tb = st.time_base();
        let params = st.parameters();
        let id = params.id();
        (params, Rational::new(tb.numerator(), tb.denominator()), id)
    };
    let spec = OutputStreamSpec {
        source_index: 0,
        kind,
        params,
        src_tb: tb,
        metadata: vec![],
        attached_pic: None,
        disposition: 0,
    };
    let e = |s: &'static str| move |e: MediaError| format!("{s}: {e:?}");
    let mut mux = Muxer::create(dst, c, &[spec], &[]).map_err(e("header"))?;
    for (_, pkt) in input.packets() {
        mux.write(0, pkt, tb).map_err(e("write"))?;
    }
    mux.finish().map_err(e("trailer"))?;
    let mut out = ff::format::input(dst).map_err(|e| format!("reopen: {e}"))?;
    let got = out
        .stream(0)
        .map(|s| s.parameters().id())
        .ok_or("reopen: no stream")?;
    // MP4 and TS have one tag for MPEG-1 audio, so layer II may come back labelled mp3.
    let mpeg_audio = id == ff::codec::Id::MP2 && got == ff::codec::Id::MP3;
    if got != id && !mpeg_audio {
        return Err(format!("reads back as {}", got.name()));
    }
    if out.packets().next().is_none() {
        return Err("reopen: no packets".into());
    }
    Ok(())
}

#[test]
fn check_stream_agrees_with_muxing_for_every_container_and_codec() {
    let bin = ffmpeg_bin().clone();
    ff::init().unwrap();
    ff::log::set_level(ff::log::Level::Fatal);
    let dir = tempfile::tempdir().unwrap();
    let mut wrong = Vec::new();
    let mut made = 0;
    for &(kind, name, enc) in SOURCES {
        let Some(src) = generate(&bin, dir.path(), kind, name, enc[0]) else {
            continue;
        };
        made += 1;
        let params = ff::format::input(&src)
            .unwrap()
            .stream(0)
            .unwrap()
            .parameters();
        for &c in offered_containers() {
            let dst = dir.path().join(format!("out.{}", c.ext()));
            let real = mux_and_reopen(&src, &dst, c, kind);
            let claim = check_stream(c, kind, &params) == Compat::Ok;
            if claim != real.is_ok() {
                wrong.push(format!(
                    "{name} -> {c:?}: check_stream {claim}, mux {real:?}"
                ));
            }
        }
    }
    assert!(made >= 20, "only {made} sources generated");
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
