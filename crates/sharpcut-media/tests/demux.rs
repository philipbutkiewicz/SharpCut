mod support;

use sharpcut_media::{Demuxer, MediaError, Packet, Rational, StreamKind, Timestamp, probe};
use support::{Sample, generate};

fn read_all(d: &mut Demuxer) -> Vec<Packet> {
    let mut out = Vec::new();
    while let Some(p) = d.read().unwrap() {
        out.push(p);
    }
    out
}

#[test]
fn reads_av_in_nondecreasing_dts_with_leading_keyframe() {
    let s = generate(Sample::AvH264);
    let mut d = Demuxer::open(&s.path, None).unwrap();
    let packets = read_all(&mut d);
    let video: Vec<_> = packets
        .iter()
        .filter(|p| p.kind == StreamKind::Video)
        .collect();
    let audio: Vec<_> = packets
        .iter()
        .filter(|p| p.kind == StreamKind::Audio)
        .collect();
    assert!(!video.is_empty() && !audio.is_empty());
    assert!(video[0].keyframe);
    for set in [&video, &audio] {
        let dts: Vec<Timestamp> = set.iter().filter_map(|p| p.dts).collect();
        assert!(dts.windows(2).all(|w| w[0] <= w[1]));
        assert!(set.iter().all(|p| p.stream == set[0].stream));
    }
}

#[test]
fn seek_to_keyframe_lands_at_or_before_target_within_a_gop() {
    let s = generate(Sample::AvH264);
    let mut d = Demuxer::open(&s.path, None).unwrap();
    let target = Timestamp::new(3, Rational::new(1, 1));
    d.seek_to_keyframe(target).unwrap();
    let first = loop {
        let p = d.read().unwrap().expect("packet after seek");
        if p.kind == StreamKind::Video {
            break p;
        }
    };
    assert!(first.keyframe);
    let pts = first.pts.unwrap();
    assert!(pts <= target, "pts {} after target", pts.to_seconds());
    assert!(target.to_seconds() - pts.to_seconds() <= 2.0);
}

#[test]
fn set_audio_track_filters_to_chosen_stream() {
    let s = generate(Sample::TwoAudio);
    let info = probe(&s.path).unwrap();
    assert_eq!(info.audio_tracks.len(), 2);
    for (i, track) in info.audio_tracks.iter().enumerate() {
        let mut d = Demuxer::open(&s.path, None).unwrap();
        d.set_audio_track(i);
        let want = track.index;
        let packets = read_all(&mut d);
        let audio: Vec<_> = packets
            .iter()
            .filter(|p| p.kind == StreamKind::Audio)
            .collect();
        assert!(!audio.is_empty());
        assert!(audio.iter().all(|p| p.stream == want));
    }
}

#[test]
fn open_with_audio_track_selects_it() {
    let s = generate(Sample::TwoAudio);
    let info = probe(&s.path).unwrap();
    let mut d = Demuxer::open(&s.path, Some(1)).unwrap();
    let want = info.audio_tracks[1].index;
    assert!(
        read_all(&mut d)
            .iter()
            .filter(|p| p.kind == StreamKind::Audio)
            .all(|p| p.stream == want)
    );
}

#[test]
fn default_track_is_the_flagged_one() {
    let s = generate(Sample::TwoAudio);
    let info = probe(&s.path).unwrap();
    let def = info.audio_tracks.iter().position(|t| t.default).unwrap();
    let mut d = Demuxer::open(&s.path, None).unwrap();
    let want = info.audio_tracks[def].index;
    assert!(
        read_all(&mut d)
            .iter()
            .filter(|p| p.kind == StreamKind::Audio)
            .all(|p| p.stream == want)
    );
}

#[test]
fn audio_only_has_no_video() {
    let s = generate(Sample::AudioOnly);
    assert_eq!(
        Demuxer::open(&s.path, None).err(),
        Some(MediaError::NoVideo)
    );
}

#[test]
fn video_only_has_no_audio_parameters() {
    let s = generate(Sample::VideoOnly);
    let mut d = Demuxer::open(&s.path, None).unwrap();
    assert!(d.audio_parameters().is_none());
    assert!(read_all(&mut d).iter().all(|p| p.kind == StreamKind::Video));
}

#[test]
fn japanese_path_opens() {
    let s = generate(Sample::JapanesePath);
    let mut d = Demuxer::open(&s.path, None).unwrap();
    assert!(d.read().unwrap().is_some());
}

#[test]
fn track_info_reports_channels_and_rates() {
    let a = probe(&generate(Sample::AvSecond).path).unwrap();
    assert_eq!(a.audio_tracks.len(), 1);
    assert_eq!(a.audio_tracks[0].channels, 1);
    assert_eq!(a.audio_tracks[0].sample_rate, 22050);

    let b = probe(&generate(Sample::AvH264).path).unwrap();
    assert_eq!(b.audio_tracks[0].channels, 2);
    assert_eq!(b.audio_tracks[0].sample_rate, 48000);

    let c = probe(&generate(Sample::TwoAudio).path).unwrap();
    assert_eq!(c.audio_tracks.len(), 2);
    assert_eq!(c.audio_tracks.iter().filter(|t| t.default).count(), 1);
    assert_eq!(c.audio_streams, 2);
}

#[test]
fn an_unknown_audio_track_leaves_the_default_one() {
    let s = generate(Sample::AvH264);
    let d = Demuxer::open(&s.path, Some(7)).unwrap();
    assert!(d.audio_parameters().is_some());
    let none = Demuxer::open(&s.path, Some(usize::MAX)).unwrap();
    assert!(none.audio_parameters().is_none());
}
