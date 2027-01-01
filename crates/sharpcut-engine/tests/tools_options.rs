use std::fs;

use sharpcut_engine::export::planner::{AudioParams, StreamParams, VideoParams};
use sharpcut_engine::messages::MessageKey;
use sharpcut_engine::tools::estimate::estimate;
use sharpcut_engine::tools::options::{codecs_for, fit_to, resolve};
use sharpcut_engine::tools::presets::Presets;
use sharpcut_engine::tools::{InputInfo, TranscodeOptions};
use sharpcut_media::export::streams::{DisplayParams, SourceStream};
use sharpcut_media::export::{Container, StreamType};
use sharpcut_media::transcode::{AudioCodec, AudioTarget, EncoderInfo, RateControl, VideoCodec};
use sharpcut_media::{CodecParameters, MediaInfo, Rational, Timestamp};

const MINUTE: i64 = 60_000_000;

fn audio_stream(index: usize, bit_rate: i64) -> SourceStream {
    let mut params = CodecParameters::new();
    unsafe { (*params.as_mut_ptr()).bit_rate = bit_rate };
    SourceStream {
        index,
        kind: StreamType::Audio,
        codec: "aac".into(),
        params,
        time_base: Rational::new(1, 48_000),
        frame_rate: Rational::new(0, 1),
        metadata: Vec::new(),
        disposition: 0,
        attached_pic: None,
        width: 0,
        height: 0,
        pix_fmt: String::new(),
        sample_rate: 48_000,
        channels: 2,
        extradata: Vec::new(),
        hdr: false,
        display: display(),
        beside: Default::default(),
    }
}

fn display() -> DisplayParams {
    DisplayParams {
        rotation: [1 << 16, 0, 0, 1 << 16],
        sar: (1, 1),
        color: [0; 4],
        hdr: Vec::new(),
        crop: Default::default(),
    }
}

fn input(hdr: bool, audio_bit_rates: &[i64]) -> InputInfo {
    let streams: Vec<SourceStream> = audio_bit_rates
        .iter()
        .enumerate()
        .map(|(i, &b)| audio_stream(i + 1, b))
        .collect();
    InputInfo {
        id: 7,
        path: "a.mp4".into(),
        name: "a.mp4".into(),
        size: 1,
        mtime_ms: 0,
        stamp: None,
        media: MediaInfo {
            container: "mp4".into(),
            duration: None,
            start: Timestamp {
                pts: 0,
                tb: Rational::new(1, 1000),
            },
            video: None,
            audio_streams: streams.len(),
            audio_tracks: Vec::new(),
            subtitle_streams: 0,
            chapters: 0,
        },
        params: StreamParams {
            video: Some(VideoParams {
                stream: 0,
                codec: "h264".into(),
                width: 1920,
                height: 1080,
                pix_fmt: "yuv420p".into(),
                frame_rate: (30, 1),
                extradata: Vec::new(),
                hdr,
                display: display(),
                encoder: Ok("libx264".into()),
                unsupported_in: Vec::new(),
            }),
            audio: streams
                .iter()
                .map(|s| AudioParams {
                    stream: s.index,
                    codec: "aac".into(),
                    sample_rate: 48_000,
                    channels: 2,
                    unsupported_in: Vec::new(),
                })
                .collect(),
            other: Vec::new(),
        },
        streams,
    }
}

fn encoder(name: &str, codec: VideoCodec, hardware: bool, ten_bit: bool) -> EncoderInfo {
    EncoderInfo {
        name: name.into(),
        codec,
        hardware,
        ten_bit,
        two_pass: !hardware,
    }
}

fn encoders() -> Vec<EncoderInfo> {
    vec![
        encoder("h264_videotoolbox", VideoCodec::H264, true, false),
        encoder("libx264", VideoCodec::H264, false, false),
        encoder("libx265", VideoCodec::Hevc, false, true),
    ]
}

fn aac(kbps: u32) -> AudioTarget {
    AudioTarget::Encode {
        codec: AudioCodec::Aac,
        kbps,
        channels: None,
        sample_rate: None,
    }
}

fn bitrate(kbps: u32) -> RateControl {
    RateControl::Bitrate {
        kbps,
        two_pass: false,
    }
}

fn issue_codec(r: Result<impl std::fmt::Debug, sharpcut_engine::tools::ToolIssue>) -> String {
    let issue = r.unwrap_err();
    assert!(issue.blocks);
    assert_eq!(issue.input, Some(7));
    match issue.message {
        MessageKey::ToolNoEncoder { codec } => codec,
        other => panic!("{other:?}"),
    }
}

#[test]
fn bitrate_estimate() {
    let o = TranscodeOptions {
        rate: bitrate(8000),
        audio: aac(192),
        ..Default::default()
    };
    assert_eq!(
        estimate(&o, &input(false, &[0]), MINUTE),
        (62_668_800, false)
    );
}

#[test]
fn copied_audio_uses_source_bitrate_or_192() {
    let o = TranscodeOptions {
        rate: bitrate(8000),
        ..Default::default()
    };
    assert_eq!(estimate(&o, &input(false, &[0]), MINUTE).0, 62_668_800);
    assert_eq!(
        estimate(&o, &input(false, &[192_000, 0]), MINUTE).0,
        64_137_600
    );
    assert_eq!(estimate(&o, &input(false, &[96_000]), MINUTE).0, 61_934_400);
    let none = TranscodeOptions {
        audio: AudioTarget::Drop,
        ..o
    };
    assert_eq!(estimate(&none, &input(false, &[0]), MINUTE).0, 61_200_000);
}

#[test]
fn quality_estimate_is_rough_and_monotonic_in_q() {
    let src = input(false, &[]);
    let at = |q, codec| {
        let o = TranscodeOptions {
            rate: RateControl::Quality(q),
            codec,
            ..Default::default()
        };
        let (bytes, rough) = estimate(&o, &src, MINUTE);
        assert!(rough);
        bytes
    };
    // 1920*1080*30*60 * 0.056 / 8
    assert_eq!(at(70, VideoCodec::H264), 26_127_360);
    assert_eq!(at(83, VideoCodec::H264), 52_254_720);
    assert!(at(70, VideoCodec::Hevc) * 3 < at(70, VideoCodec::H264));
    assert_eq!(at(10, VideoCodec::Ffv1), at(90, VideoCodec::Ffv1));
    let all: Vec<u64> = (0..=100).map(|q| at(q, VideoCodec::H264)).collect();
    assert!(all.windows(2).all(|w| w[0] < w[1]));
}

#[test]
fn quality_estimate_uses_target_size_and_rate() {
    let o = TranscodeOptions {
        rate: RateControl::Quality(70),
        size: Some((961, 541)),
        fps: Some(Rational::new(15, 1)),
        ..Default::default()
    };
    // 960*540*15*60 * 0.056 / 8
    assert_eq!(estimate(&o, &input(false, &[]), MINUTE).0, 3_265_920);
}

#[test]
fn quality_estimate_knows_the_encoder_and_a_source_with_little_detail() {
    let mut src = input(false, &[]);
    let at = |encoder: &str, codec, src: &InputInfo| {
        let o = TranscodeOptions {
            encoder: Some(encoder.into()),
            codec,
            ..Default::default()
        };
        estimate(&o, src, MINUTE).0
    };
    let software = at("libx265", VideoCodec::Hevc, &src);
    assert!(at("hevc_videotoolbox", VideoCodec::Hevc, &src) > 4 * software);
    let full = at("libx264", VideoCodec::H264, &src);
    // A minute at 1 Mbit/s in all, and one at 20.
    src.media.duration = Some(Timestamp::new(60, Rational::new(1, 1)));
    src.size = 7_500_000;
    let low = at("libx264", VideoCodec::H264, &src);
    assert!(
        low < full * 7 / 10 && low > full * 4 / 10,
        "{low} of {full}"
    );
    src.size = 150_000_000;
    assert_eq!(at("libx264", VideoCodec::H264, &src), full);
}

#[test]
fn every_container_offers_its_codecs() {
    use AudioCodec::*;
    use VideoCodec::*;
    let sorted = |c| {
        let (v, a) = codecs_for(c);
        let mut v: Vec<String> = v.iter().map(|x| format!("{x:?}")).collect();
        let mut a: Vec<String> = a.iter().map(|x| format!("{x:?}")).collect();
        v.sort();
        a.sort();
        (v.join(" "), a.join(" "))
    };
    let want = |v: &[VideoCodec], a: &[AudioCodec]| {
        let mut v: Vec<String> = v.iter().map(|x| format!("{x:?}")).collect();
        let mut a: Vec<String> = a.iter().map(|x| format!("{x:?}")).collect();
        v.sort();
        a.sort();
        (v.join(" "), a.join(" "))
    };
    assert_eq!(
        sorted(Container::Mp4).1,
        want(&[], &[Aac, Mp3, Opus, Ac3, Flac, Eac3, Alac]).1
    );
    assert_eq!(
        sorted(Container::Mov).1,
        want(&[], &[Aac, Mp3, Ac3, Eac3, Alac, Pcm]).1
    );
    assert_eq!(
        sorted(Container::Mkv),
        want(
            &[H264, Hevc, Av1, Vp9, ProRes, DnxHr, Mpeg4, Mjpeg, Ffv1],
            &[Aac, Mp3, Opus, Ac3, Flac, Eac3, Mp2, Alac, Vorbis, Pcm]
        )
    );
    assert_eq!(sorted(Container::WebM), want(&[Vp9, Av1], &[Opus, Vorbis]));
    assert_eq!(
        sorted(Container::MpegTs),
        want(&[H264, Hevc], &[Aac, Mp3, Ac3, Eac3, Mp2])
    );
}

#[test]
fn webm_fits_vp9_opus_and_reports_change() {
    let o = TranscodeOptions {
        encoder: Some("libx264".into()),
        audio: aac(128),
        ..Default::default()
    };
    let (fitted, changed) = fit_to(Container::WebM, &o);
    assert!(changed);
    assert_eq!(fitted.container, Container::WebM);
    assert_eq!(fitted.codec, VideoCodec::Vp9);
    assert_eq!(fitted.encoder, None);
    assert_eq!(
        fitted.audio,
        AudioTarget::Encode {
            codec: AudioCodec::Opus,
            kbps: 128,
            channels: None,
            sample_rate: None,
        }
    );

    let (same, changed) = fit_to(Container::WebM, &fitted);
    assert!(!changed);
    assert_eq!(same.audio, fitted.audio);
    let (mkv, changed) = fit_to(Container::Mkv, &o);
    assert!(!changed);
    assert_eq!(mkv.encoder, o.encoder);
}

#[test]
fn no_encoder_named_picks_software() {
    let (video, audio) = resolve(&Default::default(), &input(false, &[0]), &encoders(), 4).unwrap();
    assert_eq!(video.encoder, "libx264");
    assert_eq!(audio, AudioTarget::Copy);
    let hw = TranscodeOptions {
        encoder: Some("h264_videotoolbox".into()),
        ..Default::default()
    };
    let (video, _) = resolve(&hw, &input(false, &[]), &encoders(), 4).unwrap();
    assert_eq!(video.encoder, "h264_videotoolbox");
}

#[test]
fn missing_preset_encoder_is_an_issue_not_a_substitute() {
    let o = TranscodeOptions {
        encoder: Some("h264_nvenc".into()),
        ..Default::default()
    };
    let src = input(false, &[]);
    assert_eq!(issue_codec(resolve(&o, &src, &encoders(), 4)), "H.264");
    let o = TranscodeOptions {
        encoder: Some("libx265".into()),
        ..Default::default()
    };
    assert_eq!(issue_codec(resolve(&o, &src, &encoders(), 4)), "H.264");
    let o = TranscodeOptions {
        codec: VideoCodec::Av1,
        ..Default::default()
    };
    assert_eq!(issue_codec(resolve(&o, &src, &encoders(), 4)), "AV1");
}

#[test]
fn hdr_keep_with_x264_8bit_is_an_issue() {
    let src = input(true, &[]);
    let o = TranscodeOptions::default();
    assert_eq!(
        issue_codec(resolve(&o, &src, &encoders(), 4)),
        "10-bit H.264"
    );
    let hevc = TranscodeOptions {
        codec: VideoCodec::Hevc,
        ..Default::default()
    };
    assert!(resolve(&hevc, &src, &encoders(), 4).is_ok());
    let sdr = TranscodeOptions {
        hdr: sharpcut_media::transcode::HdrMode::ToneMap,
        ..o
    };
    assert!(resolve(&sdr, &src, &encoders(), 4).is_ok());
}

#[test]
fn odd_size_rounds_down() {
    let o = TranscodeOptions {
        size: Some((1279, 719)),
        ..Default::default()
    };
    let (video, _) = resolve(&o, &input(false, &[]), &encoders(), 4).unwrap();
    assert_eq!(video.size, Some((1278, 718)));
    let (video, _) = resolve(&Default::default(), &input(false, &[]), &encoders(), 4).unwrap();
    assert_eq!(video.size, None);
}

#[test]
fn presets_round_trip_and_survive_corruption() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path().join("config");
    assert!(Presets::load(&dir).is_empty());

    let small = TranscodeOptions {
        size: Some((640, 360)),
        rate: bitrate(900),
        ..Default::default()
    };
    let web = fit_to(Container::WebM, &small).0;
    Presets::save(&dir, "small", &small).unwrap();
    Presets::save(&dir, "web", &web).unwrap();
    Presets::save(&dir, "small", &web).unwrap();
    let names: Vec<_> = Presets::load(&dir)
        .into_iter()
        .map(|(n, o)| (n, o.container))
        .collect();
    assert_eq!(
        names,
        [
            ("small".to_string(), Container::WebM),
            ("web".to_string(), Container::WebM)
        ]
    );

    Presets::delete(&dir, "small").unwrap();
    Presets::delete(&dir, "absent").unwrap();
    let left = Presets::load(&dir);
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].0, "web");
    assert_eq!(left[0].1.size, Some((640, 360)));
    assert_eq!(left[0].1.rate, bitrate(900));

    let file = dir.join("presets.ron");
    fs::write(&file, b"[(\"broken\"").unwrap();
    assert!(Presets::load(&dir).is_empty());
    assert_eq!(
        fs::read(dir.join("presets.ron.bad")).unwrap(),
        b"[(\"broken\""
    );
    assert!(!file.exists());

    fs::write(&file, b"\xff").unwrap();
    Presets::save(&dir, "new", &small).unwrap();
    assert_eq!(fs::read(dir.join("presets.ron.bad2")).unwrap(), b"\xff");
    assert_eq!(
        fs::read(dir.join("presets.ron.bad")).unwrap(),
        b"[(\"broken\""
    );
    assert_eq!(Presets::load(&dir).len(), 1);
}

#[test]
fn a_preset_size_follows_each_inputs_shape() {
    let o = TranscodeOptions {
        size: Some((1280, 720)),
        short_side: Some(720),
        ..Default::default()
    };
    let size = |src: &InputInfo| resolve(&o, src, &encoders(), 4).unwrap().0.size;
    assert_eq!(size(&input(false, &[])), Some((1280, 720)));
    let mut portrait = input(false, &[]);
    let video = portrait.params.video.as_mut().unwrap();
    (video.width, video.height) = (1080, 1920);
    assert_eq!(size(&portrait), Some((720, 1280)));
    let mut turned = input(false, &[]);
    turned.params.video.as_mut().unwrap().display.rotation = [0, 1 << 16, -(1 << 16), 0];
    assert_eq!(size(&turned), Some((720, 1280)));
}
