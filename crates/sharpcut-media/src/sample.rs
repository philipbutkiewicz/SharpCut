//! One picture per interval, scaled and upright, for analysis.

use std::path::Path;

use ff::format::Pixel;
use ff::software::scaling;
use ffmpeg_next as ff;

use crate::crop::PictureDecoder;
use crate::demux::{Demuxer, StreamKind};
use crate::error::MediaError;
use crate::keyframes::MAX_CONSECUTIVE_ERRORS;
use crate::time::{Rational, Timestamp};

const MILLIS: Rational = Rational::new(1, 1000);

pub struct SampledPicture {
    /// From the start of the file.
    pub time_ms: i64,
    /// Of the file, 0 if unknown.
    pub duration_ms: i64,
    pub width: u32,
    pub height: u32,
    /// Packed RGB, turned as the player shows it.
    pub rgb: Vec<u8>,
}

fn fail<E>(_: E) -> MediaError {
    MediaError::Decode
}

struct Sampler<'a> {
    every: i64,
    due: i64,
    start_ms: i64,
    duration_ms: i64,
    rotation: u16,
    scaler: Option<(scaling::Context, (Pixel, u32, u32))>,
    size: &'a dyn Fn(u32, u32) -> (u32, u32),
    each: &'a mut dyn FnMut(SampledPicture) -> bool,
    tb: Rational,
    seen: bool,
}

impl Sampler<'_> {
    /// False once `each` wants no more.
    fn take(&mut self, frame: &ff::frame::Video) -> Result<bool, MediaError> {
        let Some(pts) = frame.timestamp().or(frame.pts()) else {
            return Ok(true);
        };
        self.seen = true;
        let time_ms = Timestamp::new(pts, self.tb).rescale(MILLIS).pts - self.start_ms;
        if time_ms < self.due {
            return Ok(true);
        }
        self.due = (time_ms.max(0) / self.every + 1) * self.every;
        let picture = self.scale(frame, time_ms.max(0))?;
        Ok((self.each)(picture))
    }

    fn scale(
        &mut self,
        frame: &ff::frame::Video,
        time_ms: i64,
    ) -> Result<SampledPicture, MediaError> {
        let (w, h) = (frame.width(), frame.height());
        let sar = frame.aspect_ratio();
        let square = squared(
            w,
            (
                sar.numerator().max(0) as u32,
                sar.denominator().max(0) as u32,
            ),
        );
        let turned = self.rotation % 180 == 90;
        let shown = if turned { (h, square) } else { (square, h) };
        let (ow, oh) = (self.size)(shown.0, shown.1);
        let (sw, sh) = if turned { (oh, ow) } else { (ow, oh) };
        let key = (frame.format(), w, h);
        if self.scaler.as_ref().is_none_or(|s| s.1 != key) {
            let ctx = scaling::Context::get(
                frame.format(),
                w,
                h,
                Pixel::RGB24,
                sw,
                sh,
                scaling::Flags::BILINEAR,
            )
            .map_err(fail)?;
            self.scaler = Some((ctx, key));
        }
        let scaler = &mut self.scaler.as_mut().ok_or(MediaError::Decode)?.0;
        Ok(SampledPicture {
            time_ms,
            duration_ms: self.duration_ms,
            width: ow,
            height: oh,
            rgb: turn(
                run(scaler, frame, sw, sh)?,
                sw as usize,
                sh as usize,
                self.rotation,
            ),
        })
    }
}

/// The width in square pixels.
fn squared(width: u32, sar: (u32, u32)) -> u32 {
    if sar.0 == 0 || sar.1 == 0 {
        return width;
    }
    let r = (f64::from(sar.0) / f64::from(sar.1)).clamp(0.1, 10.0);
    ((f64::from(width) * r).round() as u32).max(1)
}

/// Packed RGB of the scaler's output size.
fn run(
    scaler: &mut scaling::Context,
    frame: &ff::frame::Video,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, MediaError> {
    let mut out = ff::frame::Video::empty();
    scaler.run(frame, &mut out).map_err(fail)?;
    let (stride, row) = (out.stride(0), width as usize * 3);
    let mut rgb = Vec::with_capacity(row * height as usize);
    for y in 0..height as usize {
        rgb.extend_from_slice(&out.data(0)[y * stride..y * stride + row]);
    }
    Ok(rgb)
}

/// The picture shown `at_ms` into the file: upright, in square pixels, full size.
pub fn picture_at(path: &Path, at_ms: i64) -> Result<SampledPicture, MediaError> {
    let info = crate::probe::probe(path)?;
    let video = info.video.as_ref().ok_or(MediaError::NoVideo)?;
    let start = info.start.rescale(MILLIS).pts;
    let target = Timestamp::new(start + at_ms.max(0), MILLIS);
    let shot = crate::decode::decode_frame_at(path, target)?;
    let (w, h) = (shot.width, shot.height);
    let mut frame = ff::frame::Video::new(Pixel::RGBA, w, h);
    let (stride, row) = (frame.stride(0), w as usize * 4);
    for (y, line) in shot.rgba.chunks_exact(row).enumerate() {
        frame.data_mut(0)[y * stride..y * stride + row].copy_from_slice(line);
    }
    let square = squared(w, shot.sar);
    let mut scaler = scaling::Context::get(
        Pixel::RGBA,
        w,
        h,
        Pixel::RGB24,
        square,
        h,
        scaling::Flags::BILINEAR,
    )
    .map_err(fail)?;
    let rgb = turn(
        run(&mut scaler, &frame, square, h)?,
        square as usize,
        h as usize,
        video.rotation,
    );
    let (width, height) = if video.rotation % 180 == 90 {
        (h, square)
    } else {
        (square, h)
    };
    Ok(SampledPicture {
        time_ms: shot.pts.rescale(MILLIS).pts - start,
        duration_ms: video
            .duration
            .or(info.duration)
            .map_or(0, |d| d.rescale(MILLIS).pts),
        width,
        height,
        rgb,
    })
}

/// Clockwise by 90, 180 or 270 degrees.
fn turn(rgb: Vec<u8>, w: usize, h: usize, rotation: u16) -> Vec<u8> {
    if rotation == 0 {
        return rgb;
    }
    let (ow, oh) = if rotation == 180 { (w, h) } else { (h, w) };
    let mut out = Vec::with_capacity(rgb.len());
    for y in 0..oh {
        for x in 0..ow {
            let (sx, sy) = match rotation {
                90 => (y, h - 1 - x),
                180 => (w - 1 - x, h - 1 - y),
                _ => (w - 1 - y, x),
            };
            out.extend_from_slice(&rgb[(sy * w + sx) * 3..][..3]);
        }
    }
    out
}

/// Calls `each` with the first picture at or after every `every_ms`, scaled to
/// `size` of its displayed size, until it returns false or the file ends.
pub fn sample_pictures(
    path: &Path,
    every_ms: u32,
    size: &dyn Fn(u32, u32) -> (u32, u32),
    cancelled: &dyn Fn() -> bool,
    each: &mut dyn FnMut(SampledPicture) -> bool,
) -> Result<(), MediaError> {
    let mut demuxer = Demuxer::open(path, Some(usize::MAX))?;
    demuxer.keep_only(StreamKind::Video);
    let info = demuxer.info().clone();
    let video = info.video.as_ref().ok_or(MediaError::NoVideo)?;
    let params = demuxer.video_parameters();
    let mut context = ff::codec::context::Context::from_parameters(params.clone()).map_err(fail)?;
    context.set_threading(ff::threading::Config {
        kind: ff::threading::Type::Frame,
        count: 0,
    });
    let decoder = context.decoder().video().map_err(fail)?;
    let mut decoder = PictureDecoder::new(decoder, &params);
    let duration = video.duration.or(info.duration);
    let mut sampler = Sampler {
        every: i64::from(every_ms.max(1)),
        due: 0,
        start_ms: info.start.rescale(MILLIS).pts,
        duration_ms: duration.map_or(0, |d| d.rescale(MILLIS).pts),
        rotation: video.rotation,
        scaler: None,
        size,
        each,
        tb: video.time_base,
        seen: false,
    };
    let mut frame = ff::frame::Video::empty();
    let mut errors = 0;
    loop {
        if cancelled() {
            return Err(MediaError::Cancelled);
        }
        let packet = demuxer.read()?;
        let end = packet.is_none();
        let sent = match packet {
            Some(p) => decoder.send_packet(&p.into_ffmpeg()),
            None => decoder.send_eof(),
        };
        if sent.is_err() {
            errors += 1;
            if errors >= MAX_CONSECUTIVE_ERRORS {
                return Err(MediaError::Decode);
            }
        } else {
            errors = 0;
        }
        while decoder.receive_frame(&mut frame).is_ok() {
            if !sampler.take(&frame)? {
                return Ok(());
            }
            if cancelled() {
                return Err(MediaError::Cancelled);
            }
        }
        if end {
            return if sampler.seen {
                Ok(())
            } else {
                Err(MediaError::Decode)
            };
        }
    }
}
