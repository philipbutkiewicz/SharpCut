//! Every other output codec, encoded for real and probed.

use std::path::{Path, PathBuf};
use std::process::Command;

use sharpcut_media::export::Container;
use sharpcut_media::transcode::*;
use sharpcut_testmedia::{ffmpeg_bin, ffprobe_bin};

fn source(dir: &Path, pix_fmt: &str) -> PathBuf {
    let out = dir.join(format!("{pix_fmt}.mkv"));
    let args = format!(
        "-hide_banner -loglevel error -y -f lavfi -i testsrc2=s=640x360:r=25:d=1 \
         -f lavfi -i sine=r=48000:d=1 -c:v ffv1 -pix_fmt {pix_fmt} -c:a pcm_s16le -ac 2"
    );
    let status = Command::new(ffmpeg_bin())
        .args(args.split_whitespace())
        .arg(&out)
        .status()
        .expect("run ffmpeg");
    assert!(status.success());
    out
}

fn encode(
    input: &Path,
    name: &str,
    container: Container,
    encoder: &str,
    rate: RateControl,
    audio: AudioTarget,
) -> PathBuf {
    let output = input.with_file_name(format!("{name}.{}", container.ext()));
    let job = TranscodeJob {
        inputs: vec![InputSpec {
            path: input.into(),
            range: None,
        }],
        output: output.clone(),
        container,
        video: VideoTarget {
            encoder: encoder.into(),
            size: None,
            fps: None,
            scaler: Scaler::Bicubic,
            speed: Speed::Fast,
            rate,
            hdr: HdrMode::Keep,
            deinterlace: false,
            auto_deinterlace: true,
            display: None,
            filters: Default::default(),
            stretch: false,
        },
        audio,
        subtitles: true,
        chapters: Vec::new(),
        threads: 4,
        tracks: None,
        extras: None,
        planned: None,
    };
    transcode(&job, &|_| {}, &|| false)
        .unwrap_or_else(|e| panic!("{name} {}: {e:?}", container.ext()));
    output
}

fn probe(path: &Path, stream: &str, entries: &str) -> String {
    let out = Command::new(ffprobe_bin())
        .args(["-v", "error", "-of", "csv=p=0", "-count_frames"])
        .args(["-select_streams", stream])
        .args(["-show_entries", entries])
        .arg(path)
        .output()
        .expect("run ffprobe");
    // MPEG-TS lists a stream once more under its programme.
    let text = String::from_utf8(out.stdout).unwrap();
    let first = text.lines().next().unwrap_or_default();
    first.trim().trim_end_matches(',').to_string()
}

fn audio(codec: AudioCodec) -> AudioTarget {
    AudioTarget::Encode {
        codec,
        kbps: 192,
        channels: None,
        sample_rate: None,
    }
}

const Q: RateControl = RateControl::Quality(70);

#[test]
fn prores_profiles() {
    let dir = tempfile::tempdir().unwrap();
    let input = source(dir.path(), "yuv420p");
    for (profile, name, format) in [
        (0, "Proxy", "yuv422p10le"),
        (1, "LT", "yuv422p10le"),
        (2, "Standard", "yuv422p10le"),
        (3, "HQ", "yuv422p10le"),
        (4, "4444", "yuv444p10le"),
        (5, "XQ", "yuv444p10le"),
    ] {
        for c in [Container::Mov, Container::Mkv] {
            let out = encode(
                &input,
                &format!("p{profile}"),
                c,
                "prores_ks",
                RateControl::Profile(profile),
                AudioTarget::Copy,
            );
            let got = probe(
                &out,
                "v:0",
                "stream=codec_name,profile,pix_fmt,nb_read_frames",
            );
            let format = if profile >= 4 { "yuv444p1" } else { format };
            assert!(got.starts_with("prores,"), "{got}");
            assert!(got.contains(name), "{got}");
            assert!(got.contains(format), "{got}");
            assert!(got.ends_with(",25"), "{got}");
        }
    }
}

#[test]
fn dnxhr_profiles() {
    let dir = tempfile::tempdir().unwrap();
    let input = source(dir.path(), "yuv420p");
    for (profile, name, format) in [
        (1, "DNXHR LB", "yuv422p"),
        (2, "DNXHR SQ", "yuv422p"),
        (3, "DNXHR HQ", "yuv422p"),
        (4, "DNXHR HQX", "yuv422p10le"),
        (5, "DNXHR 444", "yuv444p10le"),
    ] {
        for c in [Container::Mov, Container::Mkv] {
            let out = encode(
                &input,
                &format!("d{profile}"),
                c,
                "dnxhd",
                RateControl::Profile(profile),
                AudioTarget::Copy,
            );
            let got = probe(
                &out,
                "v:0",
                "stream=codec_name,profile,pix_fmt,nb_read_frames",
            );
            assert_eq!(got, format!("dnxhd,{name},{format},25"), "{c:?}");
        }
    }
}

#[test]
fn mpeg4_and_mjpeg() {
    let dir = tempfile::tempdir().unwrap();
    let input = source(dir.path(), "yuv420p");
    let bitrate = RateControl::Bitrate {
        kbps: 2000,
        two_pass: false,
    };
    for c in [
        Container::Avi,
        Container::Mp4,
        Container::Mov,
        Container::Mkv,
    ] {
        for (encoder, codec, format) in [
            ("mpeg4", "mpeg4", "yuv420p"),
            ("mjpeg", "mjpeg", "yuvj420p"),
        ] {
            for (i, rate) in [Q, bitrate].into_iter().enumerate() {
                let audio = if c == Container::Avi {
                    audio(AudioCodec::Mp3)
                } else {
                    audio(AudioCodec::Aac)
                };
                let out = encode(&input, &format!("{encoder}{i}"), c, encoder, rate, audio);
                let got = probe(&out, "v:0", "stream=codec_name,pix_fmt,nb_read_frames");
                assert_eq!(got, format!("{codec},{format},25"), "{c:?}");
                assert!(!probe(&out, "a:0", "stream=codec_name").is_empty());
            }
        }
    }
}

#[test]
fn ffv1_keeps_the_source_pictures() {
    let dir = tempfile::tempdir().unwrap();
    for format in ["yuv420p", "yuv422p10le", "yuv444p", "gray"] {
        let input = source(dir.path(), format);
        let out = encode(
            &input,
            &format!("ffv1-{format}"),
            Container::Mkv,
            "ffv1",
            Q,
            AudioTarget::Copy,
        );
        let got = probe(&out, "v:0", "stream=codec_name,pix_fmt");
        assert_eq!(got, format!("ffv1,{format}"));
        let md5 = |path: &Path| {
            Command::new(ffmpeg_bin())
                .args(["-loglevel", "error", "-i"])
                .arg(path)
                .args(["-map", "0:v", "-f", "md5", "-"])
                .output()
                .unwrap()
                .stdout
        };
        assert_eq!(md5(&input), md5(&out), "{format}");
    }
}

#[test]
fn gif_is_silent_and_loops() {
    let dir = tempfile::tempdir().unwrap();
    let input = source(dir.path(), "yuv420p");
    let out = encode(&input, "g", Container::Gif, "gif", Q, AudioTarget::Drop);
    let got = probe(&out, "v:0", "stream=codec_name,width,height,nb_read_frames");
    assert_eq!(got, "gif,640,360,25");
    assert!(probe(&out, "a", "stream=codec_name").is_empty());
    let seconds: f64 = probe(&out, "v:0", "format=duration").parse().unwrap();
    assert!((seconds - 1.0).abs() < 0.05, "{seconds}");
    let bytes = std::fs::read(&out).unwrap();
    assert!(bytes.windows(11).any(|w| w == b"NETSCAPE2.0"));
}

#[test]
fn audio_codecs() {
    let dir = tempfile::tempdir().unwrap();
    let input = source(dir.path(), "yuv420p");
    use AudioCodec as A;
    use Container as C;
    for (codec, name, containers) in [
        (A::Pcm, "pcm_s16le", &[C::Mov, C::Mkv, C::Avi][..]),
        (A::Eac3, "eac3", &[C::Mp4, C::Mov, C::Mkv, C::MpegTs][..]),
        (A::Mp2, "mp2", &[C::Mkv, C::MpegTs, C::Avi][..]),
        (A::Alac, "alac", &[C::Mp4, C::Mov, C::Mkv][..]),
        (A::Vorbis, "vorbis", &[C::Mkv, C::WebM][..]),
    ] {
        for &c in containers {
            let video = match c {
                C::WebM => "libvpx-vp9",
                C::Avi => "mpeg4",
                _ => "libx264",
            };
            let out = encode(&input, name, c, video, Q, audio(codec));
            let got = probe(&out, "a:0", "stream=codec_name,sample_rate,channels");
            assert_eq!(got, format!("{name},48000,2"), "{c:?}");
        }
    }
}
