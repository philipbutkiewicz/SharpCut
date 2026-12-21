use ff::format::Pixel;
use ff::software::scaling;
use ffmpeg_next as ff;

use crate::demux::Packet;
use crate::error::MediaError;
use crate::hw::{self, HwFallback};
use crate::keyframes::MAX_CONSECUTIVE_ERRORS;
use crate::time::{Rational, Timestamp};

/// Video of this height or more is taken as BT.709, below it as BT.601. The
/// software converter and the GPU importers must agree, so both use this.
pub const BT709_MIN_HEIGHT: u32 = 720;

pub fn uses_bt709(height: u32) -> bool {
    height >= BT709_MIN_HEIGHT
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HwPreference {
    Off,
    Auto,
}

pub struct HwFrame(ff::frame::Video);

impl HwFrame {
    pub fn as_ffmpeg(&self) -> &ff::frame::Video {
        &self.0
    }
}

pub enum VideoPicture {
    Rgba {
        width: u32,
        height: u32,
        data: Vec<u8>,
    },
    Hardware(HwFrame),
}

impl VideoPicture {
    /// The same picture again. A hardware frame shares its surface, so no
    /// further surface of the decoder's pool is pinned.
    pub fn try_clone(&self) -> Option<VideoPicture> {
        match self {
            VideoPicture::Rgba {
                width,
                height,
                data,
            } => Some(VideoPicture::Rgba {
                width: *width,
                height: *height,
                data: data.clone(),
            }),
            VideoPicture::Hardware(frame) => {
                let mut out = ff::frame::Video::empty();
                // SAFETY: both point to live frames and `out` is empty. The
                // `Clone` of ffmpeg-next would copy pixels instead.
                let r = unsafe { ff::ffi::av_frame_ref(out.as_mut_ptr(), frame.0.as_ptr()) };
                (r >= 0).then(|| VideoPicture::Hardware(HwFrame(out)))
            }
        }
    }
}

pub struct DecodedVideo {
    pub pts: Timestamp,
    pub picture: VideoPicture,
}

struct Scaler {
    ctx: scaling::Context,
    format: Pixel,
    width: u32,
    height: u32,
    full_range: bool,
}

pub struct VideoDecoder {
    decoder: ff::decoder::Video,
    tb: Rational,
    scaler: Option<Scaler>,
    skipped: u32,
    errors: u32,
    /// Not reset by `send`, which can succeed while every receive fails.
    receive_errors: u32,
    hw_active: bool,
    fallback: Option<HwFallback>,
    download: bool,
    failed: bool,
    params: ff::codec::Parameters,
    low_latency: bool,
}

fn build(
    params: ff::codec::Parameters,
    hw: HwPreference,
    low_latency: bool,
) -> Result<(ff::decoder::Video, bool, Option<HwFallback>), MediaError> {
    crate::probe::init();
    let mut ctx = ff::codec::context::Context::from_parameters(params.clone())
        .map_err(|_| MediaError::Decode)?;
    let mut active = false;
    let mut fallback = None;
    // A platform with no hardware decoder has nothing to fall back from.
    if hw == HwPreference::Auto && hw::backend().device_type().is_some() {
        if hw::supports(&params) && hw::attach(&mut ctx).is_ok() {
            active = true;
        } else {
            fallback = Some(HwFallback::Unsupported);
        }
    }
    if !active {
        if low_latency {
            ctx.set_flags(ff::codec::flag::Flags::LOW_DELAY);
            ctx.set_threading(ff::threading::Config {
                kind: ff::threading::Type::Slice,
                count: 0,
            });
        } else {
            ctx.set_threading(ff::threading::Config {
                kind: ff::threading::Type::Frame,
                count: 0,
            });
        }
    }
    let decoder = ctx.decoder().video().map_err(|_| MediaError::Decode)?;
    Ok((decoder, active, fallback))
}

impl VideoDecoder {
    pub fn new(
        params: ff::codec::Parameters,
        time_base: Rational,
        hw: HwPreference,
    ) -> Result<VideoDecoder, MediaError> {
        let (decoder, hw_active, fallback) = build(params.clone(), hw, false)?;
        Ok(VideoDecoder {
            decoder,
            tb: time_base,
            scaler: None,
            skipped: 0,
            errors: 0,
            receive_errors: 0,
            hw_active,
            fallback,
            download: false,
            failed: false,
            params,
            low_latency: false,
        })
    }

    /// Software decoding drops frame threading and reordering delay, so the
    /// first picture after a seek needs one packet instead of several; frames
    /// may then come out in decode order, so use it for scrubbing only.
    /// Rebuilds the codec context: queued frames are discarded, so seek and
    /// feed from a keyframe afterwards. The scaler and hardware state are kept,
    /// and hardware decoding, which has no such delay, is left as it is.
    pub fn set_low_latency(&mut self, on: bool) -> Result<(), MediaError> {
        if on == self.low_latency {
            return Ok(());
        }
        if !self.hw_active && !self.failed {
            let (decoder, _, _) = build(self.params.clone(), HwPreference::Off, on)?;
            self.decoder = decoder;
            self.errors = 0;
        }
        self.low_latency = on;
        Ok(())
    }

    pub fn uses_hardware(&self) -> bool {
        self.hw_active
    }

    pub fn fallback_reason(&self) -> Option<HwFallback> {
        self.fallback
    }

    pub fn set_download(&mut self, on: bool) {
        self.download = on;
    }

    /// Rebuilds the decoder in software, typically after `HwFailed`. Seek and
    /// feed packets from a keyframe afterwards.
    pub fn reopen_software(&mut self, params: ff::codec::Parameters) -> Result<(), MediaError> {
        let (decoder, _, _) = build(params.clone(), HwPreference::Off, self.low_latency)?;
        self.decoder = decoder;
        self.params = params;
        self.hw_active = false;
        self.failed = false;
        self.errors = 0;
        self.scaler = None;
        Ok(())
    }

    fn hw_failure(&mut self) -> MediaError {
        self.hw_active = false;
        self.failed = true;
        self.fallback = Some(HwFallback::DecodeError);
        MediaError::HwFailed
    }

    /// Call `receive` until it returns `None` after every `send`; a full
    /// decoder reports `Err(Decode)`.
    ///
    /// The packet's `pts` and `dts` fields override the ones inside the
    /// FFmpeg packet.
    ///
    /// After a hardware failure `HwFailed` is returned once; input is then
    /// ignored until `reopen_software`.
    pub fn send(&mut self, packet: Packet) -> Result<(), MediaError> {
        if self.failed {
            return Ok(());
        }
        let (pts, dts) = (packet.pts.map(|t| t.pts), packet.dts.map(|t| t.pts));
        let mut inner = packet.into_ffmpeg();
        inner.set_pts(pts);
        inner.set_dts(dts);
        match self.decoder.send_packet(&inner) {
            Ok(()) => {
                self.errors = 0;
                Ok(())
            }
            Err(ff::Error::InvalidData) => {
                self.errors += 1;
                if self.errors >= MAX_CONSECUTIVE_ERRORS {
                    Err(MediaError::Decode)
                } else {
                    Ok(())
                }
            }
            Err(ff::Error::Eof) => Err(MediaError::Decode),
            Err(ff::Error::Other { errno }) if errno == ff::util::error::EAGAIN => {
                Err(MediaError::Decode)
            }
            Err(_) if self.hw_active => Err(self.hw_failure()),
            Err(_) => Err(MediaError::Decode),
        }
    }

    pub fn receive(&mut self) -> Result<Option<DecodedVideo>, MediaError> {
        if self.failed {
            return Ok(None);
        }
        let mut frame = ff::frame::Video::empty();
        loop {
            match self.decoder.receive_frame(&mut frame) {
                Ok(()) => {
                    self.receive_errors = 0;
                    let Some(pts) = frame.pts().or_else(|| frame.timestamp()) else {
                        self.skipped += 1;
                        continue;
                    };
                    let pts = Timestamp::new(pts, self.tb);
                    let picture = self.picture(frame)?;
                    return Ok(Some(DecodedVideo { pts, picture }));
                }
                Err(ff::Error::Eof) => return Ok(None),
                Err(ff::Error::Other { errno }) if errno == ff::util::error::EAGAIN => {
                    return Ok(None);
                }
                Err(e) => return Err(self.receive_failed(e)),
            }
        }
    }

    /// Damaged input is not the hardware's fault until it keeps coming.
    fn receive_failed(&mut self, e: ff::Error) -> MediaError {
        if !self.hw_active {
            return MediaError::Decode;
        }
        if e == ff::Error::InvalidData {
            self.receive_errors += 1;
            if self.receive_errors < MAX_CONSECUTIVE_ERRORS {
                return MediaError::Decode;
            }
        }
        self.hw_failure()
    }

    fn picture(&mut self, frame: ff::frame::Video) -> Result<VideoPicture, MediaError> {
        if !self.hw_active {
            return self.convert_rgba(&frame);
        }
        if !hw::is_hw_frame(&frame) {
            self.hw_active = false;
            self.fallback = Some(HwFallback::Unsupported);
            return self.convert_rgba(&frame);
        }
        if !self.download {
            return Ok(VideoPicture::Hardware(HwFrame(frame)));
        }
        match hw::download(&frame) {
            Ok(cpu) => self.convert_rgba(&cpu),
            Err(_) => Err(self.hw_failure()),
        }
    }

    pub fn flush(&mut self) {
        self.decoder.flush();
        self.errors = 0;
        self.receive_errors = 0;
    }

    /// Signals end of input so buffered frames come out of `receive`. Call
    /// `flush` before reusing the decoder afterwards.
    pub fn drain(&mut self) {
        let _ = self.decoder.send_eof();
    }

    pub fn skipped(&self) -> u32 {
        self.skipped
    }

    fn convert_rgba(&mut self, frame: &ff::frame::Video) -> Result<VideoPicture, MediaError> {
        let (w, h, format) = (frame.width(), frame.height(), frame.format());
        let full_range = frame.color_range() == ff::util::color::Range::JPEG;
        let stale = self.scaler.as_ref().is_none_or(|s| {
            s.format != format || s.width != w || s.height != h || s.full_range != full_range
        });
        if stale {
            self.scaler = Some(Scaler::new(format, w, h, full_range)?);
        }
        let scaler = self.scaler.as_mut().expect("scaler was just built");
        let mut out = ff::frame::Video::empty();
        scaler
            .ctx
            .run(frame, &mut out)
            .map_err(|_| MediaError::Decode)?;
        let stride = out.stride(0);
        let row = w as usize * 4;
        let src = out.data(0);
        let mut data = Vec::with_capacity(row * h as usize);
        for y in 0..h as usize {
            data.extend_from_slice(&src[y * stride..y * stride + row]);
        }
        Ok(VideoPicture::Rgba {
            width: w,
            height: h,
            data,
        })
    }
}

impl Scaler {
    fn new(format: Pixel, width: u32, height: u32, full_range: bool) -> Result<Scaler, MediaError> {
        let mut ctx = scaling::Context::get(
            format,
            width,
            height,
            Pixel::RGBA,
            width,
            height,
            scaling::Flags::BICUBIC,
        )
        .map_err(|_| MediaError::Decode)?;
        let space = if uses_bt709(height) {
            ff::ffi::SWS_CS_ITU709
        } else {
            ff::ffi::SWS_CS_ITU601
        };
        // SAFETY: the context is valid and `sws_getCoefficients` returns a
        // static table. Failure leaves swscale's default matrix in place.
        unsafe {
            let table = ff::ffi::sws_getCoefficients(space);
            ff::ffi::sws_setColorspaceDetails(
                ctx.as_mut_ptr(),
                table,
                full_range as i32,
                table,
                1,
                0,
                1 << 16,
                1 << 16,
            );
        }
        Ok(Scaler {
            ctx,
            format,
            width,
            height,
            full_range,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hardware() -> VideoDecoder {
        let mut params = ff::codec::Parameters::new();
        // SAFETY: the parameters were just allocated and are owned here.
        unsafe {
            let p = params.as_mut_ptr();
            (*p).codec_type = ff::ffi::AVMediaType::AVMEDIA_TYPE_VIDEO;
            (*p).codec_id = ff::ffi::AVCodecID::AV_CODEC_ID_H264;
        }
        let mut d = VideoDecoder::new(params, Rational::new(1, 25), HwPreference::Off).unwrap();
        d.hw_active = true;
        d
    }

    #[test]
    fn a_bad_hardware_frame_does_not_give_up_hardware() {
        let mut d = hardware();
        for _ in 1..MAX_CONSECUTIVE_ERRORS {
            assert_eq!(d.receive_failed(ff::Error::InvalidData), MediaError::Decode);
        }
        assert!(d.uses_hardware());
        assert_eq!(
            d.receive_failed(ff::Error::InvalidData),
            MediaError::HwFailed
        );
        assert!(!d.uses_hardware());
    }

    #[test]
    fn any_other_hardware_error_is_a_hardware_failure() {
        assert_eq!(
            hardware().receive_failed(ff::Error::External),
            MediaError::HwFailed
        );
    }
}
