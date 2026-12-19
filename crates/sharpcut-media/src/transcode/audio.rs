//! Audio resampling and encoder.

use super::run::MAX_JUMP_S;
use ff::ffi;
use ffmpeg_next as ff;

use super::video::encoder_error;
use super::{AudioCodec, TranscodeError};
use crate::CodecParameters;
use crate::error::MediaError;
use crate::export::{CancelCheck, Container};
use crate::keyframes::MAX_CONSECUTIVE_ERRORS;
use crate::time::{Rational, Timestamp};

struct Fifo(*mut ffi::AVAudioFifo);

impl Drop for Fifo {
    fn drop(&mut self) {
        // SAFETY: allocated by av_audio_fifo_alloc and freed once.
        unsafe { ffi::av_audio_fifo_free(self.0) };
    }
}

/// What the resampler was built for.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Input {
    rate: u32,
    format: ff::format::Sample,
    channels: u16,
    mask: u64,
}

fn decoder(params: CodecParameters, tb: Rational) -> Result<ff::decoder::Audio, MediaError> {
    let mut ctx =
        ff::codec::context::Context::from_parameters(params).map_err(|_| MediaError::Decode)?;
    // SAFETY: the context is valid and not open.
    unsafe {
        (*ctx.as_mut_ptr()).pkt_timebase = ffi::AVRational {
            num: tb.num,
            den: tb.den,
        };
    }
    ctx.decoder().audio().map_err(|_| MediaError::Decode)
}

/// One audio stream: decode, resample, encode.
pub(super) struct AudioChain<'c> {
    cancel: CancelCheck<'c>,
    /// Set for an input whose clock may jump, with its index.
    jumps: Option<usize>,
    heard: bool,
    name: &'static str,
    decoder: ff::decoder::Audio,
    encoder: ff::codec::encoder::Audio,
    graph: Option<(Input, ff::filter::Graph)>,
    fifo: Fifo,
    format: ff::format::Sample,
    layout: ff::ChannelLayout,
    rate: u32,
    chunk: usize,
    /// Output samples before the current input.
    base: i64,
    /// Source time base, and the output's zero in it.
    tb: Rational,
    zero: i64,
    /// Output samples after which nothing is kept.
    end: Option<i64>,
    /// Position of the next sample to enter the FIFO.
    position: Option<i64>,
    /// Position of the FIFO's first sample.
    head: i64,
    /// Where the next decoded frame starts if it does not say, in `tb`.
    next_in: i64,
    errors: u32,
    packets: Vec<ff::Packet>,
}

impl<'c> AudioChain<'c> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        params: CodecParameters,
        tb: Rational,
        codec: AudioCodec,
        kbps: u32,
        channels: Option<u16>,
        sample_rate: Option<u32>,
        container: Container,
        cancel: CancelCheck<'c>,
    ) -> Result<AudioChain<'c>, TranscodeError> {
        // SAFETY: the parameters are valid.
        let (source_rate, source_channels, deep) = unsafe {
            let p = &*params.as_ptr();
            let wide = [
                ffi::AVSampleFormat::AV_SAMPLE_FMT_S32,
                ffi::AVSampleFormat::AV_SAMPLE_FMT_S32P,
                ffi::AVSampleFormat::AV_SAMPLE_FMT_DBL,
                ffi::AVSampleFormat::AV_SAMPLE_FMT_DBLP,
                ffi::AVSampleFormat::AV_SAMPLE_FMT_S64,
                ffi::AVSampleFormat::AV_SAMPLE_FMT_S64P,
            ];
            // Lossy decoders give float too, but state no depth above 16.
            let deep = p.bits_per_raw_sample > 16
                || p.bits_per_coded_sample > 16
                || wide.iter().any(|f| *f as i32 == p.format);
            (p.sample_rate.max(0) as u32, p.ch_layout.nb_channels, deep)
        };
        let (name, most) = match codec {
            AudioCodec::Aac => ("aac", 8),
            AudioCodec::Opus => ("libopus", 8),
            AudioCodec::Mp3 => ("libmp3lame", 2),
            AudioCodec::Ac3 => ("ac3", 6),
            AudioCodec::Flac => ("flac", 8),
            AudioCodec::Eac3 => ("eac3", 6),
            AudioCodec::Mp2 => ("mp2", 2),
            AudioCodec::Alac => ("alac", 8),
            // FFmpeg's own, when it was built without libvorbis, is stereo only.
            AudioCodec::Vorbis if ff::encoder::find_by_name("libvorbis").is_some() => {
                ("libvorbis", 8)
            }
            AudioCodec::Vorbis => ("vorbis", 2),
            AudioCodec::Pcm if deep => ("pcm_s24le", 8),
            AudioCodec::Pcm => ("pcm_s16le", 8),
        };
        let mut channels = channels.map_or(source_channels, i32::from);
        if name == "vorbis" && channels == 1 {
            channels = 2;
        }
        let wanted = sample_rate.unwrap_or(source_rate);
        if wanted == 0 || channels <= 0 {
            return Err(MediaError::Unsupported.into());
        }
        // No silent downmix: an encoder that cannot hold the layout refuses.
        if channels > most {
            return Err(encoder_error(name));
        }
        let found = ff::encoder::find_by_name(name).ok_or_else(|| encoder_error(name))?;
        let audio = found.audio().map_err(|_| encoder_error(name))?;
        let rates: Vec<i32> = audio.rates().map(Iterator::collect).unwrap_or_default();
        // MP2 has its lower rates only at low bitrates.
        let low = codec == AudioCodec::Mp2 && wanted < 32_000;
        let rate = if !low && (rates.is_empty() || rates.contains(&(wanted as i32))) {
            wanted
        } else {
            48_000
        };
        let lossless = matches!(codec, AudioCodec::Flac | AudioCodec::Alac | AudioCodec::Pcm);
        let deep = deep && lossless;
        // The first format FLAC and ALAC offer is 16 bit.
        let format = if deep {
            use ff::format::sample::Type;
            ff::format::Sample::I32(match codec {
                AudioCodec::Alac => Type::Planar,
                _ => Type::Packed,
            })
        } else {
            audio
                .formats()
                .and_then(|mut f| f.next())
                .ok_or_else(|| encoder_error(name))?
        };
        let layout = ff::ChannelLayout::default(channels);

        let mut encoder = ff::codec::context::Context::new_with_codec(found)
            .encoder()
            .audio()
            .map_err(|_| encoder_error(name))?;
        encoder.set_rate(rate as i32);
        encoder.set_format(format);
        encoder.set_channel_layout(layout);
        encoder.set_time_base((1, rate as i32));
        if deep {
            // SAFETY: the context is valid and not open.
            unsafe { (*encoder.as_mut_ptr()).bits_per_raw_sample = 24 };
        }
        if name == "vorbis" {
            // SAFETY: the context is valid and not open.
            unsafe {
                (*encoder.as_mut_ptr()).strict_std_compliance = ffi::FF_COMPLIANCE_EXPERIMENTAL;
            }
        }
        if !lossless {
            encoder.set_bit_rate(kbps as usize * 1000);
        }
        // Elsewhere the headers travel in the stream.
        if super::global_header(container) {
            encoder.set_flags(ff::codec::flag::Flags::GLOBAL_HEADER);
        }
        let encoder = encoder.open_as(found).map_err(|_| encoder_error(name))?;

        let decoder = decoder(params, tb)?;
        // SAFETY: a plain allocation; checked for null.
        let fifo = unsafe { ffi::av_audio_fifo_alloc(format.into(), channels, 4096) };
        if fifo.is_null() {
            return Err(MediaError::Mux.into());
        }
        // SAFETY: the encoder is open.
        let chunk = unsafe { (*encoder.as_ptr()).frame_size }.max(0) as usize;
        Ok(AudioChain {
            cancel,
            jumps: None,
            heard: false,
            name,
            decoder,
            encoder,
            graph: None,
            fifo: Fifo(fifo),
            format,
            layout,
            rate,
            chunk: if chunk == 0 { 4096 } else { chunk },
            base: 0,
            tb,
            zero: 0,
            end: None,
            position: None,
            head: 0,
            next_in: 0,
            errors: 0,
            packets: Vec::new(),
        })
    }

    pub fn parameters(&self) -> Result<CodecParameters, MediaError> {
        let mut params = CodecParameters::new();
        // SAFETY: both are valid.
        let r = unsafe {
            ffi::avcodec_parameters_from_context(params.as_mut_ptr(), self.encoder.as_ptr())
        };
        if r < 0 {
            Err(MediaError::Mux)
        } else {
            Ok(params)
        }
    }

    pub fn time_base(&self) -> Rational {
        Rational::new(1, self.rate as i32)
    }

    /// Sets the output's zero (in the source time base) and length.
    pub fn set_window(&mut self, zero: i64, end: Option<i64>) {
        self.zero = zero;
        self.next_in = zero;
        self.end = end.map(|e| Timestamp::new(e, self.tb).rescale(self.time_base()).pts);
    }

    /// Starts the next input at output sample `base`. `source` is its decoder
    /// parameters, time base and zero; None leaves the input silent.
    pub fn start_part(
        &mut self,
        base: i64,
        source: Option<(CodecParameters, Rational, i64)>,
    ) -> Result<(), MediaError> {
        self.base = base;
        self.end = None;
        self.heard = false;
        self.position.get_or_insert(0);
        if let Some((params, tb, zero)) = source {
            self.decoder = decoder(params, tb)?;
            self.tb = tb;
            self.zero = zero;
            self.next_in = zero;
        }
        Ok(())
    }

    /// `Some` refuses a jump of the input's clock, naming the input.
    pub fn refuse_jumps(&mut self, input: Option<usize>) {
        self.jumps = input;
    }

    /// Where the input's video ends; later audio is cut.
    pub fn set_end(&mut self, end: i64) {
        self.end = Some(end);
    }

    /// Silence up to output sample `until`.
    pub fn silence_to(
        &mut self,
        until: i64,
        out: &mut Vec<ff::Packet>,
    ) -> Result<(), TranscodeError> {
        self.pad(until)?;
        out.append(&mut self.packets);
        Ok(())
    }

    /// Drains the input's decoder and pads it to its end.
    pub fn end_part(
        &mut self,
        decoded: bool,
        end: i64,
        out: &mut Vec<ff::Packet>,
    ) -> Result<(), TranscodeError> {
        if decoded {
            self.drain()?;
        }
        self.silence_to(end, out)
    }

    /// Flushes the encoder.
    pub fn finish(&mut self, out: &mut Vec<ff::Packet>) -> Result<(), TranscodeError> {
        self.encode(true)?;
        self.encoder
            .send_eof()
            .map_err(|_| encoder_error(self.name))?;
        self.receive()?;
        out.append(&mut self.packets);
        Ok(())
    }

    fn pad(&mut self, until: i64) -> Result<(), TranscodeError> {
        let mut position = *self.position.get_or_insert(0);
        while position < until {
            if (self.cancel)() {
                return Err(MediaError::Cancelled.into());
            }
            let n = (until - position).min(i64::from(self.rate));
            self.silence(n as usize)?;
            // A long gap must not pile up in memory.
            self.encode(false)?;
            position += n;
        }
        self.position = Some(position);
        Ok(())
    }

    fn drain(&mut self) -> Result<(), TranscodeError> {
        match self.decoder.send_eof() {
            Ok(()) => {}
            Err(ff::Error::InvalidData) => self.bad()?,
            Err(_) => return Err(MediaError::Decode.into()),
        }
        self.decode()?;
        self.flush_graph()
    }

    fn decode(&mut self) -> Result<(), TranscodeError> {
        loop {
            let mut frame = ff::frame::Audio::empty();
            match self.decoder.receive_frame(&mut frame) {
                Ok(()) => {
                    self.errors = 0;
                    self.resample(frame)?;
                    self.encode(false)?;
                }
                Err(ff::Error::Eof) => return Ok(()),
                Err(ff::Error::Other { errno }) if errno == ff::util::error::EAGAIN => {
                    return Ok(());
                }
                Err(ff::Error::InvalidData) => self.bad()?,
                Err(_) => return Err(MediaError::Decode.into()),
            }
        }
    }

    /// `None` ends the stream.
    pub fn push(
        &mut self,
        packet: Option<&ff::Packet>,
        out: &mut Vec<ff::Packet>,
    ) -> Result<(), TranscodeError> {
        let Some(packet) = packet else {
            self.drain()?;
            return self.finish(out);
        };
        match self.decoder.send_packet(packet) {
            Ok(()) => {}
            Err(ff::Error::InvalidData) => self.bad()?,
            Err(_) => return Err(MediaError::Decode.into()),
        }
        self.decode()?;
        out.append(&mut self.packets);
        Ok(())
    }

    fn bad(&mut self) -> Result<(), MediaError> {
        self.errors += 1;
        if self.errors >= MAX_CONSECUTIVE_ERRORS {
            Err(MediaError::Decode)
        } else {
            Ok(())
        }
    }

    fn resample(&mut self, mut frame: ff::frame::Audio) -> Result<(), TranscodeError> {
        // SAFETY: the frame is valid.
        let (mask, channels) = unsafe {
            let layout = &(*frame.as_ptr()).ch_layout;
            let mask = if layout.order == ffi::AVChannelOrder::AV_CHANNEL_ORDER_NATIVE {
                layout.u.mask
            } else {
                0
            };
            (mask, layout.nb_channels.max(0) as u16)
        };
        let input = Input {
            rate: frame.rate(),
            format: frame.format(),
            channels,
            mask,
        };
        let at = frame.timestamp().unwrap_or(self.next_in);
        if let Some(input) = self.jumps
            && self.heard
            && Timestamp::new(at - self.next_in, self.tb).to_seconds() > MAX_JUMP_S
        {
            return Err(MediaError::ClockRestart { input }.into());
        }
        self.heard = true;
        let length = Timestamp::new(frame.samples() as i64, Rational::new(1, input.rate as i32))
            .rescale(self.tb)
            .pts;
        self.next_in = at + length;
        if self.graph.as_ref().is_none_or(|(i, _)| *i != input) {
            self.flush_graph()?;
            self.graph = Some((input, self.build(input)?));
        }
        let pts = Timestamp::new(at - self.zero, self.tb)
            .rescale(Rational::new(1, input.rate as i32))
            .pts;
        frame.set_pts(Some(pts));
        if mask == 0 {
            // SAFETY: the frame is ours; the graph was built for the default layout.
            unsafe {
                ffi::av_channel_layout_default(
                    &mut (*frame.as_mut_ptr()).ch_layout,
                    channels.into(),
                )
            };
        }
        let (_, graph) = self.graph.as_mut().expect("just built");
        graph
            .get("in")
            .ok_or(MediaError::Decode)?
            .source()
            .add(&frame)
            .map_err(|_| MediaError::Decode)?;
        self.pull()
    }

    fn build(&self, input: Input) -> Result<ff::filter::Graph, MediaError> {
        let failed = |_| MediaError::Unsupported;
        let mask = if input.mask != 0 {
            input.mask
        } else {
            ff::ChannelLayout::default(input.channels.into()).bits()
        };
        let args = format!(
            "time_base=1/{r}:sample_rate={r}:sample_fmt={}:channel_layout=0x{mask:x}",
            input.format.name(),
            r = input.rate,
        );
        let chain = format!(
            "aresample={r},aformat=sample_fmts={}:sample_rates={r}:channel_layouts=0x{:x}",
            self.format.name(),
            self.layout.bits(),
            r = self.rate,
        );
        let source = ff::filter::find("abuffer").ok_or(MediaError::Unsupported)?;
        let sink = ff::filter::find("abuffersink").ok_or(MediaError::Unsupported)?;
        let mut graph = ff::filter::Graph::new();
        graph.add(&source, "in", &args).map_err(failed)?;
        graph.add(&sink, "out", "").map_err(failed)?;
        graph
            .output("in", 0)
            .and_then(|p| p.input("out", 0))
            .and_then(|p| p.parse(&chain))
            .map_err(failed)?;
        graph.validate().map_err(failed)?;
        Ok(graph)
    }

    fn flush_graph(&mut self) -> Result<(), TranscodeError> {
        let Some((_, graph)) = self.graph.as_mut() else {
            return Ok(());
        };
        graph
            .get("in")
            .ok_or(MediaError::Decode)?
            .source()
            .flush()
            .map_err(|_| MediaError::Decode)?;
        self.pull()?;
        self.graph = None;
        Ok(())
    }

    fn pull(&mut self) -> Result<(), TranscodeError> {
        loop {
            let (_, graph) = self.graph.as_mut().expect("a graph");
            let mut frame = ff::frame::Audio::empty();
            let got = graph
                .get("out")
                .ok_or(MediaError::Decode)?
                .sink()
                .frame(&mut frame);
            match got {
                Ok(()) => self.place(&frame)?,
                Err(ff::Error::Eof) => return Ok(()),
                Err(ff::Error::Other { errno }) if errno == ff::util::error::EAGAIN => {
                    return Ok(());
                }
                Err(_) => return Err(MediaError::Decode.into()),
            }
        }
    }

    /// Puts a resampled frame on the timeline: gaps become silence, overlaps
    /// and whatever lies outside the window are cut.
    fn place(&mut self, frame: &ff::frame::Audio) -> Result<(), TranscodeError> {
        let rate = i64::from(self.rate);
        let samples = frame.samples() as i64;
        let at = frame.pts().unwrap_or(0) + self.base;
        let mut position = *self.position.get_or_insert_with(|| {
            self.head = at.max(0);
            self.head
        });
        // Rounded container timestamps jitter by a millisecond or so.
        let slack = rate / 50;
        let mut skip = 0;
        if at - position > slack {
            let mut gap = at - position;
            if let Some(end) = self.end {
                gap = gap.min((end - position).max(0));
            }
            while gap > 0 {
                if (self.cancel)() {
                    return Err(MediaError::Cancelled.into());
                }
                let n = gap.min(rate);
                self.silence(n as usize)?;
                // A long gap must not pile up in memory.
                self.encode(false)?;
                position += n;
                gap -= n;
            }
        } else if position - at > slack || (at < self.base && position == self.base) {
            if position - at > rate && at >= self.base {
                return Err(MediaError::ClockRestart { input: 0 }.into());
            }
            skip = (position - at).clamp(0, samples);
        }
        let mut take = samples - skip;
        if let Some(end) = self.end {
            take = take.min((end - position).max(0));
        }
        if take > 0 {
            // SAFETY: the frame holds `samples` samples in the FIFO's format, and
            // `skip + take` does not pass its end.
            unsafe {
                let f = &*frame.as_ptr();
                let planar = self.format.is_planar();
                let channels = self.layout.channels() as usize;
                let step = self.format.bytes() * if planar { 1 } else { channels };
                let mut planes: Vec<*mut std::ffi::c_void> = (0..if planar { channels } else { 1 })
                    .map(|i| (*f.extended_data.add(i)).add(skip as usize * step).cast())
                    .collect();
                self.write(planes.as_mut_ptr(), take as usize)?;
            }
            position += take;
        }
        self.position = Some(position);
        Ok(())
    }

    /// # Safety
    /// `planes` must hold `samples` samples in the FIFO's format.
    unsafe fn write(
        &mut self,
        planes: *mut *mut std::ffi::c_void,
        samples: usize,
    ) -> Result<(), MediaError> {
        // SAFETY: per the contract above.
        let n = unsafe { ffi::av_audio_fifo_write(self.fifo.0, planes.cast(), samples as i32) };
        if n == samples as i32 {
            Ok(())
        } else {
            Err(MediaError::Mux)
        }
    }

    fn silence(&mut self, samples: usize) -> Result<(), MediaError> {
        let mut frame = ff::frame::Audio::new(self.format, samples, self.layout);
        // SAFETY: the frame was just allocated with this layout and size.
        unsafe {
            let f = &mut *frame.as_mut_ptr();
            ffi::av_samples_set_silence(
                f.extended_data,
                0,
                samples as i32,
                f.ch_layout.nb_channels,
                self.format.into(),
            );
            self.write(f.extended_data.cast(), samples)
        }
    }

    fn encode(&mut self, all: bool) -> Result<(), TranscodeError> {
        loop {
            // SAFETY: the FIFO is valid.
            let size = unsafe { ffi::av_audio_fifo_size(self.fifo.0) }.max(0) as usize;
            if size == 0 || (size < self.chunk && !all) {
                return Ok(());
            }
            let n = size.min(self.chunk);
            let mut frame = ff::frame::Audio::new(self.format, n, self.layout);
            frame.set_rate(self.rate);
            // SAFETY: the frame holds `n` samples in the FIFO's format.
            let read = unsafe {
                let f = &mut *frame.as_mut_ptr();
                ffi::av_audio_fifo_read(self.fifo.0, f.extended_data.cast(), n as i32)
            };
            if read != n as i32 {
                return Err(MediaError::Mux.into());
            }
            frame.set_pts(Some(self.head));
            self.head += n as i64;
            self.encoder
                .send_frame(&frame)
                .map_err(|_| encoder_error(self.name))?;
            self.receive()?;
        }
    }

    fn receive(&mut self) -> Result<(), TranscodeError> {
        loop {
            let mut packet = ff::Packet::empty();
            match self.encoder.receive_packet(&mut packet) {
                Ok(()) => self.packets.push(packet),
                Err(ff::Error::Eof) => return Ok(()),
                Err(ff::Error::Other { errno }) if errno == ff::util::error::EAGAIN => {
                    return Ok(());
                }
                Err(_) => return Err(encoder_error(self.name)),
            }
        }
    }
}
