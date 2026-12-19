use ff::util::format::Sample as SampleFormat;
use ff::util::format::sample::Type as SampleType;
use ffmpeg_next as ff;

use crate::adec::{AudioChunk, AudioFormat};
use crate::error::MediaError;
use crate::time::{Rational, Timestamp};

/// Speeds are held as integers in millionths so source positions stay exact.
const SCALE: i64 = 1_000_000;
const MIN_SPEED: f64 = 0.25;
const MAX_SPEED: f64 = 4.0;

fn quantize(speed: f64) -> Result<i64, MediaError> {
    if !(MIN_SPEED..=MAX_SPEED).contains(&speed) {
        return Err(MediaError::BadSpeed);
    }
    Ok((speed * SCALE as f64).round() as i64)
}

fn layout_for(channels: u16) -> ff::ChannelLayout {
    ff::ChannelLayout::default(channels as i32)
}

fn tenth_micro(v: i64) -> String {
    format!("{}.{:07}", v / 10_000_000, v % 10_000_000)
}

/// One atempo stage covers 0.5 to 2.0 at full quality, so the range is split
/// into at most two stages. Values are in 1e-7 units.
fn stages(num: i64) -> Vec<String> {
    let n = num * 10;
    if num < SCALE / 2 {
        vec![tenth_micro(5_000_000), tenth_micro(n * 2)]
    } else if num > 2 * SCALE {
        vec![tenth_micro(20_000_000), tenth_micro(n / 2)]
    } else {
        vec![tenth_micro(n)]
    }
}

struct Active {
    graph: ff::filter::Graph,
    in_frames: i64,
}

impl Active {
    fn build(format: AudioFormat, num: i64) -> Result<Active, MediaError> {
        let bad = |_| MediaError::Decode;
        let mut graph = ff::filter::Graph::new();
        let layout = layout_for(format.channels);
        let args = format!(
            "time_base=1/{r}:sample_rate={r}:sample_fmt=flt:channel_layout=0x{:x}",
            layout.bits(),
            r = format.sample_rate
        );
        let abuffer = ff::filter::find("abuffer").ok_or(MediaError::Decode)?;
        let sink = ff::filter::find("abuffersink").ok_or(MediaError::Decode)?;
        let atempo = ff::filter::find("atempo").ok_or(MediaError::Decode)?;
        graph.add(&abuffer, "in", &args).map_err(bad)?;
        let mut names = vec!["in".to_string()];
        for (i, value) in stages(num).iter().enumerate() {
            let name = format!("t{i}");
            graph
                .add(&atempo, &name, &format!("tempo={value}"))
                .map_err(bad)?;
            names.push(name);
        }
        graph.add(&sink, "out", "").map_err(bad)?;
        names.push("out".to_string());
        for pair in names.windows(2) {
            let mut a = graph.get(&pair[0]).ok_or(MediaError::Decode)?;
            let mut b = graph.get(&pair[1]).ok_or(MediaError::Decode)?;
            a.link(0, &mut b, 0);
        }
        graph.validate().map_err(bad)?;
        Ok(Active {
            graph,
            in_frames: 0,
        })
    }

    fn feed(&mut self, chunk: &AudioChunk) -> Result<(), MediaError> {
        let channels = chunk.format.channels as usize;
        let frames = chunk.samples.len() / channels;
        let mut frame = ff::frame::Audio::new(
            SampleFormat::F32(SampleType::Packed),
            frames,
            layout_for(chunk.format.channels),
        );
        frame.set_rate(chunk.format.sample_rate);
        frame.set_pts(Some(self.in_frames));
        let dst = &mut frame.data_mut(0)[..frames * channels * 4];
        for (d, s) in dst.as_chunks_mut::<4>().0.iter_mut().zip(&chunk.samples) {
            d.copy_from_slice(&s.to_ne_bytes());
        }
        self.in_frames += frames as i64;
        self.graph
            .get("in")
            .ok_or(MediaError::Decode)?
            .source()
            .add(&frame)
            .map_err(|_| MediaError::Decode)
    }

    fn end_input(&mut self) -> Result<(), MediaError> {
        self.graph
            .get("in")
            .ok_or(MediaError::Decode)?
            .source()
            .flush()
            .map_err(|_| MediaError::Decode)
    }

    fn pull(&mut self, format: AudioFormat) -> Result<Vec<Vec<f32>>, MediaError> {
        let mut out = Vec::new();
        let mut sink = self.graph.get("out").ok_or(MediaError::Decode)?;
        loop {
            let mut frame = ff::frame::Audio::empty();
            match sink.sink().frame(&mut frame) {
                Ok(()) => {
                    let n = frame.samples() * format.channels as usize;
                    let bytes = &frame.data(0)[..n * 4];
                    out.push(
                        bytes
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .map(|b| f32::from_ne_bytes(*b))
                            .collect(),
                    );
                }
                Err(ff::Error::Eof) => break,
                Err(ff::Error::Other { errno }) if errno == ff::error::EAGAIN => break,
                Err(_) => return Err(MediaError::Decode),
            }
        }
        Ok(out)
    }
}

pub struct TempoFilter {
    format: AudioFormat,
    num: i64,
    active: Option<Active>,
    /// Source position of the next output sample, in source samples times
    /// `SCALE`. `None` until the first input chunk after a flush.
    position: Option<i128>,
    pending: Vec<AudioChunk>,
}

impl TempoFilter {
    pub fn new(format: AudioFormat, speed: f64) -> Result<TempoFilter, MediaError> {
        let num = quantize(speed)?;
        if format.channels == 0 || format.sample_rate == 0 || format.sample_rate > i32::MAX as u32 {
            return Err(MediaError::Decode);
        }
        let mut f = TempoFilter {
            format,
            num,
            active: None,
            position: None,
            pending: Vec::new(),
        };
        f.rebuild()?;
        Ok(f)
    }

    pub fn process(&mut self, chunk: AudioChunk) -> Result<Vec<AudioChunk>, MediaError> {
        if chunk.format != self.format {
            self.change_format(chunk.format)?;
        }
        let mut out = std::mem::take(&mut self.pending);
        if chunk.samples.is_empty() {
            return Ok(out);
        }
        if self.num == SCALE {
            out.push(chunk);
            return Ok(out);
        }
        if self.position.is_none() {
            let tb = Rational::new(1, self.format.sample_rate as i32);
            self.position = Some(chunk.pts.rescale(tb).pts as i128 * SCALE as i128);
        }
        let active = self.active.as_mut().ok_or(MediaError::Decode)?;
        active.feed(&chunk)?;
        let pulled = active.pull(self.format)?;
        self.emit(pulled, &mut out);
        Ok(out)
    }

    /// Output already buffered under the old speed is kept, and the new speed
    /// continues from the exact source position reached.
    pub fn set_speed(&mut self, speed: f64) -> Result<(), MediaError> {
        let num = quantize(speed)?;
        if num == self.num {
            return Ok(());
        }
        self.finish_active()?;
        if num == SCALE || self.num == SCALE {
            self.position = None;
        }
        self.num = num;
        self.rebuild()
    }

    pub fn flush(&mut self) -> Result<(), MediaError> {
        self.pending.clear();
        self.position = None;
        self.rebuild()
    }

    pub fn drain(&mut self) -> Result<Vec<AudioChunk>, MediaError> {
        self.finish_active()?;
        self.position = None;
        self.rebuild()?;
        Ok(std::mem::take(&mut self.pending))
    }

    fn rebuild(&mut self) -> Result<(), MediaError> {
        self.active = if self.num == SCALE {
            None
        } else {
            Some(Active::build(self.format, self.num)?)
        };
        Ok(())
    }

    fn finish_active(&mut self) -> Result<(), MediaError> {
        let Some(mut active) = self.active.take() else {
            return Ok(());
        };
        active.end_input()?;
        let pulled = active.pull(self.format)?;
        let mut out = std::mem::take(&mut self.pending);
        self.emit(pulled, &mut out);
        self.pending = out;
        Ok(())
    }

    fn change_format(&mut self, format: AudioFormat) -> Result<(), MediaError> {
        if format.channels == 0 || format.sample_rate == 0 || format.sample_rate > i32::MAX as u32 {
            return Err(MediaError::Decode);
        }
        self.finish_active()?;
        self.format = format;
        self.position = None;
        self.rebuild()
    }

    fn emit(&mut self, pulled: Vec<Vec<f32>>, out: &mut Vec<AudioChunk>) {
        let tb = Rational::new(1, self.format.sample_rate as i32);
        let channels = self.format.channels as usize;
        for samples in pulled {
            let Some(pos) = self.position else {
                continue;
            };
            let frames = (samples.len() / channels) as i128;
            let scale = SCALE as i128;
            let pts = (pos + scale / 2).div_euclid(scale) as i64;
            self.position = Some(pos + frames * self.num as i128);
            out.push(AudioChunk {
                pts: Timestamp::new(pts, tb),
                format: self.format,
                samples,
            });
        }
    }
}
