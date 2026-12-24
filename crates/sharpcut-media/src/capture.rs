//! One frame at full resolution as it is shown: upright, square pixels, SDR.

use std::path::Path;

use ff::format::Pixel;
use ff::software::scaling;
use ffmpeg_next as ff;

use crate::error::MediaError;
use crate::time::{Rational, Timestamp};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageFormat {
    Png,
    Jpeg,
}

impl ImageFormat {
    pub fn extension(self) -> &'static str {
        match self {
            ImageFormat::Png => "png",
            ImageFormat::Jpeg => "jpg",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Capture {
    /// Of the frame found, in container time.
    pub pts: Timestamp,
    pub width: u32,
    pub height: u32,
    /// Packed RGB.
    pub rgb: Vec<u8>,
    /// The source was PQ or HLG and has been mapped to SDR.
    pub tone_mapped: bool,
}

const MICROS: Rational = Rational::new(1, 1_000_000);
/// Rounding to microseconds must not land past the frame, which would pick the next one.
const SLACK_US: i64 = 1;
const JPEG_QSCALE: i32 = 2;
/// Diffuse white in the SDR picture, in nits.
const REFERENCE_WHITE: f32 = 203.0;
const HDR_PEAK: f32 = 1000.0;
const KNEE: f32 = 0.6;

fn fail<E>(_: E) -> MediaError {
    MediaError::Decode
}

/// `at` counts from the start of the file; the frame is the first at or after it.
pub fn capture_at(path: &Path, at: Timestamp) -> Result<Capture, MediaError> {
    let info = crate::probe::probe(path)?;
    let rotation = info.video.ok_or(MediaError::NoVideo)?.rotation;
    let micros = at.rescale(MICROS).pts + info.start.rescale(MICROS).pts;
    let target = Timestamp::new(micros - SLACK_US, MICROS);
    let (frame, pts, _) = crate::decode::decode_native_at(path, target)?;
    let hdr = matches!(
        frame.color_transfer_characteristic(),
        ff::util::color::TransferCharacteristic::SMPTE2084
            | ff::util::color::TransferCharacteristic::ARIB_STD_B67
    );
    let (w, h) = (frame.width(), frame.height());
    let rgb = if hdr {
        tone_map(&frame)?
    } else {
        to_rgb(&frame, Pixel::RGB24, false)?
    };
    let sar = frame.aspect_ratio();
    let (rgb, w, h) = square(
        rgb,
        w,
        h,
        (
            sar.numerator().max(0) as u32,
            sar.denominator().max(0) as u32,
        ),
    )?;
    let (rgb, w, h) = turn(rgb, w, h, rotation);
    Ok(Capture {
        pts,
        width: w,
        height: h,
        rgb,
        tone_mapped: hdr,
    })
}

fn matrix(frame: &ff::frame::Video, hdr: bool) -> i32 {
    use ff::util::color::Space;
    match frame.color_space() {
        Space::BT709 => ff::ffi::SWS_CS_ITU709,
        Space::BT470BG | Space::SMPTE170M | Space::FCC => ff::ffi::SWS_CS_ITU601,
        Space::SMPTE240M => ff::ffi::SWS_CS_SMPTE240M,
        Space::BT2020NCL | Space::BT2020CL => ff::ffi::SWS_CS_BT2020,
        _ if hdr => ff::ffi::SWS_CS_BT2020,
        _ if crate::crop::frame_uses_bt709(frame) => ff::ffi::SWS_CS_ITU709,
        _ => ff::ffi::SWS_CS_ITU601,
    }
}

/// Packed `target` (RGB24 or RGB48LE) at the frame's size; the matrix is the tagged one or, untagged, the player's choice by height.
fn to_rgb(frame: &ff::frame::Video, target: Pixel, hdr: bool) -> Result<Vec<u8>, MediaError> {
    let (w, h) = (frame.width(), frame.height());
    let mut ctx = scaling::Context::get(
        frame.format(),
        w,
        h,
        target,
        w,
        h,
        scaling::Flags::BICUBIC | scaling::Flags::ACCURATE_RND | scaling::Flags::FULL_CHR_H_INT,
    )
    .map_err(fail)?;
    let full = frame.color_range() == ff::util::color::Range::JPEG;
    // SAFETY: the context is valid and `sws_getCoefficients` returns a static table.
    unsafe {
        let table = ff::ffi::sws_getCoefficients(matrix(frame, hdr));
        ff::ffi::sws_setColorspaceDetails(
            ctx.as_mut_ptr(),
            table,
            i32::from(full),
            table,
            1,
            0,
            1 << 16,
            1 << 16,
        );
    }
    let mut out = ff::frame::Video::empty();
    ctx.run(frame, &mut out).map_err(fail)?;
    let bytes = if target == Pixel::RGB24 { 3 } else { 6 };
    let (stride, row) = (out.stride(0), w as usize * bytes);
    let mut packed = Vec::with_capacity(row * h as usize);
    for y in 0..h as usize {
        packed.extend_from_slice(&out.data(0)[y * stride..y * stride + row]);
    }
    Ok(packed)
}

fn pq_to_nits(e: f32) -> f32 {
    const M1: f32 = 2610.0 / 16384.0;
    const M2: f32 = 2523.0 / 4096.0 * 128.0;
    const C1: f32 = 3424.0 / 4096.0;
    const C2: f32 = 2413.0 / 4096.0 * 32.0;
    const C3: f32 = 2392.0 / 4096.0 * 32.0;
    let p = e.max(0.0).powf(1.0 / M2);
    10000.0 * ((p - C1).max(0.0) / (C2 - C3 * p)).powf(1.0 / M1)
}

/// Scene light of an HLG signal, 0 to 1.
fn hlg_to_scene(e: f32) -> f32 {
    const A: f32 = 0.178_832_77;
    const B: f32 = 0.284_668_92;
    const C: f32 = 0.559_910_7;
    if e <= 0.5 {
        e * e / 3.0
    } else {
        (((e - C) / A).exp() + B) / 12.0
    }
}

fn srgb_encode(l: f32) -> f32 {
    if l <= 0.003_130_8 {
        12.92 * l
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    }
}

/// Identity below the knee, then rolls off so that the HDR peak lands on 1.
fn roll_off(x: f32) -> f32 {
    if x <= KNEE {
        return x;
    }
    let peak = HDR_PEAK / REFERENCE_WHITE;
    let t = (x - KNEE) / (1.0 - KNEE);
    let tp = (peak - KNEE) / (1.0 - KNEE);
    KNEE + (1.0 - KNEE) * t * (1.0 + t / (tp * tp)) / (1.0 + t)
}

/// BT.2020 to BT.709 primaries, linear light.
fn to_709(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    (
        1.660_491 * r - 0.587_641 * g - 0.072_850 * b,
        -0.124_55 * r + 1.132_9 * g - 0.008_349 * b,
        -0.018_151 * r - 0.100_579 * g + 1.118_73 * b,
    )
}

fn tone_map(frame: &ff::frame::Video) -> Result<Vec<u8>, MediaError> {
    use ff::util::color::{Primaries, TransferCharacteristic};
    let pq = frame.color_transfer_characteristic() == TransferCharacteristic::SMPTE2084;
    let wide = !matches!(
        frame.color_primaries(),
        Primaries::BT709 | Primaries::BT470BG | Primaries::SMPTE170M
    );
    let coded = to_rgb(frame, Pixel::RGB48LE, true)?;
    let eotf: Vec<f32> = (0..=65535u32)
        .map(|v| {
            let e = v as f32 / 65535.0;
            if pq {
                pq_to_nits(e) / REFERENCE_WHITE
            } else {
                hlg_to_scene(e)
            }
        })
        .collect();
    const STEPS: usize = 16384;
    let oetf: Vec<u8> = (0..=STEPS)
        .map(|i| (srgb_encode(i as f32 / STEPS as f32) * 255.0 + 0.5) as u8)
        .collect();
    let encode = |l: f32| oetf[(l.clamp(0.0, 1.0) * STEPS as f32 + 0.5) as usize];
    let mut out = vec![0u8; coded.len() / 2];
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let pixels = out.len() / 3;
    let per = pixels.div_ceil(threads).max(1);
    std::thread::scope(|scope| {
        for (src, dst) in coded.chunks(per * 6).zip(out.chunks_mut(per * 3)) {
            let (eotf, encode) = (&eotf, &encode);
            scope.spawn(move || {
                for (s, d) in src
                    .as_chunks::<6>()
                    .0
                    .iter()
                    .zip(dst.as_chunks_mut::<3>().0.iter_mut())
                {
                    let c = |i: usize| eotf[usize::from(u16::from_le_bytes([s[i], s[i + 1]]))];
                    let (mut r, mut g, mut b) = (c(0), c(2), c(4));
                    if !pq {
                        // System gamma 1.2 on the luminance, for a 1000 nit display.
                        let y = 0.2627 * r + 0.678 * g + 0.0593 * b;
                        let gain = y.max(1e-6).powf(0.2) * HDR_PEAK / REFERENCE_WHITE;
                        (r, g, b) = (r * gain, g * gain, b * gain);
                    }
                    if wide {
                        (r, g, b) = to_709(r, g, b);
                    }
                    let (r, g, b) = (r.max(0.0), g.max(0.0), b.max(0.0));
                    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                    let k = if y > 1e-6 { roll_off(y) / y } else { 1.0 };
                    d[0] = encode(r * k);
                    d[1] = encode(g * k);
                    d[2] = encode(b * k);
                }
            });
        }
    });
    Ok(out)
}

/// Widens to square pixels.
fn square(
    rgb: Vec<u8>,
    w: u32,
    h: u32,
    sar: (u32, u32),
) -> Result<(Vec<u8>, u32, u32), MediaError> {
    if sar.0 == 0 || sar.1 == 0 || sar.0 == sar.1 {
        return Ok((rgb, w, h));
    }
    let r = (f64::from(sar.0) / f64::from(sar.1)).clamp(0.1, 10.0);
    let nw = ((f64::from(w) * r).round() as u32).max(1);
    let mut src = ff::frame::Video::new(Pixel::RGB24, w, h);
    let (stride, row) = (src.stride(0), w as usize * 3);
    for (y, line) in rgb.chunks_exact(row).enumerate() {
        src.data_mut(0)[y * stride..y * stride + row].copy_from_slice(line);
    }
    let mut ctx = scaling::Context::get(
        Pixel::RGB24,
        w,
        h,
        Pixel::RGB24,
        nw,
        h,
        scaling::Flags::BICUBIC,
    )
    .map_err(fail)?;
    let mut out = ff::frame::Video::empty();
    ctx.run(&src, &mut out).map_err(fail)?;
    let (stride, row) = (out.stride(0), nw as usize * 3);
    let mut packed = Vec::with_capacity(row * h as usize);
    for y in 0..h as usize {
        packed.extend_from_slice(&out.data(0)[y * stride..y * stride + row]);
    }
    Ok((packed, nw, h))
}

/// Clockwise degrees, as the display matrix gives them.
fn turn(src: Vec<u8>, w: u32, h: u32, rotation: u16) -> (Vec<u8>, u32, u32) {
    if !matches!(rotation, 90 | 180 | 270) {
        return (src, w, h);
    }
    let (w, h) = (w as usize, h as usize);
    let (ow, oh) = if rotation == 180 { (w, h) } else { (h, w) };
    let mut out = Vec::with_capacity(src.len());
    for y in 0..oh {
        for x in 0..ow {
            let (sx, sy) = match rotation {
                90 => (y, h - 1 - x),
                180 => (w - 1 - x, h - 1 - y),
                _ => (w - 1 - y, x),
            };
            let i = (sy * w + sx) * 3;
            out.extend_from_slice(&src[i..i + 3]);
        }
    }
    (out, ow as u32, oh as u32)
}

impl Capture {
    /// Left and right swapped, or top and bottom.
    pub fn mirrored(mut self, sideways: bool) -> Capture {
        let row = self.width as usize * 3;
        if sideways {
            for line in self.rgb.chunks_exact_mut(row) {
                line.as_chunks_mut::<3>().0.reverse();
            }
        } else {
            self.rgb = self
                .rgb
                .chunks_exact(row)
                .rev()
                .flatten()
                .copied()
                .collect();
        }
        self
    }

    /// Clockwise by 90, 180 or 270 degrees.
    pub fn turned(self, degrees: u16) -> Capture {
        let (rgb, width, height) = turn(self.rgb, self.width, self.height, degrees);
        Capture {
            rgb,
            width,
            height,
            ..self
        }
    }

    pub fn encode(&self, format: ImageFormat) -> Result<Vec<u8>, MediaError> {
        crate::probe::init();
        let (w, h) = (self.width, self.height);
        let mut rgb = ff::frame::Video::new(Pixel::RGB24, w, h);
        let (stride, row) = (rgb.stride(0), w as usize * 3);
        for (y, line) in self.rgb.chunks_exact(row).enumerate() {
            rgb.data_mut(0)[y * stride..y * stride + row].copy_from_slice(line);
        }
        let (id, pix) = match format {
            ImageFormat::Png => (ff::codec::Id::PNG, Pixel::RGB24),
            ImageFormat::Jpeg => (ff::codec::Id::MJPEG, Pixel::YUVJ444P),
        };
        let mut frame = if pix == Pixel::RGB24 {
            rgb
        } else {
            let mut ctx = scaling::Context::get(
                Pixel::RGB24,
                w,
                h,
                pix,
                w,
                h,
                scaling::Flags::BICUBIC | scaling::Flags::ACCURATE_RND,
            )
            .map_err(fail)?;
            let mut out = ff::frame::Video::empty();
            ctx.run(&rgb, &mut out).map_err(fail)?;
            out
        };
        frame.set_pts(Some(0));
        let codec = ff::encoder::find(id).ok_or(MediaError::Unsupported)?;
        let mut enc = ff::codec::context::Context::new_with_codec(codec)
            .encoder()
            .video()
            .map_err(fail)?;
        enc.set_width(w);
        enc.set_height(h);
        enc.set_format(pix);
        enc.set_time_base((1, 25));
        if format == ImageFormat::Jpeg {
            enc.set_color_range(ff::util::color::Range::JPEG);
            enc.set_flags(ff::codec::flag::Flags::QSCALE);
            enc.set_global_quality(JPEG_QSCALE * ff::ffi::FF_QP2LAMBDA);
            frame.set_quality((JPEG_QSCALE * ff::ffi::FF_QP2LAMBDA) as usize);
        }
        let mut enc = enc.open_as(codec).map_err(fail)?;
        enc.send_frame(&frame).map_err(fail)?;
        enc.send_eof().map_err(fail)?;
        let mut out = ff::Packet::empty();
        enc.receive_packet(&mut out).map_err(fail)?;
        out.data().map(<[u8]>::to_vec).ok_or(MediaError::Decode)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pq_reference_points() {
        assert!(pq_to_nits(0.0).abs() < 1e-3);
        assert!((pq_to_nits(1.0) - 10000.0).abs() < 1.0);
        assert!((pq_to_nits(0.508_078) - 100.0).abs() < 1.0);
    }

    #[test]
    fn roll_off_is_monotonic_and_ends_at_one() {
        let peak = HDR_PEAK / REFERENCE_WHITE;
        assert!((roll_off(peak) - 1.0).abs() < 1e-4);
        assert_eq!(roll_off(0.3), 0.3);
        let mut last = 0.0;
        for i in 0..=100 {
            let v = roll_off(peak * i as f32 / 100.0);
            assert!(v >= last);
            last = v;
        }
    }

    #[test]
    fn hlg_reference_points() {
        assert!(hlg_to_scene(0.0).abs() < 1e-6);
        assert!((hlg_to_scene(1.0) - 1.0).abs() < 1e-3);
    }

    #[test]
    fn turning_moves_the_top_left_pixel() {
        // 2x1: red, green.
        let src = vec![255, 0, 0, 0, 255, 0];
        let (out, w, h) = turn(src.clone(), 2, 1, 90);
        assert_eq!((w, h), (1, 2));
        assert_eq!(out, vec![255, 0, 0, 0, 255, 0]);
        let (out, ..) = turn(src, 2, 1, 270);
        assert_eq!(out, vec![0, 255, 0, 255, 0, 0]);
    }
}
