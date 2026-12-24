use std::collections::VecDeque;

use ff::software::resampling;
use ff::util::format::Sample as SampleFormat;
use ff::util::format::sample::Type as SampleType;
use ffmpeg_next as ff;

use crate::demux::Packet;
use crate::error::MediaError;
use crate::keyframes::MAX_CONSECUTIVE_ERRORS;
use crate::time::{Rational, Timestamp};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioFormat {
    pub sample_rate: u32,
    pub channels: u16,
}

pub struct AudioChunk {
    pub pts: Timestamp,
    pub format: AudioFormat,
    pub samples: Vec<f32>,
}

type SourceKey = (SampleFormat, ff::ChannelLayout, u32);

pub struct AudioDecoder {
    decoder: ff::decoder::Audio,
    time_base: Rational,
    output: AudioFormat,
    resampler: Option<(SourceKey, resampling::Context)>,
    /// Stream-time-base pts of the first output sample since the last flush or
    /// format change, and the output frames emitted since then.
    base: Option<i64>,
    emitted: u64,
    pending: VecDeque<AudioChunk>,
    draining: bool,
    tail_flushed: bool,
    /// Consecutive `InvalidData` results.
    errors: u32,
    unplayable_channels: Option<u16>,
}

fn layout_for(channels: u16) -> ff::ChannelLayout {
    ff::ChannelLayout::default(channels as i32)
}

impl AudioDecoder {
    pub fn new(
        params: ff::codec::Parameters,
        time_base: Rational,
        output: AudioFormat,
    ) -> Result<AudioDecoder, MediaError> {
        if output.channels == 0
            || output.sample_rate == 0
            || time_base.num == 0
            || time_base.den == 0
        {
            return Err(MediaError::Decode);
        }
        let mut ctx =
            ff::codec::context::Context::from_parameters(params).map_err(|_| MediaError::Decode)?;
        // Without it the decoder drops the encoder delay but leaves the time where it was.
        // SAFETY: the context is valid and not open.
        unsafe {
            (*ctx.as_mut_ptr()).pkt_timebase = ff::ffi::AVRational {
                num: time_base.num,
                den: time_base.den,
            };
        }
        let decoder = ctx.decoder().audio().map_err(|_| MediaError::Decode)?;
        Ok(AudioDecoder {
            decoder,
            time_base,
            output,
            resampler: None,
            base: None,
            emitted: 0,
            pending: VecDeque::new(),
            draining: false,
            tail_flushed: false,
            errors: 0,
            unplayable_channels: None,
        })
    }

    pub fn send(&mut self, packet: Packet) -> Result<(), MediaError> {
        self.draining = false;
        self.tail_flushed = false;
        let inner = packet.into_ffmpeg();
        match self.decoder.send_packet(&inner) {
            Ok(()) => {
                self.errors = 0;
                Ok(())
            }
            Err(ff::Error::InvalidData) => self.invalid(),
            Err(_) => Err(MediaError::Decode),
        }
    }

    pub fn receive(&mut self) -> Result<Option<AudioChunk>, MediaError> {
        if let Some(c) = self.pending.pop_front() {
            return Ok(Some(c));
        }
        loop {
            let mut frame = ff::frame::Audio::empty();
            match self.decoder.receive_frame(&mut frame) {
                Ok(()) => {
                    self.errors = 0;
                    if let Some(c) = self.convert(&mut frame)? {
                        return Ok(Some(c));
                    }
                }
                Err(ff::Error::Eof) => return self.finish_tail(),
                Err(ff::Error::Other { errno }) if errno == ff::error::EAGAIN => return Ok(None),
                Err(ff::Error::InvalidData) => self.invalid()?,
                Err(_) => return Err(MediaError::Decode),
            }
        }
    }

    fn invalid(&mut self) -> Result<(), MediaError> {
        self.errors += 1;
        if self.errors < MAX_CONSECUTIVE_ERRORS {
            Ok(())
        } else {
            Err(MediaError::Decode)
        }
    }

    /// Set once a frame could not be converted because of how many channels it has.
    pub fn unplayable_channels(&self) -> Option<u16> {
        self.unplayable_channels
    }

    pub fn flush(&mut self) {
        self.errors = 0;
        self.decoder.flush();
        self.resampler = None;
        self.base = None;
        self.emitted = 0;
        self.pending.clear();
        self.draining = false;
        self.tail_flushed = false;
    }

    /// Signals end of input. Keep calling `receive` until it returns `None`.
    pub fn drain(&mut self) {
        if !self.draining {
            self.draining = true;
            let _ = self.decoder.send_eof();
        }
    }

    /// Output continues from the exact position reached under the old format.
    pub fn set_output(&mut self, output: AudioFormat) -> Result<(), MediaError> {
        if output.channels == 0 || output.sample_rate == 0 {
            return Err(MediaError::Decode);
        }
        if output == self.output {
            return Ok(());
        }
        if let Some(pos) = self.position() {
            self.base = Some(pos);
        }
        self.emitted = 0;
        self.resampler = None;
        self.output = output;
        Ok(())
    }

    fn position(&self) -> Option<i64> {
        let base = self.base?;
        let rate = Rational::new(1, self.output.sample_rate as i32);
        Some(
            base + Timestamp::new(self.emitted as i64, rate)
                .rescale(self.time_base)
                .pts,
        )
    }

    fn finish_tail(&mut self) -> Result<Option<AudioChunk>, MediaError> {
        if !self.draining || self.tail_flushed {
            return Ok(None);
        }
        self.tail_flushed = true;
        Ok(self.flush_resampler())
    }

    fn convert(&mut self, frame: &mut ff::frame::Audio) -> Result<Option<AudioChunk>, MediaError> {
        let layout = if frame.channel_layout().channels() as u16 == frame.channels()
            && !frame.channel_layout().is_empty()
        {
            frame.channel_layout()
        } else {
            layout_for(frame.channels())
        };
        // swresample rejects a frame whose layout differs from the one it was set up with.
        frame.set_channel_layout(layout);
        let key: SourceKey = (frame.format(), layout, frame.rate());
        if self.base.is_none() {
            self.base = Some(frame.pts().unwrap_or(0));
            self.emitted = 0;
        }
        let mut held = None;
        if self.resampler.as_ref().map(|(k, _)| *k) != Some(key) {
            held = self.flush_resampler();
            let ctx = resampling::Context::get(
                key.0,
                key.1,
                key.2,
                SampleFormat::F32(SampleType::Packed),
                layout_for(self.output.channels),
                self.output.sample_rate,
            )
            .map_err(|_| {
                // A count without a usual layout cannot be mixed to another one.
                if layout.0.order == ff::ffi::AVChannelOrder::AV_CHANNEL_ORDER_UNSPEC {
                    self.unplayable_channels = Some(frame.channels());
                }
                MediaError::Decode
            })?;
            self.resampler = Some((key, ctx));
        }
        let (_, ctx) = self.resampler.as_mut().expect("resampler was just set");
        let capacity = frame.samples() as u64 * self.output.sample_rate as u64
            / frame.rate().max(1) as u64
            + 64
            + ctx.delay().map_or(0, |d| d.output.max(0) as u64);
        // A hostile sample rate must not ask for hundreds of megabytes: ten seconds at the output rate is far above any real frame.
        let capacity = capacity.min(self.output.sample_rate as u64 * 10);
        let mut out = ff::frame::Audio::new(
            SampleFormat::F32(SampleType::Packed),
            capacity as usize,
            layout_for(self.output.channels),
        );
        out.set_rate(self.output.sample_rate);
        ctx.run(frame, &mut out).map_err(|_| MediaError::Decode)?;
        let chunk = if out.samples() == 0 {
            None
        } else {
            self.chunk_from(&out)
        };
        let Some(held) = held else {
            return Ok(chunk);
        };
        self.pending.extend(chunk);
        Ok(Some(held))
    }

    fn flush_resampler(&mut self) -> Option<AudioChunk> {
        let (_, ctx) = self.resampler.as_mut()?;
        // swr writes into the frame it is given, so it needs room up front.
        let room = ctx.delay().map_or(0, |d| d.output.max(0) as usize) + 64;
        let mut out = ff::frame::Audio::new(
            SampleFormat::F32(SampleType::Packed),
            room,
            layout_for(self.output.channels),
        );
        out.set_rate(self.output.sample_rate);
        if ctx.flush(&mut out).is_err() || out.samples() == 0 {
            return None;
        }
        self.chunk_from(&out)
    }

    fn chunk_from(&mut self, out: &ff::frame::Audio) -> Option<AudioChunk> {
        let frames = out.samples();
        let channels = self.output.channels as usize;
        let bytes = &out.data(0)[..frames * channels * 4];
        let samples = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_ne_bytes(*b))
            .collect();
        let pts = Timestamp::new(self.position()?, self.time_base);
        self.emitted += frames as u64;
        Some(AudioChunk {
            pts,
            format: self.output,
            samples,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(rate: u32, samples: usize, pts: i64) -> ff::frame::Audio {
        let mut f = ff::frame::Audio::new(
            SampleFormat::F32(SampleType::Packed),
            samples,
            layout_for(1),
        );
        f.set_rate(rate);
        f.set_pts(Some(pts));
        f.data_mut(0).fill(0);
        f
    }

    #[test]
    fn a_rate_change_keeps_what_the_resampler_still_holds() {
        ff::init().unwrap();
        let mut params = ff::codec::Parameters::new();
        // SAFETY: the parameters were just allocated and are owned here.
        unsafe {
            let p = params.as_mut_ptr();
            (*p).codec_type = ff::ffi::AVMediaType::AVMEDIA_TYPE_AUDIO;
            (*p).codec_id = ff::ffi::AVCodecID::AV_CODEC_ID_PCM_S16LE;
            (*p).sample_rate = 44_100;
            ff::ffi::av_channel_layout_default(&mut (*p).ch_layout, 1);
        }
        let output = AudioFormat {
            sample_rate: 48_000,
            channels: 1,
        };
        let mut dec = AudioDecoder::new(params, Rational::new(1, 48_000), output).unwrap();
        let mut total = 0;
        for mut f in [frame(44_100, 4410, 0), frame(22_050, 2205, 4800)] {
            if let Some(c) = dec.convert(&mut f).unwrap() {
                total += c.samples.len();
            }
        }
        dec.draining = true;
        while let Some(c) = dec
            .pending
            .pop_front()
            .or_else(|| dec.finish_tail().unwrap())
        {
            total += c.samples.len();
        }
        assert!((total as i64 - 9600).abs() <= 2, "{total}");
    }
}
