//! Video filter graph and encoder.

use std::collections::HashMap;
use std::ffi::CString;
use std::path::PathBuf;

use ff::ffi;
use ff::ffi::AVColorPrimaries as Primaries;
use ff::ffi::AVColorSpace as Matrix;
use ff::ffi::AVColorTransferCharacteristic as Transfer;
use ff::format::Pixel;
use ff::packet::Mut;
use ffmpeg_next as ff;

use super::encoders::settings_for;
use super::filters::{Plan, interlaced_coding};
use super::{HdrMode, RateControl, Scaler, TranscodeError, VideoTarget, detect_encoders};
use crate::CodecParameters;
use crate::error::MediaError;
use crate::export::{CancelCheck, Container};
use crate::probe::has_alpha;
use crate::time::Rational;

const HDR_SIDE_DATA: [(ffi::AVFrameSideDataType, ffi::AVPacketSideDataType); 2] = [
    (
        ffi::AVFrameSideDataType::AV_FRAME_DATA_MASTERING_DISPLAY_METADATA,
        ffi::AVPacketSideDataType::AV_PKT_DATA_MASTERING_DISPLAY_METADATA,
    ),
    (
        ffi::AVFrameSideDataType::AV_FRAME_DATA_CONTENT_LIGHT_LEVEL,
        ffi::AVPacketSideDataType::AV_PKT_DATA_CONTENT_LIGHT_LEVEL,
    ),
];

#[derive(Clone)]
pub(super) enum Pass {
    Only,
    First(PathBuf),
    Second(PathBuf),
}

/// What the stream says about its pictures, apart from the frames.
pub(super) struct VideoSource {
    pub tb: Rational,
    pub frame_rate: Rational,
    pub matrix: Option<[i32; 9]>,
    /// Mastering display and content light, as in `HDR_SIDE_DATA`.
    pub hdr: [Option<Vec<u8>>; 2],
}

pub(super) fn is_hdr_transfer(t: Transfer) -> bool {
    matches!(
        t,
        Transfer::AVCOL_TRC_SMPTE2084 | Transfer::AVCOL_TRC_ARIB_STD_B67
    )
}

pub(super) fn is_hardware(encoder: &str) -> bool {
    ["_videotoolbox", "_mf", "_amf", "_nvenc", "_qsv", "_vaapi"]
        .iter()
        .any(|s| encoder.ends_with(s))
}

pub(super) fn encoder_error(name: &str) -> TranscodeError {
    TranscodeError::Encoder {
        name: name.to_string(),
        hardware: is_hardware(name),
    }
}

/// What decides the shape of the filter graph.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Shape {
    width: i32,
    height: i32,
    format: i32,
    sar: (i32, i32),
    color: (i32, i32, i32, i32),
}

struct Output {
    width: u32,
    height: u32,
    sar: (i32, i32),
    format: Pixel,
    /// Matrix and range of every picture.
    color: (Matrix, ffi::AVColorRange),
}

struct Graph {
    shape: Shape,
    graph: ff::filter::Graph,
    tb: Rational,
}

struct Encoder {
    ctx: ff::codec::encoder::video::Video,
    tb: Rational,
    #[cfg(target_os = "linux")]
    upload: Option<super::vaapi::Upload>,
    #[cfg(target_os = "linux")]
    coded_size: Option<(i32, i32)>,
    _stats_in: Option<CString>,
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: `stats_in` is ours; the context must not free or read it later.
        unsafe { (*self.ctx.as_mut_ptr()).stats_in = std::ptr::null_mut() };
    }
}

pub(super) struct VideoChain<'a> {
    target: &'a VideoTarget,
    container: Container,
    threads: usize,
    source: VideoSource,
    /// Set when parts differ: the HDR transfer every picture ends up in.
    hdr_out: Option<Transfer>,
    /// Some part of a join is HDR.
    any_hdr: bool,
    pass: Pass,
    cancel: CancelCheck<'a>,
    output: Option<Output>,
    graph: Option<Graph>,
    encoder: Option<Encoder>,
    /// Pictures per second out of the graph.
    rate: Rational,
    stats_out: Vec<u8>,
    /// Durations by pts, for encoders that leave their packets without one.
    durations: HashMap<i64, i64>,
    /// End of the latest input frame, in the source time base.
    input_end: i64,
    last_pts: Option<i64>,
    sent: u64,
    received: u64,
    end: i64,
}

/// More than these and the encoder does not open.
fn most_threads(encoder: &str) -> usize {
    match encoder {
        // Pictures encoded at once; its pool still has every thread.
        "libx265" => 16,
        _ => 64,
    }
}

impl<'a> VideoChain<'a> {
    pub fn new(
        target: &'a VideoTarget,
        container: Container,
        threads: usize,
        source: VideoSource,
        pass: Pass,
        cancel: CancelCheck<'a>,
    ) -> Result<VideoChain<'a>, TranscodeError> {
        let name = target.encoder.as_str();
        let two_pass = matches!(target.rate, RateControl::Bitrate { two_pass: true, .. });
        if ff::encoder::find_by_name(name).is_none()
            || (two_pass && !matches!(name, "libx264" | "libx265" | "libvpx-vp9"))
            || (target.filters.interlace.is_some() && !interlaced_coding(name))
        {
            return Err(encoder_error(name));
        }
        Ok(VideoChain {
            target,
            container,
            threads,
            source,
            hdr_out: None,
            any_hdr: false,
            pass,
            cancel,
            output: None,
            graph: None,
            encoder: None,
            rate: Rational::new(0, 1),
            stats_out: Vec::new(),
            durations: HashMap::new(),
            input_end: 0,
            last_pts: None,
            sent: 0,
            received: 0,
            end: 0,
        })
    }

    pub fn convert_to_hdr(&mut self, transfer: Transfer) {
        self.hdr_out = Some(transfer);
    }

    pub fn has_hdr_input(&mut self) {
        self.any_hdr = true;
    }

    /// Ends one input: the graph is drained, the encoder carries on.
    pub fn end_part(&mut self, out: &mut Vec<ff::Packet>) -> Result<(), TranscodeError> {
        self.flush_graph(out)
    }

    pub fn set_source(&mut self, source: VideoSource) {
        self.source = source;
    }

    /// Where the pictures encoded so far end, in `time_base`.
    pub fn end(&self) -> i64 {
        self.end
    }

    pub fn is_open(&self) -> bool {
        self.encoder.is_some()
    }

    pub fn time_base(&self) -> Rational {
        self.encoder.as_ref().map_or(self.source.tb, |e| e.tb)
    }

    pub fn frames(&self) -> u64 {
        self.received
    }

    pub fn duration_us(&self) -> i64 {
        crate::time::Timestamp::new(self.end, self.time_base())
            .rescale(Rational::new(1, 1_000_000))
            .pts
    }

    /// `frame.pts` is on the output timeline, in the source time base.
    pub fn push(
        &mut self,
        mut frame: ff::frame::Video,
        duration: i64,
        out: &mut Vec<ff::Packet>,
    ) -> Result<(), TranscodeError> {
        self.input_end = frame.pts().unwrap_or(0) + duration;
        // SAFETY: the frame is valid and ours.
        unsafe {
            let f = &mut *frame.as_mut_ptr();
            f.duration = duration;
            // Otherwise the encoder repeats the source's I, P and B choices.
            f.pict_type = ffi::AVPictureType::AV_PICTURE_TYPE_NONE;
            if is_hdr_transfer(f.color_trc) {
                if f.color_primaries == Primaries::AVCOL_PRI_UNSPECIFIED {
                    f.color_primaries = Primaries::AVCOL_PRI_BT2020;
                }
                if f.colorspace == Matrix::AVCOL_SPC_UNSPECIFIED {
                    f.colorspace = Matrix::AVCOL_SPC_BT2020_NCL;
                }
            }
        }
        let shape = shape(&frame);
        if self.graph.as_ref().is_none_or(|g| g.shape != shape) {
            self.flush_graph(out)?;
            self.graph = Some(self.build(&frame, shape)?);
        }
        let graph = self.graph.as_mut().expect("just built");
        graph
            .graph
            .get("in")
            .ok_or(MediaError::Decode)?
            .source()
            .add(&frame)
            .map_err(|_| MediaError::Decode)?;
        self.pull(out)
    }

    fn flush_graph(&mut self, out: &mut Vec<ff::Packet>) -> Result<(), TranscodeError> {
        let Some(graph) = self.graph.as_mut() else {
            return Ok(());
        };
        let mut source = graph.graph.get("in").ok_or(MediaError::Decode)?;
        // SAFETY: the source belongs to the configured graph. The end time lets
        // `fps` give the last frame its full length.
        let r = unsafe { ffi::av_buffersrc_close(source.as_mut_ptr(), self.input_end, 0) };
        if r < 0 {
            return Err(MediaError::Decode.into());
        }
        self.pull(out)?;
        self.graph = None;
        Ok(())
    }

    fn pull(&mut self, out: &mut Vec<ff::Packet>) -> Result<(), TranscodeError> {
        loop {
            if (self.cancel)() {
                return Err(MediaError::Cancelled.into());
            }
            let graph = self.graph.as_mut().expect("a graph");
            let tb = graph.tb;
            let mut frame = ff::frame::Video::empty();
            let got = graph
                .graph
                .get("out")
                .ok_or(MediaError::Decode)?
                .sink()
                .frame(&mut frame);
            match got {
                Ok(()) => self.encode(frame, tb, out)?,
                Err(ff::Error::Eof) => return Ok(()),
                Err(ff::Error::Other { errno }) if errno == ff::util::error::EAGAIN => {
                    return Ok(());
                }
                Err(_) => return Err(MediaError::Decode.into()),
            }
        }
    }

    fn encode(
        &mut self,
        mut frame: ff::frame::Video,
        tb: Rational,
        out: &mut Vec<ff::Packet>,
    ) -> Result<(), TranscodeError> {
        // SAFETY: the frame is valid and ours.
        unsafe {
            let f = frame.as_mut_ptr();
            ffi::av_frame_remove_side_data(
                f,
                ffi::AVFrameSideDataType::AV_FRAME_DATA_DISPLAYMATRIX,
            );
            if !is_hdr_transfer((*f).color_trc) {
                for (kind, _) in HDR_SIDE_DATA {
                    ffi::av_frame_remove_side_data(f, kind);
                }
            }
        }
        if self.encoder.is_none() {
            #[cfg(target_os = "linux")]
            let headers = self.vaapi_headers(&frame, tb)?;
            #[cfg_attr(not(target_os = "linux"), expect(unused_mut))]
            let mut encoder = self.open(&frame, tb)?;
            #[cfg(target_os = "linux")]
            if let Some(headers) = headers {
                if !headers.apply(&mut encoder.ctx) {
                    return Err(encoder_error(&self.target.encoder));
                }
                encoder.coded_size = headers.size;
            }
            self.encoder = Some(encoder);
        }
        let own = self.time_base();
        let rescale = |v| crate::time::Timestamp::new(v, tb).rescale(own).pts;
        // SAFETY: as above.
        let duration = rescale(unsafe { (*frame.as_ptr()).duration });
        let mut pts = rescale(frame.pts().ok_or(MediaError::Decode)?);
        if let Some(last) = self.last_pts
            && pts <= last
        {
            // At a rebuilt graph `fps` can repeat a slot; a source quirk must not lose a frame.
            if self.fps().is_some() {
                return Ok(());
            }
            pts = last + 1;
        }
        self.last_pts = Some(pts);
        self.end = self.end.max(pts + duration);
        self.durations.insert(pts, duration);
        frame.set_pts(Some(pts));
        let name = &self.target.encoder;
        let encoder = self.encoder.as_mut().expect("opened above");
        #[cfg(target_os = "linux")]
        if let Some(upload) = &encoder.upload {
            frame = upload.copy(&frame).map_err(|_| encoder_error(name))?;
        }
        encoder
            .ctx
            .send_frame(&frame)
            .map_err(|_| encoder_error(name))?;
        self.sent += 1;
        self.receive(out)
    }

    fn receive(&mut self, out: &mut Vec<ff::Packet>) -> Result<(), TranscodeError> {
        let name = &self.target.encoder;
        let encoder = self.encoder.as_mut().expect("an open encoder");
        loop {
            if (self.cancel)() {
                return Err(MediaError::Cancelled.into());
            }
            let mut packet = ff::Packet::empty();
            let got = encoder.ctx.receive_packet(&mut packet);
            // libvpx hands over its statistics once, when it has been drained.
            if matches!(got, Err(ff::Error::Eof)) && matches!(self.pass, Pass::First(_)) {
                // SAFETY: the context is open; stats_out is null or a C string.
                unsafe {
                    let stats = (*encoder.ctx.as_ptr()).stats_out;
                    if !stats.is_null() {
                        self.stats_out = std::ffi::CStr::from_ptr(stats).to_bytes().to_vec();
                    }
                }
            }
            match got {
                Ok(()) => {
                    self.received += 1;
                    if let Some(d) = packet.pts().and_then(|p| self.durations.remove(&p))
                        && packet.duration() <= 0
                    {
                        // SAFETY: the packet is valid and ours.
                        unsafe { (*packet.as_mut_ptr()).duration = d };
                    }
                    out.push(packet);
                }
                Err(ff::Error::Eof) => return Ok(()),
                Err(ff::Error::Other { errno }) if errno == ff::util::error::EAGAIN => {
                    return Ok(());
                }
                Err(_) => return Err(encoder_error(name)),
            }
        }
    }

    pub fn finish(&mut self, out: &mut Vec<ff::Packet>) -> Result<(), TranscodeError> {
        self.flush_graph(out)?;
        let name = &self.target.encoder;
        let Some(encoder) = self.encoder.as_mut() else {
            return Err(MediaError::NoVideo.into());
        };
        encoder.ctx.send_eof().map_err(|_| encoder_error(name))?;
        self.receive(out)?;
        // A first pass may output nothing: only its statistics are kept.
        if self.sent != self.received && !matches!(self.pass, Pass::First(_)) {
            return Err(encoder_error(name));
        }
        if let Pass::First(stats) = &self.pass
            && name == "libvpx-vp9"
        {
            std::fs::write(stats, &self.stats_out).map_err(|_| MediaError::Io)?;
        }
        Ok(())
    }

    fn build(&mut self, frame: &ff::frame::Video, shape: Shape) -> Result<Graph, TranscodeError> {
        // SAFETY: the frame is valid.
        let f = unsafe { &*frame.as_ptr() };
        let interlaced = f.flags & ffi::AV_FRAME_FLAG_INTERLACED != 0;
        let top_first = f.flags & ffi::AV_FRAME_FLAG_TOP_FIELD_FIRST != 0;
        let matrix = self.source.matrix.or_else(|| frame_matrix(frame));
        let (turns, swaps) = matrix.map_or((Vec::new(), false), |m| autorotate(&m));
        // A DVD raster kept as it is stays interlaced; turned fields would not.
        let keeps_fields = self.container == Container::MpegPs
            && self.target.size == Some((shape.width as u32, shape.height as u32))
            && !swaps
            && !self.target.filters.quarter_turn();
        let auto = self.target.auto_deinterlace && !keeps_fields;
        let mut plan = Plan::new(
            self.target,
            interlaced,
            top_first,
            self.source.frame_rate,
            auto,
            self.fps(),
        );
        let kept_interlaced = plan.kept_interlaced;
        self.rate = plan.output_rate();
        let tone_map = self.target.hdr == HdrMode::ToneMap && is_hdr_transfer(f.color_trc);
        if tone_map && !super::can_tone_map() {
            return Err(TranscodeError::ToneMapUnavailable);
        }

        let mut chain: Vec<String> = Vec::new();
        plan.prepare(&mut chain);
        let flipped = turns.iter().any(|t| t == "vflip");
        chain.extend(turns);
        if flipped {
            plan.flipped(&mut chain);
        }
        let (mut w, mut h) = (shape.width as u32, shape.height as u32);
        let mut sar = shape.sar;
        if swaps {
            (w, h, sar) = (h, w, (sar.1, sar.0));
        }
        let mut size = (w, h);
        plan.reshape(&mut chain, &mut size, &mut sar)?;
        (w, h) = size;

        let convert = self.hdr_out.filter(|&t| !tone_map && f.color_trc != t);
        if convert.is_some() && !super::can_tone_map() {
            return Err(TranscodeError::ToneMapUnavailable);
        }
        let color = if tone_map {
            (Matrix::AVCOL_SPC_BT709, ffi::AVColorRange::AVCOL_RANGE_MPEG)
        } else if convert.is_some() {
            (
                Matrix::AVCOL_SPC_BT2020_NCL,
                ffi::AVColorRange::AVCOL_RANGE_MPEG,
            )
        } else {
            (f.colorspace, f.color_range)
        };

        if self.output.is_none() {
            let format = self.pick_format(f)?;
            let (width, height, sar) = match self.target.size {
                Some((width, height)) => {
                    let (width, height) = (even_up(width), even_up(height));
                    let sar = self
                        .target
                        .display
                        .map_or((1, 1), |d| pixel_shape(d, (width, height)));
                    (width, height, sar)
                }
                None => (even_up(w), even_up(h), sar),
            };
            // MPEG-2 here is DVD-Video, which is in the SD colours; JPEG is
            // read as full range BT.601.
            let color = match self.container {
                Container::MpegPs => (sd_matrix(height), ffi::AVColorRange::AVCOL_RANGE_MPEG),
                _ if self.target.encoder == "mjpeg" => (
                    Matrix::AVCOL_SPC_BT470BG,
                    ffi::AVColorRange::AVCOL_RANGE_JPEG,
                ),
                _ => color,
            };
            self.output = Some(Output {
                width,
                height,
                sar,
                format,
                color,
            });
        }
        let out = self.output.as_ref().expect("just set");
        let flags = match self.target.scaler {
            Scaler::Bilinear => "bilinear",
            Scaler::Bicubic => "bicubic",
            Scaler::Lanczos => "lanczos",
        };
        let (sw, sh) = if self.target.stretch {
            (out.width, out.height)
        } else {
            fit((w, h), sar, (out.width, out.height), out.sar)
        };
        // A later input in another matrix or range is converted to the first's.
        let mut recolor = String::new();
        if !tone_map && convert.is_none() {
            let full = ffi::AVColorRange::AVCOL_RANGE_JPEG;
            if (color.1 == full) != (out.color.1 == full) {
                let range = if out.color.1 == full { "pc" } else { "tv" };
                recolor += &format!(":out_range={range}");
            }
            // Untagged HD is bt709; swscale would take it for bt601.
            let untagged_hd = color.0 == Matrix::AVCOL_SPC_UNSPECIFIED && h >= 720;
            let from = matrix_name(color.0).or_else(|| untagged_hd.then_some("bt709"));
            if let (Some(from), Some(to)) = (from, matrix_name(out.color.0))
                && from != to
            {
                if untagged_hd {
                    recolor += &format!(":in_color_matrix={from}");
                }
                recolor += &format!(":out_color_matrix={to}");
            }
        }
        if (sw, sh) != (w, h) || !recolor.is_empty() || kept_interlaced {
            // Also so that 4:2:2 to 4:2:0 does not mix the fields.
            let interl = if kept_interlaced { ":interl=1" } else { "" };
            chain.push(format!(
                "scale=w={sw}:h={sh}:flags={flags}{interl}{recolor}"
            ));
        }
        if let Some(to) = convert {
            chain.push(to_hdr(f, to));
        }
        if tone_map {
            chain.push(
                "zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,\
                 tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv"
                    .into(),
            );
        }
        plan.finish(&mut chain);
        if (sw, sh) != (out.width, out.height) {
            // An odd field offset would swap the fields.
            let step = if kept_interlaced { 4 } else { 2 };
            chain.push(format!(
                "pad={}:{}:{}:{}",
                out.width,
                out.height,
                (out.width - sw) / 2 / 2 * 2,
                (out.height - sh) / 2 / step * step,
            ));
        }
        if self.container == Container::MpegPs {
            if tone_map || convert.is_some() {
                chain.push("scale=out_color_matrix=bt601".into());
            }
            let standard = if out.height == 576 {
                "bt470bg"
            } else {
                "smpte170m"
            };
            chain.push(format!(
                "setparams=color_primaries={standard}:color_trc=smpte170m:colorspace={standard}"
            ));
        }
        chain.push(format!("setsar=r={}/{}:max=1000000", out.sar.0, out.sar.1));
        plan.frame_rate(&mut chain);
        // MPEG-4 cannot state a finer one.
        if self.fps().is_none() && self.target.encoder == "mpeg4" && self.source.tb.den > 65535 {
            chain.push("settb=expr=1/60000".into());
        }
        let name = out
            .format
            .descriptor()
            .map(|d| d.name())
            .ok_or(MediaError::Unsupported)?;
        if out.format == Pixel::PAL8 {
            // A palette for each picture, so that nothing waits for the end.
            chain.push(
                "split[a][b];[a]palettegen=stats_mode=single[p];\
                 [b][p]paletteuse=new=1:dither=bayer:bayer_scale=3"
                    .into(),
            );
        } else {
            chain.push(format!("format=pix_fmts={name}"));
        }
        plan.interlace(&mut chain);

        let tb = self.source.tb;
        let mut args = format!(
            "video_size={}x{}:pix_fmt={}:time_base={}/{}:pixel_aspect={}/{}:colorspace={}:range={}",
            shape.width,
            shape.height,
            shape.format,
            tb.num,
            tb.den,
            shape.sar.0,
            shape.sar.1,
            shape.color.0,
            shape.color.1,
        );
        let rate = self.source.frame_rate;
        if rate.num > 0 && rate.den > 0 {
            args += &format!(":frame_rate={}/{}", rate.num, rate.den);
        }
        let failed = |_| MediaError::Unsupported;
        let buffer = ff::filter::find("buffer").ok_or(MediaError::Unsupported)?;
        let sink = ff::filter::find("buffersink").ok_or(MediaError::Unsupported)?;
        let mut graph = ff::filter::Graph::new();
        // SAFETY: the graph is new; it frees the string.
        unsafe {
            let opts = CString::new(format!("flags={flags}+accurate_rnd")).expect("no NUL");
            let g = graph.as_mut_ptr();
            (*g).scale_sws_opts = ffi::av_strdup(opts.as_ptr());
            (*g).nb_threads = self.threads as i32;
        }
        graph.add(&buffer, "in", &args).map_err(failed)?;
        graph.add(&sink, "out", "").map_err(failed)?;
        graph
            .output("in", 0)
            .and_then(|p| p.input("out", 0))
            .and_then(|p| p.parse(&chain.join(",")))
            .map_err(failed)?;
        graph.validate().map_err(failed)?;
        let mut sink = graph.get("out").ok_or(MediaError::Unsupported)?;
        // SAFETY: the graph is configured.
        let tb = unsafe { ffi::av_buffersink_get_time_base(sink.as_mut_ptr()) };
        Ok(Graph {
            shape,
            graph,
            tb: Rational::new(tb.num, tb.den),
        })
    }

    /// The output's frame rate, if it is not the source's timing.
    fn fps(&self) -> Option<Rational> {
        self.target.fps.or_else(|| {
            // AVI has no timestamps; MPEG-2 has a fixed rate.
            let r = self.source.frame_rate;
            let sane = r.num > 0 && r.den > 0 && i64::from(r.num) <= 120 * i64::from(r.den);
            (self.container == Container::Avi || self.target.encoder == "mpeg2video")
                .then(|| if sane { r } else { Rational::new(30, 1) })
        })
    }

    fn pick_format(&self, f: &ffi::AVFrame) -> Result<Pixel, TranscodeError> {
        let name = self.target.encoder.as_str();
        // SAFETY: the format of a decoded frame has a descriptor.
        let depth = unsafe {
            let d =
                ffi::av_pix_fmt_desc_get(std::mem::transmute::<i32, ffi::AVPixelFormat>(f.format));
            d.as_ref().map_or(8, |d| d.comp[0].depth)
        };
        let hdr = self.hdr_out.is_some() || is_hdr_transfer(f.color_trc);
        let keeps_hdr = self.target.hdr == HdrMode::Keep && hdr;
        let fixed = match name {
            "dnxhd" if keeps_hdr && !matches!(self.target.rate, RateControl::Profile(4 | 5)) => {
                return Err(encoder_error(name));
            }
            "mjpeg" => Some(Pixel::YUVJ420P),
            "gif" if keeps_hdr => return Err(encoder_error(name)),
            "gif" => Some(Pixel::PAL8),
            // SAFETY: a decoded frame's format is a pixel format.
            _ => own_format(name, &self.target.rate, unsafe {
                Pixel::from(std::mem::transmute::<i32, ffi::AVPixelFormat>(f.format))
            }),
        };
        if let Some(format) = fixed {
            return Ok(format);
        }
        let hdr_out = self.hdr_out.is_some();
        // High 10 plays almost nowhere: tone-mapped H.264 is 8-bit.
        let sdr_h264 = self.target.hdr == HdrMode::ToneMap
            && (self.any_hdr || is_hdr_transfer(f.color_trc))
            && (name == "libx264" || name.starts_with("h264_"));
        let ten_bit = (depth > 8 || hdr_out)
            && !sdr_h264
            && detect_encoders(is_hardware(name))
                .iter()
                .any(|e| e.name == name && e.ten_bit);
        let hdr = hdr_out || is_hdr_transfer(f.color_trc);
        if !ten_bit && self.target.hdr == HdrMode::Keep && hdr {
            return Err(encoder_error(name));
        }
        Ok(match (ten_bit, is_hardware(name)) {
            (false, false) => Pixel::YUV420P,
            (false, true) => Pixel::NV12,
            (true, false) => Pixel::YUV420P10LE,
            (true, true) => Pixel::P010LE,
        })
    }

    fn open(&self, frame: &ff::frame::Video, tb: Rational) -> Result<Encoder, TranscodeError> {
        let name = self.target.encoder.as_str();
        let fail = || encoder_error(name);
        let codec = ff::encoder::find_by_name(name).ok_or_else(fail)?;
        let mut video = ff::codec::context::Context::new_with_codec(codec)
            .encoder()
            .video()
            .map_err(|_| fail())?;
        video.set_width(frame.width());
        video.set_height(frame.height());
        video.set_format(frame.format());
        #[cfg(target_os = "linux")]
        let upload = if super::vaapi::is_vaapi(name) {
            let ten_bit = frame.format() == Pixel::P010LE;
            let node = super::vaapi::node_for(name, ten_bit).ok_or_else(fail)?;
            let (format, width, height) = (frame.format(), frame.width(), frame.height());
            let upload =
                super::vaapi::Upload::new(&node, format, width, height).map_err(|_| fail())?;
            upload.attach(&mut video);
            Some(upload)
        } else {
            None
        };
        video.set_time_base((tb.num, tb.den));
        let rate = self.rate;
        let rate = if rate.num > 0 && rate.den > 0 {
            rate
        } else {
            Rational::new(25, 1)
        };
        video.set_frame_rate(Some((rate.num, rate.den)));

        let mut options = settings_for(name, &self.target.rate, self.target.speed);
        let mut extra: Vec<(&str, String)> = Vec::new();
        if name == "mpeg2video" {
            // Half a second or so, as DVD-Video allows.
            let gop = if frame.height() == 576 { "15" } else { "18" };
            extra.push(("g", gop.into()));
        }
        let mut stats_in = None;
        let software = !is_hardware(name);
        if name == "libx265" {
            let mut params = "log-level=error".to_string();
            if self.threads > 0 {
                params += &format!(":pools={}", self.threads);
            }
            extra.push(("x265-params", params));
        }
        if name == "libvpx-vp9" {
            extra.push(("row-mt", "1".into()));
        }
        let stats_key = match name {
            "libx264" => Some("stats"),
            "libx265" => Some("x265-stats"),
            _ => None,
        };
        let (pass_flag, stats) = match &self.pass {
            Pass::Only => (0, None),
            Pass::First(p) => (ffi::AV_CODEC_FLAG_PASS1, Some(p)),
            Pass::Second(p) => (ffi::AV_CODEC_FLAG_PASS2, Some(p)),
        };
        if let Some(path) = stats {
            if let Some(key) = stats_key {
                extra.push((key, path.to_str().ok_or(MediaError::Io)?.to_string()));
            } else if matches!(self.pass, Pass::Second(_)) {
                let text = std::fs::read(path).map_err(|_| MediaError::Io)?;
                stats_in = Some(CString::new(text).map_err(|_| fail())?);
            }
        }
        options.append(&mut extra);

        // SAFETY: the context is not open yet and was allocated for this codec; the
        // frame's side data is copied into buffers the context owns.
        unsafe {
            let f = &*frame.as_ptr();
            let c = &mut *video.as_mut_ptr();
            c.sample_aspect_ratio = f.sample_aspect_ratio;
            c.color_primaries = f.color_primaries;
            c.color_trc = f.color_trc;
            c.colorspace = f.colorspace;
            c.color_range = f.color_range;
            c.chroma_sample_location = f.chroma_location;
            c.flags |= pass_flag as i32;
            if super::global_header(self.container) {
                c.flags |= ffi::AV_CODEC_FLAG_GLOBAL_HEADER as i32;
            }
            if f.flags & ffi::AV_FRAME_FLAG_INTERLACED != 0 {
                c.flags |=
                    (ffi::AV_CODEC_FLAG_INTERLACED_DCT | ffi::AV_CODEC_FLAG_INTERLACED_ME) as i32;
                c.field_order = if f.flags & ffi::AV_FRAME_FLAG_TOP_FIELD_FIRST != 0 {
                    ffi::AVFieldOrder::AV_FIELD_TT
                } else {
                    ffi::AVFieldOrder::AV_FIELD_BB
                };
            }
            if software {
                c.thread_count = self.threads.min(most_threads(name)) as i32;
            } else {
                // The generic default of 12 frames wastes most of the bitrate.
                c.gop_size = (i64::from(rate.num) * 5 / i64::from(rate.den)).max(1) as i32;
            }
            if let Some(stats) = &stats_in {
                c.stats_in = stats.as_ptr() as *mut _;
            }
            for (i, (kind, _)) in HDR_SIDE_DATA.into_iter().enumerate() {
                let Some(data) = self.hdr_data(frame, i) else {
                    continue;
                };
                let sd = ffi::av_frame_side_data_new(
                    &mut c.decoded_side_data,
                    &mut c.nb_decoded_side_data,
                    kind,
                    data.len(),
                    0,
                );
                if !sd.is_null() {
                    std::ptr::copy_nonoverlapping(data.as_ptr(), (*sd).data, data.len());
                }
            }
        }

        let mut dict = ff::Dictionary::new();
        for (key, value) in &options {
            dict.set(key, value);
        }
        // SAFETY: `raw` is freed below.
        let mut raw = unsafe { dict.disown() };
        // SAFETY: the context is not open; `raw` is ours to free afterwards.
        let (opened, unused) = unsafe {
            let r = ffi::avcodec_open2(video.as_mut_ptr(), codec.as_ptr(), &mut raw);
            let unused = ffi::av_dict_count(raw);
            ffi::av_dict_free(&mut raw);
            (r, unused)
        };
        let encoder = Encoder {
            ctx: ff::codec::encoder::video::Video(video.0),
            tb,
            #[cfg(target_os = "linux")]
            upload,
            #[cfg(target_os = "linux")]
            coded_size: None,
            _stats_in: stats_in,
        };
        if opened < 0 || unused != 0 {
            return Err(fail());
        }
        Ok(encoder)
    }

    /// The headers are needed before the first packet is out, so another
    /// encoder makes them from the same picture. It is closed again before the
    /// real one opens: a driver may allow only one. FFmpeg's own headers can
    /// be wrong without anyone noticing, so none from the driver is a failure.
    #[cfg(target_os = "linux")]
    fn vaapi_headers(
        &self,
        frame: &ff::frame::Video,
        tb: Rational,
    ) -> Result<Option<super::vaapi::Headers>, TranscodeError> {
        let name = &self.target.encoder;
        if !super::vaapi::is_vaapi(name) || !super::global_header(self.container) {
            return Ok(None);
        }
        let fail = |_| encoder_error(name);
        let mut trial = self.open(frame, tb)?;
        let upload = trial.upload.as_ref().expect("a VAAPI encoder");
        let picture = upload.copy(frame).map_err(fail)?;
        trial.ctx.send_frame(&picture).map_err(fail)?;
        trial.ctx.send_eof().map_err(fail)?;
        let mut packet = ff::Packet::empty();
        trial.ctx.receive_packet(&mut packet).map_err(fail)?;
        super::vaapi::Headers::read(&trial.ctx, &packet)
            .map(Some)
            .ok_or_else(|| encoder_error(name))
    }

    /// The frame's own HDR metadata, else the stream's; none for SDR output.
    fn hdr_data(&self, frame: &ff::frame::Video, i: usize) -> Option<Vec<u8>> {
        // SAFETY: the frame is valid; side data holds `size` bytes.
        unsafe {
            if !is_hdr_transfer((*frame.as_ptr()).color_trc) {
                return None;
            }
            let sd = ffi::av_frame_get_side_data(frame.as_ptr(), HDR_SIDE_DATA[i].0);
            match sd.as_ref() {
                Some(sd) => Some(std::slice::from_raw_parts(sd.data, sd.size).to_vec()),
                None => self.source.hdr[i].clone(),
            }
        }
    }

    /// The open encoder's parameters, with the HDR metadata the container writes.
    pub fn parameters(&self) -> Result<CodecParameters, MediaError> {
        let encoder = self.encoder.as_ref().ok_or(MediaError::Mux)?;
        let mut params = CodecParameters::new();
        // SAFETY: both are valid; side data is copied into buffers `params` owns.
        unsafe {
            let c = &*encoder.ctx.as_ptr();
            if ffi::avcodec_parameters_from_context(params.as_mut_ptr(), c) < 0 {
                return Err(MediaError::Mux);
            }
            let p = &mut *params.as_mut_ptr();
            #[cfg(target_os = "linux")]
            if let Some((w, h)) = encoder.coded_size
                && (w, h) != (p.width, p.height)
            {
                // Top, bottom, left, right.
                let crop = [0, h - p.height, 0, w - p.width].map(i32::to_le_bytes);
                let to = ffi::av_packet_side_data_new(
                    &mut p.coded_side_data,
                    &mut p.nb_coded_side_data,
                    ffi::AVPacketSideDataType::AV_PKT_DATA_FRAME_CROPPING,
                    16,
                    0,
                );
                if !to.is_null() {
                    std::ptr::copy_nonoverlapping(crop.as_ptr().cast(), (*to).data, 16);
                    (p.width, p.height) = (w, h);
                }
            }
            for i in 0..c.nb_decoded_side_data.max(0) as usize {
                let from = &**c.decoded_side_data.add(i);
                let Some(&(_, kind)) = HDR_SIDE_DATA.iter().find(|(k, _)| *k == from.type_) else {
                    continue;
                };
                let to = ffi::av_packet_side_data_new(
                    &mut p.coded_side_data,
                    &mut p.nb_coded_side_data,
                    kind,
                    from.size,
                    0,
                );
                if !to.is_null() {
                    std::ptr::copy_nonoverlapping(from.data, (*to).data, from.size);
                }
            }
        }
        Ok(params)
    }
}

/// The format of the editing codecs, which `rate` or the source sets.
fn own_format(encoder: &str, rate: &RateControl, source: Pixel) -> Option<Pixel> {
    let profile = match *rate {
        RateControl::Profile(p) => p,
        _ => 0,
    };
    match encoder {
        "prores_ks" if profile >= 4 => Some(Pixel::YUV444P10LE),
        "prores_ks" => Some(Pixel::YUV422P10LE),
        "dnxhd" if profile == 5 => Some(Pixel::YUV444P10LE),
        "dnxhd" if profile == 4 => Some(Pixel::YUV422P10LE),
        "dnxhd" => Some(Pixel::YUV422P),
        "ffv1" => source_format(source, encoder),
        _ => None,
    }
}

/// The name of the pixel format ProRes, DNxHR or FFV1 makes of `source`. None: another encoder,
/// or 4:2:0 for want of a better one.
pub fn editing_format(encoder: &str, rate: &RateControl, source: &str) -> Option<&'static str> {
    crate::probe::init();
    let format = own_format(encoder, rate, source.parse().ok()?)?;
    format.descriptor().map(|d| d.name())
}

/// Whether a re-encode to `target` keeps the alpha of pictures decoded as `format`.
pub fn keeps_alpha(target: &VideoTarget, format: &str) -> bool {
    let f = &target.filters;
    // These have no pixel formats with alpha.
    let drops = f.detelecine.is_some()
        || f.denoise.is_some()
        || f.deinterlace.is_some_and(|d| d.combed_only);
    let kept = || {
        editing_format(&target.encoder, &target.rate, format)?
            .parse()
            .ok()
    };
    !drops && (target.encoder == "gif" || kept().is_some_and(has_alpha))
}

/// The source's own format, if the encoder takes it: lossless stays lossless.
fn source_format(own: Pixel, encoder: &str) -> Option<Pixel> {
    let own = match own {
        Pixel::YUVJ420P => Pixel::YUV420P,
        Pixel::YUVJ422P => Pixel::YUV422P,
        Pixel::YUVJ444P => Pixel::YUV444P,
        other => other,
    };
    let codec = ff::encoder::find_by_name(encoder)?.video().ok()?;
    codec.formats()?.any(|p| p == own).then_some(own)
}

fn matrix_name(m: Matrix) -> Option<&'static str> {
    match m {
        Matrix::AVCOL_SPC_BT709 => Some("bt709"),
        Matrix::AVCOL_SPC_BT470BG | Matrix::AVCOL_SPC_SMPTE170M => Some("bt601"),
        Matrix::AVCOL_SPC_BT2020_NCL | Matrix::AVCOL_SPC_BT2020_CL => Some("bt2020"),
        _ => None,
    }
}

/// SDR, or HDR in the other transfer, into `to`. SDR white lands at 203 nits (BT.2408).
fn to_hdr(f: &ffi::AVFrame, to: Transfer) -> String {
    let mut unsaid = Vec::new();
    if f.color_trc == Transfer::AVCOL_TRC_UNSPECIFIED {
        unsaid.push("color_trc=bt709");
    }
    if f.colorspace == Matrix::AVCOL_SPC_UNSPECIFIED {
        unsaid.push("colorspace=bt709");
    }
    if f.color_primaries == Primaries::AVCOL_PRI_UNSPECIFIED {
        unsaid.push("color_primaries=bt709");
    }
    // zscale refuses what the frame leaves unsaid.
    let tags = if unsaid.is_empty() {
        String::new()
    } else {
        format!("setparams={},", unsaid.join(":"))
    };
    let transfer = if to == Transfer::AVCOL_TRC_ARIB_STD_B67 {
        "arib-std-b67"
    } else {
        "smpte2084"
    };
    format!(
        "{tags}zscale=t=linear:npl=203,format=gbrpf32le,zscale=p=bt2020,\
         zscale=t={transfer}:m=bt2020nc:r=tv:npl=203,format=pix_fmts=yuv420p10le"
    )
}

fn shape(frame: &ff::frame::Video) -> Shape {
    // SAFETY: the frame is valid.
    let f = unsafe { &*frame.as_ptr() };
    let sar = f.sample_aspect_ratio;
    Shape {
        width: f.width,
        height: f.height,
        format: f.format,
        sar: if sar.num > 0 && sar.den > 0 {
            (sar.num, sar.den)
        } else {
            (1, 1)
        },
        color: (
            f.colorspace as i32,
            f.color_range as i32,
            f.color_primaries as i32,
            f.color_trc as i32,
        ),
    }
}

fn frame_matrix(frame: &ff::frame::Video) -> Option<[i32; 9]> {
    // SAFETY: the frame is valid; the matrix is nine ints.
    unsafe {
        let sd = ffi::av_frame_get_side_data(
            frame.as_ptr(),
            ffi::AVFrameSideDataType::AV_FRAME_DATA_DISPLAYMATRIX,
        );
        sd.as_ref()
            .filter(|sd| sd.size >= 36)
            .map(|sd| std::ptr::read_unaligned(sd.data as *const [i32; 9]))
    }
}

/// The filters the ffmpeg CLI inserts for a display matrix, and whether they swap the sides.
fn autorotate(m: &[i32; 9]) -> (Vec<String>, bool) {
    // SAFETY: the matrix has nine entries.
    let mut theta = -unsafe { ffi::av_display_rotation_get(m.as_ptr()) }.round();
    theta -= 360.0 * (theta / 360.0 + 0.9 / 360.0).floor();
    let near = |a: f64| (theta - a).abs() < 1.0;
    let one = |f: &str| vec![f.to_string()];
    if near(90.0) {
        let dir = if m[3] > 0 { "cclock_flip" } else { "clock" };
        (one(&format!("transpose={dir}")), true)
    } else if near(180.0) {
        let mut out = Vec::new();
        if m[0] < 0 {
            out.push("hflip".into());
        }
        if m[4] < 0 {
            out.push("vflip".into());
        }
        (out, false)
    } else if near(270.0) {
        let dir = if m[3] < 0 { "clock_flip" } else { "cclock" };
        (one(&format!("transpose={dir}")), true)
    } else if theta.abs() > 1.0 {
        (one(&format!("rotate={theta}*PI/180")), false)
    } else if m[4] < 0 {
        (one("vflip"), false)
    } else {
        (Vec::new(), false)
    }
}

fn sd_matrix(height: u32) -> Matrix {
    if height == 576 {
        Matrix::AVCOL_SPC_BT470BG
    } else {
        Matrix::AVCOL_SPC_SMPTE170M
    }
}

/// The pixel aspect that shows a `w`x`h` raster at `dw`:`dh`.
fn pixel_shape((dw, dh): (u32, u32), (w, h): (u32, u32)) -> (i32, i32) {
    let (n, d) = (u64::from(dw) * u64::from(h), u64::from(dh) * u64::from(w));
    let (mut a, mut b) = (n, d);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    ((n / a.max(1)) as i32, (d / a.max(1)) as i32)
}

fn even_up(v: u32) -> u32 {
    v.max(1).next_multiple_of(2)
}

/// The size that shows a `w`x`h` picture inside the output without stretching it.
fn fit((w, h): (u32, u32), sar: (i32, i32), (ow, oh): (u32, u32), osar: (i32, i32)) -> (u32, u32) {
    let [w_, h_, ow_, oh_] = [w, h, ow, oh].map(u128::from);
    let [n, d, on, od] = [sar.0, sar.1, osar.0, osar.1].map(|v| v.max(1) as u128);
    let even =
        |num: u128, den: u128, max: u32| (((num + den) / (den * 2) * 2) as u32).clamp(2, max);
    let (sw, sh) = if w_ * n * oh_ * od >= ow_ * on * h_ * d {
        (ow, even(ow_ * on * h_ * d, od * w_ * n, oh))
    } else {
        (even(oh_ * w_ * n * od, h_ * d * on, ow), oh)
    };
    // Rounding alone must not resample a picture that already fits.
    if w <= ow && h <= oh && sw.abs_diff(w) <= 1 && sh.abs_diff(h) <= 1 {
        (w, h)
    } else {
        (sw, sh)
    }
}

#[cfg(test)]
mod tests {
    use super::fit;

    #[test]
    fn fit_keeps_display_aspect() {
        assert_eq!(fit((720, 576), (64, 45), (640, 640), (1, 1)), (640, 360));
        assert_eq!(fit((321, 181), (1, 1), (322, 182), (1, 1)), (321, 181));
        assert_eq!(fit((640, 480), (1, 1), (320, 180), (1, 1)), (240, 180));
        assert_eq!(fit((720, 480), (8, 9), (720, 480), (8, 9)), (720, 480));
    }
}
