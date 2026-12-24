//! One decode pass for signal analysis: small grey pictures and audio levels.

use std::path::Path;

use ff::format::Pixel;
use ff::software::{resampling, scaling};
use ff::util::format::Sample;
use ff::util::format::sample::Type as SampleType;
use ffmpeg_next as ff;

use crate::crop::PictureDecoder;
use crate::error::MediaError;
use crate::keyframes::MAX_CONSECUTIVE_ERRORS;
use crate::probe::{info_from, open, rational, read_packet};
use crate::time::{Rational, Timestamp};

pub const LEVEL_SECS: f64 = 0.05;

const PICTURE_WIDTH: u32 = 160;
const MAX_CHANNELS: u16 = 8;
/// Timestamps going back further than this have started over.
const RESTART_SECS: f64 = 1.0;
const MAX_SILENCE_SECS: f64 = 3600.0;

#[derive(Clone, Copy, Debug, Default)]
pub struct Wants {
    pub video: bool,
    /// The position in `MediaInfo::audio_tracks`, or the default track.
    pub audio: Option<Option<usize>>,
}

/// Times are seconds from the start of the file.
pub enum Reading<'a> {
    /// Full range grey, one size for the whole file. It lasts until the next one.
    Picture { time: f64, luma: &'a [u8] },
    /// RMS over all channels, `0.0` for silence.
    Level { time: f64, secs: f64, rms: f64 },
}

/// Puts one stream's timestamps on a clock that never goes back.
#[derive(Default)]
struct Clock {
    offset: f64,
    next: f64,
}

impl Clock {
    fn place(&mut self, raw: Option<f64>) -> f64 {
        let Some(raw) = raw else { return self.next };
        if raw + self.offset < self.next - RESTART_SECS {
            self.offset = self.next - raw;
        }
        (raw + self.offset).max(0.0)
    }
}

struct Video {
    index: usize,
    tb: Rational,
    decoder: PictureDecoder,
    size: Option<(u32, u32)>,
    scaler: Option<((Pixel, u32, u32, bool), scaling::Context)>,
    clock: Clock,
    luma: Vec<u8>,
    /// Length of one frame, for placing frames that carry no time.
    step: f64,
}

struct Audio {
    index: usize,
    tb: Rational,
    decoder: ff::decoder::Audio,
    resampler: Option<((Sample, ff::ChannelLayout, u32), resampling::Context)>,
    clock: Clock,
    window: u64,
    sum: f64,
    count: u64,
    covered: f64,
}

/// Reads the whole file. `progress` rises to 1.
pub fn analyze(
    path: &Path,
    wants: Wants,
    sink: &mut dyn FnMut(Reading),
    progress: &mut dyn FnMut(f32),
    cancelled: &dyn Fn() -> bool,
) -> Result<(), MediaError> {
    let mut ctx = open(path)?;
    let info = info_from(&ctx)?;
    let origin = info.start.to_seconds();
    let duration = info.duration.map_or(0.0, |d| d.to_seconds());
    let mut video = match &info.video {
        Some(v) if wants.video && !is_picture(&ctx, v.index) => Some(Video::new(&ctx, v.index)?),
        _ => None,
    };
    let mut audio = match wants.audio {
        Some(choice) => {
            let tracks = &info.audio_tracks;
            let track = match choice {
                Some(i) => tracks.get(i),
                None => tracks.iter().find(|t| t.default).or(tracks.first()),
            };
            track.map(|t| Audio::new(&ctx, t.index)).transpose()?
        }
        None => None,
    };
    if video.is_none() && audio.is_none() {
        return Err(if wants.audio.is_none() {
            MediaError::NoVideo
        } else {
            MediaError::NoStreams
        });
    }
    for (i, mut s) in ctx.streams_mut().enumerate() {
        if video.as_ref().is_none_or(|v| v.index != i)
            && audio.as_ref().is_none_or(|a| a.index != i)
        {
            // SAFETY: the stream belongs to the open context.
            unsafe { (*s.as_mut_ptr()).discard = ff::ffi::AVDiscard::AVDISCARD_ALL };
        }
    }

    let mut done = 0.0f32;
    let mut errors = 0u32;
    loop {
        if cancelled() {
            return Err(MediaError::Cancelled);
        }
        let mut packet = ff::Packet::empty();
        match read_packet(&mut packet, &mut ctx) {
            Ok(()) => errors = 0,
            Err(ff::Error::Eof) => break,
            Err(ff::Error::InvalidData) => {
                errors += 1;
                if errors >= MAX_CONSECUTIVE_ERRORS {
                    return Err(MediaError::Io);
                }
                continue;
            }
            Err(_) => return Err(MediaError::Io),
        }
        let index = packet.stream();
        let mut tb = None;
        if let Some(v) = video.as_mut().filter(|v| v.index == index) {
            tb = Some(v.tb);
            // A damaged packet costs its picture, not the file.
            let _ = v.decoder.send_packet(&packet);
            v.receive(origin, sink)?;
        } else if let Some(a) = audio.as_mut().filter(|a| a.index == index) {
            tb = Some(a.tb);
            let _ = a.decoder.send_packet(&packet);
            a.receive(origin, sink)?;
        }
        if let (Some(tb), Some(pts)) = (tb, packet.pts())
            && duration > 0.0
        {
            let at = (Timestamp::new(pts, tb).to_seconds() - origin) / duration;
            let at = at.clamp(0.0, 0.999) as f32;
            if at >= done + 0.001 {
                done = at;
                progress(done);
            }
        }
    }
    if let Some(v) = &mut video {
        let _ = v.decoder.send_eof();
        v.receive(origin, sink)?;
    }
    if let Some(a) = &mut audio {
        let _ = a.decoder.send_eof();
        a.receive(origin, sink)?;
        a.flush(sink);
    }
    progress(1.0);
    Ok(())
}

/// Cover art is a video stream too.
fn is_picture(ctx: &ff::format::context::Input, index: usize) -> bool {
    ctx.stream(index).is_some_and(|s| {
        s.disposition()
            .contains(ff::format::stream::Disposition::ATTACHED_PIC)
    })
}

fn context(
    ctx: &ff::format::context::Input,
    index: usize,
) -> Result<(ff::codec::context::Context, Rational), MediaError> {
    let s = ctx.stream(index).ok_or(MediaError::NoStreams)?;
    let decoder = ff::codec::context::Context::from_parameters(s.parameters())
        .map_err(|_| MediaError::Decode)?;
    Ok((decoder, rational(s.time_base())))
}

impl Video {
    fn new(ctx: &ff::format::context::Input, index: usize) -> Result<Video, MediaError> {
        let rate = ctx.stream(index).map(|s| rational(s.avg_frame_rate()));
        let step = rate
            .filter(|r| r.num > 0 && r.den > 0)
            .map_or(0.04, |r| f64::from(r.den) / f64::from(r.num));
        let params = ctx.stream(index).ok_or(MediaError::NoStreams)?.parameters();
        let (mut context, tb) = context(ctx, index)?;
        context.set_threading(ff::threading::Config {
            kind: ff::threading::Type::Frame,
            count: 0,
        });
        let decoder = context.decoder().video().map_err(|_| MediaError::Decode)?;
        Ok(Video {
            index,
            tb,
            decoder: PictureDecoder::new(decoder, &params),
            size: None,
            scaler: None,
            clock: Clock::default(),
            luma: Vec::new(),
            step,
        })
    }

    fn receive(&mut self, origin: f64, sink: &mut dyn FnMut(Reading)) -> Result<(), MediaError> {
        let mut frame = ff::frame::Video::empty();
        while self.decoder.receive_frame(&mut frame).is_ok() {
            let raw = frame
                .timestamp()
                .or(frame.pts())
                .map(|p| Timestamp::new(p, self.tb).to_seconds() - origin);
            let time = self.clock.place(raw);
            self.clock.next = time + self.step;
            self.shrink(&frame)?;
            sink(Reading::Picture {
                time,
                luma: &self.luma,
            });
        }
        Ok(())
    }

    fn shrink(&mut self, frame: &ff::frame::Video) -> Result<(), MediaError> {
        let (w, h, format) = (frame.width(), frame.height(), frame.format());
        let full = frame.color_range() == ff::util::color::Range::JPEG;
        let (width, height) = *self.size.get_or_insert_with(|| {
            let width = w.clamp(2, PICTURE_WIDTH);
            let height = (u64::from(h) * u64::from(width) / u64::from(w.max(1))) as u32;
            (width, height.clamp(2, PICTURE_WIDTH * 4))
        });
        let key = (format, w, h, full);
        if self.scaler.as_ref().is_none_or(|(k, _)| *k != key) {
            let mut scaler = scaling::Context::get(
                format,
                w,
                h,
                Pixel::GRAY8,
                width,
                height,
                scaling::Flags::AREA,
            )
            .map_err(|_| MediaError::Decode)?;
            // SAFETY: the context is valid and `sws_getCoefficients` returns a
            // static table. Failure leaves swscale's default in place.
            unsafe {
                let table = ff::ffi::sws_getCoefficients(ff::ffi::SWS_CS_ITU601);
                ff::ffi::sws_setColorspaceDetails(
                    scaler.as_mut_ptr(),
                    table,
                    i32::from(full),
                    table,
                    1,
                    0,
                    1 << 16,
                    1 << 16,
                );
            }
            self.scaler = Some((key, scaler));
        }
        let (_, scaler) = self.scaler.as_mut().expect("scaler was just built");
        let mut out = ff::frame::Video::empty();
        scaler
            .run(frame, &mut out)
            .map_err(|_| MediaError::Decode)?;
        let (stride, row) = (out.stride(0), width as usize);
        self.luma.clear();
        for y in 0..height as usize {
            self.luma
                .extend_from_slice(&out.data(0)[y * stride..y * stride + row]);
        }
        Ok(())
    }
}

impl Audio {
    fn new(ctx: &ff::format::context::Input, index: usize) -> Result<Audio, MediaError> {
        let (context, tb) = context(ctx, index)?;
        Ok(Audio {
            index,
            tb,
            decoder: context.decoder().audio().map_err(|_| MediaError::Decode)?,
            resampler: None,
            clock: Clock::default(),
            window: 0,
            sum: 0.0,
            count: 0,
            covered: 0.0,
        })
    }

    fn receive(&mut self, origin: f64, sink: &mut dyn FnMut(Reading)) -> Result<(), MediaError> {
        let mut frame = ff::frame::Audio::empty();
        while self.decoder.receive_frame(&mut frame).is_ok() {
            let raw = frame
                .timestamp()
                .or(frame.pts())
                .map(|p| Timestamp::new(p, self.tb).to_seconds() - origin);
            let time = self.clock.place(raw);
            self.add(&mut frame, time, sink)?;
        }
        Ok(())
    }

    fn add(
        &mut self,
        frame: &mut ff::frame::Audio,
        time: f64,
        sink: &mut dyn FnMut(Reading),
    ) -> Result<(), MediaError> {
        let channels = frame.channels().clamp(1, MAX_CHANNELS);
        let layout = if frame.channel_layout().channels() as u16 == frame.channels()
            && !frame.channel_layout().is_empty()
        {
            frame.channel_layout()
        } else {
            ff::ChannelLayout::default(i32::from(frame.channels()))
        };
        // swresample rejects a frame whose layout differs from the one it was set up with.
        frame.set_channel_layout(layout);
        let rate = frame.rate().max(1);
        let key = (frame.format(), layout, rate);
        if self.resampler.as_ref().is_none_or(|(k, _)| *k != key) {
            let out = ff::ChannelLayout::default(i32::from(channels));
            let resampler = resampling::Context::get(
                key.0,
                key.1,
                rate,
                Sample::F32(SampleType::Packed),
                out,
                rate,
            )
            .map_err(|_| MediaError::Decode)?;
            self.resampler = Some((key, resampler));
        }
        let (_, resampler) = self.resampler.as_mut().expect("resampler was just built");
        let mut out = ff::frame::Audio::new(
            Sample::F32(SampleType::Packed),
            frame.samples(),
            ff::ChannelLayout::default(i32::from(channels)),
        );
        out.set_rate(rate);
        resampler
            .run(frame, &mut out)
            .map_err(|_| MediaError::Decode)?;
        let channels = usize::from(channels);
        let bytes = &out.data(0)[..out.samples() * channels * 4];
        for (i, sample) in bytes.chunks_exact(channels * 4).enumerate() {
            let at = time + i as f64 / f64::from(rate);
            // The half sample keeps a boundary sample out of the window before.
            let window = ((at + 0.5 / f64::from(rate)) / LEVEL_SECS) as u64;
            if window > self.window {
                self.advance(window, sink);
            }
            for v in sample.as_chunks::<4>().0 {
                let v = f64::from(f32::from_ne_bytes(*v));
                if v.is_finite() {
                    self.sum += v * v;
                }
                self.count += 1;
            }
        }
        let end = time + out.samples() as f64 / f64::from(rate);
        self.covered = self.covered.max(end);
        self.clock.next = end;
        Ok(())
    }

    /// Emits the current window, and silence for any that had no samples.
    fn advance(&mut self, to: u64, sink: &mut dyn FnMut(Reading)) {
        self.flush(sink);
        let first = if self.covered > 0.0 {
            self.window + 1
        } else {
            0
        };
        let limit = (MAX_SILENCE_SECS / LEVEL_SECS) as u64;
        for w in first.max(to.saturating_sub(limit))..to {
            sink(Reading::Level {
                time: w as f64 * LEVEL_SECS,
                secs: LEVEL_SECS,
                rms: 0.0,
            });
        }
        self.window = to;
    }

    fn flush(&mut self, sink: &mut dyn FnMut(Reading)) {
        if self.count == 0 {
            return;
        }
        let time = self.window as f64 * LEVEL_SECS;
        sink(Reading::Level {
            time,
            secs: (self.covered - time).clamp(0.0, LEVEL_SECS),
            rms: (self.sum / self.count as f64).sqrt(),
        });
        (self.sum, self.count) = (0.0, 0);
    }
}
