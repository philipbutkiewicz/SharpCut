#![cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
mod support;

use std::process::Command;

use sharpcut_media::vdec::{DecodedVideo, VideoDecoder, VideoPicture};
use sharpcut_media::{
    Demuxer, HwFallback, HwPreference, MediaError, Rational, StreamKind, Timestamp,
};
use support::{Sample, generate};

fn open(path: &std::path::Path, hw: HwPreference) -> (Demuxer, VideoDecoder) {
    let d = Demuxer::open(path, None).unwrap();
    let tb = d.info().video.as_ref().unwrap().time_base;
    let dec = VideoDecoder::new(d.video_parameters(), tb, hw).unwrap();
    (d, dec)
}

fn decode(d: &mut Demuxer, dec: &mut VideoDecoder, limit: usize) -> Vec<DecodedVideo> {
    let mut out = Vec::new();
    while let Some(p) = d.read().unwrap() {
        if p.kind != StreamKind::Video {
            continue;
        }
        dec.send(p).unwrap();
        while let Some(f) = dec.receive().unwrap() {
            out.push(f);
        }
        if out.len() >= limit {
            break;
        }
    }
    if out.len() < limit {
        dec.drain();
        while let Some(f) = dec.receive().unwrap() {
            out.push(f);
        }
    }
    out.truncate(limit);
    out
}

fn is_rgba(f: &DecodedVideo) -> bool {
    matches!(f.picture, VideoPicture::Rgba { .. })
}

fn rgba(p: &VideoPicture) -> &[u8] {
    match p {
        VideoPicture::Rgba { data, .. } => data,
        VideoPicture::Hardware(_) => panic!("expected rgba"),
    }
}

/// The driver's decode profiles (`VAProfile` in va.h), `None` without a VAAPI device.
#[cfg(target_os = "linux")]
fn decode_profiles() -> Option<Vec<i32>> {
    use std::ffi::{c_int, c_void};

    use ffmpeg_next::ffi::*;

    #[link(name = "va")]
    unsafe extern "C" {
        fn vaMaxNumEntrypoints(display: *mut c_void) -> c_int;
        fn vaQueryConfigEntrypoints(
            display: *mut c_void,
            profile: c_int,
            entrypoints: *mut c_int,
            count: *mut c_int,
        ) -> c_int;
    }
    const VLD: c_int = 1;

    if !support::register_renderer(true) {
        return None;
    }
    let node = sharpcut_media::hw::render_nodes().into_iter().next()?;
    let mut device = std::ptr::null_mut();
    // SAFETY: the out pointer and the name are valid, and no options are allowed. The display is
    // used before the one reference to the device is dropped.
    unsafe {
        let kind = AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI;
        let none = std::ptr::null_mut();
        if av_hwdevice_ctx_create(&mut device, kind, node.as_ptr(), none, 0) < 0 {
            return None;
        }
        let context = (*device).data as *const AVHWDeviceContext;
        let display = (*((*context).hwctx as *const AVVAAPIDeviceContext)).display;
        let mut list = vec![0; vaMaxNumEntrypoints(display) as usize];
        let found = (0..64)
            .filter(|profile| {
                let mut n = 0;
                vaQueryConfigEntrypoints(display, *profile, list.as_mut_ptr(), &mut n) == 0
                    && list[..n as usize].contains(&VLD)
            })
            .collect();
        av_buffer_unref(&mut device);
        Some(found)
    }
}

/// True when this Linux machine has no VAAPI device at all, such as a container.
fn skip(name: &str) -> bool {
    #[cfg(target_os = "linux")]
    if decode_profiles().is_none() {
        eprintln!("SKIPPED {name}: no VAAPI device");
        return true;
    }
    let _ = name;
    false
}

#[test]
fn auto_uses_hardware_and_yields_hardware_frames() {
    if skip("auto_uses_hardware_and_yields_hardware_frames") {
        return;
    }
    let s = generate(Sample::AvH264);
    let (mut d, mut dec) = open(&s.path, HwPreference::Auto);
    if cfg!(not(target_os = "macos")) && !dec.uses_hardware() {
        eprintln!(
            "SKIPPED auto_uses_hardware_and_yields_hardware_frames: no hardware device (fallback {:?})",
            dec.fallback_reason()
        );
        return;
    }
    assert!(dec.uses_hardware());
    assert_eq!(dec.fallback_reason(), None);
    let frames = decode(&mut d, &mut dec, 20);
    assert_eq!(frames.len(), 20);
    assert!(
        frames
            .iter()
            .all(|f| matches!(f.picture, VideoPicture::Hardware(_)))
    );
    assert!(dec.uses_hardware());
}

#[test]
fn download_matches_software_pts_and_pixels() {
    if skip("download_matches_software_pts_and_pixels") {
        return;
    }
    let s = generate(Sample::AvH264);
    let (mut d, mut sw) = open(&s.path, HwPreference::Off);
    assert!(!sw.uses_hardware());
    let soft = decode(&mut d, &mut sw, 20);
    let (mut d, mut hw) = open(&s.path, HwPreference::Auto);
    hw.set_download(true);
    let hard = decode(&mut d, &mut hw, 20);
    assert!(hw.uses_hardware());
    assert_eq!(soft.len(), 20);
    assert_eq!(hard.len(), 20);
    assert_same(&soft, &hard, 6.0);
}

fn mean_diff(a: &DecodedVideo, b: &DecodedVideo) -> f64 {
    let (x, y) = (rgba(&a.picture), rgba(&b.picture));
    assert_eq!(x.len(), y.len());
    let sum: u64 = x.iter().zip(y).map(|(p, q)| p.abs_diff(*q) as u64).sum();
    sum as f64 / x.len() as f64
}

/// Same times and sizes, and pixels at most `limit` apart on average in every frame.
fn assert_same(soft: &[DecodedVideo], hard: &[DecodedVideo], limit: f64) {
    assert_eq!(soft.len(), hard.len());
    let mut worst = 0.0f64;
    for (a, b) in soft.iter().zip(hard) {
        assert_eq!(a.pts, b.pts);
        assert_eq!(size(&a.picture), size(&b.picture));
        worst = worst.max(mean_diff(a, b));
    }
    eprintln!("worst mean abs diff {worst}");
    assert!(worst < limit, "mean abs diff {worst}");
}

fn size(p: &VideoPicture) -> (u32, u32) {
    match p {
        VideoPicture::Rgba { width, height, .. } => (*width, *height),
        VideoPicture::Hardware(_) => panic!("expected rgba"),
    }
}

fn encode(dir: &std::path::Path, name: &str, size: &str, args: &[&str]) -> std::path::PathBuf {
    encode_long(dir, name, size, 2, args)
}

fn encode_long(
    dir: &std::path::Path,
    name: &str,
    size: &str,
    secs: u32,
    args: &[&str],
) -> std::path::PathBuf {
    let path = dir.join(name);
    let status = Command::new(support::ffmpeg())
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(["-f", "lavfi", "-i"])
        .arg(format!("testsrc2=size={size}:rate=25:duration={secs}"))
        .args(args)
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success(), "{name}");
    path
}

fn assert_download_matches(path: &std::path::Path) {
    let (mut d, mut sw) = open(path, HwPreference::Off);
    let soft = decode(&mut d, &mut sw, 10);
    let (mut d, mut hw) = open(path, HwPreference::Auto);
    hw.set_download(true);
    let hard = decode(&mut d, &mut hw, 10);
    assert!(hw.uses_hardware());
    assert_same(&soft, &hard, 1.0);
}

#[test]
fn a_downloaded_frame_keeps_its_colour_range() {
    if skip("a_downloaded_frame_keeps_its_colour_range") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    // Dark grey, which the wrong range moves by more than the limit.
    let filter = "drawbox=color=0x202020:t=fill,scale=out_range=full";
    let args = ["-vf", filter, "-color_range", "pc", "-pix_fmt", "yuv420p"];
    assert_download_matches(&encode(dir.path(), "range.mp4", "640x360", &args));
}

/// VideoToolbox ignores cropping on the left and top.
#[cfg(target_os = "linux")]
#[test]
fn a_downloaded_frame_is_cropped() {
    if skip("a_downloaded_frame_is_cropped") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let args = [
        "-x264-params",
        "crop-rect=64,32,16,8",
        "-pix_fmt",
        "yuv420p",
    ];
    assert_download_matches(&encode(dir.path(), "crop.mp4", "640x360", &args));
}

/// FFmpeg's own AV1 decoder does not open with such a header, libdav1d only warns.
#[cfg(target_os = "linux")]
#[test]
fn av1_with_an_unreadable_header_opens_in_software() {
    if skip("av1_with_an_unreadable_header_opens_in_software") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let args = ["-c:v", "libsvtav1", "-pix_fmt", "yuv420p"];
    let path = encode(dir.path(), "header.mp4", "640x360", &args);
    let mut bytes = std::fs::read(&path).unwrap();
    // The size of the sequence header in the `av1C` box, after four bytes of flags and the OBU type.
    let at = bytes.windows(4).position(|w| w == b"av1C").unwrap() + 4 + 4 + 1;
    bytes[at] = 0x7f;
    std::fs::write(&path, bytes).unwrap();
    let (mut d, mut dec) = open(&path, HwPreference::Auto);
    assert!(!dec.uses_hardware());
    assert_eq!(dec.fallback_reason(), Some(HwFallback::Unsupported));
    assert_eq!(decode(&mut d, &mut dec, 10).len(), 10);
}

/// FFmpeg would go on in software on a single thread.
#[cfg(target_os = "linux")]
#[test]
fn a_stream_refused_while_decoding_asks_for_a_software_decoder() {
    if skip("a_stream_refused_while_decoding_asks_for_a_software_decoder") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    // Wider than most GPUs take for H.264.
    let args = [
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-pix_fmt",
        "yuv420p",
    ];
    let path = encode(dir.path(), "wide.mp4", "8320x480", &args);
    let (mut d, mut dec) = open(&path, HwPreference::Auto);
    assert!(dec.uses_hardware());
    let mut failed = false;
    while let Some(p) = d.read().unwrap() {
        failed |= dec.send(p).err() == Some(MediaError::HwFailed);
        match dec.receive() {
            Ok(None) => {}
            Ok(Some(f)) => panic!("a frame at {:?} from the refused decoder", f.pts),
            Err(e) => failed |= e == MediaError::HwFailed,
        }
    }
    assert!(failed);
    assert!(!dec.uses_hardware());
    assert_eq!(dec.fallback_reason(), Some(HwFallback::Unsupported));
    let (mut d, _) = open(&path, HwPreference::Off);
    dec.reopen_software(d.video_parameters()).unwrap();
    assert_eq!(decode(&mut d, &mut dec, 5).len(), 5);
}

#[cfg(target_os = "linux")]
fn packets(path: &std::path::Path) -> Vec<sharpcut_media::Packet> {
    let mut d = Demuxer::open(path, None).unwrap();
    let mut out = Vec::new();
    while let Some(p) = d.read().unwrap() {
        if p.kind == StreamKind::Video {
            out.push(p);
        }
    }
    out
}

/// FFmpeg holds a hardware picture back until enough packets followed to know its place.
#[cfg(target_os = "linux")]
#[test]
fn scrubbing_in_hardware_needs_only_the_keyframe() {
    if skip("scrubbing_in_hardware_needs_only_the_keyframe") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let args = [
        "-c:v", "libx264", "-pix_fmt", "yuv420p", "-g", "10", "-bf", "3",
    ];
    let path = encode(dir.path(), "scrub.mp4", "640x360", &args);
    let (mut d, mut sw) = open(&path, HwPreference::Off);
    let soft = decode(&mut d, &mut sw, usize::MAX);
    let (_, mut dec) = open(&path, HwPreference::Auto);
    dec.set_download(true);
    dec.set_low_latency(true).unwrap();
    for skipped in [10, 30] {
        dec.flush();
        let mut later = packets(&path).into_iter().skip(skipped);
        assert!(!dec.stopped_at_keyframe());
        dec.send(later.next().unwrap()).unwrap();
        let picture = dec.receive().unwrap().expect("a picture from one packet");
        assert_same(&soft[skipped..=skipped], &[picture], 1.5);
        assert!(dec.stopped_at_keyframe());
        dec.send(later.next().unwrap()).unwrap();
        assert!(dec.receive().unwrap().is_none());
    }
    dec.set_low_latency(false).unwrap();
    dec.flush();
    let mut hard = Vec::new();
    for p in packets(&path) {
        dec.send(p).unwrap();
        while let Some(f) = dec.receive().unwrap() {
            hard.push(f);
        }
    }
    dec.drain();
    while let Some(f) = dec.receive().unwrap() {
        hard.push(f);
    }
    assert_same(&soft, &hard, 1.5);
}

/// Seeks as the player does and returns the pictures of the next `n` packets that give one.
fn after_seek(
    d: &mut Demuxer,
    dec: &mut VideoDecoder,
    ms: i64,
    scrub: bool,
    n: usize,
) -> Result<Vec<DecodedVideo>, MediaError> {
    let micros = Rational::new(1, 1_000_000);
    let start = d.info().start.rescale(micros).pts;
    d.seek_to_keyframe(Timestamp::new(start + ms * 1000, micros))?;
    dec.set_low_latency(scrub)?;
    dec.flush();
    let mut out = Vec::new();
    while out.len() < n {
        let Some(p) = d.read()? else {
            dec.drain();
            while let Some(f) = dec.receive()? {
                out.push(f);
            }
            break;
        };
        if p.kind != StreamKind::Video {
            continue;
        }
        dec.send(p)?;
        while let Some(f) = dec.receive()? {
            out.push(f);
        }
    }
    out.truncate(n);
    Ok(out)
}

/// Every picture is the one software decoding gives at that time.
fn assert_among(soft: &[DecodedVideo], hard: &[DecodedVideo], what: &str) {
    for h in hard {
        let same = soft.iter().position(|s| s.pts == h.pts);
        let i = same.unwrap_or_else(|| panic!("{what}: no picture at {:?}", h.pts));
        eprint!("{what}: ");
        assert_same(&soft[i..=i], std::slice::from_ref(h), 6.0);
    }
}

/// A seek in MPEG-TS lands between two keyframes.
#[test]
fn seeks_do_not_cost_the_hardware_decoder() {
    if skip("seeks_do_not_cost_the_hardware_decoder") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let h264 = ["-c:v", "libx264", "-pix_fmt", "yuv420p", "-x264-params"];
    let hevc = ["-c:v", "libx265", "-pix_fmt", "yuv420p", "-x265-params"];
    let closed = "keyint=50:min-keyint=50:bframes=3:scenecut=0";
    let open_gop = "keyint=50:min-keyint=50:open-gop=1:log-level=error";
    for (name, codec, params) in [
        ("closed.ts", h264, closed),
        ("closed.mts", h264, closed),
        ("closed.mp4", h264, closed),
        ("hevc.ts", hevc, open_gop),
        ("hevc.mkv", hevc, open_gop),
    ] {
        let args = [&codec[..], &[params]].concat();
        let path = encode_long(dir.path(), name, "640x360", 12, &args);
        let (mut d, mut sw) = open(&path, HwPreference::Off);
        let soft = decode(&mut d, &mut sw, usize::MAX);
        let (mut d, mut hw) = open(&path, HwPreference::Auto);
        if cfg!(not(target_os = "macos")) && !hw.uses_hardware() {
            eprintln!("SKIPPED {name}: no hardware decoder");
            continue;
        }
        hw.set_download(true);
        assert_same(&soft[..5], &decode(&mut d, &mut hw, 5), 6.0);
        for scrub in [false, true] {
            for ms in [2_500, 5_700, 9_100, 3_900, 0] {
                let what = format!("{name} at {ms} ms, scrub {scrub}");
                let n = if scrub { 1 } else { 12 };
                let hard = after_seek(&mut d, &mut hw, ms, scrub, n)
                    .unwrap_or_else(|e| panic!("{what}: {e:?}"));
                assert!(!hard.is_empty(), "{what}: no picture");
                assert_among(&soft, &hard, &what);
            }
        }
        assert!(hw.uses_hardware(), "{name}");
    }
}

/// Keyframes that are no IDR pictures: open groups, and intra refresh, which has no whole one.
#[test]
fn h264_without_idr_pictures_plays_undamaged_after_a_seek() {
    if skip("h264_without_idr_pictures_plays_undamaged_after_a_seek") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let open_gop = "keyint=50:min-keyint=50:bframes=3:scenecut=0:open-gop=1";
    let one_ref = "keyint=50:min-keyint=50:bframes=3:scenecut=0:open-gop=1:ref=1";
    let short = "keyint=30:min-keyint=30:bframes=5:b-pyramid=normal:open-gop=1";
    let refresh = "keyint=50:bframes=0:intra-refresh=1";
    for (name, params) in [
        ("open.ts", open_gop),
        ("open.mp4", open_gop),
        ("open.mkv", open_gop),
        ("one_ref.mp4", one_ref),
        ("short.mp4", short),
        ("refresh.ts", refresh),
        ("refresh.mp4", refresh),
    ] {
        // Damaged there, and D3D11VA does not say so.
        if cfg!(windows) && name.starts_with("refresh") {
            continue;
        }
        let args = [
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-x264-params",
            params,
        ];
        let path = encode_long(dir.path(), name, "640x360", 12, &args);
        let (mut d, mut sw) = open(&path, HwPreference::Off);
        let soft = decode(&mut d, &mut sw, usize::MAX);
        let (mut d, mut dec) = open(&path, HwPreference::Auto);
        if !dec.uses_hardware() {
            eprintln!("SKIPPED {name}: no hardware decoder");
            continue;
        }
        dec.set_download(true);
        assert_same(&soft[..5], &decode(&mut d, &mut dec, 5), 1.5);
        let refresh = name.starts_with("refresh");
        for scrub in [true, false, true] {
            for ms in [4_700, 9_100, 2_500, 6_100, 7_900, 1_300] {
                let what = format!("{name} at {ms} ms, scrub {scrub}");
                let n = if scrub { 1 } else { 40 };
                let mut pictures = after_seek(&mut d, &mut dec, ms, scrub, n);
                if refresh && pictures.as_ref().err() == Some(&MediaError::HwFailed) {
                    dec.reopen_software(d.video_parameters()).unwrap();
                    pictures = after_seek(&mut d, &mut dec, ms, scrub, n);
                }
                let pictures = pictures.unwrap_or_else(|e| panic!("{what}: {e:?}"));
                assert!(!pictures.is_empty(), "{what}");
                for (k, p) in pictures.iter().enumerate() {
                    let i = soft.iter().position(|s| s.pts == p.pts).unwrap();
                    let limit = if refresh { 6.0 } else { 1.5 };
                    // Some GPUs repeat the keyframe in place of the picture after it.
                    if cfg!(windows) && !scrub && k == 1 && mean_diff(&soft[i - 1], p) < limit {
                        continue;
                    }
                    eprint!("{what}: ");
                    assert_same(&soft[i..=i], std::slice::from_ref(p), limit);
                }
            }
        }
        assert!(refresh || dec.uses_hardware(), "{name}");
    }
}

/// As recordings of a broadcast do.
#[test]
fn a_file_that_starts_between_keyframes_stays_in_hardware() {
    if skip("a_file_that_starts_between_keyframes_stays_in_hardware") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    for (name, params) in [
        ("closed.ts", "keyint=50:min-keyint=50:scenecut=0"),
        ("open.ts", "keyint=50:min-keyint=50:scenecut=0:open-gop=1"),
    ] {
        let args = [
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-x264-params",
            params,
        ];
        let whole = encode_long(dir.path(), name, "640x360", 8, &args);
        let (mut d, mut sw) = open(&whole, HwPreference::Off);
        let soft = decode(&mut d, &mut sw, usize::MAX);
        let bytes = std::fs::read(&whole).unwrap();
        let cut = dir.path().join("cut.ts");
        std::fs::write(&cut, &bytes[bytes.len() / 188 / 6 * 188..]).unwrap();
        let (mut d, mut hw) = open(&cut, HwPreference::Auto);
        if cfg!(not(target_os = "macos")) && !hw.uses_hardware() {
            eprintln!("SKIPPED {name}: no hardware decoder");
            continue;
        }
        hw.set_download(true);
        let mut first = None;
        let mut hard = Vec::new();
        while let Some(p) = d.read().unwrap() {
            if p.kind != StreamKind::Video {
                continue;
            }
            first.get_or_insert(p.keyframe);
            hw.send(p).unwrap();
            while let Some(f) = hw.receive().unwrap() {
                hard.push(f);
            }
        }
        assert_eq!(first, Some(false), "cut between keyframes");
        assert!(hard.len() > 100, "{name}: {}", hard.len());
        assert_among(&soft, &hard, name);
        assert!(hw.uses_hardware(), "{name}");
    }
}

#[test]
fn a_stream_that_marks_no_keyframe_goes_to_software() {
    if skip("a_stream_that_marks_no_keyframe_goes_to_software") {
        return;
    }
    let s = generate(Sample::AvH264);
    let (mut d, mut dec) = open(&s.path, HwPreference::Auto);
    if !dec.uses_hardware() {
        eprintln!("SKIPPED a_stream_that_marks_no_keyframe_goes_to_software: no hardware decoder");
        return;
    }
    while let Some(mut p) = d.read().unwrap() {
        if p.kind == StreamKind::Video {
            p.keyframe = false;
            dec.send(p).unwrap();
            assert!(dec.receive().unwrap().is_none());
        }
    }
    dec.drain();
    assert_eq!(dec.receive().err(), Some(MediaError::HwFailed));
    assert_eq!(dec.fallback_reason(), Some(HwFallback::Unsupported));
}

/// Scrubbing stops at the keyframe, which here takes two packets.
#[cfg(target_os = "linux")]
#[test]
fn scrubbing_shows_both_fields() {
    if skip("scrubbing_shows_both_fields") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = sharpcut_testmedia::field_clip(&dir.path().join("fields.ts"));
    let (mut d, mut sw) = open(&path, HwPreference::Off);
    let soft = decode(&mut d, &mut sw, usize::MAX);
    assert_eq!(soft.len(), 50);
    let (_, mut hw) = open(&path, HwPreference::Auto);
    if cfg!(not(target_os = "macos")) && !hw.uses_hardware() {
        eprintln!("SKIPPED scrubbing_shows_both_fields: no hardware decoder");
        return;
    }
    hw.set_download(true);
    hw.set_low_latency(true).unwrap();
    for frame in [0, 22, 10] {
        hw.flush();
        let mut later = packets(&path).into_iter().skip(2 * frame);
        hw.send(later.next().unwrap()).unwrap();
        assert!(hw.receive().unwrap().is_none(), "half a picture");
        hw.send(later.next().unwrap()).unwrap();
        let hard = hw.receive().unwrap().expect("a picture from two fields");
        assert_among(&soft, &[hard], &format!("frame {frame}"));
    }
    assert!(hw.uses_hardware());
}

/// Every codec, in hardware exactly where the driver lists the profile.
#[cfg(target_os = "linux")]
#[test]
fn vaapi_yields_the_pictures_of_software_decoding() {
    let Some(profiles) = decode_profiles() else {
        eprintln!("SKIPPED vaapi_yields_the_pictures_of_software_decoding: no VAAPI device");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let ten = "yuv420p10le";
    for (name, size, codec, format, profile) in [
        ("h264.mp4", "1920x1080", "libx264", "yuv420p", 7),
        ("h264_10.mp4", "1920x1080", "libx264", ten, 36),
        ("hevc.mp4", "1920x1080", "libx265", "yuv420p", 17),
        ("hevc10.mp4", "1920x1080", "libx265", ten, 18),
        ("vp9.webm", "1920x1080", "libvpx-vp9", "yuv420p", 19),
        ("vp9_odd.webm", "853x479", "libvpx-vp9", "yuv420p", 19),
        ("vp9_10.webm", "1920x1080", "libvpx-vp9", ten, 21),
        ("av1.mp4", "1920x1080", "libsvtav1", "yuv420p", 32),
        ("av1_10.mkv", "1920x1080", "libsvtav1", ten, 32),
        ("vp8.webm", "1280x720", "libvpx", "yuv420p", 14),
        ("mpeg2.mpg", "1280x720", "mpeg2video", "yuv420p", 1),
        ("mpeg4.mp4", "1280x720", "mpeg4", "yuv420p", 2),
        ("mjpeg.mov", "1280x720", "mjpeg", "yuvj420p", 12),
    ] {
        let mut args = vec!["-c:v", codec, "-pix_fmt", format, "-g", "25"];
        match codec {
            "libx265" => args.extend(["-x265-params", "log-level=error"]),
            "libvpx-vp9" | "libvpx" => args.extend(["-deadline", "realtime", "-cpu-used", "8"]),
            _ => {}
        }
        let path = encode(dir.path(), name, size, &args);
        let (mut d, mut sw) = open(&path, HwPreference::Off);
        let soft = decode(&mut d, &mut sw, usize::MAX);
        let (mut d, mut hw) = open(&path, HwPreference::Auto);
        hw.set_download(true);
        let listed = profiles.contains(&profile);
        // A profile that is not offered is known before decoding.
        assert_eq!(hw.uses_hardware(), listed, "{name}");
        let hard = decode(&mut d, &mut hw, usize::MAX);
        assert_eq!(soft.len(), 50, "{name}");
        eprint!("{name}: hardware={} ", hw.uses_hardware());
        assert_same(&soft, &hard, 1.0);
        assert_eq!(hw.uses_hardware(), listed, "{name}");
        assert_eq!(hw.fallback_reason().is_none(), listed, "{name}");
    }
}

#[test]
fn off_does_not_use_hardware() {
    let s = generate(Sample::AvH264);
    let (mut d, mut dec) = open(&s.path, HwPreference::Off);
    assert!(!dec.uses_hardware());
    assert_eq!(dec.fallback_reason(), None);
    assert!(decode(&mut d, &mut dec, 5).iter().all(is_rgba));
}

#[test]
fn unsupported_stream_falls_back_and_still_decodes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("yuv444.mp4");
    let status = Command::new(support::ffmpeg())
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args([
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:rate=25:duration=2",
        ])
        .args(["-c:v", "libx264", "-pix_fmt", "yuv444p"])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    let (mut d, mut dec) = open(&path, HwPreference::Auto);
    assert!(!dec.uses_hardware());
    assert_eq!(dec.fallback_reason(), Some(HwFallback::Unsupported));
    let frames = decode(&mut d, &mut dec, 10);
    assert_eq!(frames.len(), 10);
    assert!(frames.iter().all(is_rgba));
}

#[test]
fn reopen_software_rebuilds_in_software() {
    if skip("reopen_software_rebuilds_in_software") {
        return;
    }
    let s = generate(Sample::AvH264);
    let (mut d, mut dec) = open(&s.path, HwPreference::Auto);
    assert!(dec.uses_hardware());
    dec.reopen_software(d.video_parameters()).unwrap();
    assert!(!dec.uses_hardware());
    assert!(decode(&mut d, &mut dec, 5).iter().all(is_rgba));
}
