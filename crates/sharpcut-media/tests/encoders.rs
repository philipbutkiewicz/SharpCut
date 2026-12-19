use sharpcut_media::transcode::{
    EncoderInfo, VideoCodec, can_tone_map, detect_encoders, native_quality,
};

fn find<'a>(list: &'a [EncoderInfo], name: &str) -> Option<&'a EncoderInfo> {
    list.iter().find(|e| e.name == name)
}

/// False means skip the check; a missing libx264 fails unless allowed.
fn x264_expected(list: &[EncoderInfo]) -> bool {
    let found = find(list, "libx264").is_some();
    assert!(
        found || std::env::var("SHARPCUT_ALLOW_NO_X264").as_deref() == Ok("1"),
        "libx264 is missing: install it or set SHARPCUT_ALLOW_NO_X264=1"
    );
    found
}

#[test]
fn software_encoders_listed() {
    let list = detect_encoders(false);
    if !x264_expected(&list) {
        return;
    }
    for (name, codec) in [("libx264", VideoCodec::H264), ("libx265", VideoCodec::Hevc)] {
        let e = find(&list, name).unwrap_or_else(|| panic!("{name} not listed"));
        assert_eq!(e.codec, codec);
        assert!(!e.hardware);
        assert!(e.two_pass);
    }
}

#[test]
fn hardware_false_lists_none() {
    assert!(detect_encoders(false).iter().all(|e| !e.hardware));
}

#[test]
fn hardware_true_keeps_the_software_ones() {
    let software = detect_encoders(false);
    let all = detect_encoders(true);
    for e in &software {
        assert!(all.contains(e), "{} dropped", e.name);
    }
    assert_eq!(detect_encoders(true), all);
}

#[test]
fn print_detected_encoders() {
    for e in detect_encoders(true) {
        println!(
            "FOUND {} hardware={} ten_bit={}",
            e.name, e.hardware, e.ten_bit
        );
    }
}

#[test]
fn quality_70_is_crf_23_for_x264_and_28_for_x265() {
    assert_eq!(native_quality("libx264", 70), 23);
    assert_eq!(native_quality("libx265", 70), 28);
}

#[test]
fn native_quality_follows_each_scale() {
    for e in ["h264_nvenc", "hevc_amf", "av1_qsv"] {
        assert_eq!(native_quality(e, 70), 23, "{e}");
    }
    assert_eq!(native_quality("libsvtav1", 70), 35);
    assert_eq!(native_quality("libvpx-vp9", 70), 35);
    assert_eq!(native_quality("hevc_videotoolbox", 70), 70);
    assert_eq!(native_quality("h264_mf", 70), 70);
    assert_eq!(native_quality("libx265", 0), 51);
    assert_eq!(native_quality("libx264", 255), 11);
}

#[cfg(target_os = "macos")]
#[test]
fn videotoolbox_h264_detected() {
    let list = detect_encoders(true);
    let e = find(&list, "h264_videotoolbox").expect("h264_videotoolbox");
    assert!(e.hardware);
    assert!(!e.two_pass);
    assert!(!e.ten_bit);
}

#[test]
fn can_tone_map_needs_zscale_and_tonemap() {
    ffmpeg_next::init().unwrap();
    let both = ["zscale", "tonemap"]
        .iter()
        .all(|f| ffmpeg_next::filter::find(f).is_some());
    assert_eq!(can_tone_map(), both);
}
