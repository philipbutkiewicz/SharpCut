pub mod adec;
pub mod analyze;
pub mod capture;
pub mod crop;
pub mod decode;
pub mod demux;
pub mod error;
pub mod export;
mod extent;
pub mod hw;
pub mod keyframes;
pub mod probe;
pub mod remote;
mod sample;
pub mod tempo;
pub mod thumb;
pub mod time;
pub mod transcode;
pub mod vdec;

pub use capture::{Capture, ImageFormat, capture_at};
pub use crop::{ContainerCrop, frame_uses_bt709, shown_area};
#[doc(hidden)]
pub use decode::decode_frame_at_diagnostic;
pub use decode::{VideoFrame, decode_frame_at};
pub use demux::{Demuxer, IndexEntry, Packet, StreamKind};
pub type CodecParameters = ffmpeg_next::codec::Parameters;
pub use error::MediaError;
pub use hw::HwFallback;
#[doc(hidden)]
pub use keyframes::{IncompleteSignal, scan_keyframes_diagnostic};
pub use keyframes::{KeyframeIndex, scan_keyframes};
pub use probe::{AudioTrackInfo, MediaInfo, VideoStreamInfo, probe};
pub use sample::{SampledPicture, picture_at, sample_pictures};
pub use time::{Rational, Timestamp};
pub use vdec::{
    BT709_MIN_HEIGHT, DecodedVideo, HwFrame, HwPreference, Received, VideoDecoder, VideoPicture,
    Wanted, uses_bt709,
};

pub fn ffmpeg_version() -> String {
    let v = ffmpeg_next::codec::version();
    format!("libavcodec {}.{}.{}", v >> 16, (v >> 8) & 0xff, v & 0xff)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ffmpeg_version_reports_libavcodec() {
        let v = ffmpeg_version();
        assert!(!v.is_empty());
        assert!(v.starts_with("libavcodec "));
    }
}
