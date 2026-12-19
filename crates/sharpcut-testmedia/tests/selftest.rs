use sharpcut_testmedia::{
    Cont, Kind, assert_clean, assert_frames, counter_frame_yuv420, generate, inspect,
    read_counter_luma8, x264_or_skip, x265_or_skip,
};
use std::path::Path;
use std::time::Instant;

fn leading_pictures(path: &Path) -> usize {
    ffmpeg_next::init().unwrap();
    let mut ictx = ffmpeg_next::format::input(path).unwrap();
    let vi = ictx
        .streams()
        .best(ffmpeg_next::media::Type::Video)
        .unwrap()
        .index();
    let mut key_pts: Option<i64> = None;
    let mut leading = 0;
    for (stream, packet) in ictx.packets() {
        if stream.index() != vi {
            continue;
        }
        if packet.is_key() {
            key_pts = packet.pts();
        } else if let (Some(k), Some(p)) = (key_pts, packet.pts())
            && p < k
        {
            leading += 1;
        }
    }
    leading
}

#[test]
fn closed_gop_fixture_decodes_clean_with_contiguous_counters() {
    if !x264_or_skip() {
        return;
    }
    let fx = generate(Kind::ClosedGop, Cont::Mp4);
    let f = inspect(&fx.path);
    assert_clean(&f);
    assert_frames(&f, 0..360);
    assert!(f.first_audio_pts_us.is_some());
    assert!((f.duration_us - 12_000_000).abs() < 200_000);
}

#[test]
fn open_gop_fixture_has_leading_pictures() {
    if !x264_or_skip() {
        return;
    }
    let fx = generate(Kind::OpenGopH264, Cont::Mp4);
    // One per keyframe after the first.
    assert!(leading_pictures(&fx.path) >= 11);
    assert_clean(&inspect(&fx.path));
}

#[test]
fn open_gop_hevc_fixture_has_leading_pictures() {
    if !x265_or_skip() {
        return;
    }
    let fx = generate(Kind::OpenGopHevc, Cont::Mkv);
    // One per keyframe after the first.
    assert!(leading_pictures(&fx.path) >= 11);
}

#[test]
fn ntsc_fixture_rate_is_30000_1001() {
    if !x264_or_skip() {
        return;
    }
    let fx = generate(Kind::Ntsc2997, Cont::Mp4);
    let f = inspect(&fx.path);
    let v = f
        .streams
        .iter()
        .find(|s| s.kind == sharpcut_testmedia::StreamKind::Video);
    assert_eq!(v.unwrap().avg_frame_rate, (30000, 1001));
    assert_clean(&f);
}

#[test]
fn hdr_fixture_carries_mastering_display_side_data() {
    if !x265_or_skip() {
        return;
    }
    let fx = generate(Kind::Hdr10Hevc10, Cont::Mp4);
    let hdr = inspect(&fx.path).hdr.expect("hdr facts");
    assert!(hdr.mastering_display);
    assert_eq!(hdr.content_light, Some((1000, 400)));
}

#[test]
fn verifier_flags_a_green_frame() {
    let (w, h) = (320, 180);
    let good = counter_frame_yuv420(1234, w, h);
    assert_eq!(read_counter_luma8(&good, w, w, h), Some(1234));
    let green = vec![0u8; w * h];
    assert_eq!(read_counter_luma8(&green, w, w, h), None);
    let black = vec![16u8; w * h];
    assert_eq!(read_counter_luma8(&black, w, w, h), None);
}

#[test]
fn long_sparse_fixture_is_cheap_to_generate() {
    if !x264_or_skip() {
        return;
    }
    let t = Instant::now();
    let fx = generate(Kind::LongSparse, Cont::Mp4);
    // Loose bound: only meant to catch a slow encoder preset on a loaded machine.
    assert!(t.elapsed().as_secs() < 60, "took {:?}", t.elapsed());
    let f = inspect(&fx.path);
    assert!((f.duration_us - 1_800_000_000).abs() < 1_000_000);
}

#[test]
fn track_variants_are_generated() {
    if !x264_or_skip() {
        return;
    }
    use sharpcut_testmedia::StreamKind::*;
    let n = |k, c, kind| {
        inspect(&generate(k, c).path)
            .streams
            .iter()
            .filter(|s| s.kind == kind)
            .count()
    };
    assert_eq!(n(Kind::TwoAudio, Cont::Mkv, Audio), 2);
    assert_eq!(n(Kind::SubtitleTrack, Cont::Mp4, Subtitle), 1);
    assert_eq!(n(Kind::AttachedPicture, Cont::Mp4, AttachedPic), 1);
    let f = inspect(&generate(Kind::AudioOffset, Cont::Mp4).path);
    assert!(f.first_audio_pts_us.unwrap() >= 400_000);
    let f = inspect(&generate(Kind::Vfr, Cont::Mkv).path);
    assert_clean(&f);
    let f = inspect(&generate(Kind::IntraOnly, Cont::Mkv).path);
    assert_clean(&f);
    let f = inspect(&generate(Kind::Interlaced, Cont::Mp4).path);
    assert_clean(&f);
}

#[test]
fn every_plain_kind_decodes_clean_in_every_container() {
    if !x264_or_skip() {
        return;
    }
    for cont in [Cont::Mp4, Cont::Mov, Cont::Mkv, Cont::Ts] {
        for kind in [Kind::BFrames, Kind::OpenGopH264, Kind::TwoAudio] {
            assert_clean(&inspect(&generate(kind, cont).path));
        }
    }
    assert_clean(&inspect(&generate(Kind::Hd1080, Cont::Mp4).path));
}
