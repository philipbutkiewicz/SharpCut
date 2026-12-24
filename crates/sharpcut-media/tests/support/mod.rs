//! Samples are made with the `ffmpeg` CLI (prerequisite).
//!
//! Containers per sample:
//! - H264Gop25: MP4 with `+faststart` (moov first).
//! - AudioOnly: Matroska (.mka), one sine audio stream.
//! - StartOffset: Matroska (an MP4 edit list would hide the offset).
//! - Vfr: Matroska.
//! - Truncated: faststart MP4 cut at 70 percent (moov first, prefix readable).
//! - ShortCut: the faststart MP4 cut at 95 percent.
//! - Corrupt: the StartOffset-style MKV with 4 KB of 0xA5 written mid-file.
//! - MpegTs: MPEG-TS, whose seek lands past a backward target (no index).
//! - AvH264: faststart MP4, H.264 25 fps, 440 Hz stereo audio, 6 s.
//! - VideoOnly: faststart MP4 without an audio stream.
//! - TwoAudio: Matroska with 220 Hz and 880 Hz audio streams.
//! - AvVfr: Matroska, variable frame rate with audio.
//! - AvStartOffset: Matroska with a 1.4 s start offset and audio.
//! - AvSecond: faststart MP4, 320x180 at 30 fps, 22.05 kHz mono 660 Hz audio, 4 s.
//! - Hd1080: faststart MP4, 1920x1080 at 25 fps, GOP 25, 48 kHz stereo audio, 8 s.
//! - JapanesePath: the faststart MP4 copied into a directory with Japanese
//!   characters and a space.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;

#[derive(Clone, Copy, Debug)]
pub enum Sample {
    H264Gop25,
    AudioOnly,
    StartOffset,
    Vfr,
    Truncated,
    ShortCut,
    Corrupt,
    JapanesePath,
    LumaCounter,
    CorruptLuma,
    MpegTs,
    AvH264,
    VideoOnly,
    TwoAudio,
    AvVfr,
    AvStartOffset,
    AvSecond,
    Hd1080,
}

pub struct Generated {
    pub path: PathBuf,
    _dir: TempDir,
}

pub fn ffmpeg() -> PathBuf {
    sharpcut_testmedia::ffmpeg_bin().clone()
}

fn run(args: &[&str], out: &Path) {
    let status = Command::new(ffmpeg())
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .arg(out)
        .status()
        .unwrap_or_else(|e| {
            panic!("the `ffmpeg` CLI is required to generate test samples but could not run: {e}")
        });
    assert!(
        status.success(),
        "ffmpeg failed generating {}",
        out.display()
    );
}

const VIDEO_SRC: &str = "testsrc2=size=320x240:rate=25:duration=10";
const X264: [&str; 8] = [
    "-c:v",
    "libx264",
    "-g",
    "25",
    "-keyint_min",
    "25",
    "-sc_threshold",
    "0",
];

fn h264(out: &Path) {
    let mut args = vec!["-f", "lavfi", "-i", VIDEO_SRC];
    args.extend(X264);
    args.extend(["-pix_fmt", "yuv420p", "-movflags", "+faststart"]);
    run(&args, out);
}

fn luma_counter(out: &Path) {
    run(
        &[
            "-f",
            "lavfi",
            "-i",
            "nullsrc=s=64x64:r=25,geq=lum='mod(N*5,256)':cb=128:cr=128",
            "-frames:v",
            "50",
            "-c:v",
            "libx264",
            "-crf",
            "10",
            "-g",
            "25",
            "-keyint_min",
            "25",
            "-sc_threshold",
            "0",
            "-bf",
            "0",
            "-pix_fmt",
            "yuv420p",
            "-movflags",
            "+faststart",
        ],
        out,
    );
}

pub fn generate(kind: Sample) -> Generated {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = match kind {
        Sample::H264Gop25 => {
            let p = dir.path().join("h264.mp4");
            h264(&p);
            p
        }
        Sample::AudioOnly => {
            let p = dir.path().join("audio.mka");
            run(&["-f", "lavfi", "-i", "sine=frequency=440:duration=3"], &p);
            p
        }
        Sample::StartOffset => {
            let p = dir.path().join("offset.mkv");
            let mut args = vec!["-f", "lavfi", "-i", VIDEO_SRC];
            args.extend(X264);
            args.extend(["-pix_fmt", "yuv420p", "-output_ts_offset", "2"]);
            run(&args, &p);
            p
        }
        Sample::Vfr => {
            let p = dir.path().join("vfr.mkv");
            let mut args = vec![
                "-f",
                "lavfi",
                "-i",
                VIDEO_SRC,
                "-vf",
                "select='not(eq(mod(n,5),1))'",
                "-fps_mode",
                "vfr",
            ];
            args.extend(X264);
            args.extend(["-pix_fmt", "yuv420p"]);
            run(&args, &p);
            p
        }
        Sample::Truncated => {
            let full = dir.path().join("full.mp4");
            h264(&full);
            let bytes = std::fs::read(&full).expect("read sample");
            let p = dir.path().join("truncated.mp4");
            std::fs::write(&p, &bytes[..bytes.len() * 7 / 10]).expect("write truncated");
            p
        }
        Sample::ShortCut => {
            let full = dir.path().join("full.mp4");
            h264(&full);
            let bytes = std::fs::read(&full).expect("read sample");
            let p = dir.path().join("short.mp4");
            std::fs::write(&p, &bytes[..bytes.len() * 95 / 100]).expect("write cut");
            p
        }
        Sample::Corrupt => {
            let p = dir.path().join("corrupt.mkv");
            let mut args = vec!["-f", "lavfi", "-i", VIDEO_SRC];
            args.extend(X264);
            args.extend(["-pix_fmt", "yuv420p"]);
            run(&args, &p);
            let mut bytes = std::fs::read(&p).expect("read sample");
            let mid = bytes.len() / 2;
            for b in &mut bytes[mid..mid + 4096] {
                *b = 0xA5;
            }
            std::fs::write(&p, bytes).expect("write corrupt");
            p
        }
        Sample::MpegTs => {
            let p = dir.path().join("clip.ts");
            let mut args = vec!["-f", "lavfi", "-i", VIDEO_SRC];
            args.extend(X264);
            args.extend(["-pix_fmt", "yuv420p", "-bf", "0"]);
            run(&args, &p);
            p
        }
        Sample::LumaCounter => {
            let p = dir.path().join("luma.mp4");
            luma_counter(&p);
            p
        }
        Sample::CorruptLuma => {
            let p = dir.path().join("luma_corrupt.mp4");
            luma_counter(&p);
            let mut bytes = std::fs::read(&p).expect("read sample");
            let mdat = bytes
                .windows(4)
                .position(|w| w == b"mdat")
                .expect("mdat box");
            let start = mdat + 4 + (bytes.len() - mdat) / 2;
            for b in &mut bytes[start..start + 600] {
                *b = 0xA5;
            }
            std::fs::write(&p, bytes).expect("write corrupt");
            p
        }
        Sample::AvH264 => {
            let p = dir.path().join("av.mp4");
            let mut args = vec![
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x240:rate=25:duration=6",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=6:sample_rate=48000",
                "-ac",
                "2",
                "-c:a",
                "aac",
            ];
            args.extend(X264);
            args.extend(["-pix_fmt", "yuv420p", "-movflags", "+faststart"]);
            run(&args, &p);
            p
        }
        Sample::VideoOnly => {
            let p = dir.path().join("silent.mp4");
            h264(&p);
            p
        }
        Sample::TwoAudio => {
            let p = dir.path().join("two.mkv");
            let mut args = vec![
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x240:rate=25:duration=4",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=220:duration=4",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=880:duration=4",
                "-map",
                "0:v",
                "-map",
                "1:a",
                "-map",
                "2:a",
                "-c:a",
                "aac",
            ];
            args.extend(X264);
            args.extend(["-pix_fmt", "yuv420p"]);
            run(&args, &p);
            p
        }
        Sample::AvVfr => {
            let p = dir.path().join("av_vfr.mkv");
            let mut args = vec![
                "-f",
                "lavfi",
                "-i",
                VIDEO_SRC,
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=10",
                "-vf",
                "select='not(eq(mod(n,5),1))'",
                "-fps_mode",
                "vfr",
                "-c:a",
                "aac",
            ];
            args.extend(X264);
            args.extend(["-pix_fmt", "yuv420p"]);
            run(&args, &p);
            p
        }
        Sample::AvStartOffset => {
            let p = dir.path().join("av_offset.mkv");
            let mut args = vec![
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x240:rate=25:duration=6",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=6",
                "-c:a",
                "aac",
            ];
            args.extend(X264);
            args.extend(["-pix_fmt", "yuv420p", "-output_ts_offset", "1.4"]);
            run(&args, &p);
            p
        }
        Sample::AvSecond => {
            let p = dir.path().join("second.mp4");
            let mut args = vec![
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x180:rate=30:duration=4",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=660:duration=4:sample_rate=22050",
                "-ac",
                "1",
                "-c:a",
                "aac",
            ];
            args.extend([
                "-c:v",
                "libx264",
                "-g",
                "30",
                "-keyint_min",
                "30",
                "-sc_threshold",
                "0",
            ]);
            args.extend(["-pix_fmt", "yuv420p", "-movflags", "+faststart"]);
            run(&args, &p);
            p
        }
        Sample::Hd1080 => {
            let p = dir.path().join("hd.mp4");
            let mut args = vec![
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=1920x1080:rate=25:duration=8",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=8:sample_rate=48000",
                "-ac",
                "2",
                "-c:a",
                "aac",
                "-preset",
                "ultrafast",
            ];
            args.extend(X264);
            args.extend(["-pix_fmt", "yuv420p", "-movflags", "+faststart"]);
            run(&args, &p);
            p
        }
        Sample::JapanesePath => {
            let src = dir.path().join("src.mp4");
            h264(&src);
            let sub = dir.path().join("テスト 動画");
            std::fs::create_dir(&sub).expect("mkdir");
            let p = sub.join("動画 clip.mp4");
            std::fs::copy(&src, &p).expect("copy");
            p
        }
    };
    Generated { path, _dir: dir }
}

/// Registers a renderer that takes or refuses every frame, on the first GPU of this Linux machine.
/// False when that GPU decodes nothing, as in a container. The first call decides for the process.
#[cfg(target_os = "linux")]
pub fn register_renderer(takes: bool) -> bool {
    use sharpcut_media::{Demuxer, HwPreference, VideoDecoder, hw};
    let Some(node) = hw::render_nodes().into_iter().next() else {
        return false;
    };
    hw::set_renderer(node, move |_| takes).unwrap();
    let s = generate(Sample::AvH264);
    let d = Demuxer::open(&s.path, None).unwrap();
    let tb = d.info().video.as_ref().unwrap().time_base;
    let dec = VideoDecoder::new(d.video_parameters(), tb, HwPreference::Auto).unwrap();
    dec.uses_hardware()
}

/// Noise, whose every moment can be told from the others, and clips that carry it.
pub struct Noise {
    samples: Vec<f32>,
    dir: TempDir,
}

impl Noise {
    pub const RATE: usize = 48_000;

    pub fn new() -> Noise {
        let dir = tempfile::tempdir().expect("temp dir");
        let (wav, raw) = (dir.path().join("noise.wav"), dir.path().join("noise.raw"));
        let noise = "anoisesrc=seed=7:r=48000:d=12:a=0.5,lowpass=3000,lowpass=3000";
        run(&["-f", "lavfi", "-i", noise, "-c:a", "pcm_f32le"], &wav);
        run(&["-i", wav.to_str().unwrap(), "-f", "f32le"], &raw);
        let bytes = std::fs::read(raw).unwrap();
        let samples = bytes.as_chunks::<4>().0;
        Noise {
            samples: samples.iter().map(|b| f32::from_le_bytes(*b)).collect(),
            dir,
        }
    }

    pub fn clip(&self, codec: &str, container: &str) -> PathBuf {
        let path = self.dir.path().join(format!("{codec}.{container}"));
        let wav = self.dir.path().join("noise.wav");
        let mut args = vec!["-f", "lavfi", "-i"];
        args.push("testsrc2=size=160x90:rate=25:duration=12");
        args.extend(["-i", wav.to_str().unwrap(), "-c:a", codec, "-b:a", "192k"]);
        args.extend(["-c:v", "libx264", "-preset", "ultrafast", "-g", "25"]);
        run(&args, &path);
        path
    }

    /// How late mono sound said to start at `at` seconds is, in milliseconds.
    pub fn late_ms(&self, sound: &[f32], at: f64) -> f64 {
        const LEN: usize = 3000;
        const REACH: i64 = 2400;
        let at = (at * Noise::RATE as f64).round() as i64;
        let match_at = |shift: i64| {
            let from = usize::try_from(at - shift).ok()?;
            let there = self.samples.get(from..from + LEN)?;
            let dot: f64 = (there.iter().zip(sound))
                .map(|(a, b)| f64::from(a * b))
                .sum();
            let power: f64 = there.iter().map(|a| f64::from(a * a)).sum();
            Some(dot / power.sqrt())
        };
        assert!(sound.len() >= LEN, "{} samples", sound.len());
        let best = (-REACH..=REACH)
            .filter_map(|s| Some((match_at(s)?, s)))
            .max_by(|a, b| a.0.total_cmp(&b.0));
        best.expect("within the noise").1 as f64 * 1000.0 / Noise::RATE as f64
    }
}
