mod support;

use sharpcut_media::probe;
use support::{Sample, generate};

fn audio_count(s: Sample) -> usize {
    let g = generate(s);
    let info = probe(&g.path).unwrap();
    assert!(info.video.is_some());
    info.audio_streams
}

#[test]
fn av_h264_has_one_audio_stream() {
    assert_eq!(audio_count(Sample::AvH264), 1);
}

#[test]
fn video_only_has_no_audio() {
    assert_eq!(audio_count(Sample::VideoOnly), 0);
}

#[test]
fn two_audio_has_two_streams() {
    assert_eq!(audio_count(Sample::TwoAudio), 2);
}

#[test]
fn av_vfr_has_audio() {
    assert_eq!(audio_count(Sample::AvVfr), 1);
}

#[test]
fn av_start_offset_starts_late() {
    let g = generate(Sample::AvStartOffset);
    let info = probe(&g.path).unwrap();
    assert_eq!(info.audio_streams, 1);
    assert!(
        info.start.to_seconds() > 1.3,
        "start {}",
        info.start.to_seconds()
    );
}

#[test]
fn av_second_is_small_mono() {
    let g = generate(Sample::AvSecond);
    let info = probe(&g.path).unwrap();
    let v = info.video.unwrap();
    assert_eq!((v.width, v.height), (320, 180));
    assert_eq!(info.audio_streams, 1);
}
