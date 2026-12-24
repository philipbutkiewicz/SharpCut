//! Which encoders this machine has.

use std::ffi::CString;
use std::sync::OnceLock;

use ff::ffi;
use ff::packet::Mut;
use ffmpeg_next as ff;

use super::{RateControl, Speed, VideoCodec};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncoderInfo {
    pub name: String,
    pub codec: VideoCodec,
    pub hardware: bool,
    pub ten_bit: bool,
    pub two_pass: bool,
}

const SOFTWARE: [(&str, VideoCodec); 11] = [
    ("libx264", VideoCodec::H264),
    ("libx265", VideoCodec::Hevc),
    ("libsvtav1", VideoCodec::Av1),
    ("libvpx-vp9", VideoCodec::Vp9),
    ("mpeg2video", VideoCodec::Mpeg2),
    ("prores_ks", VideoCodec::ProRes),
    ("dnxhd", VideoCodec::DnxHr),
    ("mpeg4", VideoCodec::Mpeg4),
    ("mjpeg", VideoCodec::Mjpeg),
    ("ffv1", VideoCodec::Ffv1),
    ("gif", VideoCodec::Gif),
];

const HARDWARE: &[(&str, VideoCodec)] = &[
    ("h264_videotoolbox", VideoCodec::H264),
    ("hevc_videotoolbox", VideoCodec::Hevc),
    ("h264_mf", VideoCodec::H264),
    ("hevc_mf", VideoCodec::Hevc),
    ("av1_mf", VideoCodec::Av1),
    ("h264_amf", VideoCodec::H264),
    ("hevc_amf", VideoCodec::Hevc),
    ("av1_amf", VideoCodec::Av1),
    ("h264_nvenc", VideoCodec::H264),
    ("hevc_nvenc", VideoCodec::Hevc),
    ("av1_nvenc", VideoCodec::Av1),
    ("h264_qsv", VideoCodec::H264),
    ("hevc_qsv", VideoCodec::Hevc),
    ("av1_qsv", VideoCodec::Av1),
    ("vp9_qsv", VideoCodec::Vp9),
    #[cfg(target_os = "linux")]
    ("h264_vaapi", VideoCodec::H264),
    #[cfg(target_os = "linux")]
    ("hevc_vaapi", VideoCodec::Hevc),
    #[cfg(target_os = "linux")]
    ("av1_vaapi", VideoCodec::Av1),
];

/// The encoders that open and return a packet. The first call of each kind
/// encodes a frame with every candidate, so call it off the UI thread.
pub fn detect_encoders(hardware: bool) -> Vec<EncoderInfo> {
    static SOFT: OnceLock<Vec<EncoderInfo>> = OnceLock::new();
    static HARD: OnceLock<Vec<EncoderInfo>> = OnceLock::new();
    crate::probe::init();
    let mut list = SOFT.get_or_init(|| probe_all(&SOFTWARE, false)).clone();
    if hardware {
        list.extend_from_slice(HARD.get_or_init(|| probe_all(HARDWARE, true)));
    }
    list
}

fn probe_all(candidates: &[(&str, VideoCodec)], hardware: bool) -> Vec<EncoderInfo> {
    probe_with(candidates, hardware, |name, ten_bit| {
        #[cfg(target_os = "linux")]
        if super::vaapi::is_vaapi(name) {
            return super::vaapi::node_for(name, ten_bit).is_some();
        }
        test_encode(name, ten_bit, &RateControl::default(), Speed::Fast).is_ok()
    })
}

fn probe_with(
    candidates: &[(&str, VideoCodec)],
    hardware: bool,
    works: impl Fn(&str, bool) -> bool,
) -> Vec<EncoderInfo> {
    // Linked software, so it needs no probe, and closing SVT-AV1 can abort the process.
    let works = |name: &str, ten_bit| match name {
        "libsvtav1" => ff::encoder::find_by_name(name).is_some(),
        _ => works(name, ten_bit),
    };
    candidates
        .iter()
        .filter(|(name, _)| works(name, false))
        .map(|&(name, codec)| EncoderInfo {
            name: name.to_string(),
            codec,
            hardware,
            ten_bit: works(name, true),
            two_pass: matches!(name, "libx264" | "libx265" | "libvpx-vp9"),
        })
        .collect()
}

/// HDR to SDR needs a `zscale`, which only an FFmpeg with libzimg has.
pub fn can_tone_map() -> bool {
    crate::probe::init();
    ["zscale", "tonemap"]
        .iter()
        .all(|f| ff::filter::find(f).is_some())
}

/// The encoder's own number for a 0 to 100 quality.
pub fn native_quality(encoder: &str, q: u8) -> u8 {
    let q = q.min(100);
    // q * 0.4, rounded
    let step = ((u16::from(q) * 2 + 2) / 5) as u8;
    match encoder {
        // An HEVC QP means a higher quality than the same H.264 one. VideoToolbox and Media
        // Foundation take no QP.
        "libx265" | "hevc_amf" | "hevc_nvenc" | "hevc_qsv" | "hevc_vaapi" => (56 - step).min(51),
        // Quantizer scale, 2 (best) to 31.
        "mpeg2video" | "mpeg4" | "mjpeg" => {
            let off = u32::from(100 - q);
            (2 + off * off * 29 / 10_000) as u8
        }
        "libsvtav1" | "libvpx-vp9" => 63 - step,
        e if e.ends_with("_videotoolbox") || e.ends_with("_mf") => q,
        _ => 51 - step,
    }
}

/// Private and codec options to open `enc` with.
pub(crate) fn settings_for(
    enc: &str,
    rate: &RateControl,
    speed: Speed,
) -> Vec<(&'static str, String)> {
    let pick = |fast, medium, slow| -> &'static str {
        match speed {
            Speed::Fast => fast,
            Speed::Medium => medium,
            Speed::Slow => slow,
        }
    };
    let family = enc.rsplit('_').next().unwrap_or(enc);
    let mut out: Vec<(&'static str, String)> = match enc {
        "libx264" | "libx265" => vec![("preset", pick("veryfast", "medium", "slow").into())],
        "libsvtav1" => vec![("preset", pick("10", "8", "6").into())],
        "libvpx-vp9" => vec![
            ("cpu-used", pick("4", "2", "1").into()),
            ("deadline", "good".into()),
        ],
        _ => match family {
            "videotoolbox" if speed == Speed::Fast => vec![("prio_speed", "1".into())],
            // Without this Media Foundation picks Microsoft's software encoder.
            "mf" => vec![("hw_encoding", "1".into())],
            "amf" => vec![("quality", pick("speed", "balanced", "quality").into())],
            "nvenc" => vec![("preset", pick("p2", "p4", "p6").into())],
            "qsv" => vec![("preset", pick("veryfast", "medium", "slow").into())],
            _ => Vec::new(),
        },
    };
    match enc {
        "mpeg2video" => {
            mpeg2_settings(rate, &mut out);
            return out;
        }
        "prores_ks" | "dnxhd" => {
            let other = if enc == "dnxhd" { 2 } else { 3 };
            let profile = match *rate {
                RateControl::Profile(p) => p,
                _ => other,
            };
            out.push(("profile", profile.to_string()));
            if enc == "prores_ks" {
                // Some editors only take Apple's.
                out.push(("vendor", "apl0".into()));
            }
            return out;
        }
        "ffv1" => {
            out.push(("level", "3".into()));
            out.push(("slicecrc", "1".into()));
            return out;
        }
        "gif" => return out,
        "mpeg4" | "mjpeg" => {
            if let RateControl::Quality(q) = *rate {
                let n = native_quality(enc, q).to_string();
                out.push(("qmin", n.clone()));
                out.push(("qmax", n));
                return out;
            }
        }
        _ => {}
    }
    match *rate {
        RateControl::Bitrate { kbps, .. } => {
            out.push(("b", (u64::from(kbps) * 1000).to_string()));
            if family == "amf" {
                out.push(("rc", "vbr_peak".into()));
            }
        }
        RateControl::Profile(_) => {}
        RateControl::Quality(q) => {
            let n = native_quality(enc, q);
            match family {
                "videotoolbox" => {
                    let scaled = u32::from(n) * ffi::FF_QP2LAMBDA as u32;
                    out.push(("flags", "+qscale".into()));
                    out.push(("global_quality", scaled.to_string()));
                }
                "mf" => {
                    out.push(("rate_control", "quality".into()));
                    out.push(("quality", n.to_string()));
                }
                "amf" => {
                    // AV1 counts its quantizer to 255, not 51.
                    let qp = u16::from(n) * if enc == "av1_amf" { 5 } else { 1 };
                    out.push(("rc", "cqp".into()));
                    out.push(("qp_i", qp.to_string()));
                    out.push(("qp_p", qp.to_string()));
                }
                "nvenc" => {
                    out.push(("rc", "vbr".into()));
                    out.push(("cq", n.to_string()));
                    out.push(("b", "0".into()));
                }
                "vaapi" => {
                    // To 255 for AV1, as for AMF.
                    let qp = u16::from(n) * if enc == "av1_vaapi" { 5 } else { 1 };
                    out.push(("rc_mode", "CQP".into()));
                    out.push(("global_quality", qp.to_string()));
                }
                "qsv" => out.push(("global_quality", n.to_string())),
                _ => {
                    out.push(("crf", n.to_string()));
                    if enc == "libvpx-vp9" {
                        out.push(("b", "0".into()));
                    }
                }
            }
        }
    }
    out
}

/// DVD-Video limits. 8 Mbit/s leaves room for four AC-3 tracks.
fn mpeg2_settings(rate: &RateControl, out: &mut Vec<(&'static str, String)>) {
    const MAX: u64 = 8_000_000;
    let b = match *rate {
        RateControl::Bitrate { kbps, .. } => (u64::from(kbps) * 1000).min(MAX),
        RateControl::Quality(q) => {
            out.push(("qmin", native_quality("mpeg2video", q).to_string()));
            MAX
        }
        RateControl::Profile(_) => MAX,
    };
    out.push(("b", b.to_string()));
    out.push(("maxrate", MAX.to_string()));
    out.push(("minrate", "0".into()));
    out.push(("bufsize", "1835008".into()));
    out.push(("bf", "2".into()));
}

struct Dict(*mut ffi::AVDictionary);

impl Drop for Dict {
    fn drop(&mut self) {
        // SAFETY: the dictionary is owned by this wrapper; freeing null is allowed.
        unsafe { ffi::av_dict_free(&mut self.0) };
    }
}

/// Whether a VAAPI encoder works on this render node.
#[cfg(target_os = "linux")]
pub(super) fn works_on(name: &str, ten_bit: bool, node: &std::ffi::CStr) -> bool {
    test_encode_on(
        name,
        ten_bit,
        &RateControl::default(),
        Speed::Fast,
        Some(node),
    )
    .is_ok()
}

/// Encodes one 640x360 frame. An option the encoder does not take is a failure.
fn test_encode(name: &str, ten_bit: bool, rate: &RateControl, speed: Speed) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    if super::vaapi::is_vaapi(name) {
        let node = super::vaapi::node_for(name, ten_bit).ok_or("no gpu")?;
        return test_encode_on(name, ten_bit, rate, speed, Some(&node));
    }
    test_encode_on(name, ten_bit, rate, speed, None)
}

/// `node` is the GPU of a VAAPI encoder.
#[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
fn test_encode_on(
    name: &str,
    ten_bit: bool,
    rate: &RateControl,
    speed: Speed,
    node: Option<&std::ffi::CStr>,
) -> Result<(), String> {
    crate::probe::init();
    let codec = ff::encoder::find_by_name(name).ok_or("not built in")?;
    let hardware = !SOFTWARE.iter().any(|(n, _)| *n == name);
    let format = match (ten_bit, hardware) {
        _ if name == "prores_ks" => ff::format::Pixel::YUV422P10LE,
        (false, _) if name == "dnxhd" => ff::format::Pixel::YUV422P,
        (true, _) if name == "dnxhd" => ff::format::Pixel::YUV422P10LE,
        (false, _) if name == "mjpeg" => ff::format::Pixel::YUVJ420P,
        (false, _) if name == "gif" => ff::format::Pixel::GRAY8,
        (false, false) => ff::format::Pixel::YUV420P,
        (false, true) => ff::format::Pixel::NV12,
        (true, false) => ff::format::Pixel::YUV420P10LE,
        (true, true) => ff::format::Pixel::P010LE,
    };
    let mut video = ff::codec::context::Context::new_with_codec(codec)
        .encoder()
        .video()
        .map_err(|e| e.to_string())?;
    video.set_width(640);
    video.set_height(360);
    video.set_format(format);
    video.set_time_base((1, 30));
    video.set_frame_rate(Some((30, 1)));

    #[cfg(target_os = "linux")]
    let upload = if let Some(node) = node {
        let upload =
            super::vaapi::Upload::new(node, format, 640, 360).map_err(|e| format!("gpu: {e}"))?;
        upload.attach(&mut video);
        Some(upload)
    } else {
        None
    };

    let mut dict = Dict(std::ptr::null_mut());
    // 10-bit DNxHR is HQX.
    let rate = match name {
        "dnxhd" if ten_bit => &RateControl::Profile(4),
        _ => rate,
    };
    for (key, value) in settings_for(name, rate, speed) {
        let key = CString::new(key).map_err(|e| e.to_string())?;
        let value = CString::new(value).map_err(|e| e.to_string())?;
        // SAFETY: both strings are NUL terminated and copied by the dictionary.
        unsafe { ffi::av_dict_set(&mut dict.0, key.as_ptr(), value.as_ptr(), 0) };
    }
    // SAFETY: the context is not open yet and was allocated for this codec.
    let r = unsafe { ffi::avcodec_open2(video.as_mut_ptr(), codec.as_ptr(), &mut dict.0) };
    if r < 0 {
        return Err(format!("open: {}", ff::Error::from(r)));
    }
    // SAFETY: dict is valid or null after avcodec_open2.
    if unsafe { ffi::av_dict_count(dict.0) } != 0 {
        return Err("option not taken".into());
    }

    let mut frame = ff::frame::Video::new(format, 640, 360);
    for plane in 0..frame.planes() {
        frame.data_mut(plane).fill(0);
    }
    frame.set_pts(Some(0));
    #[cfg(target_os = "linux")]
    if let Some(upload) = &upload {
        frame = upload.copy(&frame).map_err(|e| format!("upload: {e}"))?;
    }
    // SAFETY: the encoder is open; the frame matches its size and format.
    unsafe {
        let ctx = video.as_mut_ptr();
        let sent = ffi::avcodec_send_frame(ctx, frame.as_ptr());
        if sent < 0 {
            return Err(format!("send: {}", ff::Error::from(sent)));
        }
        ffi::avcodec_send_frame(ctx, std::ptr::null());
    }
    let mut packet = ff::Packet::empty();
    // SAFETY: the encoder is open and draining; packet is a valid empty packet.
    let mut receive =
        || unsafe { ffi::avcodec_receive_packet(video.as_mut_ptr(), packet.as_mut_ptr()) };
    let got = receive();
    if got < 0 {
        return Err(format!("receive: {}", ff::Error::from(got)));
    }
    // Closing SVT-AV1 undrained makes that abort likelier.
    while receive() >= 0 {}
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(enc: &str, rate: RateControl, speed: Speed, key: &str) -> Option<String> {
        settings_for(enc, &rate, speed)
            .into_iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_gpu_that_cannot_encode_is_passed_over() {
        use super::super::vaapi::{first_working, node_for};
        let order = |works: &str| {
            let nodes = [c"/a", c"/b", c"/c"].map(|n| n.to_owned()).to_vec();
            first_working(nodes, |n| works.contains(&n.to_str().unwrap()[1..]))
        };
        assert_eq!(order("bc").as_deref(), Some(c"/b"));
        assert_eq!(order(""), None);

        crate::probe::init();
        let Some(good) = node_for("h264_vaapi", false) else {
            eprintln!("SKIPPED a_gpu_that_cannot_encode_is_passed_over: no VAAPI encoder");
            return;
        };
        // No such file, then a device that is no GPU.
        let mut nodes = vec![c"/dev/dri/none".to_owned(), c"/dev/null".to_owned()];
        nodes.push(good.clone());
        let found = first_working(nodes, |n| works_on("h264_vaapi", false, n));
        assert_eq!(found, Some(good));
    }

    // Closing SVT-AV1 can abort the process, so detection must not open one.
    #[test]
    fn detection_lists_svt_av1_without_opening_it() {
        crate::probe::init();
        let opened = std::cell::RefCell::new(Vec::new());
        let list = probe_with(&SOFTWARE, false, |name, _| {
            opened.borrow_mut().push(name.to_string());
            true
        });
        assert!(!opened.borrow().iter().any(|n| n == "libsvtav1"));
        let built_in = ff::encoder::find_by_name("libsvtav1").is_some();
        let listed = list.iter().find(|e| e.name == "libsvtav1");
        assert_eq!(listed.is_some(), built_in);
        assert!(listed.is_none_or(|e| e.ten_bit && !e.two_pass));
    }

    #[test]
    fn quality_becomes_crf() {
        let q = RateControl::Quality(70);
        assert_eq!(value("libx264", q, Speed::Medium, "crf").unwrap(), "23");
        assert_eq!(value("libx265", q, Speed::Medium, "crf").unwrap(), "28");
        assert_eq!(value("libvpx-vp9", q, Speed::Medium, "b").unwrap(), "0");
    }

    // HEVC at a QP means more than H.264 at it: hardware takes libx265's numbers.
    #[test]
    fn hardware_hevc_has_the_software_quantizer() {
        for (q, hevc) in [(0, 51), (10, 51), (50, 36), (70, 28), (100, 16)] {
            assert_eq!(native_quality("libx265", q), hevc);
            for enc in ["hevc_amf", "hevc_nvenc", "hevc_qsv", "hevc_vaapi"] {
                assert_eq!(native_quality(enc, q), hevc, "{enc} at {q}");
            }
        }
    }

    #[test]
    fn only_hevc_hardware_differs_from_h264() {
        for (enc, at_70) in [
            ("libx264", 23),
            ("libsvtav1", 35),
            ("libvpx-vp9", 35),
            ("h264_amf", 23),
            ("h264_nvenc", 23),
            ("h264_qsv", 23),
            ("h264_vaapi", 23),
            ("av1_amf", 23),
            ("av1_nvenc", 23),
            ("av1_qsv", 23),
            ("av1_vaapi", 23),
            ("vp9_qsv", 23),
            ("h264_videotoolbox", 70),
            ("hevc_videotoolbox", 70),
            ("h264_mf", 70),
            ("hevc_mf", 70),
            ("av1_mf", 70),
        ] {
            assert_eq!(native_quality(enc, 70), at_70, "{enc}");
        }
    }

    #[test]
    fn bitrate_is_in_bits_and_has_no_crf() {
        let rate = RateControl::Bitrate {
            kbps: 1500,
            two_pass: false,
        };
        assert_eq!(
            value("libx264", rate, Speed::Medium, "b").unwrap(),
            "1500000"
        );
        assert_eq!(value("libx264", rate, Speed::Medium, "crf"), None);
    }

    #[test]
    fn speed_maps_to_each_encoder() {
        let q = RateControl::default();
        for (speed, x264, svt, vp9) in [
            (Speed::Fast, "veryfast", "10", "4"),
            (Speed::Medium, "medium", "8", "2"),
            (Speed::Slow, "slow", "6", "1"),
        ] {
            assert_eq!(value("libx264", q, speed, "preset").unwrap(), x264);
            assert_eq!(value("libx265", q, speed, "preset").unwrap(), x264);
            assert_eq!(value("libsvtav1", q, speed, "preset").unwrap(), svt);
            assert_eq!(value("libvpx-vp9", q, speed, "cpu-used").unwrap(), vp9);
        }
    }

    #[test]
    fn vaapi_quality_is_a_constant_quantizer() {
        let q = RateControl::Quality(70);
        for (enc, qp) in [
            ("h264_vaapi", "23"),
            ("hevc_vaapi", "28"),
            ("av1_vaapi", "115"),
        ] {
            assert_eq!(value(enc, q, Speed::Medium, "rc_mode").unwrap(), "CQP");
            assert_eq!(value(enc, q, Speed::Medium, "global_quality").unwrap(), qp);
            assert_eq!(value(enc, q, Speed::Medium, "crf"), None);
        }
        // Without a mode FFmpeg takes the best the driver has for a bitrate.
        let rate = RateControl::Bitrate {
            kbps: 1500,
            two_pass: false,
        };
        assert_eq!(
            value("av1_vaapi", rate, Speed::Medium, "b").unwrap(),
            "1500000"
        );
        assert_eq!(value("av1_vaapi", rate, Speed::Medium, "rc_mode"), None);
    }

    // T10 opens encoders with these: an option FFmpeg does not take would be ignored silently.
    #[test]
    fn every_listed_encoder_takes_its_settings() {
        let rates = [
            RateControl::Quality(0),
            RateControl::Quality(70),
            RateControl::Quality(100),
            RateControl::Bitrate {
                kbps: 2000,
                two_pass: false,
            },
        ];
        let mut failures = Vec::new();
        for e in detect_encoders(true) {
            for speed in [Speed::Fast, Speed::Medium, Speed::Slow] {
                for rate in rates {
                    for ten_bit in [false, true] {
                        if ten_bit && !e.ten_bit {
                            continue;
                        }
                        if let Err(why) = test_encode(&e.name, ten_bit, &rate, speed) {
                            failures.push(format!(
                                "{} 10bit={ten_bit} {rate:?} {speed:?}: {why}",
                                e.name
                            ));
                        }
                    }
                }
            }
        }
        assert!(failures.is_empty(), "{failures:#?}");
    }
}
