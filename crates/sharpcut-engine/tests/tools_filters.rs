use std::path::{Path, PathBuf};
use std::process::Command;

use sharpcut_engine::tools::TranscodeOptions;
use sharpcut_engine::tools::inspect::inspect;
use sharpcut_engine::tools::options::resolve;
use sharpcut_media::transcode::{
    Crop, Detelecine, EncoderInfo, FieldOrder, Filters, Rotate, VideoCodec,
};
use sharpcut_testmedia::ffmpeg_bin;

fn source(dir: &Path) -> PathBuf {
    let out = dir.join("a.mkv");
    let done = Command::new(ffmpeg_bin())
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
        ])
        .args(["testsrc2=s=320x180:r=25:d=0.2", "-c:v", "ffv1"])
        .arg(&out)
        .status()
        .unwrap();
    assert!(done.success());
    out
}

fn encoders() -> Vec<EncoderInfo> {
    [("libx264", VideoCodec::H264), ("libx265", VideoCodec::Hevc)]
        .map(|(name, codec)| EncoderInfo {
            name: name.into(),
            codec,
            hardware: false,
            ten_bit: true,
            two_pass: true,
        })
        .to_vec()
}

#[test]
fn options_saved_without_filters_still_load() {
    let o: TranscodeOptions = ron::from_str("(deinterlace: true)").unwrap();
    assert!(o.deinterlace);
    assert_eq!(o.filters, Filters::default());
    let o: TranscodeOptions =
        ron::from_str("(filters: (grayscale: true, crop: (left: 4)))").unwrap();
    assert!(o.filters.grayscale);
    assert_eq!(o.filters.crop.left, 4);
}

#[test]
fn filters_reach_the_encoder_and_shape_a_preset_size() {
    let d = tempfile::tempdir().unwrap();
    let input = inspect(1, &source(d.path()), None).unwrap();
    let filters = Filters {
        rotate: Rotate::Quarter,
        crop: Crop {
            top: 80,
            ..Crop::default()
        },
        detelecine: Some(Detelecine::Pullup),
        ..Filters::default()
    };
    let o = TranscodeOptions {
        short_side: Some(90),
        filters: filters.clone(),
        ..TranscodeOptions::default()
    };
    let (video, _) = resolve(&o, &input, &encoders(), 4).unwrap();
    assert_eq!(video.filters, filters);
    // Turned to 180x320, cropped to 180x240.
    assert_eq!(video.size, Some((90, 120)));
}

#[test]
fn interlaced_output_is_refused_for_codecs_that_cannot() {
    let d = tempfile::tempdir().unwrap();
    let input = inspect(1, &source(d.path()), None).unwrap();
    let filters = Filters {
        interlace: Some(FieldOrder::Top),
        ..Filters::default()
    };
    let o = TranscodeOptions {
        filters,
        ..TranscodeOptions::default()
    };
    assert!(resolve(&o, &input, &encoders(), 4).is_ok());
    let o = TranscodeOptions {
        codec: VideoCodec::Hevc,
        ..o
    };
    let issue = resolve(&o, &input, &encoders(), 4).unwrap_err();
    assert!(issue.blocks);
}
