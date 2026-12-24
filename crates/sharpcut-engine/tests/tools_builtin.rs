use std::collections::HashSet;

use sharpcut_engine::export::planner::VideoParams;
use sharpcut_engine::tools::TranscodeOptions;
use sharpcut_engine::tools::builtin::{Group, Tag, builtins};
use sharpcut_engine::tools::options::{codecs_for, conform, fit_to};
use sharpcut_media::Rational;
use sharpcut_media::export::Container;
use sharpcut_media::export::streams::DisplayParams;
use sharpcut_media::transcode::{AudioTarget, RateControl, VideoCodec};

fn source(width: u32, height: u32, rate: (i64, i64)) -> VideoParams {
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
            sar: (1, 1),
            color: [0; 4],
            hdr: Vec::new(),
            crop: Default::default(),
        },
        encoder: Ok("libx264".into()),
        unsupported_in: Vec::new(),
    }
}

#[test]
fn names_are_unique_and_one_is_recommended() {
    let all = builtins();
    let names: HashSet<_> = all.iter().map(|b| &b.name).collect();
    assert_eq!(names.len(), all.len());
    let recommended: Vec<_> = all.iter().filter(|b| b.tag == Tag::Recommended).collect();
    assert_eq!(recommended.len(), 1);
    assert_eq!(all[0].tag, Tag::Recommended);
}

#[test]
fn each_group_is_listed_together() {
    let mut groups: Vec<Group> = builtins().iter().map(|b| b.group).collect();
    let all = groups.len();
    groups.dedup();
    let distinct: HashSet<_> = groups.iter().map(|g| format!("{g:?}")).collect();
    assert_eq!(distinct.len(), groups.len(), "of {all}");
}

#[test]
fn every_preset_fits_its_container_and_its_own_rules() {
    let v = source(1920, 1080, (30, 1));
    for b in builtins() {
        let (fitted, changed) = fit_to(b.options.container, &b.options);
        assert!(!changed, "{}: {fitted:?}", b.name);
        if b.options.container == Container::MpegPs {
            let same = conform(&b.options, Some(&v));
            assert_eq!(
                format!("{same:?}"),
                format!("{:?}", b.options),
                "{}",
                b.name
            );
        }
    }
}

#[test]
fn recording_presets_keep_size_and_rate() {
    for b in builtins().iter().filter(|b| b.group == Group::Recordings) {
        let o = conform(&b.options, Some(&source(355, 289, (10, 1))));
        assert!(
            o.fps.is_none() && o.size.is_none() && o.short_side.is_none(),
            "{}",
            b.name
        );
        assert!(o.auto_deinterlace, "{}", b.name);
    }
}

#[test]
fn the_asked_for_rates_are_there_for_4k_and_1080p() {
    let names: HashSet<String> = builtins().into_iter().map(|b| b.name).collect();
    for size in ["4K", "1080p"] {
        for rate in ["23.976", "24", "25", "29.97", "30", "50", "59.94", "60"] {
            assert!(names.contains(&format!("{size} {rate}")), "{size} {rate}");
        }
    }
    for dvd in [
        "NTSC DVD 16:9",
        "PAL DVD 4:3",
        "PAL 16:9 MP4",
        "NTSC 4:3 MP4",
    ] {
        assert!(names.contains(dvd), "{dvd}");
    }
}

fn rate_of(o: &TranscodeOptions) -> Option<(i32, i32)> {
    o.fps.map(|f| (f.num, f.den))
}

#[test]
fn a_gif_is_silent_and_never_faster_than_asked() {
    let (mut o, changed) = fit_to(Container::Gif, &TranscodeOptions::default());
    assert!(changed);
    assert_eq!(
        (o.codec, o.audio.clone()),
        (VideoCodec::Gif, AudioTarget::Drop)
    );
    o.max_fps = Some(Rational::new(15, 1));
    let slow = source(640, 360, (10, 1));
    assert_eq!(rate_of(&conform(&o, Some(&slow))), None);
    let fast = source(640, 360, (60, 1));
    assert_eq!(rate_of(&conform(&o, Some(&fast))), Some((15, 1)));
    // GIF players cannot show more than 50.
    o.max_fps = None;
    assert_eq!(rate_of(&conform(&o, Some(&fast))), Some((50, 1)));
}

#[test]
fn profiles_belong_to_prores_and_dnxhr() {
    let prores = TranscodeOptions {
        container: Container::Mov,
        codec: VideoCodec::ProRes,
        ..TranscodeOptions::default()
    };
    let v = source(1920, 1080, (25, 1));
    assert_eq!(conform(&prores, Some(&v)).rate, RateControl::Profile(3));
    let h264 = TranscodeOptions {
        rate: RateControl::Profile(3),
        ..TranscodeOptions::default()
    };
    assert_eq!(conform(&h264, Some(&v)).rate, RateControl::default());
}

#[test]
fn each_codec_is_offered_only_where_it_fits() {
    use VideoCodec as V;
    let has = |c, v| codecs_for(c).0.contains(&v);
    assert!(has(Container::Mov, V::ProRes) && has(Container::Mkv, V::DnxHr));
    assert!(!has(Container::Mp4, V::ProRes) && !has(Container::WebM, V::Mjpeg));
    assert!(has(Container::Mkv, V::Ffv1) && !has(Container::Mov, V::Ffv1));
    assert_eq!(codecs_for(Container::Avi).0, [V::Mpeg4, V::Mjpeg]);
    assert_eq!(codecs_for(Container::Gif).0, [V::Gif]);
    assert!(codecs_for(Container::Gif).1.is_empty());
}
