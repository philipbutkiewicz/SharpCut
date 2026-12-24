use std::path::{Path, PathBuf};
use std::process::Command;

use ffmpeg_next as ff;
use sharpcut_media::export::containers::{Compat, check_stream};
use sharpcut_media::export::cutplan::{AudioCut, VideoCut, plan_audio_cut, plan_video_cut};
use sharpcut_media::export::editlist::{
    LeadIn, patch_edit_list, prepare_edit_list_part, trim_edit_list,
};
use sharpcut_media::export::index::{PacketIndex, StreamIndex, scan_packets};
use sharpcut_media::export::mux::{Muxer, OutputStreamSpec};
use sharpcut_media::export::remux::{remux, remux_reshaped};
use sharpcut_media::export::reshape::Reshape;
use sharpcut_media::export::streams::{SourceStream, probe_streams};
use sharpcut_media::export::{Container, CutMode, SnapMode, StreamType, VideoMethod};
use sharpcut_media::transcode::Rotate;
use sharpcut_media::{Rational, Timestamp, probe};
use sharpcut_testmedia::{
    Cont, Facts, Kind, assert_clean, assert_frames, ffmpeg_bin, generate, inspect, x264_or_skip,
    x265_or_skip,
};
use tempfile::TempDir;

fn never() -> bool {
    false
}

fn stream(idx: &PacketIndex, kind: StreamType) -> Option<&StreamIndex> {
    idx.streams.iter().find(|s| s.kind == kind)
}

/// Raw pts of the displayed frames, in display order.
fn shown(v: &StreamIndex) -> Vec<i64> {
    let mut p: Vec<i64> = v
        .packets
        .iter()
        .filter(|p| !p.discard)
        .filter_map(|p| p.time())
        .collect();
    p.sort_unstable();
    p
}

struct Exported {
    out: PathBuf,
    cut: VideoCut,
    audio: Option<AudioCut>,
    lead: LeadIn,
    /// Segment duration of the cut, in seconds.
    seconds: f64,
    frame_seconds: f64,
    _dir: TempDir,
}

fn lead_in(e: &Exported) -> u32 {
    match e.cut.method {
        VideoMethod::EditList { lead_in_frames } => lead_in_frames,
        ref other => panic!("not an edit list cut: {other:?}"),
    }
}

/// A minimal stand-in for the packet copy: frames `[first, last)` of `src`.
fn export(src: &Path, first: usize, last: usize, container: Container) -> Exported {
    ff::init().unwrap();
    let origin = probe(src).unwrap().start;
    let index = scan_packets(src, &never).unwrap();
    let v = stream(&index, StreamType::Video).unwrap();
    let pts = shown(v);
    let seg = |raw: i64| {
        let tb = v.time_base;
        Timestamp::new(raw - origin.rescale(tb).pts, tb)
    };
    let (start, end) = (seg(pts[first]), seg(pts[last]));
    let cut = plan_video_cut(
        v,
        origin,
        start,
        end,
        CutMode::Exact,
        SnapMode::Before,
        true,
    );
    let audio_index = stream(&index, StreamType::Audio);
    let audio = audio_index.map(|a| plan_audio_cut(a, origin, cut.actual_start, end));
    let lead = prepare_edit_list_part(&cut, v);

    let dir = TempDir::new().unwrap();
    let out = dir.path().join(format!("out.{}", container.ext()));
    let mut input = ff::format::input(src).unwrap();
    let specs: Vec<OutputStreamSpec> = input
        .streams()
        .filter(|s| s.index() == v.stream || audio_index.is_some_and(|a| a.stream == s.index()))
        .map(|s| OutputStreamSpec {
            source_index: s.index(),
            kind: if s.index() == v.stream {
                StreamType::Video
            } else {
                StreamType::Audio
            },
            params: s.parameters(),
            src_tb: Rational::new(s.time_base().numerator(), s.time_base().denominator()),
            metadata: Vec::new(),
            attached_pic: None,
            disposition: 0,
        })
        .collect();
    let mut mux = Muxer::create(&out, container, &specs, &[]).unwrap();
    let mut seen = vec![0usize; input.streams().count()];
    for (s, mut pkt) in input.packets() {
        let i = s.index();
        let pos = seen[i];
        seen[i] += 1;
        let keep = if i == v.stream {
            pos >= cut.first_pos && pos < cut.end_pos && !cut.drop.contains(&pos)
        } else {
            audio_index.is_some_and(|a| a.stream == i)
                && audio
                    .as_ref()
                    .is_some_and(|a| pos >= a.first_pos && pos < a.end_pos)
        };
        if !keep {
            continue;
        }
        let tb = Rational::new(s.time_base().numerator(), s.time_base().denominator());
        let shift = lead.shift.rescale(tb).pts;
        pkt.set_pts(pkt.pts().map(|t| t - shift));
        pkt.set_dts(pkt.dts().map(|t| t - shift));
        mux.write(i, pkt, tb).unwrap();
    }
    mux.finish().unwrap();
    let seconds = cut.display_end.to_seconds() - cut.actual_start.to_seconds();
    trim_edit_list(&out, 1, seconds_ts(seconds)).unwrap();
    let frame_seconds =
        (pts[first + 1] - pts[first]) as f64 * v.time_base.num as f64 / v.time_base.den as f64;
    Exported {
        out,
        cut,
        audio,
        lead,
        seconds,
        frame_seconds,
        _dir: dir,
    }
}

fn seconds_ts(s: f64) -> Timestamp {
    Timestamp::new((s * 1e6).round() as i64, Rational::new(1, 1_000_000))
}

/// Every frame in the file, edit list ignored.
fn decoded_without_edit_list(path: &Path) -> usize {
    let out = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-ignore_editlist", "1", "-i"])
        .arg(path)
        .args(["-map", "0:v:0", "-fps_mode", "passthrough"])
        .args(["-f", "framemd5", "-"])
        .output()
        .unwrap();
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.starts_with('#'))
        .count()
}

struct Elst {
    movie_scale: u32,
    media_scale: u32,
    /// (duration, media_time)
    entries: Vec<(u64, i64)>,
}

fn find(data: &[u8], name: &[u8]) -> Vec<(usize, usize)> {
    let (mut at, mut out) = (0, Vec::new());
    while at + 8 <= data.len() {
        let size = u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) as usize;
        let (head, size) = match size {
            1 => (
                16,
                u64::from_be_bytes(data[at + 8..at + 16].try_into().unwrap()) as usize,
            ),
            0 => (8, data.len() - at),
            n => (8, n),
        };
        if &data[at + 4..at + 8] == name {
            out.push((at + head, at + size));
        }
        at += size;
    }
    out
}

fn child<'a>(data: &'a [u8], path: &[&[u8]]) -> &'a [u8] {
    path.iter().fold(data, |d, name| {
        let (a, b) = find(d, name)[0];
        &d[a..b]
    })
}

fn be(data: &[u8]) -> u64 {
    data.iter().fold(0, |v, &b| v << 8 | b as u64)
}

/// Edit list of the `n`th track.
fn elst(path: &Path, n: usize) -> Elst {
    let data = std::fs::read(path).unwrap();
    let moov = child(&data, &[b"moov"]);
    let mvhd = child(moov, &[b"mvhd"]);
    let (a, b) = find(moov, b"trak")[n];
    let trak = &moov[a..b];
    let mdhd = child(trak, &[b"mdia", b"mdhd"]);
    let scale = |h: &[u8]| {
        let at = if h[0] == 1 { 20 } else { 12 };
        be(&h[at..at + 4]) as u32
    };
    let e = child(trak, &[b"edts", b"elst"]);
    let w = if e[0] == 1 { 8 } else { 4 };
    let entries = (0..be(&e[4..8]) as usize)
        .map(|i| {
            let at = 8 + i * (2 * w + 4);
            let time = be(&e[at + w..at + 2 * w]);
            let time = if w == 4 {
                time as u32 as i32 as i64
            } else {
                time as i64
            };
            (be(&e[at..at + w]), time)
        })
        .collect();
    Elst {
        movie_scale: scale(mvhd),
        media_scale: scale(mdhd),
        entries,
    }
}

fn check(e: &Exported, first: u32, last: u32) -> Facts {
    let f = inspect(&e.out);
    assert_clean(&f);
    assert_frames(&f, first..last);
    f
}

#[test]
fn exact_start_off_keyframe_first_displayed_frame_is_requested_frame() {
    if !x264_or_skip() {
        return;
    }
    let fx = generate(Kind::ClosedGop, Cont::Mp4);
    let e = export(&fx.path, 45, 100, Container::Mp4);
    assert_eq!(lead_in(&e), 15);
    let f = check(&e, 45, 100);
    assert_eq!(f.video_pts_us[0], 0);
}

#[test]
fn lead_in_frames_not_displayed_but_decodable() {
    if !x264_or_skip() {
        return;
    }
    let fx = generate(Kind::ClosedGop, Cont::Mp4);
    let e = export(&fx.path, 50, 90, Container::Mp4);
    let lead = lead_in(&e) as usize;
    assert_eq!(lead, 20);
    let displayed = check(&e, 50, 90).frame_counters.len();
    assert!(decoded_without_edit_list(&e.out) >= displayed + lead);
}

#[test]
fn edit_list_duration_equals_segment_duration_within_one_frame() {
    if !x264_or_skip() {
        return;
    }
    let fx = generate(Kind::BFrames, Cont::Mp4);
    // Ends inside a B-frame run, so a later reference frame is copied too.
    for last in [98, 99, 100, 101, 102] {
        let e = export(&fx.path, 45, last, Container::Mp4);
        let l = elst(&e.out, 0);
        let shown = l.entries.last().unwrap().0 as f64 / l.movie_scale as f64;
        assert!(
            (shown - e.seconds).abs() <= e.frame_seconds,
            "elst {shown} s, segment {} s",
            e.seconds
        );
        check(&e, 45, last as u32);
    }
}

#[test]
fn a_copy_hides_the_same_pictures_at_the_end() {
    if !x264_or_skip() {
        return;
    }
    let fx = generate(Kind::BFrames, Cont::Mp4);
    let dir = TempDir::new().unwrap();
    let whole = |src: &Path, frames: std::ops::Range<u32>| {
        let video = probe(src).unwrap().video.unwrap().index;
        for to in [Container::Mp4, Container::Mov] {
            let out = dir.path().join(format!("copy.{}", to.ext()));
            remux(src, &out, to, &[], &|_| {}, &|| false).unwrap();
            assert_frames(&inspect(&out), frames.clone());
            let turn = Some((video, Reshape::Turn(Rotate::Half)));
            remux_reshaped(src, &out, to, &[], turn, &|_| {}, &|| false).unwrap();
            assert_eq!(inspect(&out).frame_counters.len(), frames.len(), "{to:?}");
        }
    };
    for last in [98, 99, 100, 101, 102] {
        let e = export(&fx.path, 45, last, Container::Mp4);
        whole(&e.out, 45..last as u32);
    }

    // The video starts after the sound.
    let late = dir.path().join("late.mp4");
    let path = fx.path.to_str().unwrap();
    let done = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-y", "-i", path, "-itsoffset", "0.5", "-i"])
        .args([path, "-map", "1:v", "-map", "0:a", "-c", "copy", "-t", "4"])
        .arg(&late)
        .status()
        .unwrap();
    assert!(done.success());
    trim_edit_list(&late, 1, seconds_ts(2.0)).unwrap();
    let frames = inspect(&late).frame_counters.len() as u32;
    assert_eq!(frames, 60);
    whole(&late, 0..frames);

    // It hides pictures before the first one too. They show, as the edit starts at the first packet,
    // but none is lost for it.
    let l = elst(&late, 0);
    assert_eq!(l.entries.len(), 2, "an empty edit first");
    let (duration, media_time) = l.entries[1];
    let hidden = 5 * i64::from(l.media_scale) / 30;
    patch_edit_list(&late, 1, media_time + hidden, duration as i64).unwrap();
    let shown = inspect(&late).frame_counters;
    assert_eq!(shown.len(), 60);
    for to in [Container::Mp4, Container::Mov] {
        let out = dir.path().join(format!("copy.{}", to.ext()));
        remux(&late, &out, to, &[], &|_| {}, &|| false).unwrap();
        let copy = inspect(&out).frame_counters;
        assert!(copy.ends_with(&shown), "{to:?}: {copy:?} for {shown:?}");
    }
}

/// Puts the `n`th box of this name first in `moov`, which comes after the media.
fn move_first(path: &Path, name: &[u8; 4], n: usize) {
    let mut data = std::fs::read(path).unwrap();
    let (from, to) = find(&data, b"moov")[0];
    assert!(from > find(&data, b"mdat")[0].0);
    let moov = &mut data[from..to];
    let (a, b) = find(moov, name)[n];
    moov[..b].rotate_right(b - (a - 8));
    std::fs::write(path, data).unwrap();
}

#[test]
fn the_end_is_hidden_whatever_comes_before_the_video() {
    if !x264_or_skip() {
        return;
    }
    let fx = generate(Kind::BFrames, Cont::Mp4);
    let e = export(&fx.path, 45, 99, Container::Mov);
    let dir = TempDir::new().unwrap();
    let path = |name: &str| dir.path().join(name);
    let ffmpeg = |args: &[&str], out: &Path| {
        let mut c = Command::new(ffmpeg_bin());
        c.args(["-v", "error", "-y"]).args(args).arg(out);
        assert!(c.status().unwrap().success(), "{args:?}");
    };
    let picture = path("cover.png");
    let one = "color=red:s=64x64:d=1:r=1";
    ffmpeg(&["-f", "lavfi", "-i", one, "-frames:v", "1"], &picture);
    let chapters = path("chapters.txt");
    std::fs::write(
        &chapters,
        ";FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1\nSTART=0\nEND=1\ntitle=a\n",
    )
    .unwrap();
    let source = e.out.to_str().unwrap();
    let copy = ["-map", "0", "-c", "copy"];
    let cover = [
        &["-i", source, "-i", picture.to_str().unwrap()][..],
        &["-map", "0", "-map", "1", "-c", "copy"],
        &["-disposition:v:1", "attached_pic"],
    ]
    .concat();
    let chapter = [
        &["-i", source, "-i", chapters.to_str().unwrap()][..],
        &["-map_chapters", "1"],
        &copy,
    ]
    .concat();
    let timecode = [&["-i", source][..], &copy, &["-timecode", "01:00:00:00"]].concat();
    for (name, args, what, n) in [
        ("cover.mp4", cover, b"udta", 0),
        ("chapter.mov", chapter, b"trak", 2),
        ("timecode.mov", timecode, b"trak", 2),
        (
            "sound.mov",
            [&["-i", source][..], &copy].concat(),
            b"trak",
            1,
        ),
    ] {
        let src = path(name);
        ffmpeg(&args, &src);
        move_first(&src, what, n);
        let video = probe(&src).unwrap().video.unwrap().index;
        assert!(video > 0, "{name}: the video is still first");
        trim_edit_list(&src, 1, seconds_ts(1.0)).unwrap();
        assert_eq!(inspect(&src).frame_counters.len(), 30, "{name}");
        for to in [Container::Mp4, Container::Mov] {
            let out = path(&format!("copy.{}", to.ext()));
            let streams = probe_streams(&src).unwrap();
            let unfit = |s: &&SourceStream| check_stream(to, s.kind, &s.params) != Compat::Ok;
            let drop: Vec<usize> = streams.iter().filter(unfit).map(|s| s.index).collect();
            remux(&src, &out, to, &drop, &|_| {}, &|| false).unwrap();
            assert_frames(&inspect(&out), 45..75);
        }
    }
}

#[test]
fn works_for_bframe_stream_and_ntsc() {
    if !x264_or_skip() {
        return;
    }
    for kind in [Kind::BFrames, Kind::Ntsc2997] {
        let fx = generate(kind, Cont::Mp4);
        for first in [31, 44, 59] {
            let e = export(&fx.path, first, 100, Container::Mp4);
            assert_eq!(lead_in(&e) as usize, first - 30, "{kind:?}");
            check(&e, first as u32, 100);
        }
    }
}

#[test]
fn mov_container_same_result_as_mp4() {
    if !x264_or_skip() {
        return;
    }
    let fx = generate(Kind::ClosedGop, Cont::Mov);
    let mov = export(&fx.path, 45, 100, Container::Mov);
    let mp4 = export(&fx.path, 45, 100, Container::Mp4);
    let (a, b) = (check(&mov, 45, 100), check(&mp4, 45, 100));
    assert_eq!(a.video_pts_us, b.video_pts_us);
}

/// Adaptive B placement leaves the testmedia open-GOP fixtures without leading
/// pictures, so these force them.
fn open_gop(dir: &Path, encoder: &str, params_flag: &str) -> PathBuf {
    let fx = generate(Kind::ClosedGop, Cont::Mp4);
    let out = dir.join(format!("{encoder}.mp4"));
    let ok = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-i"])
        .arg(&fx.path)
        .args(["-c:v", encoder, "-c:a", "copy", params_flag])
        .arg("keyint=30:min-keyint=30:scenecut=0:open-gop=1:bframes=3:b-adapt=0:log-level=error")
        .arg(&out)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    out
}

#[test]
fn open_gop_start_inside_second_gop_hides_leading_pictures() {
    let dir = TempDir::new().unwrap();
    let mut sources = Vec::new();
    if x264_or_skip() {
        sources.push(open_gop(dir.path(), "libx264", "-x264-params"));
        if x265_or_skip() {
            sources.push(open_gop(dir.path(), "libx265", "-x265-params"));
        }
    }
    for src in sources {
        let e = export(&src, 45, 100, Container::Mp4);
        assert!(!e.cut.drop.is_empty(), "{src:?} has no leading pictures");
        check(&e, 45, 100);
    }
}

#[test]
fn audio_priming_preserved_and_av_offset_reported() {
    if !x264_or_skip() {
        return;
    }
    let fx = generate(Kind::ClosedGop, Cont::Mp4);

    let whole = export(&fx.path, 0, 100, Container::Mp4);
    let l = elst(&whole.out, 1);
    let priming = l.entries.last().unwrap().1 as f64 / l.media_scale as f64;
    assert!((priming - 1024.0 / 48000.0).abs() < 1e-4, "{priming}");

    let e = export(&fx.path, 45, 100, Container::Mp4);
    let audio = e.audio.as_ref().unwrap();
    assert!((-21_334..=0).contains(&audio.offset_us), "{audio:?}");
    let f = check(&e, 45, 100);
    // The packet straddling the start is hidden up to the first frame.
    let l = elst(&e.out, 1);
    let skip = l.entries.last().unwrap().1 as f64 / l.media_scale as f64;
    assert!(
        (skip + audio.offset_us as f64 / 1e6).abs() < 1e-4,
        "skip {skip}"
    );
    assert!(f.first_audio_pts_us.unwrap().abs() <= 21_334);
}

#[test]
fn source_that_already_has_edit_list_is_not_double_shifted() {
    if !x264_or_skip() {
        return;
    }
    let fx = generate(Kind::ClosedGop, Cont::Mp4);
    let dir = TempDir::new().unwrap();
    let src = dir.path().join("trimmed.mp4");
    let ok = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-ss", "1.5", "-i"])
        .arg(&fx.path)
        .args(["-c", "copy", "-use_editlist", "1"])
        .arg(&src)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    let before = inspect(&src);
    assert_eq!(before.frame_counters[0], Some(45));
    let e = export(&src, 30, 60, Container::Mp4);
    assert!(lead_in(&e) > 0);
    check(&e, 75, 105);
}

#[test]
fn patch_edit_list_keeps_file_size_and_decodes() {
    if !x264_or_skip() {
        return;
    }
    let fx = generate(Kind::ClosedGop, Cont::Mp4);
    let e = export(&fx.path, 45, 100, Container::Mp4);
    let size = std::fs::metadata(&e.out).unwrap().len();
    let l = elst(&e.out, 0);
    let (duration, media_time) = *l.entries.last().unwrap();
    let frame = l.media_scale as i64 / 30;
    patch_edit_list(
        &e.out,
        1,
        media_time + 5 * frame,
        duration as i64 - l.movie_scale as i64 / 6,
    )
    .unwrap();
    assert_eq!(std::fs::metadata(&e.out).unwrap().len(), size);
    check(&e, 50, 100);
}

#[test]
fn patch_edit_list_rejects_a_missing_track_and_leaves_the_file() {
    if !x264_or_skip() {
        return;
    }
    let fx = generate(Kind::ClosedGop, Cont::Mp4);
    let e = export(&fx.path, 45, 100, Container::Mp4);
    let before = std::fs::read(&e.out).unwrap();
    assert!(patch_edit_list(&e.out, 9, 0, 1).is_err());
    assert_eq!(std::fs::read(&e.out).unwrap(), before);
}

#[test]
fn lead_in_shift_is_the_first_displayed_frame() {
    if !x264_or_skip() {
        return;
    }
    let fx = generate(Kind::BFrames, Cont::Mp4);
    let e = export(&fx.path, 45, 100, Container::Mp4);
    assert_eq!(e.lead.shift.to_seconds(), 1.5);
}
