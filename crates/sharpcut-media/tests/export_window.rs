use std::path::Path;

use sharpcut_media::export::cutplan::{plan_audio_cut, plan_video_cut};
use sharpcut_media::export::index::{
    PacketIndex, StreamIndex, Window, index_segment, merge_indexes, scan_packets,
};
use sharpcut_media::export::splice::open_gop_join;
use sharpcut_media::export::{CutMode, SnapMode, StreamType};
use sharpcut_media::{Rational, Timestamp, probe};
use sharpcut_testmedia::{Cont, Kind, generate, x265_or_skip};

const MS: Rational = Rational::new(1, 1000);

fn ms(v: i64) -> Timestamp {
    Timestamp::new(v, MS)
}

fn never() -> bool {
    false
}

fn of(index: &PacketIndex, kind: StreamType) -> Vec<&StreamIndex> {
    index.streams.iter().filter(|s| s.kind == kind).collect()
}

fn describe(
    index: &PacketIndex,
    origin: Timestamp,
    (start, end): (i64, i64),
    mode: CutMode,
    snap: SnapMode,
    edit_list: bool,
) -> String {
    let v = of(index, StreamType::Video)[0];
    let cut = plan_video_cut(v, origin, ms(start), ms(end), mode, snap, edit_list);
    let mut out = format!(
        "{:?} {:?} {:?}",
        cut.method, cut.actual_start, cut.display_end
    );
    if cut.first_pos < cut.end_pos {
        let drop: Vec<_> = cut.drop.iter().map(|&i| v.packets[i].time()).collect();
        out += &format!(
            " video {:?}..{:?} drop {drop:?} idr {} join {}",
            v.packets[cut.first_pos].time(),
            v.packets[cut.end_pos - 1].time(),
            !v.packets[cut.first_pos].non_idr,
            open_gop_join(v, origin, &cut),
        );
    }
    for a in of(index, StreamType::Audio) {
        let c = plan_audio_cut(a, origin, cut.actual_start, ms(end), false);
        let ends = (c.first_pos < c.end_pos).then(|| {
            (
                a.packets[c.first_pos].time(),
                a.packets[c.end_pos - 1].time(),
            )
        });
        out += &format!(" audio {ends:?} {}", c.offset_us);
    }
    out
}

fn assert_slices(full: &PacketIndex, win: &PacketIndex) {
    for (f, w) in full.streams.iter().zip(&win.streams) {
        let mut at = 0;
        for (i, p) in w.packets.iter().enumerate() {
            let found = f.packets[at..]
                .iter()
                .position(|q| (q.time(), q.size) == (p.time(), p.size))
                .unwrap_or_else(|| panic!("stream {}: {p:?} is not in the file", w.stream));
            assert!(
                found == 0 || i == 0 || w.gaps.contains(&i),
                "stream {}: hole of {found} before {i}",
                w.stream
            );
            at += found + 1;
        }
    }
}

fn check(path: &Path, spans: &[(i64, i64)]) {
    let origin = probe(path).unwrap().start;
    let full = scan_packets(path, &never).unwrap();
    for (&span, end_moves) in spans.iter().flat_map(|s| [(s, false), (s, true)]) {
        let win = index_segment(path, origin, ms(span.0), ms(span.1), end_moves, &never)
            .unwrap()
            .index;
        assert_slices(&full, &win);
        for mode in [CutMode::Keyframe, CutMode::Exact] {
            for snap in [SnapMode::Before, SnapMode::Nearest, SnapMode::After] {
                for edit_list in [false, true] {
                    assert_eq!(
                        describe(&win, origin, span, mode, snap, edit_list),
                        describe(&full, origin, span, mode, snap, edit_list),
                        "{path:?} {span:?} {mode:?} {snap:?} {edit_list}"
                    );
                }
            }
        }
    }
}

const SPANS: &[(i64, i64)] = &[
    (0, 2_000),
    (0, 12_000),
    (500, 1_100),
    (1_000, 2_000),
    (1_700, 9_300),
    (3_333, 8_008),
    (4_999, 5_034),
    (6_500, 11_900),
    (11_000, 20_000),
    (15_000, 16_000),
];

#[test]
fn windows_match_full_scan() {
    for (kind, cont) in [
        (Kind::ClosedGop, Cont::Mp4),
        (Kind::ClosedGop, Cont::Mov),
        (Kind::ClosedGop, Cont::Mkv),
        (Kind::ClosedGop, Cont::Ts),
        (Kind::OpenGopH264, Cont::Mp4),
        (Kind::OpenGopH264, Cont::Mkv),
        (Kind::OpenGopH264, Cont::Ts),
        (Kind::BFrames, Cont::Mp4),
        (Kind::BFrames, Cont::Mkv),
        (Kind::BFrames, Cont::Ts),
        (Kind::Ntsc2997, Cont::Mp4),
        (Kind::Ntsc2997, Cont::Ts),
        (Kind::Vfr, Cont::Mp4),
        (Kind::Vfr, Cont::Mkv),
        (Kind::AudioOffset, Cont::Mp4),
        (Kind::AudioOffset, Cont::Mkv),
        (Kind::AudioOffset, Cont::Ts),
        (Kind::TwoAudio, Cont::Mkv),
        (Kind::SubtitleTrack, Cont::Mkv),
        (Kind::SubtitleTrack, Cont::Mp4),
        (Kind::AttachedPicture, Cont::Mp4),
        (Kind::IntraOnly, Cont::Mov),
    ] {
        check(&generate(kind, cont).path, SPANS);
    }
    if x265_or_skip() {
        check(&generate(Kind::OpenGopHevc, Cont::Mkv).path, SPANS);
    }
}

#[test]
fn windows_match_full_scan_on_a_long_file() {
    let fx = generate(Kind::LongSparse, Cont::Mp4);
    check(
        &fx.path,
        &[(605_000, 1_203_000), (1_790_000, 1_900_000), (3, 1_799_999)],
    );
}

#[test]
fn a_long_file_is_read_only_around_the_cuts() {
    for cont in [Cont::Mp4, Cont::Mkv, Cont::Ts] {
        let fx = generate(Kind::LongSparse, cont);
        let origin = probe(&fx.path).unwrap().start;
        let w = index_segment(&fx.path, origin, ms(605_000), ms(1_203_000), false, &never).unwrap();
        // 18 000 packets in the file, 100 per GOP.
        assert!(w.packets_read < 1_000, "{cont:?}: {}", w.packets_read);
        let size = std::fs::metadata(&fx.path).unwrap().len();
        assert!(w.bytes_read < size / 10, "{cont:?}: {}", w.bytes_read);
        assert_eq!(w.index.streams[0].gaps.len(), 1);
    }
}

#[test]
fn the_packets_before_the_last_keyframe_are_read_too() {
    for cont in [Cont::Mp4, Cont::Mkv, Cont::Ts] {
        // A keyframe every 10 s, one of them less than the seek margin before the end.
        let fx = generate(Kind::LongSparse, cont);
        let origin = probe(&fx.path).unwrap().start;
        let full = scan_packets(&fx.path, &never).unwrap();
        let w = index_segment(&fx.path, origin, ms(605_000), ms(1_200_500), true, &never).unwrap();
        let frames = |index: &PacketIndex| {
            let v = &index.streams[0];
            let cut = plan_video_cut(
                v,
                origin,
                ms(605_000),
                ms(1_200_000),
                CutMode::Keyframe,
                SnapMode::Before,
                false,
            );
            (v.packets[cut.end_pos - 1].time(), cut.display_end)
        };
        assert_eq!(frames(&w.index), frames(&full), "{cont:?}");
    }
}

#[test]
fn the_packets_before_the_last_keyframe_are_read_only_when_the_end_can_move() {
    for cont in [Cont::Mp4, Cont::Mkv, Cont::Ts] {
        let fx = generate(Kind::LongSparse, cont);
        let origin = probe(&fx.path).unwrap().start;
        let read = |end, end_moves| {
            index_segment(&fx.path, origin, ms(605_000), ms(end), end_moves, &never).unwrap()
        };
        let (fixed, moves) = (read(1_201_500, false), read(1_201_500, true));
        // A GOP has 100 packets.
        assert!(
            fixed.packets_read + 100 <= moves.packets_read,
            "{cont:?}: {} and {}",
            fixed.packets_read,
            moves.packets_read
        );
        let key = |w: &Window| w.index.streams[0].packets[w.index.streams[0].gaps[0]].time();
        assert!(key(&fixed) > key(&moves), "{cont:?}");
    }
}

#[test]
fn merged_segments_plan_like_a_full_scan() {
    let fx = generate(Kind::ClosedGop, Cont::Mkv);
    let origin = probe(&fx.path).unwrap().start;
    let full = scan_packets(&fx.path, &never).unwrap();
    let spans = [(8_200, 11_000), (1_500, 9_000), (2_100, 2_900)];
    let windows: Vec<_> = spans
        .iter()
        .map(|&(s, e)| {
            index_segment(&fx.path, origin, ms(s), ms(e), false, &never)
                .unwrap()
                .index
        })
        .collect();
    let merged = merge_indexes(&windows.iter().collect::<Vec<_>>());
    assert_slices(&full, &merged);
    for span in spans {
        for mode in [CutMode::Keyframe, CutMode::Exact] {
            assert_eq!(
                describe(&merged, origin, span, mode, SnapMode::Before, false),
                describe(&full, origin, span, mode, SnapMode::Before, false),
            );
        }
    }
}
