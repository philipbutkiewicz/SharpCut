use serde::{Deserialize, Serialize};
use sharpcut_media::Rational;
use sharpcut_media::export::Container;
use sharpcut_media::transcode::{
    AudioCodec, AudioTarget, Crop, EncoderInfo, Filters, HdrMode, RateControl, Scaler, Speed,
    VideoCodec, VideoTarget, interlaced_coding,
};

use super::{InputInfo, ToolIssue};
use crate::export::planner::VideoParams;
use crate::messages::MessageKey;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct TranscodeOptions {
    pub container: Container,
    pub codec: VideoCodec,
    pub encoder: Option<String>,
    pub size: Option<(u32, u32)>,
    /// A resolution preset: each input keeps its shape, `size` is the first one's.
    pub short_side: Option<u32>,
    pub fps: Option<Rational>,
    pub scaler: Scaler,
    pub speed: Speed,
    pub rate: RateControl,
    pub audio: AudioTarget,
    pub hdr: HdrMode,
    pub deinterlace: bool,
    pub filters: Filters,
    /// Deinterlace only what is flagged as interlaced.
    pub auto_deinterlace: bool,
    /// Shape the `size` raster is shown at, with pixels that are not square.
    pub display: Option<(u32, u32)>,
    /// A faster source is brought down to this; a slower one is left alone.
    pub max_fps: Option<Rational>,
}

impl Default for TranscodeOptions {
    fn default() -> Self {
        TranscodeOptions {
            container: Container::Mp4,
            codec: VideoCodec::H264,
            encoder: None,
            size: None,
            short_side: None,
            fps: None,
            scaler: Scaler::default(),
            speed: Speed::default(),
            rate: RateControl::default(),
            audio: AudioTarget::default(),
            hdr: HdrMode::default(),
            deinterlace: false,
            filters: Filters::default(),
            auto_deinterlace: false,
            display: None,
            max_fps: None,
        }
    }
}

pub fn codecs_for(c: Container) -> (&'static [VideoCodec], &'static [AudioCodec]) {
    use AudioCodec as A;
    use VideoCodec as V;
    match c {
        Container::Mp4 => (
            &[V::H264, V::Hevc, V::Av1, V::Vp9, V::Mpeg4, V::Mjpeg],
            &[A::Aac, A::Mp3, A::Opus, A::Ac3, A::Flac, A::Eac3, A::Alac],
        ),
        Container::Mkv => (
            &[
                V::H264,
                V::Hevc,
                V::Av1,
                V::Vp9,
                V::ProRes,
                V::DnxHr,
                V::Mpeg4,
                V::Mjpeg,
                V::Ffv1,
            ],
            &[
                A::Aac,
                A::Mp3,
                A::Opus,
                A::Ac3,
                A::Flac,
                A::Eac3,
                A::Mp2,
                A::Alac,
                A::Vorbis,
                A::Pcm,
            ],
        ),
        Container::Mov => (
            &[V::H264, V::Hevc, V::ProRes, V::DnxHr, V::Mpeg4, V::Mjpeg],
            &[A::Aac, A::Mp3, A::Ac3, A::Eac3, A::Alac, A::Pcm],
        ),
        Container::WebM => (&[V::Vp9, V::Av1], &[A::Opus, A::Vorbis]),
        Container::MpegTs => (
            &[V::H264, V::Hevc],
            &[A::Aac, A::Mp3, A::Ac3, A::Eac3, A::Mp2],
        ),
        Container::MpegPs => (&[V::Mpeg2], &[A::Ac3, A::Mp2]),
        Container::Avi => (&[V::Mpeg4, V::Mjpeg], &[A::Mp3, A::Ac3, A::Mp2, A::Pcm]),
        Container::Flv => (&[V::H264, V::Mpeg4], &[A::Aac, A::Mp3]),
        Container::Asf => (&[V::Mpeg4], &[A::Mp3]),
        Container::Ogg => (&[V::Vp9, V::Av1], &[A::Opus, A::Vorbis]),
        Container::M2ts => (
            &[V::H264, V::Hevc],
            &[A::Aac, A::Mp3, A::Ac3, A::Eac3, A::Mp2],
        ),
        Container::Gif => (&[V::Gif], &[]),
    }
}

impl TranscodeOptions {
    /// Interlaced input comes out progressive.
    pub(super) fn deinterlaces(&self) -> bool {
        self.deinterlace || self.filters.deinterlaces()
    }
}

/// A codec's name, the most channels it takes, and its sample rates (any when empty).
pub(super) fn audio_limits(codec: AudioCodec) -> (&'static str, u32, &'static [u32]) {
    const DOLBY: &[u32] = &[48000, 44100, 32000];
    const AAC: &[u32] = &[
        96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
    ];
    match codec {
        AudioCodec::Aac => ("AAC", 8, AAC),
        AudioCodec::Opus => ("Opus", 8, &[48000, 24000, 16000, 12000, 8000]),
        AudioCodec::Mp3 => (
            "MP3",
            2,
            &[44100, 48000, 32000, 22050, 24000, 16000, 11025, 12000, 8000],
        ),
        AudioCodec::Ac3 => ("AC-3", 6, DOLBY),
        AudioCodec::Flac => ("FLAC", 8, &[]),
        AudioCodec::Eac3 => ("E-AC-3", 6, DOLBY),
        AudioCodec::Mp2 => ("MP2", 2, DOLBY),
        AudioCodec::Alac => ("ALAC", 8, &[]),
        AudioCodec::Vorbis => ("Vorbis", 8, &[]),
        AudioCodec::Pcm => ("PCM", 8, &[]),
    }
}

pub fn codec_label(codec: VideoCodec) -> &'static str {
    match codec {
        VideoCodec::H264 => "H.264",
        VideoCodec::Hevc => "HEVC",
        VideoCodec::Av1 => "AV1",
        VideoCodec::Vp9 => "VP9",
        VideoCodec::Mpeg2 => "MPEG-2",
        VideoCodec::ProRes => "ProRes",
        VideoCodec::DnxHr => "DNxHR",
        VideoCodec::Mpeg4 => "MPEG-4",
        VideoCodec::Mjpeg => "MJPEG",
        VideoCodec::Ffv1 => "FFV1",
        VideoCodec::Gif => "GIF",
    }
}

/// The encoder that needs no hardware.
pub fn software_encoder(codec: VideoCodec) -> &'static str {
    match codec {
        VideoCodec::H264 => "libx264",
        VideoCodec::Hevc => "libx265",
        VideoCodec::Av1 => "libsvtav1",
        VideoCodec::Vp9 => "libvpx-vp9",
        VideoCodec::Mpeg2 => "mpeg2video",
        VideoCodec::ProRes => "prores_ks",
        VideoCodec::DnxHr => "dnxhd",
        VideoCodec::Mpeg4 => "mpeg4",
        VideoCodec::Mjpeg => "mjpeg",
        VideoCodec::Ffv1 => "ffv1",
        VideoCodec::Gif => "gif",
    }
}

/// Picks a profile, not a quality or bitrate.
pub fn has_profiles(codec: VideoCodec) -> bool {
    matches!(codec, VideoCodec::ProRes | VideoCodec::DnxHr)
}

/// Quality or bitrate can be set.
pub fn has_rate(codec: VideoCodec) -> bool {
    !has_profiles(codec) && !matches!(codec, VideoCodec::Ffv1 | VideoCodec::Gif)
}

/// True when something had to change to fit the container.
pub fn fit_to(c: Container, o: &TranscodeOptions) -> (TranscodeOptions, bool) {
    let (video, audio) = codecs_for(c);
    let mut fitted = TranscodeOptions {
        container: c,
        ..o.clone()
    };
    let mut changed = false;
    if !video.contains(&fitted.codec) {
        fitted.codec = video[0];
        fitted.encoder = None;
        changed = true;
    }
    if let AudioTarget::Encode { codec, .. } = &mut fitted.audio
        && !audio.is_empty()
        && !audio.contains(codec)
    {
        *codec = audio[0];
        changed = true;
    }
    if audio.is_empty() && fitted.audio != AudioTarget::Drop {
        fitted.audio = AudioTarget::Drop;
        changed = true;
    }
    // Copied audio need not be DVD audio.
    if c == Container::MpegPs && fitted.audio == AudioTarget::Copy {
        fitted.audio = AudioTarget::Encode {
            codec: AudioCodec::Ac3,
            kbps: DVD_AUDIO_KBPS,
            channels: None,
            sample_rate: Some(48_000),
        };
        changed = true;
    }
    (fitted, changed)
}

const DVD_AUDIO_KBPS: u32 = 448;

/// The options as the container demands them for this picture.
pub fn conform(o: &TranscodeOptions, v: Option<&VideoParams>) -> TranscodeOptions {
    let mut out = o.clone();
    match (has_profiles(o.codec), o.rate) {
        (true, RateControl::Profile(_)) => {}
        // HQ, in both.
        (true, _) => out.rate = RateControl::Profile(3),
        (false, RateControl::Profile(_)) => out.rate = RateControl::default(),
        (false, _) => {}
    }
    if o.container == Container::MpegPs {
        dvd(&mut out, v);
        return out;
    }
    // GIF players cannot show more than 50.
    let gif = (o.container == Container::Gif).then(|| Rational::new(50, 1));
    if let Some(max) = o.max_fps.or(gif)
        && let Some((num, den)) = o
            .fps
            .map(|f| (i64::from(f.num), i64::from(f.den)))
            .or_else(|| v.map(|v| v.frame_rate))
        && num * i64::from(max.den) > den * i64::from(max.num)
    {
        out.fps = Some(max);
    }
    out
}

/// DVD-Video: NTSC or PAL, 4:3 or 16:9.
fn dvd(o: &mut TranscodeOptions, v: Option<&VideoParams>) {
    let rate = o
        .fps
        .map(|f| (i64::from(f.num), i64::from(f.den)))
        .or_else(|| v.map(|v| v.frame_rate))
        .filter(|r| r.0 > 0 && r.1 > 0);
    let pal = match o.size {
        Some((720, 576)) => true,
        Some((720, 480)) => false,
        _ => rate.is_some_and(|(n, d)| {
            let fps = n as f64 / d as f64;
            (fps - 25.0).abs() < 0.5 || (fps - 50.0).abs() < 0.5
        }),
    };
    let shape = match o.size {
        Some((w, h)) if (w, h) != (720, 480) && (w, h) != (720, 576) => Some((w, h)),
        _ => v.and_then(shown),
    };
    let wide = shape.is_none_or(|(w, h)| u64::from(w) * 2 > u64::from(h) * 3);
    o.display = o.display.or(Some(if wide { (16, 9) } else { (4, 3) }));
    o.size = Some((720, if pal { 576 } else { 480 }));
    o.short_side = None;
    o.fps = Some(if pal {
        Rational::new(25, 1)
    } else {
        Rational::new(30_000, 1001)
    });
    // MPEG-2 holds no HDR.
    o.hdr = HdrMode::ToneMap;
    if let AudioTarget::Encode {
        kbps, sample_rate, ..
    } = &mut o.audio
    {
        *kbps = (*kbps).min(DVD_AUDIO_KBPS);
        *sample_rate = Some(48_000);
    }
}

pub(super) fn even_size((w, h): (u32, u32)) -> (u32, u32) {
    ((w & !1).max(2), (h & !1).max(2))
}

/// The picture as shown (square pixels, upright), rounded up to even.
pub(super) fn shown_size(input: &InputInfo) -> Option<(u32, u32)> {
    shown(input.params.video.as_ref()?)
}

fn shown(v: &VideoParams) -> Option<(u32, u32)> {
    let (num, den) = v.display.sar;
    let width = if num > 0 && den > 0 {
        (f64::from(v.width) * f64::from(num) / f64::from(den)).round() as u32
    } else {
        v.width
    };
    let [a, b, _, d] = v.display.rotation;
    let (w, h) = if a == 0 && d == 0 && b != 0 {
        (v.height, width)
    } else {
        (width, v.height)
    };
    (w > 0 && h > 0).then_some((w + w % 2, h + h % 2))
}

/// The 2x2 part of a display matrix lies the picture on its side.
pub(super) fn on_its_side(rotation: [i32; 4]) -> bool {
    let [a, b, ..] = rotation.map(i32::unsigned_abs);
    b > a
}

/// The shape as shown, not rounded: a rounded width gives 1282x720 from a DVD.
pub(super) fn ratio(v: &VideoParams) -> Option<(u32, u32)> {
    let (num, den) = v.display.sar;
    let (num, den) = if num > 0 && den > 0 {
        (num as u32, den as u32)
    } else {
        (1, 1)
    };
    let (w, h) = (v.width.checked_mul(num)?, v.height.checked_mul(den)?);
    let [a, b, _, d] = v.display.rotation;
    let turned = a == 0 && d == 0 && b != 0;
    (w > 0 && h > 0).then_some(if turned { (h, w) } else { (w, h) })
}

pub fn preset_size(short: u32, (w, h): (u32, u32)) -> (u32, u32) {
    let long = |a: u32, b: u32| {
        let v = f64::from(short) * f64::from(a) / f64::from(b);
        ((v / 2.0).round() as u32 * 2).max(2)
    };
    if w >= h {
        (long(w, h), short)
    } else {
        (short, long(h, w))
    }
}

/// The size asked for this input; None keeps its own.
pub(super) fn target_size(o: &TranscodeOptions, src: &InputInfo) -> Option<(u32, u32)> {
    match &src.params.video {
        Some(v) => size_for(o, v),
        None => o.size,
    }
}

/// `target_size` for one picture.
pub(crate) fn size_for(o: &TranscodeOptions, v: &VideoParams) -> Option<(u32, u32)> {
    let o = &conform(o, Some(v));
    match o.short_side {
        Some(short) => {
            // A crop is in shown pixels, which the ratio is not.
            let own = if o.filters.crop == Crop::default() {
                ratio(v)
            } else {
                shown(v)
            };
            own.map(|s| preset_size(short, o.filters.shape(s)))
                .or(o.size)
        }
        None => o.size,
    }
}

pub fn resolve(
    o: &TranscodeOptions,
    src: &InputInfo,
    encoders: &[EncoderInfo],
    _threads: usize,
) -> Result<(VideoTarget, AudioTarget), ToolIssue> {
    let o = &conform(o, src.params.video.as_ref());
    let issue = |codec: String| ToolIssue {
        input: Some(src.id),
        message: MessageKey::ToolNoEncoder { codec },
        blocks: true,
    };
    let codec = codec_label(o.codec);
    let encoder = encoders
        .iter()
        .filter(|e| e.codec == o.codec)
        .find(|e| match &o.encoder {
            Some(name) => e.name == *name,
            None => !e.hardware,
        })
        .ok_or_else(|| issue(codec.into()))?;
    let hdr = src.params.video.as_ref().is_some_and(|v| v.hdr);
    // GIF has no more than 8 bits, DNxHR only in two profiles.
    let shallow = o.codec == VideoCodec::Gif
        || (o.codec == VideoCodec::DnxHr && !matches!(o.rate, RateControl::Profile(4 | 5)));
    if hdr && o.hdr == HdrMode::Keep && (!encoder.ten_bit || shallow) {
        return Err(issue(format!("10-bit {codec}")));
    }
    if o.filters.interlace.is_some() && !interlaced_coding(&encoder.name) {
        return Err(issue(format!("interlaced {codec}")));
    }
    let video = VideoTarget {
        encoder: encoder.name.clone(),
        size: target_size(o, src).map(even_size),
        fps: o.fps,
        scaler: o.scaler,
        speed: o.speed,
        rate: o.rate,
        hdr: o.hdr,
        deinterlace: o.deinterlace,
        filters: o.filters.clone(),
        auto_deinterlace: o.auto_deinterlace,
        display: o.display,
        stretch: false,
    };
    Ok((video, o.audio.clone()))
}
