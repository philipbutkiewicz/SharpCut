use sharpcut_media::transcode::{AudioCodec, AudioTarget, RateControl, VideoCodec};

use super::options::{even_size, target_size};
use super::{InputInfo, TranscodeOptions};

const UNKNOWN_AUDIO_BPS: f64 = 192_000.0;

/// Bytes, and whether it is only a rough guess.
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
            let factor = match o.codec {
                VideoCodec::H264 => 1.0,
                VideoCodec::Hevc | VideoCodec::Vp9 => 0.65,
                VideoCodec::Av1 => 0.5,
                VideoCodec::Mpeg2 => 2.0,
                VideoCodec::Mpeg4 => 1.6,
                VideoCodec::Mjpeg => 6.0,
                // Lossless, or all but.
                VideoCodec::Ffv1 => 40.0,
                VideoCodec::Gif => 30.0,
                VideoCodec::ProRes | VideoCodec::DnxHr => 30.0,
            };
            let bpp = 0.07 * ((f64::from(q) - 65.0) / 12.0).exp2() * factor;
            let bytes = (pixels_per_sec * bpp + audio_bps) / 8.0 * secs;
            (bytes.round() as u64, true)
        }
    }
}

fn source_bps(src: &InputInfo, index: usize) -> f64 {
    let known = src
        .streams
        .iter()
        .find(|s| s.index == index)
        // SAFETY: the parameters own a valid AVCodecParameters for their whole life.
        .map(|s| unsafe { (*s.params.as_ptr()).bit_rate });
    match known {
        Some(bps) if bps > 0 => bps as f64,
        _ => UNKNOWN_AUDIO_BPS,
    }
}
