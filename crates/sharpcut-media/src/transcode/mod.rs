//! Decode, filter, encode, mux.

mod audio;
mod concat;
mod encoders;
mod filters;
mod run;
#[cfg(target_os = "linux")]
mod vaapi;
mod video;

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub use encoders::{EncoderInfo, can_tone_map, detect_encoders, native_quality};
pub use filters::{
    Crop, Deinterlace, DeinterlaceMethod, Denoise, DenoiseMethod, Detelecine, FieldOrder, Filters,
    Rotate, Sharpen, SharpenMethod, Strength, interlaced_coding,
};
pub use run::{STATS_PREFIX, transcode};
pub use video::{editing_format, keeps_alpha};

use crate::error::MediaError;
use crate::export::Container;
use crate::export::chapters::Chapter;
use crate::export::join::JoinTrack;
use crate::time::{Rational, Timestamp};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoCodec {
    H264,
    Hevc,
    Av1,
    Vp9,
    Mpeg2,
    ProRes,
    DnxHr,
    Mpeg4,
    Mjpeg,
    Ffv1,
    Gif,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioCodec {
    Aac,
    Opus,
    Mp3,
    Ac3,
    Flac,
    Eac3,
    Mp2,
    Alac,
    Vorbis,
    /// 16 bit, or 24 when the source has more.
    Pcm,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Scaler {
    Bilinear,
    #[default]
    Bicubic,
    Lanczos,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Speed {
    Fast,
    #[default]
    Medium,
    Slow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum HdrMode {
    #[default]
    Keep,
    ToneMap,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RateControl {
    /// 0 to 100.
    Quality(u8),
    Bitrate {
        kbps: u32,
        two_pass: bool,
    },
    /// The encoder's profile number, for ProRes and DNxHR.
    Profile(u8),
}

impl Default for RateControl {
    fn default() -> Self {
        RateControl::Quality(70)
    }
}

#[derive(Clone, Debug)]
pub struct VideoTarget {
    pub encoder: String,
    pub size: Option<(u32, u32)>,
    pub fps: Option<Rational>,
    pub scaler: Scaler,
    pub speed: Speed,
    pub rate: RateControl,
    pub hdr: HdrMode,
    pub deinterlace: bool,
    pub filters: Filters,
    /// Deinterlace only the pictures flagged as interlaced.
    pub auto_deinterlace: bool,
    /// Shape the `size` raster is shown at, with pixels that are not square.
    pub display: Option<(u32, u32)>,
    /// Fill `size` whatever its shape, without black bars.
    pub stretch: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AudioTarget {
    #[default]
    Copy,
    Encode {
        codec: AudioCodec,
        kbps: u32,
        channels: Option<u16>,
        sample_rate: Option<u32>,
    },
    Drop,
}

#[derive(Clone, Debug)]
pub struct InputSpec {
    pub path: PathBuf,
    pub range: Option<(Timestamp, Timestamp)>,
}

#[derive(Clone, Debug)]
pub struct TranscodeJob {
    pub inputs: Vec<InputSpec>,
    pub output: PathBuf,
    pub container: Container,
    pub video: VideoTarget,
    pub audio: AudioTarget,
    pub subtitles: bool,
    pub chapters: Vec<Chapter>,
    pub threads: usize,
    /// None: the first input's audio and subtitle tracks, matched by position.
    pub tracks: Option<Vec<JoinTrack>>,
    /// The first input's attachments and cover art to carry; None: all.
    pub extras: Option<Vec<usize>>,
    /// The video stream of a single input whose size and rotation were planned, as its container
    /// states them. None: the first, turned by what its pictures say too.
    pub planned: Option<usize>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct TranscodeStats {
    pub frames: u64,
    pub duration_us: i64,
    /// A source is damaged or cut off within the part asked for.
    pub source_short: bool,
}

fn global_header(c: Container) -> bool {
    matches!(
        c,
        Container::Mp4 | Container::Mov | Container::Mkv | Container::WebM
    )
}

#[derive(Clone, Debug)]
pub enum TranscodeError {
    Media(MediaError),
    Encoder { name: String, hardware: bool },
    ToneMapUnavailable,
}

impl From<MediaError> for TranscodeError {
    fn from(e: MediaError) -> Self {
        TranscodeError::Media(e)
    }
}
