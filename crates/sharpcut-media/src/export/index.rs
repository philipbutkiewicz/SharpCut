use std::ops::Range;
use std::path::{Path, PathBuf};

use ff::packet::Ref as _;
use ffmpeg_next as ff;

use super::splice::is_idr;
use super::streams::kind_of;
use super::{CancelCheck, StreamType, UnsupportedReason, hevc};
use crate::error::MediaError;
use crate::keyframes::MAX_CONSECUTIVE_ERRORS;
use crate::probe::{Input, open, rational, read_packet};
use crate::time::{Rational, Timestamp};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PacketMeta {
    pub pts: Option<i64>,
    pub dts: Option<i64>,
    pub duration: i64,
    pub size: u32,
    pub key: bool,
    /// Pre-roll the decoder discards, e.g. before an edit list's start.
    pub discard: bool,
    /// H.264 keyframe that is not an IDR (open GOP).
    pub non_idr: bool,
    /// Why an HEVC splice cannot use the GOP starting here.
    pub block: Option<UnsupportedReason>,
}

/// Packets in decode order.
#[derive(Clone, Debug)]
pub struct StreamIndex {
    pub stream: usize,
    pub kind: StreamType,
    pub time_base: Rational,
    pub packets: Vec<PacketMeta>,
    /// Positions where unread packets precede `packets[i]`; empty after a full scan.
    pub gaps: Vec<usize>,
}

#[derive(Clone, Debug, Default)]
pub struct PacketIndex {
    pub streams: Vec<StreamIndex>,
}

impl StreamIndex {
    /// Positions after `key_pos`, up to the next keyframe, shown before the key.
    pub fn leading(&self, key_pos: usize) -> Vec<usize> {
        let Some(key) = self.packets.get(key_pos).and_then(PacketMeta::time) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (i, p) in self.packets.iter().enumerate().skip(key_pos + 1) {
            if p.key {
                break;
            }
            if p.time().is_some_and(|t| t < key) {
                out.push(i);
            }
        }
        out
    }

    pub fn bytes_in(&self, range: Range<usize>) -> u64 {
        let end = range.end.min(self.packets.len());
        let start = range.start.min(end);
        self.packets[start..end].iter().map(|p| p.size as u64).sum()
    }
}

/// Seek targets (ticks of `tb`) at and ever further before `ts`, then `None`
/// for the start of the file. MPEG-TS seeks can land late.
pub(crate) fn seek_targets(ts: i64, tb: Rational) -> impl Iterator<Item = Option<i64>> {
    let second = tb.den as i64 / (tb.num as i64).max(1);
    [0, 2, 10, 60, 300]
        .into_iter()
        .map(move |back| Some(ts.saturating_sub(back * second)))
        .chain([None])
}

impl PacketMeta {
    /// Display time, falling back to dts.
    pub fn time(&self) -> Option<i64> {
        self.pts.or(self.dts)
    }
}

/// NAL length prefix size of an H.264 stream; `Some(None)` is Annex B.
fn h264_framing(params: &ff::codec::Parameters) -> Option<Option<usize>> {
    if params.id() != ff::codec::Id::H264 {
        return None;
    }
    // SAFETY: the pointer is valid while `params` lives.
    let p = unsafe { &*params.as_ptr() };
    let avcc = !p.extradata.is_null() && p.extradata_size > 6 && {
        // SAFETY: extradata holds more than 6 bytes.
        unsafe { *p.extradata == 1 }
    };
    // SAFETY: as above.
    Some(avcc.then(|| unsafe { (*p.extradata.add(4) & 3) as usize + 1 }))
}

/// NAL length prefix size of an HEVC stream (`None` is Annex B), and whether
/// its Dolby Vision RPUs can be carried over.
fn hevc_framing(params: &ff::codec::Parameters) -> Option<(Option<usize>, bool)> {
    if params.id() != ff::codec::Id::HEVC {
        return None;
    }
    // SAFETY: the pointer is valid while `params` lives.
    let p = unsafe { &*params.as_ptr() };
    let extradata = if p.extradata.is_null() {
        &[]
    } else {
        // SAFETY: extradata points at extradata_size bytes.
        unsafe { std::slice::from_raw_parts(p.extradata, p.extradata_size.max(0) as usize) }
    };
    let dovi = hevc::dovi_carries(p) == Some(true);
    Some((hevc::length_size(extradata), dovi))
}

struct Source {
    path: PathBuf,
    ctx: Input,
    empty: Vec<StreamIndex>,
    framing: Vec<Option<Option<usize>>>,
    hevc: Vec<Option<(Option<usize>, bool)>>,
    packets_read: u64,
    bytes_read: u64,
}

impl Source {
    fn open(path: &Path) -> Result<Source, MediaError> {
        let ctx = open(path)?;
        let empty = ctx
            .streams()
            .map(|s| StreamIndex {
                stream: s.index(),
                kind: kind_of(&s),
                time_base: rational(s.time_base()),
                packets: Vec::new(),
                gaps: Vec::new(),
            })
            .collect();
        let framing = ctx
            .streams()
            .map(|s| h264_framing(&s.parameters()))
            .collect();
        let hevc = ctx
            .streams()
            .map(|s| hevc_framing(&s.parameters()))
            .collect();
        Ok(Source {
            path: path.to_path_buf(),
            ctx,
            empty,
            framing,
            hevc,
            packets_read: 0,
            bytes_read: 0,
        })
    }

    fn next(&mut self, cancel: CancelCheck) -> Result<Option<(usize, PacketMeta)>, MediaError> {
        let mut errors = 0u32;
        let mut packet = ff::Packet::empty();
        loop {
            if cancel() {
                return Err(MediaError::Cancelled);
            }
            match read_packet(&mut packet, &mut self.ctx) {
                Ok(()) => break,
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
        self.packets_read += 1;
        self.bytes_read += packet.size() as u64;
        let non_idr = packet.is_key()
            && self
                .framing
                .get(packet.stream())
                .copied()
                .flatten()
                .is_some_and(|size| !is_idr(packet.data().unwrap_or(&[]), size));
        let block = self
            .hevc
            .get(packet.stream())
            .copied()
            .flatten()
            .filter(|_| packet.is_key())
            .and_then(|(size, dovi)| {
                hevc::keyframe_block(packet.data().unwrap_or(&[]), size, dovi)
            });
        let meta = PacketMeta {
            pts: packet.pts(),
            dts: packet.dts(),
            duration: packet.duration(),
            size: packet.size() as u32,
            key: packet.is_key(),
            // SAFETY: the packet is valid; only a field is read.
            discard: unsafe { (*packet.as_ptr()).flags } & ff::ffi::AV_PKT_FLAG_DISCARD != 0,
            non_idr,
            block,
        };
        Ok(Some((packet.stream(), meta)))
    }

    /// Backward to the keyframe at `target` (video ticks); `None` is the start.
    fn rewind(&mut self, video: usize, target: Option<i64>) -> Result<bool, MediaError> {
        let Some(ts) = target else {
            self.ctx = open(&self.path)?;
            return Ok(true);
        };
        // SAFETY: the context is open and the stream index exists.
        let r = unsafe {
            ff::ffi::av_seek_frame(
                self.ctx.as_mut_ptr(),
                video as i32,
                ts,
                ff::ffi::AVSEEK_FLAG_BACKWARD,
            )
        };
        Ok(r >= 0)
    }

    /// Packets from a keyframe at or before `at` (seconds) up to the first
    /// keyframe after it and its leading pictures, with the audio that spans
    /// them. Also returns that keyframe's time, `None` at the end of the file.
    fn window(
        &mut self,
        video: usize,
        at: f64,
        origin: f64,
        margin: f64,
        cancel: CancelCheck,
    ) -> Result<(PacketIndex, Option<f64>), MediaError> {
        let tb = self.empty[video].time_base;
        let secs = |t: i64, tb: Rational| t as f64 * tb.num as f64 / tb.den as f64;
        let ladder = [0.0, 4.0, 16.0, 64.0, 256.0].map(|back| at - margin - back);
        let targets = ladder
            .into_iter()
            .enumerate()
            .filter(|&(_, t)| t > origin)
            .map(|(n, t)| (n, Some((t * tb.den as f64 / tb.num as f64) as i64)))
            .chain([(ladder.len(), None)]);
        for (attempt, target) in targets {
            if !self.rewind(video, target)? {
                continue;
            }
            let mut out = PacketIndex {
                streams: self.empty.clone(),
            };
            let audio: Vec<usize> = out
                .streams
                .iter()
                .filter(|s| s.kind == StreamType::Audio)
                .map(|s| s.stream)
                .collect();
            let mut first = vec![None::<f64>; out.streams.len()];
            let mut reached = vec![f64::MIN; out.streams.len()];
            // The last keyframe at or before `at`, and the first one after it.
            let (mut before, mut after) = (None::<f64>, None::<f64>);
            let (mut keyed, mut closed, mut late) = (false, false, false);
            while let Some((i, p)) = self.next(cancel)? {
                // Cover art is repeated after every seek and never cut.
                if i >= out.streams.len() || out.streams[i].kind == StreamType::AttachedPic {
                    continue;
                }
                let tb = out.streams[i].time_base;
                let time = p.time().map(|t| secs(t, tb));
                if i == video {
                    keyed |= p.key;
                    // A seek can land inside a GOP.
                    if target.is_some() && !keyed {
                        continue;
                    }
                    if let Some(k) = after {
                        closed |= p.key || time.is_none_or(|t| t >= k);
                    } else if p.key
                        && let Some(t) = time
                    {
                        // MPEG-TS seeks by position and can land anywhere before
                        // the next keyframe. Frames just before `at` are needed.
                        if before.is_none() && target.is_some() && t > at - 0.5 {
                            late = true;
                            break;
                        }
                        // The video may start after `at`.
                        if t <= at || before.is_none() {
                            before = Some(t);
                        } else {
                            after = Some(t);
                        }
                    }
                }
                out.streams[i].packets.push(p);
                if let Some(t) = time {
                    first[i].get_or_insert(t);
                    reached[i] = reached[i].max(t);
                }
                if let Some(k) = after {
                    let heard = audio.iter().all(|&a| reached[a] >= k);
                    // An audio track that ended early must not drag the read on.
                    let far = reached.iter().any(|&t| t > k + margin + 5.0);
                    if (closed && heard) || far {
                        break;
                    }
                }
            }
            if target.is_some() {
                let silent = attempt < 2
                    && audio
                        .iter()
                        .any(|&a| first[a].zip(before).is_none_or(|(f, k)| f > k));
                if late || before.is_none() || silent {
                    continue;
                }
            }
            return Ok((out, after));
        }
        Err(MediaError::Seek)
    }
}

pub fn scan_packets(path: &Path, cancel: CancelCheck) -> Result<PacketIndex, MediaError> {
    let mut source = Source::open(path)?;
    let mut streams = source.empty.clone();
    while let Some((i, p)) = source.next(cancel)? {
        if let Some(s) = streams.get_mut(i) {
            s.packets.push(p);
        }
    }
    Ok(PacketIndex { streams })
}

/// The packets needed to plan and copy one segment, and what reading them cost.
#[derive(Debug)]
pub struct Window {
    pub index: PacketIndex,
    pub packets_read: u64,
    pub bytes_read: u64,
}

/// Indexes only the surroundings of `start` and `end`, both relative to `origin`.
pub fn index_segment(
    path: &Path,
    origin: Timestamp,
    start: Timestamp,
    end: Timestamp,
    cancel: CancelCheck,
) -> Result<Window, MediaError> {
    let mut source = Source::open(path)?;
    let video = source
        .ctx
        .streams()
        .best(ff::media::Type::Video)
        .ok_or(MediaError::NoVideo)?
        .index();
    let secs = |t: Timestamp| t.pts as f64 * t.tb.num as f64 / t.tb.den as f64;
    let origin = secs(origin);
    // A cue shown at the cut can start well before it.
    let cues = source
        .empty
        .iter()
        .any(|s| matches!(s.kind, StreamType::Subtitle | StreamType::Data));
    let margin = if cues { 10.0 } else { 1.0 };
    let end = origin + secs(end);
    let (mut index, after) = source.window(video, origin + secs(start), origin, margin, cancel)?;
    if after.is_some_and(|k| k <= end) {
        let (tail, _) = source.window(video, end, origin, margin, cancel)?;
        index = merge_indexes(&[&index, &tail]);
    }
    Ok(Window {
        index,
        packets_read: source.packets_read,
        bytes_read: source.bytes_read,
    })
}

fn same_packet(a: &PacketMeta, b: &PacketMeta) -> bool {
    a.time() == b.time() && a.size == b.size
}

/// Decode position. Missing only on the first packets of a file or a seek.
fn order(p: &PacketMeta) -> i64 {
    p.dts.or(p.pts).unwrap_or(i64::MIN)
}

/// Joins overlapping windows of one file.
pub fn merge_indexes(parts: &[&PacketIndex]) -> PacketIndex {
    let Some(first) = parts.first() else {
        return PacketIndex::default();
    };
    let streams = first.streams.iter().enumerate().map(|(n, stream)| {
        let mut chunks: Vec<&[PacketMeta]> = Vec::new();
        for s in parts.iter().filter_map(|p| p.streams.get(n)) {
            let mut from = 0;
            for &to in s.gaps.iter().chain([&s.packets.len()]) {
                if from < to {
                    chunks.push(&s.packets[from..to]);
                }
                from = to;
            }
        }
        chunks.sort_by_key(|c| c[0].time().unwrap_or(i64::MIN));
        let mut packets: Vec<PacketMeta> = Vec::new();
        let mut gaps = Vec::new();
        for chunk in chunks {
            let Some(last) = packets.last().map(order) else {
                packets.extend_from_slice(chunk);
                continue;
            };
            if let Some(at) = packets.iter().rposition(|p| same_packet(p, &chunk[0])) {
                let shared = (packets.len() - at).min(chunk.len());
                for (have, new) in packets[at..].iter_mut().zip(chunk) {
                    have.dts = have.dts.or(new.dts);
                }
                packets.extend_from_slice(&chunk[shared..]);
            } else if order(&chunk[0]) > last {
                gaps.push(packets.len());
                packets.extend_from_slice(chunk);
            } else {
                packets.extend(chunk.iter().filter(|p| order(p) > last));
            }
        }
        StreamIndex {
            stream: stream.stream,
            kind: stream.kind,
            time_base: stream.time_base,
            packets,
            gaps,
        }
    });
    PacketIndex {
        streams: streams.collect(),
    }
}
