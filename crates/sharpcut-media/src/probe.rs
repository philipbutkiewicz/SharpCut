use std::path::Path;
use std::sync::Once;

use ff::media::Type;
use ffmpeg_next as ff;

use crate::crop::ContainerCrop;
use crate::error::MediaError;
use crate::extent::Seen;
use crate::remote;
use crate::time::{Rational, Timestamp};

mod raw {
    use std::os::raw::{c_char, c_int};

    unsafe extern "C" {
        // Declared with a plain int so an unknown value is never an invalid Rust enum.
        #[link_name = "av_get_pix_fmt_name"]
        pub fn pix_fmt_name(pix_fmt: c_int) -> *const c_char;
    }
}

pub(crate) fn pix_fmt_name(format: i32) -> String {
    // SAFETY: libav accepts any int and returns null for unknown values; a non-null result
    // is a static NUL-terminated string.
    let ptr = unsafe { raw::pix_fmt_name(format) };
    if ptr.is_null() {
        return String::new();
    }
    // SAFETY: checked non-null above, static NUL-terminated string.
    unsafe { std::ffi::CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

/// Not for a palette, which says so whether or not it has a transparent colour.
pub(crate) fn has_alpha(format: ff::format::Pixel) -> bool {
    let flag = u64::from(ff::ffi::AV_PIX_FMT_FLAG_ALPHA as u32);
    // SAFETY: descriptors are static.
    format != ff::format::Pixel::PAL8
        && (format.descriptor()).is_some_and(|d| unsafe { (*d.as_ptr()).flags } & flag != 0)
}

#[derive(Clone, Debug)]
pub struct VideoStreamInfo {
    pub index: usize,
    pub codec: String,
    /// As shown, without `crop`, but before `rotation`.
    pub width: u32,
    pub height: u32,
    pub time_base: Rational,
    pub avg_frame_rate: Rational,
    pub pix_fmt: String,
    pub duration: Option<Timestamp>,
    /// Clockwise degrees from the display matrix: 0, 90, 180 or 270.
    pub rotation: u16,
    pub crop: ContainerCrop,
}

#[derive(Clone, Debug)]
pub struct AudioTrackInfo {
    /// Container stream index, not the position in `MediaInfo::audio_tracks`.
    pub index: usize,
    pub codec: String,
    pub channels: u16,
    pub sample_rate: u32,
    pub language: Option<String>,
    pub default: bool,
}

#[derive(Clone, Debug)]
pub struct MediaInfo {
    pub container: String,
    pub duration: Option<Timestamp>,
    pub start: Timestamp,
    pub video: Option<VideoStreamInfo>,
    pub audio_streams: usize,
    pub audio_tracks: Vec<AudioTrackInfo>,
    pub subtitle_streams: usize,
    pub chapters: usize,
}

const AV_TIME_BASE: Rational = Rational::new(1, 1_000_000);

pub(crate) fn init() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        let _ = ff::init();
        let level = match std::env::var("SHARPCUT_FFMPEG_LOG").as_deref() {
            Ok("error") => ff::util::log::Level::Error,
            Ok("verbose") => ff::util::log::Level::Verbose,
            _ => ff::util::log::Level::Quiet,
        };
        ff::util::log::set_level(level);
    });
}

pub(crate) fn rotation(params: &ff::codec::Parameters) -> u16 {
    use ff::ffi::AVPacketSideDataType::AV_PKT_DATA_DISPLAYMATRIX;
    // SAFETY: the parameters are valid; the side data belongs to them, and the
    // matrix is read unaligned after its size is checked.
    let degrees = unsafe {
        let p = params.as_ptr();
        let side = ff::ffi::av_packet_side_data_get(
            (*p).coded_side_data,
            (*p).nb_coded_side_data,
            AV_PKT_DATA_DISPLAYMATRIX,
        );
        if side.is_null() || (*side).size < 36 {
            return 0;
        }
        let matrix = std::ptr::read_unaligned((*side).data as *const [i32; 9]);
        -ff::ffi::av_display_rotation_get(matrix.as_ptr())
    };
    if !degrees.is_finite() {
        return 0;
    }
    ((degrees / 90.0).round() as i32).rem_euclid(4) as u16 * 90
}

pub(crate) fn rational(r: ff::Rational) -> Rational {
    Rational::new(r.numerator(), r.denominator())
}

/// An open demuxer context, with the reader behind it for a remote file.
pub(crate) struct Input {
    // Dropped before the reader it uses.
    ctx: ff::format::context::Input,
    _io: Option<remote::Avio>,
    pub(crate) seen: Seen,
}

impl Input {
    fn new(ctx: ff::format::context::Input, io: Option<remote::Avio>) -> Input {
        Input {
            ctx,
            _io: io,
            seen: Seen::default(),
        }
    }

    /// Whether part of the file, or of `range` (microseconds on its clock), could not be read.
    pub(crate) fn short(&self, range: Option<(i64, i64)>) -> bool {
        self.seen.short(&self.ctx, range)
    }
}

impl std::ops::Deref for Input {
    type Target = ff::format::context::Input;
    fn deref(&self) -> &Self::Target {
        &self.ctx
    }
}

impl std::ops::DerefMut for Input {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.ctx
    }
}

/// A demuxer can report a failed network read as the end of the file, which
/// would pass for a complete copy.
pub(crate) fn read_packet(packet: &mut ff::Packet, ctx: &mut Input) -> Result<(), ff::Error> {
    let result = packet.read(&mut ctx.ctx);
    if let (Err(ff::Error::Eof), Some(_)) = (&result, &ctx._io) {
        // SAFETY: the context is open; `pb` is the reader given to it.
        let error = unsafe { (*(*ctx.ctx.as_ptr()).pb).error };
        if error < 0 {
            return Err(ff::Error::from(error));
        }
    }
    match &result {
        Ok(()) => ctx.seen.note(packet, &ctx.ctx),
        Err(ff::Error::Eof) => ctx.seen.ended(),
        Err(_) => ctx.seen.damaged(),
    }
    result
}

fn open_error(e: ff::Error) -> MediaError {
    use ff::util::error::{EACCES, ENOENT, EPERM};
    match e {
        ff::Error::Other { errno: ENOENT } => MediaError::NotFound,
        // macOS privacy protection answers EPERM.
        ff::Error::Other {
            errno: EACCES | EPERM,
        } => MediaError::Denied,
        ff::Error::InvalidData | ff::Error::Eof => MediaError::Unrecognized,
        _ => MediaError::Open,
    }
}

pub(crate) fn open(path: &Path) -> Result<Input, MediaError> {
    init();
    match remote::classify(path) {
        Ok(remote::Reference::Local) => Ok(Input::new(
            ff::format::input(path).map_err(open_error)?,
            None,
        )),
        Ok(remote::Reference::Remote) if remote::local_copy(path).is_some() => {
            let local = remote::local_copy(path).ok_or(MediaError::Open)?;
            Ok(Input::new(
                ff::format::input(&local).map_err(open_error)?,
                None,
            ))
        }
        Ok(remote::Reference::Remote) => {
            let (ctx, io) = remote::input(path)?;
            Ok(Input::new(ctx, Some(io)))
        }
        Err(_) => Err(MediaError::Open),
    }
}

pub fn probe(path: &Path) -> Result<MediaInfo, MediaError> {
    let ctx = open(path)?;
    info_from(&ctx)
}

pub(crate) fn info_from(ctx: &ff::format::context::Input) -> Result<MediaInfo, MediaError> {
    if ctx.nb_streams() == 0 {
        return Err(MediaError::NoStreams);
    }

    let mut audio_tracks = Vec::new();
    let mut subtitle_streams = 0;
    for s in ctx.streams() {
        match s.parameters().medium() {
            Type::Audio => {
                let params = s.parameters();
                // SAFETY: the pointer is valid for the life of `params`, fields are plain data.
                let (channels, sample_rate) = unsafe {
                    let p = params.as_ptr();
                    ((*p).ch_layout.nb_channels, (*p).sample_rate)
                };
                audio_tracks.push(AudioTrackInfo {
                    index: s.index(),
                    codec: params.id().name().to_string(),
                    channels: channels.clamp(0, u16::MAX as i32) as u16,
                    sample_rate: sample_rate.max(0) as u32,
                    language: s
                        .metadata()
                        .get("language")
                        .filter(|l| !l.is_empty() && *l != "und")
                        .map(str::to_string),
                    default: s
                        .disposition()
                        .contains(ff::format::stream::Disposition::DEFAULT),
                });
            }
            Type::Subtitle => subtitle_streams += 1,
            _ => {}
        }
    }

    let video = ctx.streams().best(Type::Video).map(|s| {
        let params = s.parameters();
        // SAFETY: the pointer is valid for the life of `params`, fields are plain data.
        let (width, height, format) = unsafe {
            let p = params.as_ptr();
            ((*p).width, (*p).height, (*p).format)
        };
        let crop = ContainerCrop::of(&params);
        let (width, height) = crop.size((width.max(0) as u32, height.max(0) as u32));
        VideoStreamInfo {
            index: s.index(),
            codec: params.id().name().to_string(),
            width,
            height,
            time_base: rational(s.time_base()),
            avg_frame_rate: rational(s.avg_frame_rate()),
            pix_fmt: pix_fmt_name(format),
            duration: (s.duration() != ff::ffi::AV_NOPTS_VALUE && s.duration() > 0)
                .then(|| Timestamp::new(s.duration(), rational(s.time_base()))),
            rotation: rotation(&params),
            crop,
        }
    });

    let raw_duration = ctx.duration();
    let duration = (raw_duration != ff::ffi::AV_NOPTS_VALUE && raw_duration > 0)
        .then(|| Timestamp::new(raw_duration, AV_TIME_BASE));
    // SAFETY: the context is open, so the format context pointer is valid.
    let raw_start = unsafe { (*ctx.as_ptr()).start_time };
    let start = if raw_start == ff::ffi::AV_NOPTS_VALUE {
        Timestamp::new(0, AV_TIME_BASE)
    } else {
        Timestamp::new(raw_start, AV_TIME_BASE)
    };

    Ok(MediaInfo {
        container: ctx.format().name().to_string(),
        duration,
        start,
        video,
        audio_streams: audio_tracks.len(),
        audio_tracks,
        subtitle_streams,
        chapters: ctx.nb_chapters() as usize,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_pix_fmt_values_give_empty_name() {
        init();
        for v in [-1, 100_000, i32::MAX, i32::MIN] {
            assert_eq!(pix_fmt_name(v), "", "value {v}");
        }
    }

    #[test]
    fn known_pix_fmt_value_has_name() {
        init();
        assert_eq!(
            pix_fmt_name(ff::ffi::AVPixelFormat::AV_PIX_FMT_YUV420P as i32),
            "yuv420p"
        );
    }
}
