//! PCM and ADPCM in Matroska and AVI state how many channels there are, not which.

use std::path::{Path, PathBuf};
use std::process::Command;

use sharpcut_media::adec::{AudioDecoder, AudioFormat};
use sharpcut_media::analyze::{Reading, Wants, analyze};
use sharpcut_media::export::Container;
use sharpcut_media::transcode::{
    AudioCodec, AudioTarget, HdrMode, InputSpec, RateControl, Scaler, Speed, TranscodeJob,
    VideoTarget, transcode,
};
use sharpcut_media::{Demuxer, StreamKind};
use sharpcut_testmedia::ffmpeg_bin;

/// Two seconds of a tone at half of full scale in every channel.
fn clip(dir: &Path, codec: &str, container: &str, channels: usize) -> PathBuf {
    let path = dir.join(format!("{codec}-{channels}.{container}"));
    let sound = vec!["0.5*sin(2*PI*440*t)"; channels].join("|");
    let status = Command::new(ffmpeg_bin())
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
        ])
        .arg("testsrc2=size=160x90:rate=25:duration=2")
        .args(["-f", "lavfi", "-i"])
        .arg(format!("aevalsrc={sound}:s=48000:d=2"))
        .args(["-c:v", "libx264", "-preset", "ultrafast", "-c:a", codec])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success(), "{path:?}");
    path
}

/// Frames and peak of the sound decoded to `channels`.
fn decoded(path: &Path, channels: u16) -> (usize, f32) {
    let mut d = Demuxer::open(path, None).unwrap();
    let format = AudioFormat {
        sample_rate: 48000,
        channels,
    };
    let (params, tb) = (d.audio_parameters().unwrap(), d.audio_time_base().unwrap());
    let mut dec = AudioDecoder::new(params, tb, format).unwrap();
    let mut all = Vec::new();
    while let Some(p) = d.read().unwrap() {
        if p.kind == StreamKind::Audio && dec.send(p).is_ok() {
            while let Ok(Some(c)) = dec.receive() {
                all.extend(c.samples);
            }
        }
    }
    let peak = all.iter().fold(0f32, |m, s| m.max(s.abs()));
    (all.len() / usize::from(channels), peak)
}

/// What the decoder says it cannot play when asked for `channels`.
fn unplayable(path: &Path, channels: u16) -> Option<u16> {
    let mut d = Demuxer::open(path, None).unwrap();
    let format = AudioFormat {
        sample_rate: 48000,
        channels,
    };
    let (params, tb) = (d.audio_parameters().unwrap(), d.audio_time_base().unwrap());
    let mut dec = AudioDecoder::new(params, tb, format).unwrap();
    while let Some(p) = d.read().unwrap() {
        if p.kind == StreamKind::Audio && dec.send(p).is_ok() {
            while let Ok(Some(_)) = dec.receive() {}
        }
    }
    dec.unplayable_channels()
}

fn level(path: &Path) -> Result<f64, String> {
    let mut most = 0f64;
    let wants = Wants {
        video: false,
        audio: Some(None),
    };
    let mut sink = |r: Reading| {
        if let Reading::Level { rms, .. } = r {
            most = most.max(rms);
        }
    };
    analyze(path, wants, &mut sink, &mut |_| {}, &|| false).map_err(|e| format!("{e:?}"))?;
    Ok(most)
}

fn encoded(
    inputs: &[&Path],
    codec: AudioCodec,
    channels: Option<u16>,
) -> Result<(usize, f32), String> {
    let out = tempfile::tempdir().unwrap();
    let output = out.path().join("out.mkv");
    let job = TranscodeJob {
        inputs: inputs
            .iter()
            .map(|p| InputSpec {
                path: p.into(),
                range: None,
            })
            .collect(),
        output: output.clone(),
        container: Container::Mkv,
        video: VideoTarget {
            encoder: "libx264".into(),
            size: None,
            fps: None,
            scaler: Scaler::Bicubic,
            speed: Speed::Fast,
            rate: RateControl::Quality(50),
            hdr: HdrMode::Keep,
            deinterlace: false,
            filters: Default::default(),
            auto_deinterlace: false,
            display: None,
            stretch: false,
        },
        audio: AudioTarget::Encode {
            codec,
            kbps: 192,
            channels,
            sample_rate: None,
        },
        subtitles: false,
        chapters: Vec::new(),
        threads: 4,
        tracks: None,
        extras: None,
        planned: None,
    };
    transcode(&job, &|_| {}, &|| false).map_err(|e| format!("{e:?}"))?;
    Ok(decoded(&output, 2))
}

/// Every channel count with a usual layout, and codecs and containers that state none.
fn clips(dir: &Path) -> Vec<(PathBuf, usize)> {
    [
        ("pcm_s16le", "mkv", 1),
        ("pcm_s16le", "mkv", 2),
        ("pcm_s16le", "mkv", 3),
        ("pcm_s16le", "mkv", 6),
        ("pcm_s24le", "mkv", 2),
        ("adpcm_ms", "mkv", 1),
        ("adpcm_ms", "mkv", 2),
        ("pcm_s16le", "avi", 1),
        ("pcm_s16le", "avi", 2),
        ("pcm_s16le", "avi", 6),
    ]
    .map(|(codec, container, n)| (clip(dir, codec, container, n), n))
    .into()
}

#[test]
fn it_is_decoded_as_it_is_and_to_stereo() {
    let dir = tempfile::tempdir().unwrap();
    let mut wrong = Vec::new();
    for (path, n) in clips(dir.path()) {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let (frames, peak) = decoded(&path, n as u16);
        if frames < 95_000 || (peak - 0.5).abs() > 0.02 {
            wrong.push(format!("{name}: {frames} frames, peak {peak}"));
        }
        let (frames, peak) = decoded(&path, 2);
        if frames < 95_000 || peak < 0.3 {
            wrong.push(format!("{name} to stereo: {frames} frames, peak {peak}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn it_is_measured_transcoded_and_merged() {
    let dir = tempfile::tempdir().unwrap();
    for (path, _) in clips(dir.path()) {
        let level = level(&path).unwrap();
        assert!((level - 0.354).abs() < 0.01, "{path:?}: {level}");
        for (codec, channels) in [
            (AudioCodec::Aac, None),
            (AudioCodec::Aac, Some(2)),
            (AudioCodec::Flac, None),
        ] {
            let (frames, peak) = encoded(&[&path], codec, channels).unwrap();
            assert!(frames >= 95_000 && peak > 0.3, "{path:?}: {frames} {peak}");
        }
        let (frames, peak) = encoded(&[&path, &path], AudioCodec::Aac, Some(2)).unwrap();
        assert!(frames >= 190_000 && peak > 0.3, "{path:?}: {frames} {peak}");
    }
}

/// Nine channels have no usual layout, so nothing says how to mix them.
#[test]
fn a_count_without_a_usual_layout_is_decoded_as_it_is_and_never_mixed_silently() {
    let dir = tempfile::tempdir().unwrap();
    for container in ["mkv", "avi", "mov"] {
        let path = clip(dir.path(), "pcm_s16le", container, 9);
        let (frames, peak) = decoded(&path, 9);
        assert!(frames >= 95_000 && (peak - 0.5).abs() < 0.02, "{container}");
        assert_eq!(unplayable(&path, 2), Some(9), "{container}");
        assert_eq!(unplayable(&path, 9), None, "{container}");
        assert!(level(&path).is_err());
        assert!(encoded(&[&path], AudioCodec::Aac, Some(2)).is_err());
    }
}
