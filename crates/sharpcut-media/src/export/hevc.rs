//! The HEVC bitstream work of a boundary re-encode.
//!
//! x265 numbers its parameter sets 0, as almost every source does. Ours are
//! renumbered to ids the source does not use, so both stay valid side by side:
//! in the sample entry, and when a player seeks across the join.

use ffmpeg_next as ff;

use super::UnsupportedReason;
use super::splice::{Bits, annexb_nals, prefixed_nals, unescape};
use crate::error::MediaError;

pub(super) const VPS: u8 = 32;
pub(super) const SPS: u8 = 33;
const PPS: u8 = 34;
pub(super) const SEI: u8 = 39;
const DV_RPU: u8 = 62;
const DV_ENHANCEMENT: u8 = 63;

/// End of sequence: makes the copied CRA after it start afresh, so that open-GOP
/// sources keep their picture order.
pub(super) const EOS: [u8; 2] = [36 << 1, 1];

pub(super) fn kind(nal: &[u8]) -> u8 {
    nal.first().map_or(0xff, |h| (h >> 1) & 0x3f)
}

pub(super) fn layer(nal: &[u8]) -> u8 {
    match nal {
        [a, b, ..] => (a & 1) << 5 | b >> 3,
        _ => 0,
    }
}

fn payload(nal: &[u8]) -> Vec<u8> {
    unescape(nal.get(2..).unwrap_or(&[]))
}

/// `payload` behind `header`, with emulation prevention.
pub(super) fn escaped(header: &[u8], payload: &[u8]) -> Vec<u8> {
    let mut out = header.to_vec();
    let mut zeros = 0;
    for &b in payload {
        if zeros >= 2 && b <= 3 {
            out.push(3);
            zeros = 0;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

#[derive(Default)]
pub(super) struct Writer {
    data: Vec<u8>,
    bits: usize,
}

impl Writer {
    fn bit(&mut self, b: u32) {
        if self.bits.is_multiple_of(8) {
            self.data.push(0);
        }
        if let Some(last) = self.data.last_mut() {
            *last |= ((b & 1) as u8) << (7 - self.bits % 8);
        }
        self.bits += 1;
    }

    pub(super) fn bits(&mut self, v: u32, n: u32) {
        for i in (0..n).rev() {
            self.bit(v >> i);
        }
    }

    pub(super) fn ue(&mut self, v: u32) {
        let v = v + 1;
        let len = 32 - v.leading_zeros();
        self.bits(0, len - 1);
        self.bits(v, len);
    }

    pub(super) fn copy(&mut self, from: &mut Bits, until: usize) {
        while from.at < until {
            let Some(b) = from.bit() else { break };
            self.bit(b);
        }
    }

    /// Stop bit and alignment.
    pub(super) fn close(mut self) -> Vec<u8> {
        self.bit(1);
        self.data
    }
}

/// Position of the stop bit.
pub(super) fn stop_bit(data: &[u8]) -> Option<usize> {
    let (i, b) = data.iter().enumerate().rev().find(|(_, b)| **b != 0)?;
    Some(i * 8 + 7 - b.trailing_zeros() as usize)
}

fn skip(b: &mut Bits, n: usize) {
    b.at += n;
}

/// Skips `profile_tier_level` and returns the general tier flag.
fn profile_tier_level(b: &mut Bits, sub_layers: u32) -> Option<bool> {
    skip(b, 2);
    let high = b.bit()? == 1;
    skip(b, 85 + 8);
    let mut present = Vec::new();
    for _ in 0..sub_layers {
        present.push((b.bit()? == 1, b.bit()? == 1));
    }
    if sub_layers > 0 {
        skip(b, 2 * (8 - sub_layers as usize));
    }
    for (profile, level) in present {
        skip(b, if profile { 88 } else { 0 } + if level { 8 } else { 0 });
    }
    Some(high)
}

/// `(sps id, high tier)`, leaving `b` after the id.
pub(super) fn sps_head(b: &mut Bits) -> Option<(u32, bool)> {
    skip(b, 4);
    let sub_layers = b.bits(3)?;
    skip(b, 1);
    let high = profile_tier_level(b, sub_layers)?;
    Some((b.ue()?, high))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Ids {
    vps: u32,
    sps: u32,
    /// 15..31: nine bits where x265's 0 takes one, so a slice header grows by
    /// exactly one byte and its data stays aligned.
    pps: u32,
}

impl Ids {
    fn vps(&self, nal: &[u8]) -> Option<Vec<u8>> {
        let mut data = payload(nal);
        let first = data.first_mut()?;
        *first = (self.vps as u8) << 4 | (*first & 0x0f);
        Some(escaped(&nal[..2], &data))
    }

    fn sps(&self, nal: &[u8]) -> Option<Vec<u8>> {
        let data = payload(nal);
        let end = stop_bit(&data)?;
        let mut b = Bits { data: &data, at: 0 };
        sps_head(&mut b)?;
        let after = b.at;
        let mut id_at = Bits { data: &data, at: 0 };
        skip(&mut id_at, 4);
        let sub_layers = id_at.bits(3)?;
        skip(&mut id_at, 1);
        profile_tier_level(&mut id_at, sub_layers)?;
        let mut w = Writer::default();
        w.bits(self.vps, 4);
        let mut b = Bits { data: &data, at: 4 };
        w.copy(&mut b, id_at.at);
        w.ue(self.sps);
        b.at = after;
        w.copy(&mut b, end);
        Some(escaped(&nal[..2], &w.close()))
    }

    fn pps(&self, nal: &[u8]) -> Option<Vec<u8>> {
        let data = payload(nal);
        let end = stop_bit(&data)?;
        let mut b = Bits { data: &data, at: 0 };
        b.ue()?;
        b.ue()?;
        let mut w = Writer::default();
        w.ue(self.pps);
        w.ue(self.sps);
        w.copy(&mut b, end);
        Some(escaped(&nal[..2], &w.close()))
    }

    fn slice(&self, nal: &[u8]) -> Option<Vec<u8>> {
        let data = payload(nal);
        let mut b = Bits { data: &data, at: 0 };
        // first_slice_segment_in_pic_flag, and no_output_of_prior_pics_flag on IRAPs.
        let flags = if (16..=23).contains(&kind(nal)) { 2 } else { 1 };
        skip(&mut b, flags);
        if b.ue()? != 0 {
            return None;
        }
        let mut w = Writer::default();
        let mut head = Bits { data: &data, at: 0 };
        w.copy(&mut head, flags);
        w.ue(self.pps);
        w.copy(&mut b, data.len() * 8);
        Some(escaped(&nal[..2], &w.data))
    }

    /// An x265 NAL under our ids.
    pub(super) fn apply(&self, nal: &[u8]) -> Result<Vec<u8>, MediaError> {
        match kind(nal) {
            VPS => self.vps(nal),
            SPS => self.sps(nal),
            PPS => self.pps(nal),
            0..=31 => self.slice(nal),
            _ => Some(nal.to_vec()),
        }
        .ok_or(MediaError::Unsupported)
    }
}

/// NALs of an `hvcC` or Annex B extradata, and the length prefix size.
pub(super) fn extradata_nals(extradata: &[u8]) -> (Option<usize>, Vec<&[u8]>) {
    if !is_hvcc(extradata) {
        return (None, annexb_nals(extradata));
    }
    let mut nals = Vec::new();
    for (_, list) in hvcc_arrays(extradata) {
        nals.extend(list);
    }
    (Some((extradata[21] & 3) as usize + 1), nals)
}

fn is_hvcc(extradata: &[u8]) -> bool {
    extradata.len() > 22 && !extradata.starts_with(&[0, 0, 1]) && !extradata.starts_with(&[0, 0, 0])
}

/// `(array header byte, NALs)` of an `hvcC`.
fn hvcc_arrays(data: &[u8]) -> Vec<(u8, Vec<&[u8]>)> {
    let u16_at = |at: usize| {
        data.get(at..at + 2)
            .map(|v| u16::from_be_bytes([v[0], v[1]]) as usize)
    };
    let mut out = Vec::new();
    let mut at = 23;
    for _ in 0..data.get(22).copied().unwrap_or(0) {
        let (Some(&head), Some(count)) = (data.get(at), u16_at(at + 1)) else {
            break;
        };
        at += 3;
        let mut list = Vec::new();
        for _ in 0..count {
            let Some(nal) = u16_at(at).and_then(|len| data.get(at + 2..at + 2 + len)) else {
                break;
            };
            list.push(nal);
            at += 2 + nal.len();
        }
        out.push((head, list));
    }
    out
}

/// `extradata` with the parameter sets of `sets` added, in its own framing.
pub(super) fn with_sets(extradata: &[u8], sets: &[Vec<u8>]) -> Vec<u8> {
    let new = |have: &[&[u8]], n: &Vec<u8>| !have.contains(&n.as_slice());
    let sets = sets.iter().filter(|n| matches!(kind(n), VPS..=PPS));
    if !is_hvcc(extradata) {
        let have = annexb_nals(extradata);
        let mut out = extradata.to_vec();
        for n in sets.filter(|n| new(&have, n)) {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(n);
        }
        return out;
    }
    let mut arrays = hvcc_arrays(extradata);
    for n in sets {
        match arrays.iter_mut().find(|(h, _)| h & 0x3f == kind(n)) {
            Some((_, list)) if new(list, n) => list.push(n),
            Some(_) => {}
            None => arrays.push((kind(n), vec![n])),
        }
    }
    arrays.sort_by_key(|(h, _)| h & 0x3f);
    let mut out = extradata[..22].to_vec();
    out.push(arrays.len() as u8);
    for (head, list) in arrays {
        out.push(head);
        out.extend_from_slice(&(list.len() as u16).to_be_bytes());
        for n in list {
            out.extend_from_slice(&(n.len() as u16).to_be_bytes());
            out.extend_from_slice(n);
        }
    }
    out
}

/// `(type, payload)` of each message in an SEI NAL.
fn sei_messages(nal: &[u8]) -> Vec<(u32, Vec<u8>)> {
    messages(&payload(nal))
}

fn messages(data: &[u8]) -> Vec<(u32, Vec<u8>)> {
    let mut out = Vec::new();
    let mut at = 0;
    let number = |at: &mut usize| {
        let mut n = 0u32;
        loop {
            let b = *data.get(*at)?;
            *at += 1;
            n = n.saturating_add(b as u32);
            if b != 0xff {
                return Some(n);
            }
        }
    };
    // The last byte is the stop bit.
    while at + 1 < data.len() {
        let (Some(kind), Some(size)) = (number(&mut at), number(&mut at)) else {
            break;
        };
        let Some(body) = data.get(at..at.saturating_add(size as usize)) else {
            break;
        };
        out.push((kind, body.to_vec()));
        at += size as usize;
    }
    out
}

/// One SEI NAL with the source's static HDR messages, if it has any.
fn static_hdr(nals: &[&[u8]]) -> Option<Vec<u8>> {
    // Mastering display, content light level, alternative transfer, ambient light.
    const KEEP: [u32; 4] = [137, 144, 147, 148];
    let mut kept: Vec<(u32, Vec<u8>)> = Vec::new();
    for nal in nals.iter().filter(|n| kind(n) == SEI) {
        for (kind, body) in sei_messages(nal) {
            if KEEP.contains(&kind) && !kept.iter().any(|k| k.0 == kind) {
                kept.push((kind, body));
            }
        }
    }
    (!kept.is_empty()).then(|| sei_nal(kept))
}

fn sei_nal(messages: Vec<(u32, Vec<u8>)>) -> Vec<u8> {
    escaped(&[SEI << 1, 1], &sei_payload(messages))
}

fn sei_payload(messages: Vec<(u32, Vec<u8>)>) -> Vec<u8> {
    let mut data = Vec::new();
    for (kind, body) in messages {
        for mut n in [kind as usize, body.len()] {
            while n >= 255 {
                data.push(0xff);
                n -= 255;
            }
            data.push(n as u8);
        }
        data.extend(body);
    }
    data.push(0x80);
    data
}

/// An SEI NAL of either codec without its messages of this type; empty if there are no others.
/// None if it has none of them, or cannot be read to its end.
pub(super) fn without_sei(nal: &[u8], header: usize, kind: u32) -> Option<Vec<u8>> {
    let mut data = unescape(nal.get(header..)?);
    data.truncate(data.iter().rposition(|&b| b != 0)? + 1);
    let mut kept = messages(&data);
    if sei_payload(kept.clone()) != data {
        return None;
    }
    let all = kept.len();
    kept.retain(|m| m.0 != kind);
    if kept.len() == all {
        None
    } else if kept.is_empty() {
        Some(Vec::new())
    } else {
        Some(escaped(&nal[..header], &sei_payload(kept)))
    }
}

/// HDR10+: ITU-T T.35, USA, Samsung, provider oriented code 1, application 4.
fn is_hdr10_plus(kind: u32, body: &[u8]) -> bool {
    kind == 4 && body.starts_with(&[0xb5, 0x00, 0x3c, 0x00, 0x01, 0x04])
}

/// Whether the RPUs of a stream with this Dolby Vision record can be moved to
/// re-encoded frames: profile 8, one layer, no metadata compression. `None`
/// without a record.
pub(super) fn dovi_carries(p: &ff::ffi::AVCodecParameters) -> Option<bool> {
    // AVDOVIDecoderConfigurationRecord, one byte per field: version (2),
    // profile, level, RPU, EL and BL flags, compatibility id, compression.
    Some(
        matches!(dovi_record(p)?, [_, _, 8, _, 1, 0, 1, _, rest @ ..]
        if rest.first().is_none_or(|&c| c == 0)),
    )
}

/// The Dolby Vision configuration record in the stream's side data.
pub(super) fn dovi_record(p: &ff::ffi::AVCodecParameters) -> Option<&[u8]> {
    (0..p.nb_coded_side_data.max(0) as usize).find_map(|i| {
        // SAFETY: the array holds nb_coded_side_data entries of `size` bytes each.
        unsafe {
            let d = &*p.coded_side_data.add(i);
            (d.type_ == ff::ffi::AVPacketSideDataType::AV_PKT_DATA_DOVI_CONF).then(|| {
                if d.data.is_null() {
                    &[]
                } else {
                    std::slice::from_raw_parts(d.data, d.size)
                }
            })
        }
    })
}

/// False for an RPU that leans on an earlier one, which a cut may remove.
fn rpu_stands_alone(nal: &[u8]) -> bool {
    let data = payload(nal);
    let mut b = Bits { data: &data, at: 0 };
    let check = |b: &mut Bits| {
        // NAL prefix 25, type 2.
        if b.bits(8)? != 0x19 || b.bits(6)? != 2 {
            return None;
        }
        let format = b.bits(11)?;
        skip(b, 8);
        // Without sequence info the previous RPU's applies.
        if b.bit()? != 1 {
            return None;
        }
        skip(b, 1);
        match b.bits(2)? {
            0 => {
                b.ue()?;
            }
            1 => {}
            _ => return None,
        }
        skip(b, 3);
        if format & 0x700 == 0 {
            for _ in 0..3 {
                b.ue()?;
            }
            skip(b, 1);
            // 1 is compressed display metadata, which refers back.
            if b.bits(3)? != 0 {
                return None;
            }
            skip(b, 2);
        }
        skip(b, 1);
        // use_prev_vdr_rpu_flag
        Some(b.bit()? == 0)
    };
    check(&mut b) == Some(true)
}

/// The metadata of one source picture, as NAL units.
#[derive(Default, PartialEq, Eq)]
pub(super) struct Dynamic {
    /// Goes ahead of the slices.
    pub hdr10_plus: Option<Vec<u8>>,
    /// Goes after them.
    pub rpu: Option<Vec<u8>>,
}

impl Dynamic {
    pub(super) fn is_empty(&self) -> bool {
        self.hdr10_plus.is_none() && self.rpu.is_none()
    }
}

/// `None` when the access unit holds metadata a re-encode cannot take along.
pub(super) fn dynamic(packet: &[u8], length_size: Option<usize>, dovi: bool) -> Option<Dynamic> {
    let mut out = Dynamic::default();
    let mut plus = Vec::new();
    for nal in packet_nals(packet, length_size) {
        match kind(nal) {
            DV_ENHANCEMENT => return None,
            DV_RPU => {
                if !dovi || out.rpu.is_some() || !rpu_stands_alone(nal) {
                    return None;
                }
                out.rpu = Some(nal.to_vec());
            }
            SEI => plus.extend(
                sei_messages(nal)
                    .into_iter()
                    .filter(|(kind, body)| is_hdr10_plus(*kind, body)),
            ),
            _ => {}
        }
    }
    out.hdr10_plus = (!plus.is_empty()).then(|| sei_nal(plus));
    Some(out)
}

fn packet_nals(packet: &[u8], length_size: Option<usize>) -> Vec<&[u8]> {
    match length_size {
        Some(size) => prefixed_nals(packet, size),
        None => annexb_nals(packet),
    }
}

/// Why a splice cannot use the GOP starting with this keyframe packet. `dovi`
/// is [`dovi_carries`] of its stream.
pub(super) fn keyframe_block(
    packet: &[u8],
    length_size: Option<usize>,
    dovi: bool,
) -> Option<UnsupportedReason> {
    let nals = packet_nals(packet, length_size);
    if dynamic(packet, length_size, dovi).is_none() {
        Some(UnsupportedReason::DynamicHdr)
    } else if nals.iter().any(|n| kind(n) < 32 && layer(n) > 0) {
        Some(UnsupportedReason::Multiview)
    } else if !nals.iter().any(|n| (16..=23).contains(&kind(n))) {
        Some(UnsupportedReason::NoCleanStart)
    } else {
        None
    }
}

/// Length prefix size of a source's packets; `None` is Annex B.
pub(super) fn length_size(extradata: &[u8]) -> Option<usize> {
    extradata_nals(extradata).0
}

/// What the re-encode takes from the source.
pub(super) struct SourceInfo {
    pub length_size: Option<usize>,
    pub ids: Ids,
    pub high_tier: bool,
    pub hdr_sei: Option<Vec<u8>>,
}

pub(super) fn source_info(extradata: &[u8], key: &[u8]) -> Result<SourceInfo, MediaError> {
    let (length_size, mut nals) = extradata_nals(extradata);
    nals.extend(packet_nals(key, length_size));
    let (mut vps, mut sps, mut pps) = (0u64, 0u64, 0u64);
    let mut high_tier = None;
    for nal in &nals {
        let data = payload(nal);
        let mut b = Bits { data: &data, at: 0 };
        match kind(nal) {
            VPS => vps |= 1 << b.bits(4).unwrap_or(0),
            SPS => {
                let (id, high) = sps_head(&mut b).ok_or(MediaError::Unsupported)?;
                sps |= 1 << id.min(63);
                high_tier.get_or_insert(high);
            }
            PPS => pps |= 1 << b.ue().unwrap_or(0).min(63),
            _ => {}
        }
    }
    let free = |used: u64, mut ids: std::ops::Range<u32>| {
        ids.find(|i| used & (1 << i) == 0)
            .ok_or(MediaError::Unsupported)
    };
    Ok(SourceInfo {
        length_size,
        ids: Ids {
            vps: free(vps, 1..16)?,
            sps: free(sps, 1..16)?,
            pps: free(pps, 15..31)?,
        },
        high_tier: high_tier.ok_or(MediaError::Unsupported)?,
        hdr_sei: static_hdr(&nals),
    })
}
