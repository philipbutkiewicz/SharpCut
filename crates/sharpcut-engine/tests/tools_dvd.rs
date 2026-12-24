//! Whatever is chosen for an MPEG program stream comes out as DVD-Video.

use sharpcut_engine::export::planner::VideoParams;
use sharpcut_engine::tools::TranscodeOptions;
use sharpcut_engine::tools::options::{codecs_for, conform, fit_to};
use sharpcut_media::Rational;
use sharpcut_media::export::Container;
use sharpcut_media::export::streams::DisplayParams;
use sharpcut_media::transcode::{AudioCodec, AudioTarget, HdrMode, VideoCodec};

fn source(width: u32, height: u32, rate: (i64, i64), sar: (i32, i32)) -> VideoParams {
    VideoParams {
        stream: 0,
        codec: "h264".into(),
        width,
        height,
        pix_fmt: "yuv420p".into(),
        frame_rate: rate,
        extradata: Vec::new(),
        hdr: false,
        display: DisplayParams {
            rotation: [1 << 16, 0, 0, 1 << 16],
            sar,
            color: [0; 4],
            hdr: Vec::new(),
            crop: Default::default(),
        },
        encoder: Ok("libx264".into()),
        unsupported_in: Vec::new(),
    }
}

fn mpg() -> TranscodeOptions {
    fit_to(Container::MpegPs, &TranscodeOptions::default()).0
}

#[test]
fn a_program_stream_takes_mpeg2_and_dvd_audio() {
    assert_eq!(codecs_for(Container::MpegPs).0, [VideoCodec::Mpeg2]);
    assert_eq!(codecs_for(Container::MpegPs).1[0], AudioCodec::Ac3);
    let (o, changed) = fit_to(Container::MpegPs, &TranscodeOptions::default());
    assert!(changed);
    // Copied audio need not be DVD audio.
    assert!(matches!(
        o.audio,
        AudioTarget::Encode {
            codec: AudioCodec::Ac3,
            sample_rate: Some(48000),
            ..
        }
    ));
}

#[test]
fn the_source_rate_picks_the_standard() {
    let ntsc = conform(&mpg(), Some(&source(1920, 1080, (30000, 1001), (1, 1))));
    assert_eq!(ntsc.size, Some((720, 480)));
    assert_eq!(ntsc.fps.map(|f| (f.num, f.den)), Some((30000, 1001)));
    assert_eq!(ntsc.display, Some((16, 9)));
    assert_eq!(ntsc.hdr, HdrMode::ToneMap);
    let pal = conform(&mpg(), Some(&source(720, 576, (25, 1), (16, 15))));
    assert_eq!(pal.size, Some((720, 576)));
    assert_eq!(pal.fps.map(|f| (f.num, f.den)), Some((25, 1)));
    assert_eq!(pal.display, Some((4, 3)));
    let fifty = conform(&mpg(), Some(&source(1280, 720, (50, 1), (1, 1))));
    assert_eq!(fifty.size, Some((720, 576)));
}

#[test]
fn a_chosen_raster_sets_the_rate() {
    let o = TranscodeOptions {
        size: Some((720, 576)),
        fps: Some(Rational::new(60, 1)),
        display: Some((4, 3)),
        ..mpg()
    };
    let o = conform(&o, Some(&source(1920, 1080, (30, 1), (1, 1))));
    assert_eq!(o.fps.map(|f| (f.num, f.den)), Some((25, 1)));
    assert_eq!(o.display, Some((4, 3)));
}

#[test]
fn other_containers_are_left_alone() {
    let o = TranscodeOptions::default();
    let same = conform(&o, Some(&source(1920, 1080, (30, 1), (1, 1))));
    assert_eq!(format!("{same:?}"), format!("{o:?}"));
}
