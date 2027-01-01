use super::cutplan::{ceil_ticks, keyframes, origin_ticks};
use super::index::StreamIndex;
use crate::time::{Rational, Timestamp};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitError {
    NoKeyframe,
    JumpsBack,
}

pub fn part_count(duration: Timestamp, length_s: u32) -> usize {
    if length_s == 0 {
        return 1;
    }
    let parts = duration.to_seconds() / f64::from(length_s);
    (parts.round() as usize).max(1)
}

/// Segment time (`origin` removed) of the keyframes to split at.
pub fn split_points(
    v: &StreamIndex,
    origin: Timestamp,
    duration: Timestamp,
    length_s: u32,
) -> Result<Vec<Timestamp>, SplitError> {
    if !v.packets.iter().filter_map(|p| p.dts).is_sorted() {
        return Err(SplitError::JumpsBack);
    }
    let parts = part_count(duration, length_s);
    if parts < 2 {
        return Ok(Vec::new());
    }
    let tb = v.time_base;
    let o = origin_ticks(origin, tb);
    let seg = |raw: i64| Timestamp::new(raw.saturating_sub(o), tb);
    let multiple = |i: usize| {
        let at = Timestamp::new(i as i64 * i64::from(length_s), Rational::new(1, 1));
        ceil_ticks(at, o, tb)
    };
    // AVI gives no display time: pictures right after such a keyframe may need the ones before it.
    let unsure = |i: usize| {
        let next = v.packets.get(i + 1);
        v.packets[i].pts.is_none()
            && (v.packets[i].non_idr || next.is_some_and(|n| n.pts.is_some()))
    };
    let usable = |i: usize| !v.packets[i].no_start && !unsure(i);
    let mut keys = keyframes(v);
    keys.retain(|k| seg(k.0) < duration);
    // A part before it would hold no picture.
    keys.drain(..keys.len().min(1));
    keys.retain(|k| usable(k.1));
    let mut points = Vec::new();
    for i in 1..parts {
        let rest = &keys[keys.partition_point(|k| k.0 < multiple(i))..];
        let Some(&first) = rest.first() else {
            break;
        };
        let next = multiple(i + 1);
        let closed = rest
            .iter()
            .take_while(|k| k.0 < next)
            .find(|k| v.leading(k.1).is_empty());
        points.push(seg(closed.unwrap_or(&first).0));
    }
    points.dedup();
    if points.is_empty() {
        return Err(SplitError::NoKeyframe);
    }
    Ok(points)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::cutplan::plan_video_cut;
    use crate::export::index::PacketMeta;
    use crate::export::{CutMode, SnapMode, StreamType, VideoMethod};

    const TB: Rational = Rational::new(1, 1000);
    const ZERO: Timestamp = Timestamp::new(0, TB);

    fn secs(s: i64) -> Timestamp {
        Timestamp::new(s * 1000, TB)
    }

    fn packet(dts: i64, pts: i64, key: bool) -> PacketMeta {
        PacketMeta {
            pts: Some(pts),
            dts: Some(dts),
            duration: 40,
            size: 1,
            key,
            discard: false,
            non_idr: false,
            no_start: false,
            read_at: None,
            block: None,
        }
    }

    /// Keyframes at `keys` seconds; those in `open` are followed by a picture shown before them.
    fn video(keys: &[i64], open: &[i64]) -> StreamIndex {
        let mut packets = Vec::new();
        for &k in keys {
            packets.push(packet(packets.len() as i64, k * 1000, true));
            if open.contains(&k) {
                packets.push(packet(packets.len() as i64, k * 1000 - 40, false));
            }
        }
        StreamIndex {
            stream: 0,
            kind: StreamType::Video,
            time_base: TB,
            packets,
            gaps: Vec::new(),
        }
    }

    #[test]
    fn rounds_the_remainder_into_the_last_part() {
        let parts = |minutes: i64| part_count(secs(minutes * 60), 3600);
        assert_eq!(parts(0), 1);
        assert_eq!(parts(89), 1);
        assert_eq!(parts(90), 2);
        assert_eq!(parts(100), 2);
        assert_eq!(parts(160), 3);
    }

    #[test]
    fn takes_the_next_keyframe_not_the_nearest() {
        let v = video(&[0, 59, 62, 100], &[]);
        assert_eq!(split_points(&v, ZERO, secs(120), 60), Ok(vec![secs(62)]));
    }

    #[test]
    fn delays_do_not_add_up() {
        let keys: Vec<i64> = (0..17).map(|n| n * 11).collect();
        let v = video(&keys, &[]);
        let points = split_points(&v, ZERO, secs(180), 60);
        assert_eq!(points, Ok(vec![secs(66), secs(121)]));
    }

    #[test]
    fn prefers_a_closed_keyframe() {
        let v = video(&[0, 60, 70], &[60]);
        assert_eq!(split_points(&v, ZERO, secs(120), 60), Ok(vec![secs(70)]));
    }

    #[test]
    fn takes_an_open_one_when_there_is_no_other() {
        let v = video(&[0, 65, 80, 120], &[65, 80]);
        let points = split_points(&v, ZERO, secs(180), 60);
        assert_eq!(points, Ok(vec![secs(65), secs(120)]));
    }

    #[test]
    fn one_keyframe_for_two_cuts_counts_once() {
        let v = video(&[0, 150], &[]);
        assert_eq!(split_points(&v, ZERO, secs(300), 60), Ok(vec![secs(150)]));
    }

    #[test]
    fn a_late_container_start_is_removed() {
        let v = video(&[100, 130, 160, 170], &[]);
        let origin = Timestamp::new(100_000_000, Rational::new(1, 1_000_000));
        let points = split_points(&v, origin, secs(120), 60).unwrap();
        assert_eq!(points, [secs(60)]);
        assert_eq!((points[0].pts, points[0].tb.den), (60_000, 1000));
    }

    #[test]
    fn an_origin_between_two_ticks_gives_plain_copies() {
        let v = video(&[100, 130, 161, 170, 225, 250], &[161]);
        for us in [100_000_400, 100_000_500, 100_000_600] {
            let origin = Timestamp::new(us, Rational::new(1, 1_000_000));
            let end = secs(150);
            let points = split_points(&v, origin, end, 60).unwrap();
            assert_eq!(points.len(), 2, "{us}");
            for p in points {
                for snap in [SnapMode::Before, SnapMode::Nearest, SnapMode::After] {
                    let cut = plan_video_cut(&v, origin, p, end, CutMode::Keyframe, snap, false);
                    assert_eq!(cut.method, VideoMethod::Copy, "{us} {snap:?}");
                    assert_eq!(cut.actual_start, p);
                }
            }
        }
    }

    #[test]
    fn the_first_keyframe_is_no_split_point() {
        let v = video(&[70, 100, 125], &[]);
        assert_eq!(
            split_points(&v, ZERO, secs(180), 60),
            Ok(vec![secs(100), secs(125)])
        );
    }

    #[test]
    fn a_keyframe_without_a_display_time_is_only_used_when_nothing_can_precede_it() {
        let mut v = video(&[0, 60, 70, 80], &[]);
        v.packets[1].pts = None;
        v.packets[1].dts = Some(60_000);
        v.packets[2].dts = Some(70_000);
        v.packets[3].dts = Some(80_000);
        assert_eq!(split_points(&v, ZERO, secs(120), 60), Ok(vec![secs(70)]));
        v.packets[2].pts = None;
        assert_eq!(split_points(&v, ZERO, secs(120), 60), Ok(vec![secs(60)]));
        v.packets[1].non_idr = true;
        v.packets[3].pts = None;
        assert_eq!(split_points(&v, ZERO, secs(120), 60), Ok(vec![secs(70)]));
    }

    #[test]
    fn a_keyframe_decoding_cannot_start_at_is_no_split_point() {
        let mut v = video(&[0, 60, 70], &[]);
        v.packets[1].no_start = true;
        assert_eq!(split_points(&v, ZERO, secs(120), 60), Ok(vec![secs(70)]));
        v.packets[2].no_start = true;
        let points = split_points(&v, ZERO, secs(120), 60);
        assert_eq!(points, Err(SplitError::NoKeyframe));
    }

    #[test]
    fn no_keyframe_after_the_first() {
        for keys in [&[0][..], &[0, 120]] {
            let v = video(keys, &[]);
            let points = split_points(&v, ZERO, secs(120), 60);
            assert_eq!(points, Err(SplitError::NoKeyframe));
        }
    }

    #[test]
    fn dts_that_jumps_back_is_refused() {
        let mut v = video(&[0, 30, 60], &[]);
        v.packets[1].dts = None;
        assert_eq!(split_points(&v, ZERO, secs(120), 60), Ok(vec![secs(60)]));
        v.packets[0].dts = Some(10);
        v.packets[2].dts = Some(9);
        let points = split_points(&v, ZERO, secs(120), 60);
        assert_eq!(points, Err(SplitError::JumpsBack));
    }
}
