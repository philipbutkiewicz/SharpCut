use sharpcut_media::transcode::{AudioCodec, AudioTarget, RateControl, VideoCodec};

use super::options::{even_size, software_encoder, target_size};
use super::{InputInfo, TranscodeOptions};

const UNKNOWN_AUDIO_BPS: f64 = 192_000.0;

/// (bytes, rough)
pub fn estimate(o: &TranscodeOptions, src: &InputInfo, duration_us: i64) -> (u64, bool) {
    let secs = duration_us.max(0) as f64 / 1e6;
    let audio_bps: f64 = match &o.audio {
        AudioTarget::Drop => 0.0,
        AudioTarget::Encode { codec, kbps, .. } => {
            let bps = match codec {
                // 16-bit stereo, as is and packed.
                AudioCodec::Pcm => 1_536_000.0,
                AudioCodec::Alac => 900_000.0,
                _ => f64::from(*kbps) * 1000.0,
            };
            bps * src.params.audio.len() as f64
        }
        AudioTarget::Copy => src
            .params
            .audio
            .iter()
            .map(|a| source_bps(src, a.stream))
            .sum(),
    };
    let video = src.params.video.as_ref();
    let pixels_per_sec = video.map_or(0.0, |v| {
        let (w, h) = target_size(o, src).map_or((v.width, v.height), even_size);
        let (num, den) = o.fps.map_or(v.frame_rate, |r| (r.num.into(), r.den.into()));
        let fps = if num > 0 && den > 0 {
            num as f64 / den as f64
        } else {
            30.0
        };
        f64::from(w) * f64::from(h) * fps
    });
    match o.rate {
        RateControl::Bitrate { kbps, .. } => {
            let video_bps = video.map_or(0.0, |_| f64::from(kbps) * 1000.0);
            let bytes = (video_bps + audio_bps) / 8.0 * secs * 1.02;
            (bytes.round() as u64, false)
        }
        // Bits per pixel of the published data rates.
        RateControl::Profile(p) => {
            let bpp = if o.codec == VideoCodec::ProRes {
                [0.72, 1.64, 2.36, 3.54, 5.3, 8.0]
                    .get(usize::from(p))
                    .copied()
                    .unwrap_or(3.54)
            } else {
                [0.73, 2.4, 3.54, 3.54, 7.1]
                    .get(usize::from(p).saturating_sub(1))
                    .copied()
                    .unwrap_or(3.54)
            };
            let bytes = (pixels_per_sec * bpp + audio_bps) / 8.0 * secs;
            (bytes.round() as u64, true)
        }
        RateControl::Quality(q) => {
            let encoder = o.encoder.as_deref();
            let (at_70, doubles) = bits_per_pixel(encoder.unwrap_or(software_encoder(o.codec)));
            let bpp = at_70 * ((f64::from(q) - 70.0) / doubles).exp2();
            let detail = if matches!(o.codec, VideoCodec::Ffv1 | VideoCodec::Gif) {
                1.0
            } else {
                detail(src)
            };
            let mut video_bps = pixels_per_sec * bpp * detail;
            if o.codec == VideoCodec::Mpeg2 {
                video_bps = video_bps.min(8_000_000.0);
            }
            let bytes = (video_bps + audio_bps) / 8.0 * secs;
            (bytes.round() as u64, true)
        }
    }
}

/// (at quality 70, quality steps that double it), measured on 720p and 1080p camera recordings;
/// NVENC, QSV, AMF, VAAPI and Media Foundation are guesses.
fn bits_per_pixel(encoder: &str) -> (f64, f64) {
    match encoder {
        "libx264" => (0.056, 13.0),
        "libx265" => (0.0175, 12.5),
        "libsvtav1" => (0.029, 24.0),
        "libvpx-vp9" => (0.037, 24.0),
        "h264_videotoolbox" => (0.108, 13.5),
        "hevc_videotoolbox" => (0.089, 11.0),
        "mpeg4" => (0.123, 19.0),
        "mpeg2video" => (0.15, 19.0),
        "mjpeg" => (0.42, 30.0),
        "ffv1" => (1.6, f64::INFINITY),
        "gif" => (2.8, f64::INFINITY),
        e if e.starts_with("hevc") => (0.04, 12.5),
        e if e.starts_with("av1") => (0.04, 20.0),
        _ => (0.08, 13.0),
    }
}

/// A source with few bits per pixel has little to code: a fifth of the bits gave about two thirds of the size.
fn detail(src: &InputInfo) -> f64 {
    const TYPICAL: f64 = 0.09;
    let Some(v) = src.params.video.as_ref() else {
        return 1.0;
    };
    let secs = src.media.duration.map_or(0.0, |d| d.to_seconds());
    let bps = match stream_bps(src, v.stream) {
        Some(bps) => bps,
        None if secs > 0.0 => src.size as f64 * 8.0 / secs,
        None => return 1.0,
    };
    let (num, den) = v.frame_rate;
    if num <= 0 || den <= 0 {
        return 1.0;
    }
    let pixels = f64::from(v.width) * f64::from(v.height) * num as f64 / den as f64;
    let newer = matches!(v.codec.as_str(), "hevc" | "av1" | "vp9" | "vvc");
    let bpp = bps / pixels * if newer { 2.0 } else { 1.0 };
    (bpp / TYPICAL).powf(0.27).clamp(0.3, 1.0)
}

fn stream_bps(src: &InputInfo, index: usize) -> Option<f64> {
    src.streams
        .iter()
        .find(|s| s.index == index)
        // SAFETY: the parameters own a valid AVCodecParameters for their whole life.
        .map(|s| unsafe { (*s.params.as_ptr()).bit_rate })
        .filter(|&bps| bps > 0)
        .map(|bps| bps as f64)
}

fn source_bps(src: &InputInfo, index: usize) -> f64 {
    stream_bps(src, index).unwrap_or(UNKNOWN_AUDIO_BPS)
}
