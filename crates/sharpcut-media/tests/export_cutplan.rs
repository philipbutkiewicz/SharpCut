use sharpcut_testmedia::ffmpeg_bin;
use std::path::PathBuf;
use std::process::Command;

use sharpcut_media::Demuxer;
use sharpcut_media::export::StreamType;
use sharpcut_media::export::cutplan::{VideoCut, decodable_from, plan_audio_cut, plan_video_cut};
use sharpcut_media::export::index::{PacketMeta, StreamIndex, scan_packets};
use sharpcut_media::export::{CutMode, SnapMode, UnsupportedReason, VideoMethod};
use sharpcut_media::{MediaError, Rational, StreamKind, Timestamp};

const TB25: Rational = Rational::new(1, 25);

fn idx_tb(tb: Rational, kind: StreamType, p: &[(i64, i64, bool)]) -> StreamIndex {
    StreamIndex {
        stream: 0,
        kind,
        gaps: Vec::new(),
        time_base: tb,
        packets: p
            .iter()
            .map(|&(pts, dts, key)| PacketMeta {
                pts: Some(pts),
                dts: Some(dts),
                duration: 1,
                size: 100,
                key,
                discard: false,
                non_idr: false,
                block: None,
            })
            .collect(),
    }
}

fn idx(p: &[(i64, i64, bool)]) -> StreamIndex {
    idx_tb(TB25, StreamType::Video, p)
}

/// 30 frames, keyframes at 0, 10, 20, no reordering.
fn closed() -> StreamIndex {
    let p: Vec<_> = (0..30).map(|i| (i, i, i % 10 == 0)).collect();
    idx(&p)
}

fn t(pts: i64) -> Timestamp {
    Timestamp::new(pts, TB25)
}

fn cut(v: &StreamIndex, start: i64, mode: CutMode, snap: SnapMode) -> VideoCut {
    plan_video_cut(v, t(0), t(start), t(1000), mode, snap, true)
}

#[test]
fn keyframe_snap_nearest_before_after_table() {
    use SnapMode::{After, Before, Nearest};
    let v = closed();
    // (start, snap, expected actual start, copy without snap)
    let rows = [
        (10, Before, 10, true),
        (15, Before, 10, false),
        (5, Before, 0, false),
        (-3, Before, 0, false),
        (29, Before, 20, false),
        (10, After, 10, true),
        (11, After, 20, false),
        (25, After, 20, false),
        (3, After, 10, false),
        (14, Nearest, 10, false),
        (16, Nearest, 20, false),
        (15, Nearest, 10, false),
        (26, Nearest, 20, false),
    ];
    for (start, snap, want, copy) in rows {
        let c = cut(&v, start, CutMode::Keyframe, snap);
        assert_eq!(c.actual_start, t(want), "start {start} {snap:?}");
        let method = if copy {
            VideoMethod::Copy
        } else {
            VideoMethod::KeyframeSnap
        };
        assert_eq!(c.method, method, "start {start} {snap:?}");
        assert_eq!(c.first_pos, want as usize);
    }
}

#[test]
fn keyframe_snap_on_vfr_spacing_ties_go_before() {
    let tb = Rational::new(1, 1000);
    let v = idx_tb(
        tb,
        StreamType::Video,
        &[
            (0, 0, true),
            (100, 100, false),
            (450, 450, false),
            (700, 700, true),
            (900, 900, false),
            (2100, 2100, true),
            (2200, 2200, false),
        ],
    );
    let end = Timestamp::new(5000, tb);
    let run = |s: i64, snap| {
        plan_video_cut(
            &v,
            t(0),
            Timestamp::new(s, tb),
            end,
            CutMode::Keyframe,
            snap,
            true,
        )
        .actual_start
    };
    assert_eq!(run(1400, SnapMode::Nearest), Timestamp::new(700, tb));
    assert_eq!(run(1401, SnapMode::Nearest), Timestamp::new(2100, tb));
    assert_eq!(run(1400, SnapMode::After), Timestamp::new(2100, tb));
}

#[test]
fn keyframe_snap_ntsc_times_compare_exactly() {
    let tb = Rational::new(1001, 30000);
    let p: Vec<_> = (0..30).map(|i| (i, i, i % 10 == 0)).collect();
    let v = idx_tb(tb, StreamType::Video, &p);
    let end = Timestamp::new(100, Rational::new(1, 1));
    let run = |start: Timestamp, snap| {
        plan_video_cut(&v, t(0), start, end, CutMode::Keyframe, snap, true)
    };
    // frame 10 is at 10010/30000 s
    let on = run(
        Timestamp::new(10010, Rational::new(1, 30000)),
        SnapMode::Before,
    );
    assert_eq!(on.method, VideoMethod::Copy);
    assert_eq!(on.actual_start.pts, 10);
    // 0.334 s is just past frame 10
    let s = Timestamp::new(334, Rational::new(1, 1000));
    assert_eq!(run(s, SnapMode::Before).actual_start.pts, 10);
    assert_eq!(run(s, SnapMode::After).actual_start.pts, 20);
    // 0.333 s is just before frame 10 (0.33367 s)
    let s = Timestamp::new(333, Rational::new(1, 1000));
    assert_eq!(run(s, SnapMode::Before).actual_start.pts, 0);
}

#[test]
fn exact_on_keyframe_is_copy() {
    let v = closed();
    let c = cut(&v, 10, CutMode::Exact, SnapMode::Before);
    assert_eq!(c.method, VideoMethod::Copy);
    assert_eq!(c.actual_start, t(10));
    assert_eq!(c.first_pos, 10);
}

#[test]
fn exact_off_keyframe_edit_list_when_allowed() {
    let v = closed();
    let c = cut(&v, 13, CutMode::Exact, SnapMode::Before);
    assert_eq!(c.method, VideoMethod::EditList { lead_in_frames: 3 });
    assert_eq!(c.first_pos, 10);
    assert_eq!(c.actual_start, t(13));
}

#[test]
fn exact_off_keyframe_boundary_reencode_counts_frames() {
    let v = closed();
    let c = plan_video_cut(
        &v,
        t(0),
        t(13),
        t(1000),
        CutMode::Exact,
        SnapMode::Before,
        false,
    );
    assert_eq!(
        c.method,
        VideoMethod::BoundaryReencode {
            frames: 7,
            codec: String::new(),
            encoder: String::new()
        }
    );
    assert_eq!(c.actual_start, t(13));
    assert_eq!(c.first_pos, 10);
}

#[test]
fn boundary_reencode_frames_stop_at_segment_end() {
    let v = closed();
    let c = plan_video_cut(
        &v,
        t(0),
        t(13),
        t(16),
        CutMode::Exact,
        SnapMode::Before,
        false,
    );
    let VideoMethod::BoundaryReencode { frames, .. } = c.method else {
        panic!("{:?}", c.method);
    };
    assert_eq!(frames, 3);
}

#[test]
fn open_gop_leading_pictures_are_dropped_and_listed() {
    // decode order I2 B0 B1 P5 B3 B4, display 0..5
    let v = idx(&[
        (2, 0, true),
        (0, 1, false),
        (1, 2, false),
        (5, 3, false),
        (3, 4, false),
        (4, 5, false),
    ]);
    assert_eq!(v.leading(0), vec![1, 2]);
    let c = cut(&v, 2, CutMode::Keyframe, SnapMode::Before);
    assert_eq!(c.method, VideoMethod::Copy);
    assert_eq!(c.first_pos, 0);
    assert_eq!(c.drop, vec![1, 2]);
    assert_eq!(c.actual_start, t(2));
}

#[test]
fn leading_pictures_of_the_start_key_are_never_a_start_frame() {
    let v = idx(&[
        (2, 0, true),
        (0, 1, false),
        (1, 2, false),
        (5, 3, false),
        (3, 4, false),
        (4, 5, false),
    ]);
    let c = cut(&v, 0, CutMode::Exact, SnapMode::Before);
    assert_eq!(c.method, VideoMethod::Copy);
    assert_eq!(c.actual_start, t(2));
}

/// I0 P4 B2 B1 B3 | I8 B6 B7 P12
fn reordered() -> StreamIndex {
    idx(&[
        (0, 0, true),
        (4, 1, false),
        (2, 2, false),
        (1, 3, false),
        (3, 4, false),
        (8, 5, true),
        (6, 6, false),
        (7, 7, false),
        (12, 8, false),
    ])
}

#[test]
fn bframe_tail_extends_to_cover_displayed_frames_before_end() {
    let v = reordered();
    // frames 0..2 displayed: P4 (pos 1) is needed, B1 (pos 3) is the last one shown
    let c = plan_video_cut(
        &v,
        t(0),
        t(0),
        t(3),
        CutMode::Keyframe,
        SnapMode::Before,
        true,
    );
    assert_eq!(c.first_pos, 0);
    assert_eq!(c.end_pos, 4);
    assert_eq!(c.display_end, t(3));
}

#[test]
fn end_includes_next_key_when_its_leading_pictures_show_before_end() {
    let v = reordered();
    let c = plan_video_cut(
        &v,
        t(0),
        t(0),
        t(7),
        CutMode::Keyframe,
        SnapMode::Before,
        true,
    );
    assert_eq!(c.end_pos, 7);
}

#[test]
fn end_at_a_keyframe_stops_before_it() {
    let v = closed();
    let c = plan_video_cut(
        &v,
        t(0),
        t(0),
        t(10),
        CutMode::Keyframe,
        SnapMode::Before,
        true,
    );
    assert_eq!(c.end_pos, 10);
}

#[test]
fn display_end_is_clamped_to_the_last_frame() {
    let v = closed();
    let c = plan_video_cut(
        &v,
        t(0),
        t(20),
        t(1000),
        CutMode::Keyframe,
        SnapMode::Before,
        true,
    );
    assert_eq!(c.end_pos, 30);
    assert_eq!(c.display_end, t(30));
}

#[test]
fn segment_inside_one_gop_between_keyframes_before_mode_is_snap_to_previous() {
    let v = closed();
    let c = plan_video_cut(
        &v,
        t(0),
        t(12),
        t(17),
        CutMode::Keyframe,
        SnapMode::Before,
        true,
    );
    assert_eq!(c.method, VideoMethod::KeyframeSnap);
    assert_eq!(c.actual_start, t(10));
    assert_eq!(c.end_pos, 17);
    let a = plan_video_cut(
        &v,
        t(0),
        t(12),
        t(17),
        CutMode::Keyframe,
        SnapMode::After,
        true,
    );
    assert_eq!(
        a.method,
        VideoMethod::Unsupported(UnsupportedReason::NoVideoInRange)
    );
}

#[test]
fn empty_range_is_no_video_in_range() {
    let none = VideoMethod::Unsupported(UnsupportedReason::NoVideoInRange);
    let v = closed();
    for (s, e, mode) in [
        (15, 15, CutMode::Keyframe),
        (15, 12, CutMode::Exact),
        (40, 50, CutMode::Exact),
        (40, 50, CutMode::Keyframe),
        (30, 50, CutMode::Keyframe),
    ] {
        let c = plan_video_cut(&v, t(0), t(s), t(e), mode, SnapMode::Before, true);
        assert_eq!(c.method, none, "{s}..{e}");
    }
    let empty = idx(&[]);
    let c = cut(&empty, 0, CutMode::Keyframe, SnapMode::Before);
    assert_eq!(c.method, none);
}

#[test]
fn intra_only_never_needs_reencode() {
    let p: Vec<_> = (0..30).map(|i| (i, i, true)).collect();
    let v = idx(&p);
    for start in [0, 7, 13, 29] {
        let c = plan_video_cut(
            &v,
            t(0),
            t(start),
            t(1000),
            CutMode::Exact,
            SnapMode::Before,
            false,
        );
        assert_eq!(c.method, VideoMethod::Copy, "start {start}");
        assert_eq!(c.actual_start, t(start));
    }
}

fn audio() -> StreamIndex {
    let p: Vec<_> = (0..100)
        .map(|i| PacketMeta {
            pts: Some(i * 1024),
            dts: Some(i * 1024),
            duration: 1024,
            size: 300,
            key: true,
            discard: false,
            non_idr: false,
            block: None,
        })
        .collect();
    StreamIndex {
        gaps: Vec::new(),
        stream: 1,
        kind: StreamType::Audio,
        time_base: Rational::new(1, 48000),
        packets: p,
    }
}

#[test]
fn audio_cut_packet_granularity_offset() {
    let a = audio();
    let tb = Rational::new(1, 48000);
    let end = Timestamp::new(60000, tb);
    let c = plan_audio_cut(&a, t(0), Timestamp::new(1500, tb), end);
    assert_eq!(c.first_pos, 1);
    assert!((-21333..=0).contains(&c.offset_us), "{}", c.offset_us);
    assert_eq!(c.offset_us, -9917);
    let c = plan_audio_cut(&a, t(0), Timestamp::new(5 * 1024, tb), end);
    assert_eq!((c.first_pos, c.offset_us), (5, 0));
    let c = plan_audio_cut(&a, t(0), Timestamp::new(100, Rational::new(1, 1000)), end);
    assert_eq!(c.first_pos, 4);
    assert!((-21333..=0).contains(&c.offset_us), "{}", c.offset_us);
    // 60000 / 1024 = 58.6: packets 0..=58 start below end
    assert_eq!(c.end_pos, 59);
}

#[test]
fn audio_cut_before_first_packet_reports_positive_offset() {
    let a = audio();
    let tb = Rational::new(1, 48000);
    let c = plan_audio_cut(&a, t(0), Timestamp::new(-480, tb), Timestamp::new(9000, tb));
    assert_eq!(c.first_pos, 0);
    assert_eq!(c.offset_us, 10_000);
}

/// None when the sample could not be made
/// without libx264 and `SHARPCUT_ALLOW_NO_X264=1`.
fn make_sample(name: &str, x264: &[&str]) -> Option<(tempfile::TempDir, PathBuf)> {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join(name);
    let status = Command::new(ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args([
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x120:rate=25:duration=3",
        ])
        .args([
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=3",
        ])
        .args(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac"])
        .args(x264)
        .arg(&out)
        .output()
        .unwrap();
    if !status.status.success() {
        let err = String::from_utf8_lossy(&status.stderr);
        if err.contains("libx264") && std::env::var("SHARPCUT_ALLOW_NO_X264").as_deref() == Ok("1")
        {
            eprintln!("SKIP: libx264 missing");
            return None;
        }
        panic!("ffmpeg failed: {err}");
    }
    Some((dir, out))
}

const CLOSED: [&str; 8] = [
    "-g",
    "10",
    "-bf",
    "0",
    "-sc_threshold",
    "0",
    "-movflags",
    "+faststart",
];
const OPEN: [&str; 10] = [
    "-g",
    "25",
    "-bf",
    "3",
    "-sc_threshold",
    "0",
    "-x264-params",
    "open-gop=1",
    "-movflags",
    "+faststart",
];

#[test]
fn scan_packets_matches_demux_for_closed_gop_fixture() {
    let Some((_d, path)) = make_sample("closed.mp4", &CLOSED) else {
        return;
    };
    let index = scan_packets(&path, &|| false).unwrap();
    let mut d = Demuxer::open(&path, None).unwrap();
    let mut video = Vec::new();
    let mut audio = 0;
    while let Some(p) = d.read().unwrap() {
        match p.kind {
            StreamKind::Video => video.push((p.pts, p.dts, p.keyframe)),
            StreamKind::Audio => audio += 1,
        }
    }
    let v = index
        .streams
        .iter()
        .find(|s| s.kind == StreamType::Video)
        .unwrap();
    let a = index
        .streams
        .iter()
        .find(|s| s.kind == StreamType::Audio)
        .unwrap();
    assert_eq!(a.packets.len(), audio);
    assert_eq!(v.packets.len(), video.len());
    assert_eq!(v.packets.len(), 75);
    for (m, (pts, dts, key)) in v.packets.iter().zip(&video) {
        assert_eq!(m.pts, pts.map(|t| t.pts));
        assert_eq!(m.dts, dts.map(|t| t.pts));
        assert_eq!(m.key, *key);
        assert!(m.size > 0);
    }
    assert_eq!(v.packets.iter().filter(|p| p.key).count(), 8);
    assert_eq!(
        v.bytes_in(0..v.packets.len()),
        v.packets.iter().map(|p| p.size as u64).sum()
    );
}

#[test]
fn scan_packets_honours_cancel() {
    let Some((_d, path)) = make_sample("closed.mp4", &CLOSED) else {
        return;
    };
    let r = scan_packets(&path, &|| true);
    assert_eq!(r.err(), Some(MediaError::Cancelled));
}

#[test]
fn scan_packets_missing_file_is_not_found() {
    let r = scan_packets(std::path::Path::new("/nonexistent/x.mp4"), &|| false);
    assert_eq!(r.err(), Some(MediaError::NotFound));
}

#[test]
fn decodable_from_open_gop_keyframe_drops_leading_and_decodes() {
    let Some((_d, path)) = make_sample("open.mp4", &OPEN) else {
        return;
    };
    let index = scan_packets(&path, &|| false).unwrap();
    let v = index
        .streams
        .iter()
        .find(|s| s.kind == StreamType::Video)
        .unwrap();
    let key = v
        .packets
        .iter()
        .enumerate()
        .filter(|(_, p)| p.key)
        .map(|(i, _)| i)
        .nth(1)
        .expect("second keyframe");
    assert!(!v.leading(key).is_empty(), "fixture should be open GOP");
    let until = Timestamp::new(v.packets.len() as i64 * 1000, Rational::new(1, 1000));
    assert!(decodable_from(&path, v, t(0), key, until, &|| false).unwrap());
}

fn video(path: &std::path::Path) -> StreamIndex {
    let index = scan_packets(path, &|| false).unwrap();
    index
        .streams
        .into_iter()
        .find(|s| s.kind == StreamType::Video)
        .unwrap()
}

fn keys(v: &StreamIndex) -> Vec<usize> {
    (0..v.packets.len()).filter(|&i| v.packets[i].key).collect()
}

fn far() -> Timestamp {
    Timestamp::new(1000, Rational::new(1, 1))
}

#[test]
fn decodable_from_every_mpegts_keyframe() {
    let Some((_d, path)) = make_sample("closed.ts", &["-g", "25", "-sc_threshold", "0"]) else {
        return;
    };
    let v = video(&path);
    for k in keys(&v) {
        assert!(
            decodable_from(&path, &v, t(0), k, far(), &|| false).unwrap(),
            "key {k}"
        );
    }
}

#[test]
fn decodable_from_ignores_pre_roll_hidden_by_an_edit_list() {
    let Some((d, path)) = make_sample("src.mp4", &["-g", "50", "-sc_threshold", "0"]) else {
        return;
    };
    let cut = d.path().join("cut.mp4");
    let ok = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-y", "-ss", "1.5", "-i"])
        .arg(&path)
        .args(["-c", "copy"])
        .arg(&cut)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    let v = video(&cut);
    assert!(v.packets[0].pts.unwrap() < 0, "fixture has an edit list");
    assert!(decodable_from(&cut, &v, t(0), 0, far(), &|| false).unwrap());
}

#[test]
fn decodable_from_flags_intra_refresh_keyframe() {
    let args = ["-x264-params", "intra-refresh=1", "-g", "25", "-bf", "0"];
    let Some((_d, path)) = make_sample("gdr.mp4", &args) else {
        return;
    };
    let v = video(&path);
    let k = keys(&v)[1];
    assert!(!decodable_from(&path, &v, t(0), k, far(), &|| false).unwrap());
}

#[test]
fn times_are_relative_to_the_origin() {
    let p: Vec<_> = (0..30).map(|i| (i + 37, i + 37, i % 10 == 0)).collect();
    let v = idx(&p);
    let c = plan_video_cut(
        &v,
        t(37),
        t(0),
        t(10),
        CutMode::Exact,
        SnapMode::Before,
        false,
    );
    assert_eq!(c.method, VideoMethod::Copy);
    assert_eq!((c.actual_start, c.display_end), (t(0), t(10)));
    assert_eq!((c.first_pos, c.end_pos), (0, 10));
    let c = plan_video_cut(
        &v,
        t(37),
        t(13),
        t(17),
        CutMode::Keyframe,
        SnapMode::Before,
        true,
    );
    assert_eq!((c.actual_start, c.first_pos), (t(10), 10));

    let mut a = audio();
    for p in &mut a.packets {
        p.pts = p.pts.map(|x| x + 48_000);
    }
    let tb = Rational::new(1, 48000);
    let c = plan_audio_cut(
        &a,
        Timestamp::new(48_000, tb),
        Timestamp::new(1500, tb),
        Timestamp::new(9000, tb),
    );
    assert_eq!((c.first_pos, c.offset_us), (1, -9917));
}

#[test]
fn audio_cut_from_the_start_keeps_priming() {
    let mut a = audio();
    for p in &mut a.packets {
        p.pts = p.pts.map(|x| x - 1024);
    }
    let c = plan_audio_cut(&a, t(0), t(0), t(10));
    assert_eq!((c.first_pos, c.offset_us), (0, -21333));
    let c = plan_audio_cut(&a, t(0), t(1), t(10));
    assert!(c.first_pos > 0);
}
