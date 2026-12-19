use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use ffmpeg_next as ff;
use sharpcut_media::export::copy::{PartCopy, PartStats, SourceReader, StreamClock, copy_part};
use sharpcut_media::export::cutplan::{VideoCut, plan_audio_cut, plan_video_cut};
use sharpcut_media::export::index::{PacketIndex, StreamIndex, index_segment, scan_packets};
use sharpcut_media::export::mux::{Muxer, OutputStreamSpec};
use sharpcut_media::export::{Container, CutMode, SnapMode, StreamType};
use sharpcut_media::{MediaError, Rational, Timestamp, probe};
use sharpcut_testmedia::{
    Cont, Facts, Kind, assert_clean, generate, inspect, x264_or_skip, x265_or_skip,
};
use tempfile::TempDir;

fn ms(v: i64) -> Timestamp {
    Timestamp::new(v, Rational::new(1, 1000))
}

struct Source {
    path: PathBuf,
    index: PacketIndex,
    origin: Timestamp,
}

impl Source {
    fn new(path: &Path) -> Source {
        Source {
            path: path.to_path_buf(),
            index: scan_packets(path, &|| false).unwrap(),
            origin: probe(path).unwrap().start,
        }
    }

    fn of(&self, kind: StreamType) -> Vec<&StreamIndex> {
        self.index
            .streams
            .iter()
            .filter(|s| s.kind == kind)
            .collect()
    }

    fn video(&self) -> &StreamIndex {
        self.of(StreamType::Video)[0]
    }

    /// Segment time of source frame `n` of a 30 fps fixture.
    fn frame(&self, n: u32) -> Timestamp {
        let v = self.video();
        let first = v.packets.iter().filter_map(|p| p.pts).min().unwrap();
        let ticks = n as i64 * v.time_base.den as i64 / (30 * v.time_base.num as i64);
        let origin = self.origin.rescale(v.time_base).pts;
        Timestamp::new(first + ticks - origin, v.time_base)
    }

    fn selected(&self) -> Vec<usize> {
        self.index
            .streams
            .iter()
            .filter(|s| {
                matches!(
                    s.kind,
                    StreamType::Video | StreamType::Audio | StreamType::Subtitle
                )
            })
            .map(|s| s.stream)
            .collect()
    }

    fn muxer(&self, out: &Path, container: Container) -> Muxer {
        let input = ff::format::input(&self.path).unwrap();
        let specs: Vec<_> = self
            .selected()
            .into_iter()
            .map(|i| {
                let s = &self.index.streams[i];
                OutputStreamSpec {
                    source_index: i,
                    kind: s.kind,
                    params: input.stream(i).unwrap().parameters(),
                    src_tb: s.time_base,
                    metadata: Vec::new(),
                    attached_pic: None,
                    disposition: 0,
                }
            })
            .collect();
        Muxer::create(out, container, &specs, &[]).unwrap()
    }

    fn cut(&self, start: Timestamp, end: Timestamp) -> VideoCut {
        plan_video_cut(
            self.video(),
            self.origin,
            start,
            end,
            CutMode::Keyframe,
            SnapMode::Before,
            false,
        )
    }

    /// Frames at or after the cut's end that are only there as references.
    fn tail_frames(&self, c: &VideoCut) -> u32 {
        let v = self.video();
        let end = c.display_end.rescale(v.time_base).pts + self.origin.rescale(v.time_base).pts;
        (c.first_pos..c.end_pos)
            .filter(|i| !c.drop.contains(i) && v.packets[*i].time().unwrap() >= end)
            .count() as u32
    }

    fn copy(
        &self,
        reader: &mut SourceReader,
        (start, end): (Timestamp, Timestamp),
        mux: &mut Muxer,
        clock: &mut StreamClock,
        cancel: &(dyn Fn() -> bool + Sync),
        on_bytes: &mut dyn FnMut(u64),
    ) -> Result<PartStats, MediaError> {
        let cut = self.cut(start, end);
        let audio = self
            .of(StreamType::Audio)
            .into_iter()
            .map(|a| {
                let c = plan_audio_cut(a, self.origin, cut.actual_start, cut.display_end);
                (a.stream, c)
            })
            .collect();
        let part = PartCopy {
            video_stream: self.video().stream,
            video: &cut,
            audio,
            passthrough: self
                .of(StreamType::Subtitle)
                .iter()
                .map(|s| s.stream)
                .collect(),
            index: &self.index,
            start: cut.actual_start,
            end,
        };
        copy_part(reader, &part, mux, clock, cancel, on_bytes)
    }
}

struct Output {
    path: PathBuf,
    stats: Vec<PartStats>,
    _dir: TempDir,
}

fn export(src: &Source, parts: &[(Timestamp, Timestamp)], container: Container) -> Output {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join(format!("out.{}", container.ext()));
    let mut mux = src.muxer(&path, container);
    let mut reader = SourceReader::open(&src.path, &src.selected()).unwrap();
    let mut clock = StreamClock::default();
    let stats = parts
        .iter()
        .map(|&p| {
            src.copy(&mut reader, p, &mut mux, &mut clock, &|| false, &mut |_| {})
                .unwrap()
        })
        .collect();
    mux.finish().unwrap();
    Output {
        path,
        stats,
        _dir: dir,
    }
}

fn counters(f: &Facts) -> Vec<u32> {
    f.frame_counters.iter().map(|c| c.unwrap()).collect()
}

fn us(p: i64, tb: Rational) -> i64 {
    Timestamp::new(p, tb)
        .rescale(Rational::new(1, 1_000_000))
        .pts
}

/// Output packets as (pts_us, dts_us, duration_us).
fn packets(path: &Path, kind: StreamType, nth: usize) -> Vec<(i64, i64, i64)> {
    let idx = scan_packets(path, &|| false).unwrap();
    let s = idx
        .streams
        .iter()
        .filter(|s| s.kind == kind)
        .nth(nth)
        .unwrap();
    s.packets
        .iter()
        .map(|p| {
            (
                us(p.pts.unwrap(), s.time_base),
                us(p.dts.or(p.pts).unwrap(), s.time_base),
                us(p.duration, s.time_base),
            )
        })
        .collect()
}

fn assert_dts_increasing(path: &Path) {
    let idx = scan_packets(path, &|| false).unwrap();
    for s in &idx.streams {
        let dts: Vec<i64> = s.packets.iter().filter_map(|p| p.dts).collect();
        assert!(dts.windows(2).all(|w| w[1] > w[0]), "stream {}", s.stream);
    }
}

fn assert_unique_pts(path: &Path) {
    let mut pts: Vec<i64> = packets(path, StreamType::Video, 0)
        .iter()
        .map(|p| p.0)
        .collect();
    pts.sort();
    assert!(pts.windows(2).all(|w| w[1] > w[0]), "pts collide");
}

/// Exports one segment per range and checks the displayed source frames.
fn check_frames(src: &Source, ranges: &[(u32, u32)], container: Container) -> Output {
    let parts: Vec<_> = ranges
        .iter()
        .map(|&(a, b)| (src.frame(a), src.frame(b)))
        .collect();
    let out = export(src, &parts, container);
    let want: Vec<u32> = ranges
        .iter()
        .zip(&parts)
        .flat_map(|(&(a, b), &(s, e))| a..b + src.tail_frames(&src.cut(s, e)))
        .collect();
    let f = inspect(&out.path);
    assert_clean(&f);
    assert_eq!(counters(&f), want);
    out
}

#[test]
fn single_part_copy_has_contiguous_counters_and_clean_decode() {
    if !x264_or_skip() {
        return;
    }
    let fx = generate(Kind::ClosedGop, Cont::Mp4);
    let src = Source::new(&fx.path);
    for c in [Container::Mkv, Container::Mp4] {
        check_frames(&src, &[(60, 150)], c);
    }
}

#[test]
fn part_copy_from_ts_source_finds_its_start() {
    if !x264_or_skip() {
        return;
    }
    let fx = generate(Kind::ClosedGop, Cont::Ts);
    check_frames(&Source::new(&fx.path), &[(210, 270)], Container::Mp4);
}

#[test]
fn part_starting_at_open_gop_keyframe_drops_leading_pictures_no_green() {
    if !x264_or_skip() {
        return;
    }
    let mut kinds = vec![Kind::OpenGopH264];
    if x265_or_skip() {
        kinds.push(Kind::OpenGopHevc);
    }
    for kind in kinds {
        let fx = generate(kind, Cont::Mp4);
        let src = Source::new(&fx.path);
        let cut = src.cut(ms(2000), ms(5000));
        assert!(!cut.drop.is_empty(), "{kind:?} has no leading pictures");
        for c in [Container::Mkv, Container::Mp4] {
            check_frames(&src, &[(60, 150)], c);
        }
    }
}

// H.264 open GOP is left out of the decode check: see the note in copy.rs.
#[test]
fn open_gop_parts_appended_decode_clean_and_tail_frame_does_not_collide() {
    if !x265_or_skip() {
        return;
    }
    let fx = generate(Kind::OpenGopHevc, Cont::Mp4);
    let src = Source::new(&fx.path);
    assert!(src.tail_frames(&src.cut(src.frame(30), src.frame(120))) > 0);
    for c in [Container::Mkv, Container::Mp4] {
        let out = check_frames(&src, &[(30, 120), (180, 240)], c);
        assert_unique_pts(&out.path);
        assert_dts_increasing(&out.path);
    }
}

#[test]
fn h264_open_gop_tail_frame_does_not_collide_with_next_part() {
    if !x264_or_skip() {
        return;
    }
    let fx = generate(Kind::OpenGopH264, Cont::Mp4);
    let src = Source::new(&fx.path);
    let parts = [
        (src.frame(30), src.frame(120)),
        (src.frame(120), src.frame(240)),
    ];
    assert!(src.tail_frames(&src.cut(parts[0].0, parts[0].1)) > 0);
    for c in [Container::Mkv, Container::Mp4] {
        let out = export(&src, &parts, c);
        assert_unique_pts(&out.path);
        assert_dts_increasing(&out.path);
    }
}

#[test]
fn b_frame_stream_dts_strictly_increasing_in_output() {
    if !x264_or_skip() {
        return;
    }
    let fx = generate(Kind::BFrames, Cont::Mp4);
    let src = Source::new(&fx.path);
    for c in [Container::Mkv, Container::Mp4] {
        let out = check_frames(&src, &[(30, 75), (150, 210), (0, 45)], c);
        assert_dts_increasing(&out.path);
    }
}

#[test]
fn two_parts_appended_have_continuous_video_pts_and_no_overlap() {
    if !x264_or_skip() {
        return;
    }
    let fx = generate(Kind::ClosedGop, Cont::Mp4);
    let src = Source::new(&fx.path);
    let out = check_frames(&src, &[(30, 90), (180, 240)], Container::Mp4);
    let f = inspect(&out.path);
    assert!(
        f.video_pts_us
            .windows(2)
            .all(|w| (w[1] - w[0] - 33_333).abs() <= 1),
        "{:?}",
        f.video_pts_us
    );
}

#[test]
fn audio_offset_reported_and_av_skew_within_one_packet() {
    if !x264_or_skip() {
        return;
    }
    const PACKET_US: i64 = 21_334;
    let fx = generate(Kind::ClosedGop, Cont::Mp4);
    let src = Source::new(&fx.path);
    let out = export(&src, &[(ms(2000), ms(4000))], Container::Mp4);
    let (stream, offset) = out.stats[0].audio_offset_us[0];
    assert_eq!(stream, src.of(StreamType::Audio)[0].stream);
    assert!((-PACKET_US..=0).contains(&offset), "{offset}");
    let skew = packets(&out.path, StreamType::Audio, 0)[0].0
        - packets(&out.path, StreamType::Video, 0)[0].0;
    assert!((skew - offset).abs() <= 1000, "{skew} {offset}");

    let fx = generate(Kind::AudioOffset, Cont::Mkv);
    let src = Source::new(&fx.path);
    let out = export(&src, &[(ms(0), ms(3000))], Container::Mkv);
    let offset = out.stats[0].audio_offset_us[0].1;
    assert!((offset - 500_000).abs() <= 2 * PACKET_US, "{offset}");
    let skew = packets(&out.path, StreamType::Audio, 0)[0].0
        - packets(&out.path, StreamType::Video, 0)[0].0;
    assert!((skew - offset).abs() <= 2000, "{skew} {offset}");
}

#[test]
fn join_drops_overlapping_audio_packet() {
    if !x264_or_skip() {
        return;
    }
    let fx = generate(Kind::ClosedGop, Cont::Mp4);
    let src = Source::new(&fx.path);
    let parts = [(ms(1000), ms(3000)), (ms(3000), ms(5000))];
    let out = export(&src, &parts, Container::Mp4);
    let planned: usize = parts
        .iter()
        .map(|&(s, e)| {
            let cut = src.cut(s, e);
            let a = plan_audio_cut(
                src.of(StreamType::Audio)[0],
                src.origin,
                cut.actual_start,
                cut.display_end,
            );
            a.end_pos - a.first_pos
        })
        .sum();
    let audio = packets(&out.path, StreamType::Audio, 0);
    assert_eq!(audio.len(), planned - 1);
    assert!(
        audio.windows(2).all(|w| w[1].0 >= w[0].0 + w[0].2 - 1000),
        "overlap"
    );
    // The second part's offset is that of the first packet actually kept.
    assert!(out.stats[1].audio_offset_us[0].1 > 0);
}

#[test]
fn ntsc_part_boundaries_do_not_drift_over_20_joins() {
    if !x264_or_skip() {
        return;
    }
    let fx = generate(Kind::Ntsc2997, Cont::Mp4);
    let src = Source::new(&fx.path);
    let frame = Rational::new(1001, 30000);
    let parts: Vec<_> = (0..21i64)
        .map(|n| {
            let k = n % 10;
            (
                Timestamp::new(k * 30, frame),
                Timestamp::new((k + 1) * 30, frame),
            )
        })
        .collect();
    let out = export(&src, &parts, Container::Mp4);
    let idx = scan_packets(&out.path, &|| false).unwrap();
    let v = &idx.streams[src.video().stream];
    let mut pts: Vec<i64> = v.packets.iter().map(|p| p.pts.unwrap()).collect();
    pts.sort();
    assert_eq!(pts.len(), 21 * 30);
    for (i, p) in pts.iter().enumerate() {
        assert_eq!(
            Timestamp::new(p - pts[0], v.time_base),
            Timestamp::new(i as i64, frame),
            "frame {i}"
        );
    }
    let last = packets(&out.path, StreamType::Audio, 0).last().unwrap().0;
    assert!((last - 21 * 1_001_000).abs() < 100_000, "{last}");
}

#[test]
fn multiple_audio_tracks_all_copied() {
    if !x264_or_skip() {
        return;
    }
    let fx = generate(Kind::TwoAudio, Cont::Mkv);
    let src = Source::new(&fx.path);
    let out = export(&src, &[(ms(2000), ms(5000))], Container::Mkv);
    assert_eq!(out.stats[0].audio_offset_us.len(), 2);
    for n in 0..2 {
        let a = packets(&out.path, StreamType::Audio, n);
        assert!((138..=145).contains(&a.len()), "track {n}: {}", a.len());
    }
}

#[test]
fn subtitle_packets_in_range_are_copied_and_rebased() {
    if !x264_or_skip() {
        return;
    }
    // Cues at 1 to 3 s and 5 to 7 s.
    let fx = generate(Kind::SubtitleTrack, Cont::Mkv);
    let src = Source::new(&fx.path);
    let out = export(&src, &[(ms(2000), ms(6000))], Container::Mkv);
    let subs: Vec<_> = packets(&out.path, StreamType::Subtitle, 0)
        .iter()
        .map(|p| (p.0, p.2))
        .collect();
    let video = packets(&out.path, StreamType::Video, 0)[0].0;
    let rel: Vec<_> = subs.iter().map(|&(p, d)| (p - video, d)).collect();
    assert_eq!(rel, [(0, 1_000_000), (3_000_000, 1_000_000)]);
}

#[test]
fn cancel_mid_copy_returns_cancelled_within_one_packet() {
    if !x264_or_skip() {
        return;
    }
    let fx = generate(Kind::ClosedGop, Cont::Mp4);
    let src = Source::new(&fx.path);
    let dir = TempDir::new().unwrap();
    let mut mux = src.muxer(&dir.path().join("c.mkv"), Container::Mkv);
    let mut reader = SourceReader::open(&src.path, &src.selected()).unwrap();
    let written = AtomicUsize::new(0);
    let r = src.copy(
        &mut reader,
        (ms(0), ms(10_000)),
        &mut mux,
        &mut StreamClock::default(),
        &|| written.load(Ordering::SeqCst) >= 5,
        &mut |_| {
            written.fetch_add(1, Ordering::SeqCst);
        },
    );
    assert_eq!(r.err(), Some(MediaError::Cancelled));
    assert_eq!(written.load(Ordering::SeqCst), 5);
}

#[test]
fn vfr_source_keeps_original_pts_spacing() {
    if !x264_or_skip() {
        return;
    }
    let fx = generate(Kind::Vfr, Cont::Mp4);
    let src = Source::new(&fx.path);
    let cut = src.cut(ms(2000), ms(5000));
    let v = src.video();
    let mut want: Vec<i64> = (cut.first_pos..cut.end_pos)
        .filter(|i| !cut.drop.contains(i))
        .map(|i| us(v.packets[i].pts.unwrap(), v.time_base))
        .filter(|&t| t < 5_000_000)
        .collect();
    want.sort();
    let out = export(&src, &[(ms(2000), ms(5000))], Container::Mp4);
    let mut got: Vec<i64> = packets(&out.path, StreamType::Video, 0)
        .iter()
        .map(|p| p.0)
        .collect();
    got.sort();
    got.truncate(want.len());
    let gaps = |v: &[i64]| v.windows(2).map(|w| w[1] - w[0]).collect::<Vec<_>>();
    assert!(gaps(&want).iter().any(|g| (g - 33_333).abs() > 5_000));
    for (a, b) in gaps(&want).iter().zip(gaps(&got)) {
        assert!((a - b).abs() <= 2, "{a} {b}");
    }
}

#[test]
fn a_source_cut_short_after_the_scan_fails_the_copy() {
    if !x264_or_skip() {
        return;
    }
    for cont in [Cont::Mkv, Cont::Ts] {
        let fx = generate(Kind::ClosedGop, cont);
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(fx.path.file_name().unwrap());
        std::fs::copy(&fx.path, &path).unwrap();
        let src = Source::new(&path);
        let len = std::fs::metadata(&path).unwrap().len();
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_len(len * 3 / 5).unwrap();

        let mut mux = src.muxer(&dir.path().join("o.mkv"), Container::Mkv);
        let mut reader = SourceReader::open(&src.path, &src.selected()).unwrap();
        let r = src.copy(
            &mut reader,
            (ms(0), ms(10_000)),
            &mut mux,
            &mut StreamClock::default(),
            &|| false,
            &mut |_| {},
        );
        assert_eq!(
            r.err(),
            Some(MediaError::Truncated { partial: true }),
            "{cont:?}"
        );
    }
}

#[test]
fn a_windowed_index_copies_the_same_packets_as_a_full_scan() {
    for (kind, cont, out) in [
        (Kind::ClosedGop, Cont::Mp4, Container::Mp4),
        (Kind::ClosedGop, Cont::Mkv, Container::Mkv),
        (Kind::ClosedGop, Cont::Ts, Container::MpegTs),
        (Kind::BFrames, Cont::Mkv, Container::Mkv),
        (Kind::OpenGopH264, Cont::Mp4, Container::Mp4),
        (Kind::AudioOffset, Cont::Ts, Container::Mkv),
        (Kind::Vfr, Cont::Mkv, Container::Mkv),
        (Kind::TwoAudio, Cont::Mkv, Container::Mkv),
        (Kind::SubtitleTrack, Cont::Mkv, Container::Mkv),
    ] {
        let fx = generate(kind, cont);
        let mut src = Source::new(&fx.path);
        for span in [(0, 12_000), (1_700, 9_300), (6_500, 8_000)] {
            let parts = [(ms(span.0), ms(span.1))];
            src.index = scan_packets(&src.path, &|| false).unwrap();
            let full = export(&src, &parts, out);
            src.index = index_segment(&src.path, src.origin, parts[0].0, parts[0].1, &|| false)
                .unwrap()
                .index;
            let windowed = export(&src, &parts, out);
            for stream in &src.index.streams {
                let n = src
                    .of(stream.kind)
                    .iter()
                    .position(|s| s.stream == stream.stream)
                    .unwrap();
                assert_eq!(
                    packets(&windowed.path, stream.kind, n),
                    packets(&full.path, stream.kind, n),
                    "{kind:?} {cont:?} {span:?} {:?} {n}",
                    stream.kind
                );
            }
            assert_eq!(windowed.stats, full.stats, "{kind:?} {cont:?} {span:?}");
        }
    }
}
