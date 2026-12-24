//! Small JPEG pictures from single key frame packets.

use ff::format::Pixel;
use ff::software::scaling;
use ffmpeg_next as ff;

use crate::crop::PictureDecoder;
use crate::demux::Packet;
use crate::error::MediaError;

const JPEG_QSCALE: i32 = 6;

pub struct ThumbDecoder {
    decoder: PictureDecoder,
    height: u32,
    rotation: u16,
}

fn even(v: u32) -> u32 {
    (v.max(2) + 1) & !1
}

impl ThumbDecoder {
    /// Decodes on the calling thread only, so it never competes with playback for cores.
    pub fn new(params: ff::codec::Parameters, height: u32) -> Result<ThumbDecoder, MediaError> {
        crate::probe::init();
        let rotation = crate::probe::rotation(&params);
        let mut ctx = ff::codec::context::Context::from_parameters(params.clone())
            .map_err(|_| MediaError::Decode)?;
        ctx.set_threading(ff::threading::Config::count(1));
        let decoder = ctx.decoder().video().map_err(|_| MediaError::Decode)?;
        Ok(ThumbDecoder {
            decoder: PictureDecoder::new(decoder, &params),
            height,
            rotation,
        })
    }

    pub fn jpeg(&mut self, packet: Packet) -> Result<Vec<u8>, MediaError> {
        self.decoder.flush();
        let inner = packet.into_ffmpeg();
        self.decoder
            .send_packet(&inner)
            .map_err(|_| MediaError::Decode)?;
        let _ = self.decoder.send_eof();
        let mut frame = ff::frame::Video::empty();
        self.decoder
            .receive_frame(&mut frame)
            .map_err(|_| MediaError::Decode)?;
        encode(&frame, self.height, self.rotation)
    }
}

/// Turns a YUV420 picture of even sides clockwise by 90, 180 or 270 degrees.
fn rotate(src: &ff::frame::Video, rotation: u16) -> ff::frame::Video {
    let (w, h) = (src.width(), src.height());
    let (ow, oh) = if rotation == 180 { (w, h) } else { (h, w) };
    let mut out = ff::frame::Video::new(src.format(), ow, oh);
    for plane in 0..3 {
        let shift = u32::from(plane > 0);
        let (w, h) = ((w >> shift) as usize, (h >> shift) as usize);
        let (ow, oh) = ((ow >> shift) as usize, (oh >> shift) as usize);
        let (from, to) = (src.stride(plane), out.stride(plane));
        let data = src.data(plane);
        let dst = out.data_mut(plane);
        for y in 0..oh {
            for x in 0..ow {
                let (sx, sy) = match rotation {
                    90 => (y, h - 1 - x),
                    180 => (w - 1 - x, h - 1 - y),
                    _ => (w - 1 - y, x),
                };
                dst[y * to + x] = data[sy * from + sx];
            }
        }
    }
    out
}

fn encode(frame: &ff::frame::Video, height: u32, rotation: u16) -> Result<Vec<u8>, MediaError> {
    let fail = |_| MediaError::Decode;
    let sar = frame.aspect_ratio();
    let sar = if sar.numerator() > 0 && sar.denominator() > 0 {
        f64::from(sar.numerator()) / f64::from(sar.denominator())
    } else {
        1.0
    };
    let turned = rotation % 180 == 90;
    let mut aspect = f64::from(frame.width()) * sar / f64::from(frame.height().max(1));
    if turned {
        aspect = 1.0 / aspect;
    }
    let h = even(height);
    let w = even((f64::from(h) * aspect.clamp(0.1, 10.0)).round() as u32);
    let (sw, sh) = if turned { (h, w) } else { (w, h) };
    let mut scaler = scaling::Context::get(
        frame.format(),
        frame.width(),
        frame.height(),
        Pixel::YUVJ420P,
        sw,
        sh,
        scaling::Flags::FAST_BILINEAR,
    )
    .map_err(fail)?;
    let mut small = ff::frame::Video::empty();
    scaler.run(frame, &mut small).map_err(fail)?;
    if rotation != 0 {
        small = rotate(&small, rotation);
    }
    small.set_pts(Some(0));
    let codec = ff::encoder::find(ff::codec::Id::MJPEG).ok_or(MediaError::Decode)?;
    let mut enc = ff::codec::context::Context::new_with_codec(codec)
        .encoder()
        .video()
        .map_err(fail)?;
    enc.set_width(w);
    enc.set_height(h);
    enc.set_format(Pixel::YUVJ420P);
    enc.set_color_range(ff::util::color::Range::JPEG);
    enc.set_time_base((1, 25));
    enc.set_flags(ff::codec::flag::Flags::QSCALE);
    enc.set_global_quality(JPEG_QSCALE * ff::ffi::FF_QP2LAMBDA);
    small.set_quality((JPEG_QSCALE * ff::ffi::FF_QP2LAMBDA) as usize);
    let mut enc = enc.open_as(codec).map_err(fail)?;
    enc.send_frame(&small).map_err(fail)?;
    enc.send_eof().map_err(fail)?;
    let mut out = ff::Packet::empty();
    enc.receive_packet(&mut out).map_err(fail)?;
    out.data().map(<[u8]>::to_vec).ok_or(MediaError::Decode)
}

/// Width, height and RGBA pixels of a JPEG.
pub fn decode_jpeg(data: &[u8]) -> Result<(u32, u32, Vec<u8>), MediaError> {
    crate::probe::init();
    let fail = |_| MediaError::Decode;
    let codec = ff::decoder::find(ff::codec::Id::MJPEG).ok_or(MediaError::Decode)?;
    let mut decoder = ff::codec::context::Context::new_with_codec(codec)
        .decoder()
        .video()
        .map_err(fail)?;
    decoder.send_packet(&ff::Packet::copy(data)).map_err(fail)?;
    let _ = decoder.send_eof();
    let mut frame = ff::frame::Video::empty();
    decoder.receive_frame(&mut frame).map_err(fail)?;
    let (w, h) = (frame.width(), frame.height());
    let mut scaler = scaling::Context::get(
        frame.format(),
        w,
        h,
        Pixel::RGBA,
        w,
        h,
        scaling::Flags::BILINEAR,
    )
    .map_err(fail)?;
    let mut out = ff::frame::Video::empty();
    scaler.run(&frame, &mut out).map_err(fail)?;
    let (stride, row) = (out.stride(0), w as usize * 4);
    let mut rgba = Vec::with_capacity(row * h as usize);
    for y in 0..h as usize {
        rgba.extend_from_slice(&out.data(0)[y * stride..y * stride + row]);
    }
    Ok((w, h, rgba))
}
