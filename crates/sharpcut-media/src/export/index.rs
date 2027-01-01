use std::ops::Range;
use std::path::{Path, PathBuf};

use ff::packet::Ref as _;
use ffmpeg_next as ff;

use super::splice::{extradata, is_idr};
use super::start::Starts;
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
    pub discard: bool,
    /// H.264 keyframe that is not an IDR (open GOP).
    pub non_idr: bool,
    /// A keyframe with nothing before it does not decode here. Known after a full scan only.
    pub no_start: bool,
    /// How far the video was read, in its ticks. Known after a full scan only.
    pub read_at: Option<i64>,
    pub block: Option<UnsupportedReason>,
}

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

/// `None` is the start of the file. MPEG-TS seeks can land late.
pub(crate) fn seek_targets(ts: i64, tb: Rational) -> impl Iterator<Item = Option<i64>> {
    let second = tb.den as i64 / (tb.num as i64).max(1);
    [0, 2, 10, 60, 300]
        .into_iter()
        .map(move |back| Some(ts.saturating_sub(back * second)))
        .chain([None])
}

impl PacketMeta {
    pub fn time(&self) -> Option<i64> {
        self.pts.or(self.dts)
    }
}

/// `Some(None)` is Annex B.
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

/// `None` is Annex B; the bool says whether Dolby Vision RPUs can be carried over.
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
    full: Option<Full>,
}

/// What only a scan of the whole file finds out.
struct Full {
    starts: Vec<Option<Starts>>,
    headers: Vec<Vec<u8>>,
    /// A header differs from the one at the start, or a stream was not there then.
    changes: bool,
}

impl Full {
    fn new(ctx: &Input) -> Full {
        let params = || ctx.streams().map(|s| s.parameters());
        Full {
            starts: params().map(|p| Starts::new(&p)).collect(),
            headers: params()
                // SAFETY: the pointer is valid while `p` lives.
                .map(|p| extradata(unsafe { &*p.as_ptr() }).to_vec())
                .collect(),
            changes: false,
        }
    }

    fn note(&mut self, packet: &ff::Packet) {
        use ff::codec::packet::side_data::Type;
        let i = packet.stream();
        self.changes |= packet.side_data().any(|s| match s.kind() {
            Type::NewExtraData => self.headers.get(i).is_none_or(|h| h != s.data()),
            Type::ParamChange => true,
            _ => false,
        });
        match self.starts.get_mut(i) {
            Some(Some(starts)) => starts.note(packet.data().unwrap_or(&[]), packet.is_key()),
            Some(None) => {}
            None => self.changes = true,
        }
    }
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
            full: None,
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
        if let Some(full) = &mut self.full {
            full.note(&packet);
        }
        let meta = PacketMeta {
            pts: packet.pts(),
            dts: packet.dts(),
            duration: packet.duration(),
            size: packet.size() as u32,
            key: packet.is_key(),
            // SAFETY: the packet is valid; only a field is read.
            discard: unsafe { (*packet.as_ptr()).flags } & ff::ffi::AV_PKT_FLAG_DISCARD != 0,
            non_idr,
            no_start: false,
            read_at: None,
            block,
        };
        Ok(Some((packet.stream(), meta)))
    }

    /// `target` is in video ticks; `None` is the start.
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

    /// `at` is in seconds. Also returns the next keyframe's time, `None` at the end of the file.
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
                        // MPEG-TS seeks can land late, but frames just before `at` are needed.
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
    Ok(scan_file(path, cancel)?.index)
}

pub struct Scan {
    pub index: PacketIndex,
    /// The tracks or their headers do not stay the same to the end.
    pub changes: bool,
    /// Copied into MPEG-TS, the header at the start would come back over newer ones.
    pub header_undoes: bool,
    pub source_short: bool,
}

pub fn scan_file(path: &Path, cancel: CancelCheck) -> Result<Scan, MediaError> {
    let mut source = Source::open(path)?;
    source.full = Some(Full::new(&source.ctx));
    let video = source.ctx.streams().best(ff::media::Type::Video);
    let video = video.map(|s| s.index());
    let mut streams = source.empty.clone();
    let mut read_at = None;
    while let Some((i, mut p)) = source.next(cancel)? {
        if Some(i) == video {
            read_at = p.dts.or(p.pts).or(read_at);
        }
        p.read_at = read_at;
        if let Some(s) = streams.get_mut(i) {
            s.packets.push(p);
        }
    }
    let full = source.full.take();
    let changes = full.as_ref().is_some_and(|f| f.changes);
    let mut header_undoes = false;
    let starts = full.into_iter().flat_map(|f| f.starts);
    for (stream, starts) in streams.iter_mut().zip(starts) {
        let Some(starts) = starts else {
            continue;
        };
        header_undoes |= starts.header_undoes;
        let usable = starts.usable();
        for (i, p) in stream.packets.iter_mut().enumerate() {
            p.no_start = p.key && !usable.contains(&i);
        }
    }
    Ok(Scan {
        index: PacketIndex { streams },
        changes,
        header_undoes,
        source_short: source.ctx.short(None),
    })
}

#[derive(Debug)]
pub struct Window {
    pub index: PacketIndex,
    pub packets_read: u64,
    pub bytes_read: u64,
}

/// The last keyframe up to `end`, if a stream in `tail` has nothing before it. In seconds.
fn lead_needed(tail: &PacketIndex, video: usize, end: f64) -> Option<f64> {
    let secs = |p: &PacketMeta, tb: Rational| {
        let t = p.time()?;
        Some(t as f64 * tb.num as f64 / tb.den as f64)
    };
    let v = &tail.streams[video];
    let key = v
        .packets
        .iter()
        .filter(|p| p.key)
        .filter_map(|p| secs(p, v.time_base))
        .filter(|&t| t <= end)
        .reduce(f64::max)?;
    let bare = tail
        .streams
        .iter()
        .filter(|s| s.stream == video || s.kind == StreamType::Audio)
        .filter_map(|s| secs(s.packets.first()?, s.time_base))
        .any(|first| first >= key);
    bare.then_some(key)
}

/// `start` and `end` are relative to `origin`. `end_moves`: the cut may go to the keyframe before
/// `end` and then needs the packets before that.
pub fn index_segment(
    path: &Path,
    origin: Timestamp,
    start: Timestamp,
    end: Timestamp,
    end_moves: bool,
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
        let lead = end_moves
            .then(|| lead_needed(&tail, video, end))
            .flatten()
            .map(|key| source.window(video, key - 0.001, origin, margin, cancel))
            .transpose()?;
        let mut parts = vec![&index, &tail];
        parts.extend(lead.as_ref().map(|(lead, _)| lead));
        index = merge_indexes(&parts);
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

/// Missing only on the first packets of a file or a seek.
fn order(p: &PacketMeta) -> i64 {
    p.dts.or(p.pts).unwrap_or(i64::MIN)
}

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
