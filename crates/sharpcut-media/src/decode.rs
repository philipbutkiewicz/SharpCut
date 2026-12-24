use std::path::Path;

use ff::format::Pixel;
use ff::media::Type;
use ff::software::scaling;
use ffmpeg_next as ff;

use crate::crop::PictureDecoder;
use crate::demux::first_byte;
use crate::error::MediaError;
use crate::keyframes::MAX_CONSECUTIVE_ERRORS;
use crate::probe::{Input, open, rational, read_packet};
use crate::time::{Rational, Timestamp};

#[derive(Clone, Debug)]
pub struct VideoFrame {
    pub pts: Timestamp,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// Pixel aspect; a zero means unknown.
    pub sar: (u32, u32),
}

const AV_TIME_BASE: Rational = Rational::new(1, 1_000_000);
const BACKOFFS_SECS: [i64; 3] = [2, 10, 30];

struct Reader {
    ctx: Input,
    decoder: PictureDecoder,
    index: usize,
    tb: Rational,
    eof: bool,
}

impl Reader {
    fn seek(&mut self, to: Timestamp) -> Result<(), MediaError> {
        let micros = to.rescale(AV_TIME_BASE).pts;
        self.ctx
            .seek(micros, ..micros)
            .map_err(|_| MediaError::Seek)?;
        self.restart();
        Ok(())
    }

    fn restart(&mut self) {
        self.decoder.flush();
        self.eof = false;
    }

    fn next(&mut self, out: &mut ff::frame::Video) -> bool {
        let mut errors = 0u32;
        loop {
            if self.decoder.receive_frame(out).is_ok() {
                return true;
            }
            if self.eof {
                return false;
            }
            let mut packet = ff::Packet::empty();
            match read_packet(&mut packet, &mut self.ctx) {
                Ok(()) => {
                    errors = 0;
                    if packet.stream() != self.index || packet.is_corrupt() {
                        continue;
                    }
                    let _ = self.decoder.send_packet(&packet);
                }
                Err(ff::Error::Eof) => {
                    self.eof = true;
                    let _ = self.decoder.send_eof();
                }
                Err(ff::Error::InvalidData) => {
                    errors += 1;
                    if errors >= MAX_CONSECUTIVE_ERRORS {
                        self.eof = true;
                        let _ = self.decoder.send_eof();
                    }
                }
                Err(_) => {
                    self.eof = true;
                    let _ = self.decoder.send_eof();
                }
            }
        }
    }

    fn pts_of(&self, frame: &ff::frame::Video) -> Option<Timestamp> {
        frame
            .timestamp()
            .or(frame.pts())
            .map(|p| Timestamp::new(p, self.tb))
    }
}

/// `target` is container time, including the file's start offset.
pub fn decode_frame_at(path: &Path, target: Timestamp) -> Result<VideoFrame, MediaError> {
    decode_frame_at_diagnostic(path, target).map(|(f, _)| f)
}

#[doc(hidden)]
pub fn decode_frame_at_diagnostic(
    path: &Path,
    target: Timestamp,
) -> Result<(VideoFrame, usize), MediaError> {
    let (frame, pts, attempts) = decode_native_at(path, target)?;
    Ok((to_rgba(&frame, pts)?, attempts))
}

/// The frame as the decoder made it, with the pixel format of the file.
pub(crate) fn decode_native_at(
    path: &Path,
    target: Timestamp,
) -> Result<(ff::frame::Video, Timestamp, usize), MediaError> {
    let ctx = open(path)?;
    let (index, tb, params) = {
        let s = ctx
            .streams()
            .best(Type::Video)
            .ok_or(MediaError::NoStreams)?;
        (s.index(), rational(s.time_base()), s.parameters())
    };
    let mut decoder = ff::codec::context::Context::from_parameters(params.clone())
        .map_err(|_| MediaError::Decode)?;
    decoder.set_threading(ff::threading::Config::count(1));
    let decoder = decoder.decoder().video().map_err(|_| MediaError::Decode)?;
    let mut reader = Reader {
        ctx,
        decoder: PictureDecoder::new(decoder, &params),
        index,
        tb,
        eof: false,
    };

    // SAFETY: the context is open, so the format context pointer is valid.
    let (raw_start, flags) = unsafe {
        let c = &*reader.ctx.as_ptr();
        (c.start_time, (*c.iformat).flags)
    };
    // MPEG-TS: a seek by time may not reach the first group of frames.
    let mut may_rewind = flags & ff::ffi::AVFMT_TS_DISCONT != 0;
    let mut rewound = false;
    let floor = Timestamp::new(
        if raw_start == ff::ffi::AV_NOPTS_VALUE {
            0
        } else {
            raw_start
        },
        AV_TIME_BASE,
    );
    let mut seek_to = target;
    let mut attempt = 0;
    loop {
        if !std::mem::take(&mut rewound) {
            reader.seek(seek_to)?;
        }
        let mut cur = ff::frame::Video::empty();
        let mut last = ff::frame::Video::empty();
        let mut have_last = false;
        let mut first = true;
        let mut retry = false;
        let mut late = false;
        while reader.next(&mut cur) {
            let Some(pts) = reader.pts_of(&cur) else {
                continue;
            };
            if first {
                first = false;
                if pts > target && attempt < BACKOFFS_SECS.len() && seek_to > floor {
                    retry = true;
                    break;
                }
                if may_rewind && seek_to <= floor && pts > target && pts > floor {
                    late = true;
                    break;
                }
            }
            if pts >= target {
                return Ok((cur, pts, attempt + 1));
            }
            std::mem::swap(&mut cur, &mut last);
            have_last = true;
        }
        if retry || (first && attempt < BACKOFFS_SECS.len() && seek_to > floor) {
            let back = Timestamp::new(BACKOFFS_SECS[attempt], Rational::new(1, 1));
            attempt += 1;
            seek_to = Timestamp::new(
                target
                    .rescale(AV_TIME_BASE)
                    .pts
                    .saturating_sub(back.rescale(AV_TIME_BASE).pts),
                AV_TIME_BASE,
            );
            if seek_to < floor {
                seek_to = floor;
            }
            continue;
        }
        if may_rewind && seek_to <= floor && (late || first) {
            may_rewind = false;
            rewound = first_byte(&mut reader.ctx).is_ok();
            reader.restart();
            continue;
        }
        if have_last {
            let pts = reader.pts_of(&last).ok_or(MediaError::Decode)?;
            return Ok((last, pts, attempt + 1));
        }
        return Err(MediaError::Decode);
    }
}

fn to_rgba(frame: &ff::frame::Video, pts: Timestamp) -> Result<VideoFrame, MediaError> {
    let (w, h) = (frame.width(), frame.height());
    let mut scaler = scaling::Context::get(
        frame.format(),
        w,
        h,
        Pixel::RGBA,
        w,
        h,
        scaling::Flags::BICUBIC,
    )
    .map_err(|_| MediaError::Decode)?;
    let mut out = ff::frame::Video::empty();
    scaler
        .run(frame, &mut out)
        .map_err(|_| MediaError::Decode)?;
    let stride = out.stride(0);
    let row = w as usize * 4;
    let data = out.data(0);
    let mut rgba = Vec::with_capacity(row * h as usize);
    for y in 0..h as usize {
        rgba.extend_from_slice(&data[y * stride..y * stride + row]);
    }
    let sar = frame.aspect_ratio();
    Ok(VideoFrame {
        pts,
        width: w,
        height: h,
        rgba,
        sar: (
            sar.numerator().max(0) as u32,
            sar.denominator().max(0) as u32,
        ),
    })
}
