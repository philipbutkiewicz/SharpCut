//! Every `Timestamp` passed in or returned is segment time: raw stream time minus
//! `origin`, the clip's `MediaInfo::start`. `PacketIndex` values stay raw.

use std::path::Path;

use super::index::{PacketMeta, StreamIndex};
use super::{CancelCheck, CutMode, SnapMode, UnsupportedReason, VideoMethod};
use crate::demux::{Demuxer, Packet, StreamKind};
use crate::error::MediaError;
use crate::time::{Rational, Timestamp};
use crate::vdec::{HwPreference, VideoDecoder};

#[derive(Clone, Debug, PartialEq)]
pub struct VideoCut {
    pub method: VideoMethod,
    pub first_pos: usize,
    /// Exclusive, decode order.
    pub end_pos: usize,
    pub actual_start: Timestamp,
    pub display_end: Timestamp,
    /// Leading pictures of the start keyframe, which cannot be decoded.
    pub drop: Vec<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioCut {
    pub first_pos: usize,
    pub end_pos: usize,
    pub offset_us: i64,
}

/// `t` as `(a, b)` ticks of `tb`, `a / b`, with `b > 0`. Degenerate bases give 0.
fn ticks_frac(t: Timestamp, tb: Rational) -> (i128, i128) {
    let (mut n, mut d) = (
        t.pts as i128 * t.tb.num as i128 * tb.den as i128,
        t.tb.den as i128 * tb.num as i128,
    );
    if t.tb.num == 0 || t.tb.den == 0 || tb.num == 0 || tb.den == 0 {
        return (0, 1);
    }
    if d < 0 {
        n = -n;
        d = -d;
    }
    (n, d)
}

fn clamp(v: i128) -> i64 {
    v.clamp(i64::MIN as i128, i64::MAX as i128) as i64
}

/// `origin` in ticks of `tb`, rounded the same way as the engine's frame index.
fn origin_ticks(origin: Timestamp, tb: Rational) -> i64 {
    origin.rescale(tb).pts
}

/// Segment time `t` as raw stream ticks `a / b`.
fn raw_frac(t: Timestamp, origin: i64, tb: Rational) -> (i128, i128) {
    let (n, d) = ticks_frac(t, tb);
    (n + origin as i128 * d, d)
}

fn floor_ticks(t: Timestamp, origin: i64, tb: Rational) -> i64 {
    let (n, d) = raw_frac(t, origin, tb);
    clamp(n.div_euclid(d))
}

fn ceil_ticks(t: Timestamp, origin: i64, tb: Rational) -> i64 {
    let (n, d) = raw_frac(t, origin, tb);
    clamp(-((-n).div_euclid(d)))
}

/// Exclusive end of the decode-order span from `from` that holds every packet
/// shown before `bound`: stops at the next keyframe at or after `bound`, but
/// keeps going through that key's leading pictures.
fn window(v: &StreamIndex, from: usize, bound: i64) -> usize {
    let mut last = None;
    let mut lead_of: Option<i64> = None;
    for (i, p) in v.packets.iter().enumerate().skip(from) {
        let time = p.time();
        if let Some(kt) = lead_of
            && (p.key || !time.is_some_and(|x| x < kt))
        {
            break;
        }
        if i > from && p.key && lead_of.is_none() && time.is_some_and(|x| x >= bound) {
            lead_of = time;
        }
        if time.is_some_and(|x| x < bound) {
            last = Some(i);
        }
    }
    last.map_or(from, |l| l + 1)
}

fn count_shown(v: &StreamIndex, from: usize, to: usize, lo: i64, hi: i64) -> u32 {
    v.packets[from..to]
        .iter()
        .filter(|p| p.time().is_some_and(|x| x >= lo && x < hi))
        .count() as u32
}

fn unsupported(reason: UnsupportedReason, start: Timestamp, end: Timestamp) -> VideoCut {
    VideoCut {
        method: VideoMethod::Unsupported(reason),
        first_pos: 0,
        end_pos: 0,
        actual_start: start,
        display_end: end,
        drop: Vec::new(),
    }
}

pub fn plan_video_cut(
    v: &StreamIndex,
    origin: Timestamp,
    start: Timestamp,
    end: Timestamp,
    mode: CutMode,
    snap: SnapMode,
    edit_list_ok: bool,
) -> VideoCut {
    let tb = v.time_base;
    let none = |r| unsupported(r, start, end);
    if end <= start || v.packets.is_empty() {
        return none(UnsupportedReason::NoVideoInRange);
    }
    let mut keys: Vec<(i64, usize)> = v
        .packets
        .iter()
        .enumerate()
        .filter(|(_, p)| p.key)
        .filter_map(|(i, p)| p.time().map(|t| (t, i)))
        .collect();
    keys.sort();
    let Some(&(first_key, _)) = keys.first() else {
        return none(UnsupportedReason::NotDecodableFromKeyframe);
    };
    let o = origin_ticks(origin, tb);
    let seg = |raw: i64| Timestamp::new(raw.saturating_sub(o), tb);
    let end_ceil = ceil_ticks(end, o, tb);
    let start_floor = floor_ticks(start, o, tb);
    let start_ceil = ceil_ticks(start, o, tb);
    let video_end = v
        .packets
        .iter()
        .filter_map(|p| p.time().map(|t| t.saturating_add(p.duration.max(1))))
        .max();
    if video_end.is_none_or(|e| e <= start_floor) {
        return none(UnsupportedReason::NoVideoInRange);
    }
    let before = keys
        .partition_point(|k| k.0 <= start_floor)
        .checked_sub(1)
        .map(|i| keys[i]);
    let after = keys
        .get(keys.partition_point(|k| k.0 < start_ceil))
        .copied();

    let (method, key, actual) = match mode {
        CutMode::Keyframe => {
            let pick = match snap {
                SnapMode::Before => before.or(keys.first().copied()),
                SnapMode::After => after.or(keys.last().copied()),
                SnapMode::Nearest => match (before, after) {
                    (Some(b), Some(a)) => {
                        let (n, d) = raw_frac(start, o, tb);
                        let db = n - b.0 as i128 * d;
                        let da = a.0 as i128 * d - n;
                        Some(if db <= da { b } else { a })
                    }
                    (b, a) => b.or(a),
                },
            };
            let Some((pts, pos)) = pick else {
                return none(UnsupportedReason::NoVideoInRange);
            };
            if pts >= end_ceil {
                return none(UnsupportedReason::NoVideoInRange);
            }
            let ts = seg(pts);
            let m = if ts == start {
                VideoMethod::Copy
            } else {
                VideoMethod::KeyframeSnap
            };
            (m, pos, ts)
        }
        CutMode::Exact => {
            let lo = start_ceil.max(first_key);
            let first = v
                .packets
                .iter()
                .enumerate()
                .filter_map(|(i, p)| p.time().map(|t| (t, i)))
                .filter(|&(t, _)| t >= lo)
                .min();
            let Some((f_time, f_pos)) = first else {
                return none(UnsupportedReason::NoVideoInRange);
            };
            if f_time >= end_ceil {
                return none(UnsupportedReason::NoVideoInRange);
            }
            let ts = seg(f_time);
            if v.packets[f_pos].key {
                (VideoMethod::Copy, f_pos, ts)
            } else {
                let k = keys
                    .partition_point(|k| k.0 <= f_time)
                    .checked_sub(1)
                    .map(|i| keys[i])
                    .expect("first key is not after f_time");
                let m = if edit_list_ok {
                    let to = window(v, k.1, f_time);
                    VideoMethod::EditList {
                        lead_in_frames: count_shown(v, k.1, to, k.0, f_time),
                    }
                } else {
                    let next = keys
                        .get(keys.partition_point(|x| x.0 <= f_time))
                        .map(|k| k.0);
                    let hi = next.map_or(end_ceil, |n| n.min(end_ceil));
                    let to = window(v, k.1, hi);
                    VideoMethod::BoundaryReencode {
                        frames: count_shown(v, k.1, to, f_time, hi),
                        codec: String::new(),
                        encoder: String::new(),
                    }
                };
                (m, k.1, ts)
            }
        }
    };

    let end_pos = window(v, key, end_ceil).max(key + 1);
    let drop = v.leading(key);
    let last_shown = v.packets[key..end_pos]
        .iter()
        .enumerate()
        .filter(|(i, _)| !drop.contains(&(key + i)))
        .filter_map(|(_, p)| p.time().filter(|&t| t < end_ceil).map(|t| (t, p.duration)))
        .max();
    let display_end = match last_shown {
        Some((t, dur)) if dur > 0 => {
            let e = seg(t.saturating_add(dur));
            e.min(end)
        }
        _ => end,
    };
    VideoCut {
        method,
        first_pos: key,
        end_pos,
        actual_start: actual,
        display_end,
        drop,
    }
}

pub fn plan_audio_cut(
    a: &StreamIndex,
    origin: Timestamp,
    actual_start: Timestamp,
    end: Timestamp,
) -> AudioCut {
    let tb = a.time_base;
    let o = origin_ticks(origin, tb);
    let start = floor_ticks(actual_start, o, tb);
    let end_ceil = ceil_ticks(end, o, tb);
    let n = a.packets.len();
    let covers = |p: &PacketMeta| {
        p.time()
            .is_some_and(|t| t.saturating_add(p.duration.max(1)) > start)
    };
    let Some(mut first_pos) = a.packets.iter().position(covers) else {
        return AudioCut {
            first_pos: n,
            end_pos: n,
            offset_us: 0,
        };
    };
    // A copy from the very beginning keeps the encoder priming (negative pts).
    if actual_start.pts <= 0 {
        while first_pos > 0 && a.packets[first_pos - 1].time().is_some_and(|t| t < 0) {
            first_pos -= 1;
        }
    }
    let mut end_pos = first_pos;
    for (i, p) in a.packets.iter().enumerate().skip(first_pos) {
        match p.time() {
            Some(t) if t >= end_ceil => break,
            Some(_) => end_pos = i + 1,
            None => {}
        }
    }
    let us = Rational::new(1, 1_000_000);
    let first = a.packets[first_pos].time().unwrap_or(0).saturating_sub(o);
    let offset_us = Timestamp::new(first, tb).rescale(us).pts - actual_start.rescale(us).pts;
    AudioCut {
        first_pos,
        end_pos,
        offset_us,
    }
}

/// Seeks to before `key_pos` and reads up to it. TS seeks can land late, so this
/// retries from further back and finally from the start of the file.
fn open_at(
    path: &Path,
    v: &StreamIndex,
    key_pos: usize,
    cancel: CancelCheck,
) -> Result<(Demuxer, Packet), MediaError> {
    let tb = v.time_base;
    let key = &v.packets[key_pos];
    let earlier: Vec<i64> = v.packets[..key_pos]
        .iter()
        .filter(|p| p.key)
        .filter_map(PacketMeta::time)
        .collect();
    let targets = [1, 3, 9]
        .into_iter()
        .filter_map(|back| earlier.len().checked_sub(back).map(|i| Some(earlier[i])))
        .chain([None]);
    for target in targets {
        let mut demux = Demuxer::open(path, None)?;
        if let Some(t) = target
            && demux.seek_to_keyframe(Timestamp::new(t, tb)).is_err()
        {
            continue;
        }
        while let Some(p) = demux.read()? {
            if cancel() {
                return Err(MediaError::Cancelled);
            }
            if p.kind != StreamKind::Video {
                continue;
            }
            let (pts, dts) = (p.pts.map(|t| t.pts), p.dts.map(|t| t.pts));
            if (pts, dts) == (key.pts, key.dts) {
                return Ok((demux, p));
            }
            if dts.zip(key.dts).is_some_and(|(d, k)| d > k) {
                break;
            }
        }
    }
    Err(MediaError::Seek)
}

/// Decodes from `key_pos` and checks every frame shown in `[key, until)`,
/// except the key's leading pictures and discarded pre-roll, comes out.
pub fn decodable_from(
    path: &Path,
    v: &StreamIndex,
    origin: Timestamp,
    key_pos: usize,
    until: Timestamp,
    cancel: CancelCheck,
) -> Result<bool, MediaError> {
    let tb = v.time_base;
    let key = v.packets.get(key_pos).ok_or(MediaError::Unsupported)?;
    let key_time = key.time().ok_or(MediaError::Unsupported)?;
    let hi = ceil_ticks(until, origin_ticks(origin, tb), tb);
    let to = window(v, key_pos, hi);
    let leading = v.leading(key_pos);
    let mut expected: Vec<i64> = (key_pos..to)
        .filter(|&i| !leading.contains(&i) && !v.packets[i].discard)
        .filter_map(|i| v.packets[i].time())
        .filter(|&t| t >= key_time && t < hi)
        .collect();
    expected.sort_unstable();
    expected.dedup();

    let demux = Demuxer::open(path, None)?;
    let video = demux.info().video.as_ref().ok_or(MediaError::NoVideo)?;
    if video.index != v.stream {
        return Err(MediaError::Unsupported);
    }
    let mut dec = VideoDecoder::new(demux.video_parameters(), tb, HwPreference::Off)?;
    let (mut demux, first) = open_at(path, v, key_pos, cancel)?;

    let mut seen = std::collections::HashSet::new();
    let budget = to - key_pos + 64;
    let mut fed = 0;
    let mut collect = |dec: &mut VideoDecoder| -> Result<(), MediaError> {
        while let Some(f) = dec.receive()? {
            seen.insert(f.pts.rescale(tb).pts);
        }
        Ok(())
    };
    let mut next = Some(first);
    while fed < budget {
        if cancel() {
            return Err(MediaError::Cancelled);
        }
        let Some(p) = next.take().map_or_else(|| demux.read(), |p| Ok(Some(p)))? else {
            break;
        };
        if p.kind != StreamKind::Video {
            continue;
        }
        fed += 1;
        dec.send(p)?;
        collect(&mut dec)?;
    }
    dec.drain();
    collect(&mut dec)?;
    Ok(expected.iter().all(|t| seen.contains(t)))
}
