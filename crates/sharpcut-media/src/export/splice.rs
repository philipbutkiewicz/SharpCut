//! Exact cut without an edit list: the frames from the cut to the next keyframe
//! are re-encoded as one closed GOP, the rest is stream copied.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use ff::format::Pixel;
use ffmpeg_next as ff;

use super::cutplan::{VideoCut, plan_video_cut};
use super::hevc;
use super::index::{StreamIndex, seek_targets};
use super::mux::Muxer;
use super::reshape::set_extradata;
use super::{CancelCheck, CutMode, SnapMode, UnsupportedReason, VideoMethod};
use crate::CodecParameters;
use crate::error::MediaError;
use crate::keyframes::MAX_CONSECUTIVE_ERRORS;
use crate::probe::{Input, open, read_packet};
use crate::time::{Rational, Timestamp};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncoderChoice {
    pub codec: String,
    pub encoder: String,
}

fn raw_params(p: &CodecParameters) -> &ff::ffi::AVCodecParameters {
    // SAFETY: the pointer is valid for as long as `p` is borrowed.
    unsafe { &*p.as_ptr() }
}

fn pixel(format: i32) -> Option<Pixel> {
    use Pixel::*;
    [
        YUV420P,
        YUVJ420P,
        YUV422P,
        YUVJ422P,
        YUV444P,
        YUVJ444P,
        YUV420P10LE,
        YUV422P10LE,
        YUV444P10LE,
    ]
    .into_iter()
    .find(|&p| ff::ffi::AVPixelFormat::from(p) as i32 == format)
}

fn x264_profile(profile: i32) -> Option<&'static str> {
    // The upper bits are constraint flags.
    match profile & 0xff {
        66 => Some("baseline"),
        77 => Some("main"),
        100 => Some("high"),
        110 => Some("high10"),
        122 => Some("high422"),
        244 => Some("high444"),
        _ => None,
    }
}

fn extradata(p: &ff::ffi::AVCodecParameters) -> &[u8] {
    if p.extradata.is_null() {
        &[]
    } else {
        // SAFETY: extradata points at extradata_size bytes owned by the parameters.
        unsafe { std::slice::from_raw_parts(p.extradata, p.extradata_size.max(0) as usize) }
    }
}

/// `None` in the profile list lets x265 pick (8-bit 4:2:2 has no name).
fn x265_profile(profile: i32, format: i32) -> Option<Option<&'static str>> {
    use Pixel::{YUV420P, YUV420P10LE, YUV422P, YUV422P10LE, YUV444P, YUV444P10LE};
    use Pixel::{YUVJ420P, YUVJ422P, YUVJ444P};
    // FF_PROFILE_HEVC_MAIN, _MAIN_10 and _REXT.
    match (profile, pixel(format)?) {
        (1, YUV420P | YUVJ420P) => Some(Some("main")),
        (2, YUV420P | YUV420P10LE) => Some(Some("main10")),
        (4, YUV422P | YUVJ422P) => Some(None),
        (4, YUV422P10LE) => Some(Some("main422-10")),
        (4, YUV444P | YUVJ444P) => Some(Some("main444-8")),
        (4, YUV444P10LE) => Some(Some("main444-10")),
        _ => None,
    }
}

fn hevc_refusal(p: &ff::ffi::AVCodecParameters) -> Option<UnsupportedReason> {
    if hevc::dovi_carries(p) == Some(false) {
        return Some(UnsupportedReason::DynamicHdr);
    }
    let progressive = matches!(
        p.field_order,
        ff::ffi::AVFieldOrder::AV_FIELD_UNKNOWN | ff::ffi::AVFieldOrder::AV_FIELD_PROGRESSIVE
    );
    // The SPS holds 16 bits each way; a rounded aspect ratio would alter the picture.
    let sar = p.sample_aspect_ratio;
    let exact_sar = sar.num <= 0 || sar.den <= 0 || {
        let (mut a, mut b) = (sar.num, sar.den);
        while b != 0 {
            (a, b) = (b, a % b);
        }
        sar.num / a <= 0xffff && sar.den / a <= 0xffff
    };
    let fits = progressive && exact_sar && x265_profile(p.profile, p.format).is_some();
    (!fits).then_some(UnsupportedReason::ParamsCannotMatch)
}

pub fn choose_encoder(src: &CodecParameters) -> Result<EncoderChoice, UnsupportedReason> {
    crate::probe::init();
    let p = raw_params(src);
    let (codec, encoder) = match p.codec_id {
        ff::ffi::AVCodecID::AV_CODEC_ID_H264 => {
            if x264_profile(p.profile).is_none() || pixel(p.format).is_none() {
                return Err(UnsupportedReason::ParamsCannotMatch);
            }
            ("h264", "libx264")
        }
        ff::ffi::AVCodecID::AV_CODEC_ID_HEVC => {
            if let Some(reason) = hevc_refusal(p) {
                return Err(reason);
            }
            ("hevc", "libx265")
        }
        _ => return Err(UnsupportedReason::CodecNotSupported),
    };
    if ff::encoder::find_by_name(encoder).is_none() {
        return Err(UnsupportedReason::NoEncoder);
    }
    Ok(EncoderChoice {
        codec: codec.into(),
        encoder: encoder.into(),
    })
}

/// Why the keyframes this cut depends on cannot be spliced (HEVC).
pub fn join_block(v: &StreamIndex, origin: Timestamp, cut: &VideoCut) -> Option<UnsupportedReason> {
    let block = |i: usize| v.packets.get(i).and_then(|p| p.block);
    block(cut.first_pos).or_else(|| next_key(v, origin, cut).and_then(|(k, _)| block(k)))
}

/// Same count as `VideoMethod::BoundaryReencode`; 0 when nothing is re-encoded.
pub fn boundary_frames(
    v: &StreamIndex,
    origin: Timestamp,
    start: Timestamp,
    end: Timestamp,
) -> u32 {
    let cut = plan_video_cut(
        v,
        origin,
        start,
        end,
        CutMode::Exact,
        SnapMode::Before,
        false,
    );
    match cut.method {
        VideoMethod::BoundaryReencode { frames, .. } => frames,
        _ => 0,
    }
}

/// Segment time `t` in raw stream ticks.
fn raw_ticks(v: &StreamIndex, origin: Timestamp, t: Timestamp) -> i64 {
    origin.rescale(v.time_base).pts + t.rescale(v.time_base).pts
}

/// The first keyframe shown after the cut, where copying takes over.
fn next_key(v: &StreamIndex, origin: Timestamp, cut: &VideoCut) -> Option<(usize, i64)> {
    let from = raw_ticks(v, origin, cut.actual_start);
    let to = raw_ticks(v, origin, cut.display_end);
    v.packets
        .iter()
        .enumerate()
        .skip(cut.first_pos + 1)
        .filter(|(_, p)| p.key)
        .find_map(|(i, p)| p.time().filter(|&t| t > from).map(|t| (i, t)))
        .filter(|&(i, t)| t < to && i < cut.end_pos)
}

/// True when the copy after the re-encoded frames would start on an open-GOP
/// keyframe. It would take its picture order from them and libavcodec would drop
/// frames, so such a cut is refused.
pub fn open_gop_join(v: &StreamIndex, origin: Timestamp, cut: &VideoCut) -> bool {
    next_key(v, origin, cut).is_some_and(|(k, _)| v.packets[k].non_idr)
}

/// What `copy_part` copies after `write_boundary`, given the same start and
/// position. It keeps `actual_start`, so audio and the clock cover the whole
/// part; with nothing left to copy its only video packet is dropped.
pub fn tail_cut(v: &StreamIndex, origin: Timestamp, cut: &VideoCut) -> VideoCut {
    let (first_pos, end_pos, drop) = match next_key(v, origin, cut) {
        Some((k, _)) => (k, cut.end_pos, v.leading(k)),
        None => (cut.first_pos, cut.first_pos + 1, vec![cut.first_pos]),
    };
    VideoCut {
        method: VideoMethod::Copy,
        first_pos,
        end_pos,
        actual_start: cut.actual_start,
        display_end: cut.display_end,
        drop,
    }
}

pub(super) struct Bits<'a> {
    pub data: &'a [u8],
    pub at: usize,
}

impl Bits<'_> {
    pub fn bit(&mut self) -> Option<u32> {
        let byte = *self.data.get(self.at / 8)?;
        let b = (byte >> (7 - self.at % 8)) & 1;
        self.at += 1;
        Some(b as u32)
    }

    pub fn bits(&mut self, n: u32) -> Option<u32> {
        (0..n).try_fold(0, |v, _| Some(v << 1 | self.bit()?))
    }

    pub fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some((1u32 << zeros) - 1 + self.bits(zeros)?)
    }

    fn se(&mut self) -> Option<i64> {
        let v = self.ue()? as i64;
        Some(if v % 2 == 1 { (v + 1) / 2 } else { -v / 2 })
    }
}

/// The NAL without its header byte and emulation prevention bytes.
fn rbsp(nal: &[u8]) -> Vec<u8> {
    unescape(nal.get(1..).unwrap_or(&[]))
}

pub(super) fn unescape(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut zeros = 0;
    for &b in data {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

/// `(id, max_num_ref_frames)` of an H.264 SPS.
fn parse_sps(nal: &[u8]) -> Option<(u32, u32)> {
    let data = rbsp(nal);
    let head = sps_until_size(&mut Bits { data: &data, at: 0 })?;
    Some((head.id, head.refs))
}

pub(super) struct SpsHead {
    id: u32,
    refs: u32,
    /// `ChromaArrayType`.
    pub chroma: u32,
}

/// Leaves `b` at the picture size of an H.264 SPS.
pub(super) fn sps_until_size(b: &mut Bits) -> Option<SpsHead> {
    let mut chroma = 1;
    let profile = b.bits(8)?;
    b.bits(16)?;
    let id = b.ue()?;
    if [100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135].contains(&profile) {
        let format = b.ue()?;
        let separate = format == 3 && b.bit()? == 1;
        chroma = if separate { 0 } else { format };
        b.ue()?;
        b.ue()?;
        b.bit()?;
        if b.bit()? == 1 {
            for i in 0..if format == 3 { 12 } else { 8 } {
                if b.bit()? == 0 {
                    continue;
                }
                let (mut last, mut next) = (8i64, 8i64);
                for _ in 0..if i < 6 { 16 } else { 64 } {
                    if next != 0 {
                        next = (last + b.se()?).rem_euclid(256);
                    }
                    if next != 0 {
                        last = next;
                    }
                }
            }
        }
    }
    b.ue()?;
    match b.ue()? {
        0 => {
            b.ue()?;
        }
        1 => {
            b.bit()?;
            b.se()?;
            b.se()?;
            for _ in 0..b.ue()?.min(256) {
                b.se()?;
            }
        }
        _ => {}
    }
    let refs = b.ue()?;
    b.bit()?;
    Some(SpsHead { id, refs, chroma })
}

pub(super) fn annexb_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i..i + 3] == [0, 0, 1] {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    starts
        .iter()
        .enumerate()
        .map(|(n, &from)| {
            let mut to = starts.get(n + 1).map_or(data.len(), |next| next - 3);
            while to > from && data[to - 1] == 0 {
                to -= 1;
            }
            &data[from..to]
        })
        .filter(|n| !n.is_empty())
        .collect()
}

pub(super) fn prefixed_nals(data: &[u8], size: usize) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + size <= data.len() {
        let len = data[at..at + size]
            .iter()
            .fold(0usize, |v, &b| v << 8 | b as usize);
        at += size;
        let Some(nal) = data.get(at..at.saturating_add(len)) else {
            break;
        };
        if !nal.is_empty() {
            out.push(nal);
        }
        at += len;
    }
    out
}

/// SPS and PPS of the source, and how its packets delimit NAL units.
struct ParamSets {
    /// `None` is Annex B.
    length_size: Option<usize>,
    nals: Vec<Vec<u8>>,
    sps_id: u32,
    refs: u32,
}

/// NALs of an `avcC` or Annex B extradata, and the length prefix size.
pub(super) fn avcc_nals(extradata: &[u8]) -> (Option<usize>, Vec<&[u8]>) {
    let avcc = extradata.len() > 6 && extradata[0] == 1;
    let length_size = avcc.then(|| (extradata[4] & 3) as usize + 1);
    let mut found: Vec<&[u8]> = Vec::new();
    if avcc {
        let mut at = 5;
        for mask in [0x1f, 0xff] {
            let count = extradata.get(at).map_or(0, |c| c & mask);
            at += 1;
            for _ in 0..count {
                let Some(len) = extradata.get(at..at + 2) else {
                    break;
                };
                let len = u16::from_be_bytes([len[0], len[1]]) as usize;
                at += 2;
                found.extend(extradata.get(at..at + len));
                at += len;
            }
        }
        found.retain(|n| !n.is_empty());
    } else {
        found = annexb_nals(extradata);
    }
    (length_size, found)
}

fn param_sets(extradata: &[u8], key: &[u8]) -> Result<ParamSets, MediaError> {
    let (length_size, mut found) = avcc_nals(extradata);
    let is_set = |n: &&[u8]| n.first().is_some_and(|h| matches!(h & 0x1f, 7 | 8));
    found.retain(is_set);
    if found.is_empty() {
        found = match length_size {
            Some(size) => prefixed_nals(key, size),
            None => annexb_nals(key),
        };
        found.retain(is_set);
    }
    let mut used = HashSet::new();
    let mut refs = None;
    for nal in &found {
        if nal[0] & 0x1f == 7 {
            let (id, r) = parse_sps(nal).ok_or(MediaError::Unsupported)?;
            used.insert(id);
            refs.get_or_insert(r);
        } else {
            let data = rbsp(nal);
            used.extend(Bits { data: &data, at: 0 }.ue());
        }
    }
    let refs = refs.ok_or(MediaError::Unsupported)?;
    let sps_id = (1..32)
        .find(|i| !used.contains(i))
        .ok_or(MediaError::Unsupported)?;
    Ok(ParamSets {
        length_size,
        nals: found.into_iter().map(<[u8]>::to_vec).collect(),
        sps_id,
        refs,
    })
}

fn push_nal(out: &mut Vec<u8>, length_size: Option<usize>, nal: &[u8]) -> Result<(), MediaError> {
    match length_size {
        Some(size) => {
            let len = (nal.len() as u64).to_be_bytes();
            if len[..8 - size].iter().any(|&b| b != 0) {
                return Err(MediaError::Unsupported);
            }
            out.extend_from_slice(&len[8 - size..]);
        }
        None => out.extend_from_slice(&[0, 0, 0, 1]),
    }
    out.extend_from_slice(nal);
    Ok(())
}

/// Opens `path` positioned after the packet at `key_pos`, which it returns.
fn open_at(
    path: &Path,
    v: &StreamIndex,
    key_pos: usize,
    cancel: CancelCheck,
) -> Result<(Input, ff::Packet), MediaError> {
    let key = &v.packets[key_pos];
    let time = key.time().ok_or(MediaError::Seek)?;
    let targets = seek_targets(time, v.time_base);
    for target in targets {
        let mut input = open(path)?;
        if let Some(t) = target {
            // SAFETY: the context is open; a bad stream index is reported as an error.
            let r = unsafe {
                ff::ffi::av_seek_frame(
                    input.as_mut_ptr(),
                    v.stream as i32,
                    t,
                    ff::ffi::AVSEEK_FLAG_BACKWARD,
                )
            };
            if r < 0 {
                continue;
            }
        }
        while let Some(p) = read_video(&mut input, v.stream, cancel)? {
            if p.pts() == key.pts && p.size() == key.size as usize {
                return Ok((input, p));
            }
            if p.dts().zip(key.dts).is_some_and(|(d, k)| d > k) {
                break;
            }
        }
    }
    Err(MediaError::Seek)
}

fn read_video(
    input: &mut Input,
    stream: usize,
    cancel: CancelCheck,
) -> Result<Option<ff::Packet>, MediaError> {
    let mut errors = 0u32;
    let mut packet = ff::Packet::empty();
    loop {
        if cancel() {
            return Err(MediaError::Cancelled);
        }
        match read_packet(&mut packet, input) {
            Ok(()) if packet.stream() == stream => return Ok(Some(packet)),
            Ok(()) => errors = 0,
            Err(ff::Error::Eof) => return Ok(None),
            Err(ff::Error::InvalidData) => {
                errors += 1;
                if errors >= MAX_CONSECUTIVE_ERRORS {
                    return Err(MediaError::Io);
                }
            }
            Err(_) => return Err(MediaError::Io),
        }
    }
}

pub(crate) fn is_idr(packet: &[u8], length_size: Option<usize>) -> bool {
    let nals = match length_size {
        Some(size) => prefixed_nals(packet, size),
        None => annexb_nals(packet),
    };
    nals.iter().any(|n| n[0] & 0x1f == 5)
}

/// What the encoder has to match, and how its output joins the source's.
struct Stitch {
    length_size: Option<usize>,
    /// Ahead of the first encoded picture.
    lead: Vec<Vec<u8>>,
    codec: Codec,
}

enum Codec {
    H264 {
        sps_id: u32,
        refs: u32,
    },
    Hevc {
        ids: hevc::Ids,
        high_tier: bool,
        dovi: bool,
    },
}

fn open_encoder(
    src: &CodecParameters,
    tb: Rational,
    frame_ticks: i64,
    codec: &Codec,
    choice: &EncoderChoice,
) -> Result<ff::encoder::video::Encoder, MediaError> {
    let p = raw_params(src);
    let found = ff::encoder::find_by_name(&choice.encoder).ok_or(MediaError::Unsupported)?;
    let mut enc = ff::codec::context::Context::new_with_codec(found)
        .encoder()
        .video()
        .map_err(|_| MediaError::Unsupported)?;
    enc.set_width(p.width.max(0) as u32);
    enc.set_height(p.height.max(0) as u32);
    enc.set_format(pixel(p.format).ok_or(MediaError::Unsupported)?);
    enc.set_time_base(ff::Rational::new(tb.num, tb.den));
    if p.framerate.num > 0 && p.framerate.den > 0 {
        enc.set_frame_rate(Some(ff::Rational::new(p.framerate.num, p.framerate.den)));
    } else if matches!(codec, Codec::Hevc { .. }) && frame_ticks > 0 && tb.num > 0 {
        // Without it x265 takes the time base for the rate and refuses the level.
        let ticks = i32::try_from(frame_ticks).unwrap_or(i32::MAX);
        let mut rate = ff::Rational::new(tb.den, ticks.saturating_mul(tb.num));
        rate = rate.reduce();
        enc.set_frame_rate(Some(rate));
    }
    let interlaced = !matches!(
        p.field_order,
        ff::ffi::AVFieldOrder::AV_FIELD_UNKNOWN | ff::ffi::AVFieldOrder::AV_FIELD_PROGRESSIVE
    );
    // SAFETY: the context is not opened yet; only plain fields are written.
    unsafe {
        let c = enc.as_mut_ptr();
        (*c).sample_aspect_ratio = p.sample_aspect_ratio;
        (*c).color_range = p.color_range;
        (*c).color_primaries = p.color_primaries;
        (*c).color_trc = p.color_trc;
        (*c).colorspace = p.color_space;
        (*c).chroma_sample_location = p.chroma_location;
        (*c).field_order = p.field_order;
        if interlaced {
            (*c).flags |= (ff::ffi::AV_CODEC_FLAG_INTERLACED_DCT
                | ff::ffi::AV_CODEC_FLAG_INTERLACED_ME) as i32;
        }
        if matches!(codec, Codec::Hevc { .. }) {
            (*c).flags |= ff::ffi::AV_CODEC_FLAG_GLOBAL_HEADER as i32;
        }
    }
    let mut opts = ff::Dictionary::new();
    opts.set("crf", "14");
    match codec {
        Codec::H264 { sps_id, refs } => {
            let mut x264 = format!(
                "sps-id={sps_id}:ref={}:bframes={}:b-adapt=0:keyint=infinite:scenecut=0",
                refs.clamp(&1, &16),
                p.video_delay.clamp(0, 2)
            );
            if p.level > 0 {
                x264.push_str(&format!(":level={}", p.level));
            }
            opts.set(
                "profile",
                x264_profile(p.profile).ok_or(MediaError::Unsupported)?,
            );
            opts.set("x264-params", &x264);
        }
        Codec::Hevc { high_tier, .. } => {
            let mut x265 = format!(
                "bframes=0:ref=1:keyint=-1:scenecut=0:open-gop=0:repeat-headers=0:info=0:\
                 log-level=error:high-tier={}",
                u8::from(*high_tier)
            );
            // level_idc is 30 times the level, x265 wants 10 times.
            if p.level > 0 {
                x265.push_str(&format!(":level-idc={}", p.level / 3));
            }
            let profile = x265_profile(p.profile, p.format).ok_or(MediaError::Unsupported)?;
            if let Some(profile) = profile {
                opts.set("profile", profile);
            }
            opts.set("x265-params", &x265);
        }
    }
    enc.open_with(opts).map_err(|_| MediaError::Unsupported)
}

/// The encoder for the boundary of a source, given its first keyframe packet.
fn prepare(
    params: &CodecParameters,
    key: &ff::Packet,
    tb: Rational,
    choice: &EncoderChoice,
) -> Result<(Stitch, ff::encoder::video::Encoder), MediaError> {
    let p = raw_params(params);
    let (frame_ticks, key) = (key.duration(), key.data().unwrap_or(&[]));
    if p.codec_id != ff::ffi::AVCodecID::AV_CODEC_ID_HEVC {
        let sets = param_sets(extradata(p), key)?;
        let codec = Codec::H264 {
            sps_id: sets.sps_id,
            refs: sets.refs,
        };
        let encoder = open_encoder(params, tb, frame_ticks, &codec, choice)?;
        let stitch = Stitch {
            length_size: sets.length_size,
            // For an Annex B result.
            lead: sets.nals,
            codec,
        };
        return Ok((stitch, encoder));
    }
    let info = hevc::source_info(extradata(p), key)?;
    let codec = Codec::Hevc {
        ids: info.ids,
        high_tier: info.high_tier,
        dovi: hevc::dovi_carries(p) == Some(true),
    };
    let encoder = open_encoder(params, tb, frame_ticks, &codec, choice)?;
    // SAFETY: the encoder is open and owns extradata_size bytes of headers.
    let headers = unsafe {
        let c = encoder.as_ptr();
        if (*c).extradata.is_null() {
            return Err(MediaError::Unsupported);
        }
        std::slice::from_raw_parts((*c).extradata, (*c).extradata_size.max(0) as usize)
    };
    let mut lead = Vec::new();
    for nal in annexb_nals(headers) {
        // VPS, SPS and PPS only: x265 adds an SEI describing itself.
        if (32..=34).contains(&((nal[0] >> 1) & 0x3f)) {
            lead.push(info.ids.apply(nal)?);
        }
    }
    lead.extend(info.hdr_sei);
    let stitch = Stitch {
        length_size: info.length_size,
        lead,
        codec,
    };
    Ok((stitch, encoder))
}

/// Adds the parameter sets `write_boundary` will use to `params`, the video
/// parameters of the output. The muxers then list them in the sample entry,
/// which MP4 `hvc1` readers need. H.264 needs nothing.
pub fn add_parameter_sets(
    src: &Path,
    v: &StreamIndex,
    cut: &VideoCut,
    choice: &EncoderChoice,
    params: &mut CodecParameters,
    cancel: CancelCheck,
) -> Result<(), MediaError> {
    if raw_params(params).codec_id != ff::ffi::AVCodecID::AV_CODEC_ID_HEVC {
        return Ok(());
    }
    let (input, first) = open_at(src, v, cut.first_pos, cancel)?;
    let source = input
        .stream(v.stream)
        .ok_or(MediaError::Unsupported)?
        .parameters();
    let (stitch, _) = prepare(&source, &first, v.time_base, choice)?;
    let merged = hevc::with_sets(extradata(raw_params(params)), &stitch.lead);
    // SAFETY: the parameters own their extradata.
    unsafe { set_extradata(params.as_mut_ptr(), &merged) }
}

/// HDR Vivid has no carry-over.
fn has_vivid(frame: &ff::frame::Video) -> bool {
    let kind = ff::ffi::AVFrameSideDataType::AV_FRAME_DATA_DYNAMIC_HDR_VIVID;
    // SAFETY: the frame is valid; this only looks the entry up.
    unsafe { !ff::ffi::av_frame_get_side_data(frame.as_ptr(), kind).is_null() }
}

/// The NAL units are copied from the source; the encoder must not write its own.
fn strip_dynamic(frame: &mut ff::frame::Video) {
    use ff::ffi::AVFrameSideDataType::*;
    for kind in [
        AV_FRAME_DATA_DYNAMIC_HDR_PLUS,
        AV_FRAME_DATA_DOVI_RPU_BUFFER,
        AV_FRAME_DATA_DOVI_METADATA,
    ] {
        // SAFETY: the frame is valid and ours to modify.
        unsafe { ff::ffi::av_frame_remove_side_data(frame.as_mut_ptr(), kind) };
    }
}

/// Dynamic metadata of the source packets read so far, by presentation time.
#[derive(Default)]
struct Carried {
    by_pts: HashMap<i64, hevc::Dynamic>,
    any: bool,
}

impl Carried {
    fn read(&mut self, packet: &ff::Packet, stitch: &Stitch) -> Result<(), MediaError> {
        let Codec::Hevc { dovi, .. } = stitch.codec else {
            return Ok(());
        };
        let data = packet.data().unwrap_or(&[]);
        let found = hevc::dynamic(data, stitch.length_size, dovi).ok_or(MediaError::Unsupported)?;
        self.any |= !found.is_empty();
        match packet.pts() {
            Some(t) => {
                // Two pictures at one time cannot be told apart.
                if self
                    .by_pts
                    .insert(t, found)
                    .is_some_and(|old| !old.is_empty())
                {
                    return Err(MediaError::Unsupported);
                }
            }
            None if !found.is_empty() => return Err(MediaError::Unsupported),
            None => {}
        }
        Ok(())
    }

    fn take(&mut self, pts: i64) -> Result<hevc::Dynamic, MediaError> {
        match self.by_pts.remove(&pts) {
            Some(found) => Ok(found),
            None if self.any => Err(MediaError::Unsupported),
            None => Ok(hevc::Dynamic::default()),
        }
    }
}

struct Encode<'a, 'm> {
    encoder: ff::encoder::video::Encoder,
    stitch: Stitch,
    out: &'m mut Muxer,
    stream: usize,
    tb: Rational,
    /// Display time and duration of every frame to encode, ascending.
    frames: &'a [(i64, i64)],
    sent: usize,
    shift: i64,
    delay: i64,
    headers_written: bool,
    bytes: u64,
    carried: Carried,
    /// Metadata of the frames inside the encoder.
    pending: HashMap<i64, hevc::Dynamic>,
}

impl Encode<'_, '_> {
    fn frame(&mut self, frame: &mut ff::frame::Video) -> Result<(), MediaError> {
        let Some(t) = frame.pts() else {
            return Ok(());
        };
        if self.frames.get(self.sent).is_none_or(|f| t < f.0) {
            return Ok(());
        }
        if frame.format() != self.encoder.format()
            || frame.width() != self.encoder.width()
            || frame.height() != self.encoder.height()
        {
            return Err(MediaError::Unsupported);
        }
        // A frame the decoder never produced must not pass silently.
        if t != self.frames[self.sent].0 {
            return Err(MediaError::Decode);
        }
        if matches!(self.stitch.codec, Codec::Hevc { .. }) {
            if has_vivid(frame) {
                return Err(MediaError::Unsupported);
            }
            self.pending.insert(t, self.carried.take(t)?);
            strip_dynamic(frame);
        }
        self.sent += 1;
        // No B-frames are made; `bframes` only declares the source's reorder depth,
        // without which Matroska readers guess wrong dts for the copied B-frames.
        frame.set_kind(if self.sent == 1 {
            ff::picture::Type::I
        } else {
            ff::picture::Type::P
        });
        self.encoder
            .send_frame(frame)
            .map_err(|_| MediaError::Unsupported)?;
        self.drain()
    }

    fn drain(&mut self) -> Result<(), MediaError> {
        let mut packet = ff::Packet::empty();
        while self.encoder.receive_packet(&mut packet).is_ok() {
            let (Some(pts), Some(data)) = (packet.pts(), packet.data()) else {
                continue;
            };
            let mut joined = Vec::with_capacity(data.len() + 128);
            let size = self.stitch.length_size;
            if !self.headers_written {
                for nal in &self.stitch.lead {
                    push_nal(&mut joined, size, nal)?;
                }
                self.headers_written = true;
            }
            let mut dynamic = self.pending.remove(&pts).unwrap_or_default();
            for nal in annexb_nals(data) {
                match &self.stitch.codec {
                    Codec::H264 { .. } => push_nal(&mut joined, size, nal)?,
                    Codec::Hevc { ids, .. } => {
                        // Ahead of the first slice.
                        if (nal[0] >> 1) & 0x3f < 32
                            && let Some(sei) = dynamic.hdr10_plus.take()
                        {
                            push_nal(&mut joined, size, &sei)?;
                        }
                        push_nal(&mut joined, size, &ids.apply(nal)?)?;
                    }
                }
            }
            let last = self.frames.last().is_some_and(|f| f.0 == pts);
            let mut tail: Vec<&[u8]> = dynamic.rpu.iter().map(Vec::as_slice).collect();
            if last && matches!(self.stitch.codec, Codec::Hevc { .. }) {
                // libav only reads an RPU that ends the access unit, but its
                // MPEG-TS parser starts the next one at the end of sequence.
                let at = if self.out.is_mpegts() { tail.len() } else { 0 };
                tail.insert(at, &hevc::EOS);
            }
            for nal in tail {
                push_nal(&mut joined, size, nal)?;
            }
            let duration = self
                .frames
                .binary_search_by_key(&pts, |f| f.0)
                .map_or(0, |i| self.frames[i].1);
            let mut out = ff::Packet::copy(&joined);
            out.set_pts(Some(pts + self.shift));
            out.set_dts(Some(pts + self.shift - self.delay));
            out.set_duration(duration);
            if packet.is_key() {
                out.set_flags(ff::codec::packet::Flags::KEY);
            }
            self.bytes += joined.len() as u64;
            self.out.write(self.stream, out, self.tb)?;
        }
        Ok(())
    }
}

/// Re-encodes `[cut.actual_start, next keyframe)` to `out`, starting at
/// `position` on the output timeline. Copy the rest with [`tail_cut`].
#[allow(clippy::too_many_arguments)]
pub fn write_boundary(
    src: &Path,
    v: &StreamIndex,
    origin: Timestamp,
    cut: &VideoCut,
    choice: &EncoderChoice,
    out: &mut Muxer,
    position: Timestamp,
    cancel: CancelCheck,
) -> Result<u64, MediaError> {
    let tb = v.time_base;
    if cut.first_pos >= cut.end_pos || cut.end_pos > v.packets.len() {
        return Err(MediaError::Unsupported);
    }
    if open_gop_join(v, origin, cut) || join_block(v, origin, cut).is_some() {
        return Err(MediaError::Unsupported);
    }
    let from = raw_ticks(v, origin, cut.actual_start);
    let key = next_key(v, origin, cut);
    let to = key.map_or_else(|| raw_ticks(v, origin, cut.display_end), |k| k.1);

    let mut shown: Vec<(i64, i64)> = v.packets[cut.first_pos..]
        .iter()
        .filter(|p| !p.discard)
        .filter_map(|p| p.time().map(|t| (t, p.duration)))
        .filter(|&(t, _)| t >= from && t < to)
        .collect();
    shown.sort_unstable();
    shown.dedup_by_key(|f| f.0);
    for i in 0..shown.len() {
        shown[i].1 = match shown.get(i + 1) {
            Some(next) => next.0 - shown[i].0,
            None => shown[i].1.min(to - shown[i].0),
        };
    }
    if shown.is_empty() {
        return Err(MediaError::Unsupported);
    }
    // Decode order: everything needed is at or before the last packet shown in range.
    let decode_end = v
        .packets
        .iter()
        .rposition(|p| p.time().is_some_and(|t| t < to))
        .map_or(cut.first_pos, |i| i + 1);

    // The copied keyframe's reorder delay, so dts carries on from ours into it.
    let reorder = &v.packets[key.map_or(cut.first_pos, |k| k.0)];
    let delay = reorder
        .pts
        .zip(reorder.dts)
        .map_or(0, |(p, d)| (p - d).max(0));

    let (mut input, first) = open_at(src, v, cut.first_pos, cancel)?;
    let params = input
        .stream(v.stream)
        .ok_or(MediaError::Unsupported)?
        .parameters();
    let (stitch, encoder) = prepare(&params, &first, tb, choice)?;

    let mut context = ff::codec::context::Context::from_parameters(params.clone())
        .map_err(|_| MediaError::Decode)?;
    context.set_threading(ff::threading::Config {
        kind: ff::threading::Type::Frame,
        count: 0,
    });
    let mut decoder = context.decoder().video().map_err(|_| MediaError::Decode)?;
    crate::crop::cut_exactly(&mut decoder);

    let mut encode = Encode {
        encoder,
        stitch,
        out,
        stream: v.stream,
        tb,
        frames: &shown,
        sent: 0,
        shift: position.rescale(tb).pts - from,
        delay,
        headers_written: false,
        bytes: 0,
        carried: Carried::default(),
        pending: HashMap::new(),
    };

    let mut frame = ff::frame::Video::empty();
    let mut next = Some(first);
    let mut fed = cut.first_pos;
    let mut errors = 0u32;
    while fed < decode_end {
        let packet = match next.take() {
            Some(p) => p,
            None => match read_video(&mut input, v.stream, cancel)? {
                Some(p) => p,
                None => break,
            },
        };
        fed += 1;
        encode.carried.read(&packet, &encode.stitch)?;
        match decoder.send_packet(&packet) {
            Ok(()) => errors = 0,
            Err(ff::Error::InvalidData) if errors < MAX_CONSECUTIVE_ERRORS => errors += 1,
            Err(_) => return Err(MediaError::Decode),
        }
        while decoder.receive_frame(&mut frame).is_ok() {
            if cancel() {
                return Err(MediaError::Cancelled);
            }
            let time = frame.timestamp();
            frame.set_pts(time);
            encode.frame(&mut frame)?;
        }
    }
    decoder.send_eof().map_err(|_| MediaError::Decode)?;
    while decoder.receive_frame(&mut frame).is_ok() {
        if cancel() {
            return Err(MediaError::Cancelled);
        }
        let time = frame.timestamp();
        frame.set_pts(time);
        encode.frame(&mut frame)?;
    }
    if encode.sent != shown.len() {
        return Err(MediaError::Decode);
    }
    if cancel() {
        return Err(MediaError::Cancelled);
    }
    encode
        .encoder
        .send_eof()
        .map_err(|_| MediaError::Unsupported)?;
    encode.drain()?;
    Ok(encode.bytes)
}
