use std::ptr::null_mut;

use ff::format::Pixel;
use ffmpeg_next as ff;

use crate::crop::{self, PictureDecoder};
use crate::demux::Packet;
use crate::error::MediaError;
use crate::hw::{self, HwFallback, OpenGroups};
use crate::keyframes::MAX_CONSECUTIVE_ERRORS;
use crate::time::{Rational, Timestamp};

/// The software converter and the GPU importers must agree, so both use this.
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
    /// A hardware frame shares its surface, so no further pool surface is pinned.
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
                // SAFETY: both frames live, `out` empty; ffmpeg-next's `Clone` would copy pixels.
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wanted {
    Yes,
    No,
    Before,
}

pub enum Received {
    Picture(DecodedVideo),
    Passed(Timestamp),
}

const MIN_THREADED_PIXELS: u64 = 640 * 360;
const MAX_SCALER_THREADS: usize = 8;

/// Half of the cores: the decoder and the sound need the rest.
fn scaler_threads(cores: usize, width: u32, height: u32) -> usize {
    if u64::from(width) * u64::from(height) < MIN_THREADED_PIXELS {
        return 1;
    }
    (cores / 2).clamp(1, MAX_SCALER_THREADS)
}

/// ffmpeg-next's context has no threads; these live as long as it does.
struct Scaler {
    ctx: *mut ff::ffi::SwsContext,
    format: Pixel,
    width: u32,
    height: u32,
    full_range: bool,
}

pub struct VideoDecoder {
    decoder: PictureDecoder,
    tb: Rational,
    scaler: Option<Scaler>,
    skipped: u32,
    errors: u32,
    /// Not reset by `send`, which can succeed while every receive fails.
    receive_errors: u32,
    hw_active: bool,
    fallback: Option<HwFallback>,
    download: bool,
    surfaces: (usize, u32, u32),
    render_failures: u64,
    failed: bool,
    params: ff::codec::Parameters,
    low_latency: bool,
    fresh: bool,
    unused: bool,
    keyframes: bool,
    held_back: bool,
    unmarked: bool,
    /// Packets of pictures shown before this keyframe of the group are left out.
    entry: Option<i64>,
    /// Earlier pictures than this are damaged.
    shown_from: Option<i64>,
    /// Drained after the keyframe; what follows is ignored until the next flush.
    alone: bool,
    half: bool,
    lead: Vec<ff::Packet>,
    /// A later call may still want it, and the end of the stream makes a picture of it.
    passed: Option<(i64, ff::frame::Video)>,
    again: Option<(i64, ff::frame::Video)>,
    discarding: bool,
    /// Interlaced or temporal layers: pictures marked no reference may still be needed.
    keep_all: bool,
}

/// Higher temporal layers may refer to lower pictures marked as no reference.
fn is_layered(params: &ff::codec::Parameters, packet: &ff::Packet) -> bool {
    // SAFETY: the extradata belongs to the parameters and holds `extradata_size` bytes.
    let extradata = unsafe {
        let p = &*params.as_ptr();
        match p.extradata.is_null() {
            true => &[][..],
            false => std::slice::from_raw_parts(p.extradata, p.extradata_size.max(0) as usize),
        }
    };
    let mut data = packet.data().unwrap_or_default();
    // A picture unit (type below 32) with a temporal id above 0.
    let higher = |unit: &[u8]| matches!(unit, [a, b, ..] if a >> 1 < 32 && b & 7 > 1);
    // An hvcC record starts with 1, and the units then have a length in front.
    let (Some(1), Some(length)) = (extradata.first(), extradata.get(21)) else {
        return data
            .windows(5)
            .any(|w| w[..3] == [0, 0, 1] && higher(&w[3..]));
    };
    let bytes = usize::from(length & 3) + 1;
    while let Some((length, after)) = data.split_at_checked(bytes) {
        if higher(after) {
            return true;
        }
        let length = length.iter().fold(0, |n, b| n << 8 | usize::from(*b));
        data = after.get(length..).unwrap_or_default();
    }
    false
}

fn is_interlaced(params: &ff::codec::Parameters) -> bool {
    use ff::ffi::AVFieldOrder::{AV_FIELD_BB, AV_FIELD_BT, AV_FIELD_TB, AV_FIELD_TT};
    // SAFETY: a plain field read of live parameters.
    let order = unsafe { (*params.as_ptr()).field_order };
    matches!(order, AV_FIELD_TT | AV_FIELD_BB | AV_FIELD_TB | AV_FIELD_BT)
}

fn is_idr(params: &ff::codec::Parameters, packet: &ff::Packet) -> bool {
    // SAFETY: the extradata belongs to the parameters and holds `extradata_size` bytes.
    let extradata = unsafe {
        let p = &*params.as_ptr();
        match p.extradata.is_null() {
            true => &[][..],
            false => std::slice::from_raw_parts(p.extradata, p.extradata_size.max(0) as usize),
        }
    };
    let data = packet.data().unwrap_or_default();
    let idr = |unit: &[u8]| unit.first().is_some_and(|b| b & 31 == 5);
    // An avcC record starts with 1, and the units then have a length in front.
    let ([1, _, _, _, length, ..], mut rest) = (extradata, data) else {
        return data.windows(4).any(|w| w[..3] == [0, 0, 1] && idr(&w[3..]));
    };
    let bytes = usize::from(length & 3) + 1;
    while let Some((length, after)) = rest.split_at_checked(bytes) {
        if idr(after) {
            return true;
        }
        let length = length.iter().fold(0, |n, b| n << 8 | usize::from(*b));
        rest = after.get(length..).unwrap_or_default();
    }
    false
}

/// MPEG-TS has one packet per field. An intra refresh marks keyframes that are not yet whole.
fn whole_and_field(params: &ff::codec::Parameters, packet: &ff::Packet) -> (bool, bool) {
    use ff::ffi;
    use ff::packet::Ref;
    use ffi::AVPictureStructure::{
        AV_PICTURE_STRUCTURE_BOTTOM_FIELD, AV_PICTURE_STRUCTURE_TOP_FIELD,
    };
    let (Some(data), ff::codec::Id::H264) = (packet.data(), params.id()) else {
        return (true, false);
    };
    // SAFETY: both contexts are made and freed here; the packet's data is padded.
    unsafe {
        let parser = ffi::av_parser_init(ffi::AVCodecID::AV_CODEC_ID_H264 as i32);
        let mut ctx = ffi::avcodec_alloc_context3(std::ptr::null());
        let (mut whole, mut field) = (true, false);
        if !parser.is_null()
            && !ctx.is_null()
            && ffi::avcodec_parameters_to_context(ctx, params.as_ptr()) >= 0
        {
            (*parser).flags |= ffi::PARSER_FLAG_COMPLETE_FRAMES;
            let (mut out, mut len) = (std::ptr::null_mut(), 0);
            ffi::av_parser_parse2(
                parser,
                ctx,
                &mut out,
                &mut len,
                data.as_ptr(),
                data.len() as i32,
                (*packet.as_ptr()).pts,
                (*packet.as_ptr()).dts,
                0,
            );
            whole = (*parser).pict_type == ffi::AVPictureType::AV_PICTURE_TYPE_I as i32;
            field = matches!(
                (*parser).picture_structure,
                AV_PICTURE_STRUCTURE_TOP_FIELD | AV_PICTURE_STRUCTURE_BOTTOM_FIELD
            );
        }
        ffi::av_parser_close(parser);
        ffi::avcodec_free_context(&mut ctx);
        (whole, field)
    }
}

fn open_hardware(params: &ff::codec::Parameters) -> Option<ff::decoder::Video> {
    if !hw::supports(params) {
        return None;
    }
    let mut ctx = ff::codec::context::Context::from_parameters(params.clone()).ok()?;
    hw::attach(&mut ctx).ok()?;
    let codec = hw::backend().decoder(params.id())?;
    ctx.decoder().open_as(codec).and_then(|o| o.video()).ok()
}

fn in_memory(asked: bool, backend: &dyn hw::HwBackend) -> bool {
    asked || backend.copies()
}

fn build(
    params: ff::codec::Parameters,
    hw: HwPreference,
    low_latency: bool,
) -> Result<(PictureDecoder, bool, Option<HwFallback>), MediaError> {
    crate::probe::init();
    let mut fallback = None;
    // A platform with no hardware decoder has nothing to fall back from.
    if hw == HwPreference::Auto && hw::backend().device_type().is_some() {
        if let Some(decoder) = open_hardware(&params) {
            return Ok((PictureDecoder::new(decoder, &params), true, None));
        }
        fallback = Some(HwFallback::Unsupported);
    }
    let mut ctx = ff::codec::context::Context::from_parameters(params.clone())
        .map_err(|_| MediaError::Decode)?;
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
    let decoder = ctx.decoder().video().map_err(|_| MediaError::Decode)?;
    Ok((PictureDecoder::new(decoder, &params), false, fallback))
}

impl VideoDecoder {
    pub fn new(
        params: ff::codec::Parameters,
        time_base: Rational,
        hw: HwPreference,
    ) -> Result<VideoDecoder, MediaError> {
        let (decoder, hw_active, fallback) = build(params.clone(), hw, false)?;
        Ok(VideoDecoder {
            keep_all: is_interlaced(&params),
            passed: None,
            again: None,
            discarding: false,
            decoder,
            tb: time_base,
            scaler: None,
            skipped: 0,
            errors: 0,
            receive_errors: 0,
            hw_active,
            fallback,
            download: false,
            surfaces: (0, 0, 0),
            render_failures: hw::render_failures(),
            failed: false,
            params,
            low_latency: false,
            fresh: true,
            unused: true,
            keyframes: false,
            held_back: false,
            unmarked: false,
            entry: None,
            shown_from: None,
            alone: false,
            half: false,
            lead: Vec::new(),
        })
    }

    /// Drops frame threading and reordering delay (decode order possible): for scrubbing only.
    /// Rebuilds the codec: seek to a keyframe after. A delayed hardware one gives only that one.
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

    pub fn renderer_lost(&self) -> bool {
        self.hw_active && self.render_failures != hw::render_failures()
    }

    pub fn fallback_reason(&self) -> Option<HwFallback> {
        self.fallback
    }

    pub fn set_download(&mut self, on: bool) {
        self.download = on;
    }

    pub fn reopen_software(&mut self, params: ff::codec::Parameters) -> Result<(), MediaError> {
        let (decoder, _, _) = build(params.clone(), HwPreference::Off, self.low_latency)?;
        self.decoder = decoder;
        self.params = params;
        self.hw_active = false;
        self.failed = false;
        self.errors = 0;
        self.scaler = None;
        self.start_over();
        Ok(())
    }

    fn start_over(&mut self) {
        self.fresh = true;
        self.held_back = false;
        self.entry = None;
        self.shown_from = None;
        self.alone = false;
        self.half = false;
        self.lead.clear();
        self.passed = None;
        self.again = None;
        self.set_discard(false);
    }

    /// Only where the codec and stream allow it without damage.
    pub fn set_discard(&mut self, on: bool) {
        use ff::codec::Id::{H264, HEVC, MPEG2VIDEO};
        let on = on && !self.keep_all && matches!(self.params.id(), H264 | HEVC | MPEG2VIDEO);
        self.discarding = on;
        self.decoder.discard_unused(on);
    }

    pub fn discarding(&self) -> bool {
        self.discarding
    }

    /// MPEG-TS can start mid group: a hardware decoder gives up for good on missing references.
    fn lacks_references(&mut self, packet: &Packet) -> bool {
        self.keyframes |= packet.keyframe;
        if !self.hw_active {
            return false;
        }
        if packet.keyframe {
            self.entry = None;
            return false;
        }
        self.held_back |= self.fresh;
        self.fresh || (self.entry.zip(packet.pts)).is_some_and(|(entry, pts)| pts.pts < entry)
    }

    fn enter_open_group(&mut self, pts: Option<i64>) -> Result<(), MediaError> {
        if !self.unused {
            let Some(decoder) = open_hardware(&self.params) else {
                return Err(self.refused());
            };
            self.decoder = PictureDecoder::new(decoder, &self.params);
        }
        self.shown_from = pts;
        self.entry = pts.filter(|_| hw::backend().open_groups() == OpenGroups::DropLeading);
        Ok(())
    }

    pub fn stopped_at_keyframe(&self) -> bool {
        self.alone && self.lead.is_empty()
    }

    fn refused(&mut self) -> MediaError {
        self.hw_failure();
        self.fallback = Some(HwFallback::Unsupported);
        MediaError::HwFailed
    }

    fn hw_failure(&mut self) -> MediaError {
        self.hw_active = false;
        self.failed = true;
        self.fallback = Some(HwFallback::DecodeError);
        MediaError::HwFailed
    }

    /// Drain `receive` after every `send`. The packet's `pts`/`dts` override FFmpeg's.
    /// `HwFailed` comes once; input is then ignored until `reopen_software`.
    pub fn send(&mut self, packet: Packet) -> Result<(), MediaError> {
        if self.failed || self.alone || self.lacks_references(&packet) {
            return Ok(());
        }
        let first = std::mem::replace(&mut self.fresh, false) && packet.keyframe;
        let (pts, dts) = (packet.pts.map(|t| t.pts), packet.dts.map(|t| t.pts));
        let mut inner = packet.into_ffmpeg();
        inner.set_pts(pts);
        inner.set_dts(dts);
        let open_groups = hw::backend().open_groups();
        let mut open_group = first
            && self.hw_active
            && self.params.id() == ff::codec::Id::H264
            && open_groups != OpenGroups::Unknown
            && !is_idr(&self.params, &inner);
        // Then the keyframe is all that is decoded, and any decoder will do.
        let mut stop = first
            && self.hw_active
            && self.low_latency
            && (hw::backend().delays_pictures() || open_group);
        let mut field = false;
        let whole_only = open_group && open_groups == OpenGroups::KeepLeadingOfWhole;
        if stop || whole_only {
            let (whole, one_field) = whole_and_field(&self.params, &inner);
            field = one_field;
            stop &= whole;
            open_group &= whole || !whole_only;
        }
        if open_group && !stop {
            self.enter_open_group(pts)?;
        }
        self.unused = false;
        if !self.keep_all && self.params.id() == ff::codec::Id::HEVC {
            self.keep_all = is_layered(&self.params, &inner);
            if self.keep_all {
                self.set_discard(false);
            }
        }
        match self.decoder.send_packet(&inner) {
            Ok(()) => {
                self.errors = 0;
                if stop || self.half {
                    self.half = stop && field;
                    self.lead.push(inner);
                    self.alone = !self.half && self.decoder.send_eof().is_ok();
                }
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
        match self.receive_if(|_| Wanted::Yes)? {
            Some(Received::Picture(d)) => Ok(Some(d)),
            _ => Ok(None),
        }
    }

    /// The last frame of a drained stream is a picture even if not wanted.
    pub fn receive_if(
        &mut self,
        wanted: impl FnOnce(Timestamp) -> Wanted,
    ) -> Result<Option<Received>, MediaError> {
        if self.failed {
            return Ok(None);
        }
        if std::mem::take(&mut self.unmarked) {
            return Err(self.refused());
        }
        if let Some((pts, frame)) = self.again.take() {
            return self.offer(pts, frame, wanted);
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
                    if self.shown_from.is_some_and(|from| pts < from) {
                        continue;
                    }
                    self.shown_from = None;
                    self.lead.clear();
                    self.half = false;
                    // SAFETY: a plain field read of the frame just received.
                    let flags = unsafe { (*frame.as_ptr()).flags };
                    if flags & ff::ffi::AV_FRAME_FLAG_INTERLACED != 0 {
                        self.keep_all = true;
                        self.set_discard(false);
                    }
                    return self.offer(pts, frame, wanted);
                }
                Err(ff::Error::Eof) => {
                    // No picture from the keyframe alone: go on the normal way.
                    if self.alone && !self.lead.is_empty() {
                        self.alone = false;
                        self.decoder.flush();
                        for packet in self.lead.drain(..) {
                            let _ = self.decoder.send_packet(&packet);
                        }
                    }
                    let Some((pts, frame)) = self.passed.take() else {
                        return Ok(None);
                    };
                    return self.made(pts, frame).map(Some);
                }
                Err(ff::Error::Other { errno }) if errno == ff::util::error::EAGAIN => {
                    return Ok(None);
                }
                Err(e) => return Err(self.receive_failed(e)),
            }
        }
    }

    fn offer(
        &mut self,
        pts: i64,
        frame: ff::frame::Video,
        wanted: impl FnOnce(Timestamp) -> Wanted,
    ) -> Result<Option<Received>, MediaError> {
        let time = Timestamp::new(pts, self.tb);
        match wanted(time) {
            Wanted::No => {
                self.passed = Some((pts, frame));
                return Ok(Some(Received::Passed(time)));
            }
            Wanted::Before => {
                if let Some((before, earlier)) = self.passed.take() {
                    self.again = Some((pts, frame));
                    return self.made(before, earlier).map(Some);
                }
            }
            Wanted::Yes => self.passed = None,
        }
        self.made(pts, frame).map(Some)
    }

    fn made(&mut self, pts: i64, frame: ff::frame::Video) -> Result<Received, MediaError> {
        let pts = Timestamp::new(pts, self.tb);
        let picture = self.picture(frame)?;
        Ok(Received::Picture(DecodedVideo { pts, picture }))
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
        if !hw::is_hw_frame(&frame) || !self.renders(&frame) {
            self.hw_active = false;
            self.fallback = Some(HwFallback::Unsupported);
            if hw::backend().reports_refusal() {
                self.failed = true;
                return Err(MediaError::HwFailed);
            }
            return self.convert_rgba(&frame);
        }
        if !in_memory(self.download, hw::backend()) {
            return Ok(VideoPicture::Hardware(HwFrame(frame)));
        }
        match hw::download(&frame) {
            Ok(cpu) => self.convert_rgba(&cpu),
            Err(_) => Err(self.hw_failure()),
        }
    }

    fn renders(&mut self, frame: &ff::frame::Video) -> bool {
        // SAFETY: plain field reads of a live frame, whose frames context may be null.
        let pool = unsafe {
            let frames = (*frame.as_ptr()).hw_frames_ctx;
            if frames.is_null() {
                0
            } else {
                (*frames).data as usize
            }
        };
        let surfaces = (pool, frame.width(), frame.height());
        if self.download || self.surfaces == surfaces {
            return true;
        }
        self.surfaces = surfaces;
        hw::backend().renders(frame)
    }

    pub fn flush(&mut self) {
        self.decoder.flush();
        self.start_over();
        self.errors = 0;
        self.receive_errors = 0;
    }

    pub fn drain(&mut self) {
        // A stream marking no keyframes had all held back: `receive` tells the caller.
        self.unmarked = self.hw_active && self.held_back && !self.keyframes;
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
            let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
            let bt709 = crop::frame_uses_bt709(frame);
            let threads = scaler_threads(cores, w, h);
            self.scaler = Some(Scaler::new(format, w, h, full_range, bt709, threads)?);
        }
        let scaler = self.scaler.as_mut().expect("scaler was just built");
        let out = scaler.run(frame)?;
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
    fn new(
        format: Pixel,
        width: u32,
        height: u32,
        full_range: bool,
        bt709: bool,
        threads: usize,
    ) -> Result<Scaler, MediaError> {
        let make = |threads| Scaler::open(format, width, height, full_range, bt709, threads);
        make(threads).or_else(|e| if threads > 1 { make(1) } else { Err(e) })
    }

    fn open(
        format: Pixel,
        width: u32,
        height: u32,
        full_range: bool,
        bt709: bool,
        threads: usize,
    ) -> Result<Scaler, MediaError> {
        // SAFETY: plain allocation; null is handled below.
        let ctx = unsafe { ff::ffi::sws_alloc_context() };
        let scaler = Scaler {
            ctx,
            format,
            width,
            height,
            full_range,
        };
        let space = if bt709 {
            ff::ffi::SWS_CS_ITU709
        } else {
            ff::ffi::SWS_CS_ITU601
        };
        // SAFETY: our checked context, static table; on failure swscale keeps its default matrix.
        unsafe {
            let c = ctx.as_mut().ok_or(MediaError::Decode)?;
            c.flags = ff::ffi::SwsFlags::SWS_BICUBIC as u32;
            c.threads = threads as i32;
            (c.src_w, c.src_h) = (width as i32, height as i32);
            (c.dst_w, c.dst_h) = (width as i32, height as i32);
            c.src_format = ff::ffi::AVPixelFormat::from(format) as i32;
            c.dst_format = ff::ffi::AVPixelFormat::from(Pixel::RGBA) as i32;
            if ff::ffi::sws_init_context(ctx, null_mut(), null_mut()) < 0 {
                return Err(MediaError::Decode);
            }
            let table = ff::ffi::sws_getCoefficients(space);
            ff::ffi::sws_setColorspaceDetails(
                ctx,
                table,
                full_range as i32,
                table,
                1,
                0,
                1 << 16,
                1 << 16,
            );
        }
        Ok(scaler)
    }

    /// `sws_scale` would use one thread only.
    fn run(&mut self, frame: &ff::frame::Video) -> Result<ff::frame::Video, MediaError> {
        let mut out = ff::frame::Video::empty();
        // SAFETY: the context is initialised and both frames are live; the empty one is allocated.
        let r = unsafe { ff::ffi::sws_scale_frame(self.ctx, out.as_mut_ptr(), frame.as_ptr()) };
        if r < 0 {
            return Err(MediaError::Decode);
        }
        Ok(out)
    }
}

impl Drop for Scaler {
    fn drop(&mut self) {
        // SAFETY: ours, and not used after this; null is fine.
        unsafe { ff::ffi::sws_free_context(&mut self.ctx) };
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
    fn a_backend_that_copies_yields_pictures_in_memory() {
        struct Backend(bool);
        impl hw::HwBackend for Backend {
            fn device_type(&self) -> Option<ff::ffi::AVHWDeviceType> {
                None
            }
            fn frame_format(&self) -> Pixel {
                Pixel::None
            }
            fn copies(&self) -> bool {
                self.0
            }
        }
        assert!(!in_memory(false, &Backend(false)));
        assert!(in_memory(true, &Backend(false)));
        assert!(in_memory(false, &Backend(true)));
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

    #[test]
    fn a_keyframe_packet_without_a_picture_is_not_the_end() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.mp4");
        let made = std::process::Command::new(sharpcut_testmedia::ffmpeg_bin())
            .args(["-v", "error", "-f", "lavfi", "-i"])
            .arg("testsrc2=size=320x240:rate=25:duration=1")
            .args(["-pix_fmt", "yuv420p"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(made.success());
        // The drained packet gave nothing, or a picture without a time, which cannot be shown.
        for untimed in [false, true] {
            let mut demux = crate::Demuxer::open(&path, None).unwrap();
            let tb = demux.info().video.as_ref().unwrap().time_base;
            let mut d = VideoDecoder::new(demux.video_parameters(), tb, HwPreference::Off).unwrap();
            let mut first = demux.read().unwrap().unwrap().into_ffmpeg();
            if untimed {
                first.set_pts(None);
                first.set_dts(None);
                d.decoder.send_packet(&first).unwrap();
            }
            d.decoder.send_eof().unwrap();
            d.lead.push(first);
            d.alone = true;
            assert!(!d.stopped_at_keyframe());
            assert!(d.receive().unwrap().is_none());
            assert!(!d.stopped_at_keyframe());
            let mut pictures = 0;
            while let Some(p) = demux.read().unwrap() {
                d.send(p).unwrap();
                while d.receive().unwrap().is_some() {
                    pictures += 1;
                }
            }
            d.drain();
            while d.receive().unwrap().is_some() {
                pictures += 1;
            }
            // FFmpeg may guess the missing time once more packets are in.
            assert!(pictures == 25 || untimed && pictures == 24, "{pictures}");
        }
    }

    fn noise(format: Pixel, (w, h): (u32, u32), crop: bool) -> ff::frame::Video {
        let edge = if crop { 6 } else { 0 };
        let mut frame = ff::frame::Video::new(format, w + edge, h + edge);
        let mut x = 88_172_645_463_325_252_u64;
        for plane in 0..frame.planes() {
            for bytes in frame.data_mut(plane).chunks_mut(8) {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                bytes.copy_from_slice(&x.to_ne_bytes()[..bytes.len()]);
            }
        }
        if crop {
            // SAFETY: the frame is valid and ours.
            unsafe {
                let f = &mut *frame.as_mut_ptr();
                (f.crop_left, f.crop_top, f.crop_right, f.crop_bottom) = (2, 2, 4, 4);
                assert!(ff::ffi::av_frame_apply_cropping(f, crop::UNALIGNED) >= 0);
            }
        }
        frame
    }

    fn rows(frame: &ff::frame::Video) -> Vec<&[u8]> {
        let row = frame.width() as usize * 4;
        let lines = frame.data(0).chunks(frame.stride(0));
        lines
            .take(frame.height() as usize)
            .map(|l| &l[..row])
            .collect()
    }

    fn plain(frame: &ff::frame::Video, full_range: bool, bt709: bool) -> ff::frame::Video {
        use ff::software::scaling::{Context, Flags};
        let (w, h) = (frame.width(), frame.height());
        let flags = Flags::BICUBIC;
        let mut ctx = Context::get(frame.format(), w, h, Pixel::RGBA, w, h, flags).unwrap();
        let space = if bt709 {
            ff::ffi::SWS_CS_ITU709
        } else {
            ff::ffi::SWS_CS_ITU601
        };
        // SAFETY: the context is valid and the table is static.
        unsafe {
            let table = ff::ffi::sws_getCoefficients(space);
            let range = i32::from(full_range);
            let one = 1 << 16;
            ff::ffi::sws_setColorspaceDetails(
                ctx.as_mut_ptr(),
                table,
                range,
                table,
                1,
                0,
                one,
                one,
            );
        }
        let mut out = ff::frame::Video::empty();
        ctx.run(frame, &mut out).unwrap();
        out
    }

    #[test]
    fn several_threads_make_the_same_picture_as_one() {
        crate::probe::init();
        let formats = [
            Pixel::YUV420P,
            Pixel::YUVJ420P,
            Pixel::YUVA420P,
            Pixel::NV12,
            Pixel::P010LE,
            Pixel::YUV420P10LE,
            Pixel::YUV420P12LE,
            Pixel::YUV410P,
            Pixel::YUV411P,
            Pixel::YUV422P,
            Pixel::YUV422P10LE,
            Pixel::YUV440P,
            Pixel::YUV444P,
            Pixel::YUV444P10LE,
            Pixel::YUVA444P10LE,
            Pixel::YUV444P16LE,
            Pixel::UYVY422,
            Pixel::GRAY8,
            Pixel::GRAY10LE,
            Pixel::PAL8,
            Pixel::RGB24,
            Pixel::BGRZ,
            Pixel::BGRA,
            Pixel::RGB48LE,
            Pixel::GBRP,
            Pixel::GBRP10LE,
            Pixel::XYZ12LE,
            Pixel::BAYER_RGGB8,
        ];
        let sizes = [(2, 2), (33, 31), (322, 182), (641, 361), (1280, 720)];
        for format in formats {
            for size in sizes {
                for (full_range, crop) in [(false, false), (true, false), (false, true)] {
                    let frame = noise(format, size, crop);
                    assert_eq!((frame.width(), frame.height()), size);
                    let bt709 = uses_bt709(size.1);
                    let want = plain(&frame, full_range, bt709);
                    for threads in [1, 2, 3, 5, MAX_SCALER_THREADS] {
                        let (w, h) = size;
                        let mut scaler =
                            Scaler::new(format, w, h, full_range, bt709, threads).unwrap();
                        for _ in 0..2 {
                            let got = scaler.run(&frame).unwrap();
                            assert!(
                                rows(&got) == rows(&want),
                                "{format:?} {size:?}, {threads} threads, full range \
                                 {full_range}, crop {crop}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn large_pictures_are_converted_on_half_of_the_cores() {
        let uhd = [1, 2, 3, 4, 8, 12, 16, 64].map(|cores| scaler_threads(cores, 3840, 2160));
        assert_eq!(uhd, [1, 1, 1, 2, 4, 6, 8, 8]);
        assert_eq!(scaler_threads(12, 640, 360), 6);
        assert_eq!(scaler_threads(12, 320, 240), 1);

        crate::probe::init();
        let cores = std::thread::available_parallelism().unwrap().get();
        let mut d = hardware();
        d.hw_active = false;
        for (size, threads) in [
            ((1920, 1080), scaler_threads(cores, 1920, 1080)),
            ((160, 90), 1),
        ] {
            let frame = noise(Pixel::YUV420P10LE, size, false);
            d.convert_rgba(&frame).unwrap();
            let ctx = d.scaler.as_ref().unwrap().ctx;
            // SAFETY: the context of the scaler just used.
            assert_eq!(unsafe { (*ctx).threads }, threads as i32);
            d.convert_rgba(&frame).unwrap();
            assert_eq!(d.scaler.as_ref().unwrap().ctx, ctx);
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_calling_thread_has_only_its_share_of_the_work() {
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        if cores < 4 {
            eprintln!("SKIPPED the_calling_thread_has_only_its_share_of_the_work: {cores} cores");
            return;
        }
        crate::probe::init();
        let (w, h) = (3840, 2160);
        let frame = noise(Pixel::YUV420P10LE, (w, h), false);
        // Processor time, which other programs do not lengthen.
        let own = |threads| {
            let mut scaler = Scaler::new(frame.format(), w, h, false, true, threads).unwrap();
            let used = || {
                let mut t = libc::timespec {
                    tv_sec: 0,
                    tv_nsec: 0,
                };
                // SAFETY: `t` is ours to write to.
                let r = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) };
                assert_eq!(r, 0);
                std::time::Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
            };
            let runs = (0..10).map(|_| {
                let before = used();
                scaler.run(&frame).unwrap();
                used() - before
            });
            runs.min().unwrap()
        };
        let (one, eight) = (own(1), own(8));
        assert!(eight * 2 < one, "{eight:?} of {one:?}");
    }

    #[test]
    fn one_thread_converts_where_several_are_refused() {
        crate::probe::init();
        let frame = noise(Pixel::YUV420P10LE, (1280, 720), false);
        // More than FFmpeg allocates room for.
        let threads = i32::MAX as usize;
        assert!(Scaler::open(frame.format(), 1280, 720, false, true, threads).is_err());
        let mut scaler = Scaler::new(frame.format(), 1280, 720, false, true, threads).unwrap();
        // SAFETY: the context of the scaler just made.
        assert_eq!(unsafe { (*scaler.ctx).threads }, 1);
        let got = scaler.run(&frame).unwrap();
        assert!(rows(&got) == rows(&plain(&frame, false, true)));
    }
}
