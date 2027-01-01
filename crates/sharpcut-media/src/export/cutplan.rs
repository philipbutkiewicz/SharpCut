//! Every `Timestamp` here is segment time: raw minus `origin`. `PacketIndex` values stay raw.

use super::index::{PacketMeta, StreamIndex};
use super::{CutMode, SnapMode, UnsupportedReason, VideoMethod};
use crate::time::{Rational, Timestamp};

#[derive(Clone, Debug, PartialEq)]
pub struct VideoCut {
    pub method: VideoMethod,
    pub first_pos: usize,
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

/// `a / b` ticks of `tb`, `b > 0`; degenerate bases give 0.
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

/// Must round like the engine's frame index.
pub(super) fn origin_ticks(origin: Timestamp, tb: Rational) -> i64 {
    origin.rescale(tb).pts
}

fn raw_frac(t: Timestamp, origin: i64, tb: Rational) -> (i128, i128) {
    let (n, d) = ticks_frac(t, tb);
    (n + origin as i128 * d, d)
}

fn floor_ticks(t: Timestamp, origin: i64, tb: Rational) -> i64 {
    let (n, d) = raw_frac(t, origin, tb);
    clamp(n.div_euclid(d))
}

pub(super) fn ceil_ticks(t: Timestamp, origin: i64, tb: Rational) -> i64 {
    let (n, d) = raw_frac(t, origin, tb);
    clamp(-((-n).div_euclid(d)))
}

/// Time and position, in display order.
pub(super) fn keyframes(v: &StreamIndex) -> Vec<(i64, usize)> {
    let packets = v.packets.iter().enumerate();
    let mut keys: Vec<(i64, usize)> = packets
        .filter(|(_, p)| p.key)
        .filter_map(|(i, p)| p.time().map(|t| (t, i)))
        .collect();
    keys.sort();
    keys
}

/// Runs through the leading pictures of the first keyframe at or after `bound`.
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
    let keys = keyframes(v);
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
    joins_before: bool,
) -> AudioCut {
    let tb = a.time_base;
    let o = origin_ticks(origin, tb);
    let start = floor_ticks(actual_start, o, tb);
    let start_ceil = ceil_ticks(actual_start, o, tb);
    let end_ceil = ceil_ticks(end, o, tb);
    let n = a.packets.len();
    let belongs = |p: &PacketMeta| {
        p.time().is_some_and(|t| match joins_before {
            true => t >= start_ceil,
            false => t.saturating_add(p.duration.max(1)) > start,
        })
    };
    let Some(mut first_pos) = a.packets.iter().position(belongs) else {
        return AudioCut {
            first_pos: n,
            end_pos: n,
            offset_us: 0,
        };
    };
    // A copy from the very beginning keeps the encoder priming (negative pts).
    if !joins_before && actual_start.pts <= 0 {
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
