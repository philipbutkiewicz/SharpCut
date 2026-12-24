use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

use ffmpeg_next as ff;
use sharpcut_media::export::copy::{PartCopy, SourceReader, StreamClock, copy_part};
use sharpcut_media::export::cutplan::{VideoCut, plan_video_cut};
use sharpcut_media::export::index::{PacketIndex, StreamIndex, scan_packets};
use sharpcut_media::export::mux::{Muxer, OutputStreamSpec};
use sharpcut_media::export::splice::{
    EncoderChoice, add_parameter_sets, boundary_frames, choose_encoder, join_block, open_gop_join,
    tail_cut, write_boundary,
};
use sharpcut_media::export::{
    Container, CutMode, SnapMode, StreamType, UnsupportedReason, VideoMethod,
};
use sharpcut_media::{
    Demuxer, HwPreference, MediaError, Rational, StreamKind, Timestamp, VideoDecoder, VideoPicture,
    probe,
};
use sharpcut_testmedia::{
    Cont, Fixture, Kind, counter_frame_yuv420, ffmpeg_bin, generate, inspect, read_counter_luma8,
    x264_or_skip, x265_or_skip,
};

fn never() -> bool {
    false
}

fn dir() -> tempfile::TempDir {
    let base = std::env::var_os("SHARPCUT_SCRATCH")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    tempfile::tempdir_in(base).unwrap()
}

struct Src {
    path: PathBuf,
    v: StreamIndex,
    origin: Timestamp,
    fps: Rational,
    _keep: Option<(Option<Fixture>, Option<tempfile::TempDir>)>,
}

fn load(path: PathBuf, keep: (Option<Fixture>, Option<tempfile::TempDir>)) -> Src {
    let info = probe(&path).unwrap();
    let video = info.video.clone().unwrap();
    let v = scan_packets(&path, &never)
        .unwrap()
        .streams
        .into_iter()
        .find(|s| s.stream == video.index)
        .unwrap();
    Src {
        path,
        v,
        origin: info.start,
        fps: video.avg_frame_rate,
        _keep: Some(keep),
    }
}

fn fixture(kind: Kind, cont: Cont) -> Src {
    let f = generate(kind, cont);
    load(f.path.clone(), (Some(f), None))
}

/// Counter frames encoded by the ffmpeg CLI with the given output arguments.
fn encoded(name: &str, frames: u32, rate: &str, args: &[&str]) -> Src {
    let d = dir();
    let path = d.path().join(name);
    let mut child = Command::new(ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(["-f", "rawvideo", "-pix_fmt", "yuv420p", "-s", "320x180"])
        .args(["-framerate", rate, "-i", "-"])
        .args(args)
        .arg(&path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for n in 0..frames {
        stdin.write_all(&counter_frame_yuv420(n, 320, 180)).unwrap();
    }
    drop(stdin);
    assert!(child.wait().unwrap().success());
    load(path, (None, Some(d)))
}

const OPEN_GOP: &str = "keyint=30:min-keyint=30:scenecut=0:open-gop=1:bframes=3:b-adapt=0";

const CLOSED_GOP: &str = "keyint=30:min-keyint=30:scenecut=0:open-gop=0:bframes=3:b-adapt=0";

fn closed_b(name: &str) -> Src {
    encoded(
        name,
        150,
        "30",
        &[
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-x264-params",
            CLOSED_GOP,
        ],
    )
}

fn open_gop(name: &str) -> Src {
    encoded(
        name,
        150,
        "30",
        &[
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-x264-params",
            OPEN_GOP,
        ],
    )
}

fn params(path: &Path) -> sharpcut_media::CodecParameters {
    Demuxer::open(path, None).unwrap().video_parameters()
}

fn frame_time(src: &Src, n: u32) -> Timestamp {
    Timestamp::new(n as i64, Rational::new(src.fps.den, src.fps.num))
}

fn plan(src: &Src, start: u32, end: u32) -> VideoCut {
    plan_video_cut(
        &src.v,
        src.origin,
        frame_time(src, start),
        frame_time(src, end),
        CutMode::Exact,
        SnapMode::Before,
        false,
    )
}

fn muxer(src: &Src, out: &Path, cont: Container) -> Muxer {
    muxer_with(src, out, cont, params(&src.path))
}

fn muxer_with(
    src: &Src,
    out: &Path,
    cont: Container,
    params: sharpcut_media::CodecParameters,
) -> Muxer {
    let spec = OutputStreamSpec {
        source_index: src.v.stream,
        kind: StreamType::Video,
        params,
        src_tb: src.v.time_base,
        metadata: Vec::new(),
        attached_pic: None,
        disposition: 0,
    };
    Muxer::create(out, cont, &[spec], &[]).unwrap()
}

/// Stands in for `copy_part`: the video packets of `cut`, on the same timeline.
fn copy_tail(src: &Src, cut: &VideoCut, out: &mut Muxer) {
    let tb = src.v.time_base;
    let shift = -(src.origin.rescale(tb).pts + cut.actual_start.rescale(tb).pts);
    let mut input = ff::format::input(&src.path).unwrap();
    let mut pos = 0;
    for (stream, mut p) in input.packets() {
        if stream.index() != src.v.stream {
            continue;
        }
        if pos >= cut.first_pos && pos < cut.end_pos && !cut.drop.contains(&pos) {
            p.set_pts(p.pts().map(|t| t + shift));
            p.set_dts(p.dts().map(|t| t + shift));
            out.write(src.v.stream, p, tb).unwrap();
        }
        pos += 1;
    }
}

struct Out {
    path: PathBuf,
    cut: VideoCut,
    _dir: tempfile::TempDir,
}

fn splice(src: &Src, start: u32, end: u32, cont: Container) -> Out {
    let cut = plan(src, start, end);
    assert!(
        matches!(cut.method, VideoMethod::BoundaryReencode { .. }),
        "{:?}",
        cut.method
    );
    let d = dir();
    let path = d.path().join(format!("out.{}", cont.ext()));
    let choice = choose_encoder(&params(&src.path)).unwrap();
    let mut header = params(&src.path);
    add_parameter_sets(&src.path, &src.v, &cut, &choice, &mut header, &|| false).unwrap();
    let mut out = muxer_with(src, &path, cont, header);
    let bytes = write_boundary(
        &src.path,
        &src.v,
        src.origin,
        &cut,
        &choice,
        &mut out,
        Timestamp::new(0, src.v.time_base),
        &never,
    )
    .unwrap();
    assert!(bytes > 0);
    let tail = tail_cut(&src.v, src.origin, &cut);
    copy_tail(src, &tail, &mut out);
    out.finish().unwrap();
    Out { path, cut, _dir: d }
}

/// Exactly the frames of `[start, end)`, evenly spaced. A copied tail may end in
/// reference frames at or past `end`, which `copy_part` squeezes into the last ms.
fn assert_frames(path: &Path, start: u32, end: u32) {
    let f = inspect(path);
    assert_eq!(f.decode_errors, 0, "decode errors");
    assert_eq!(f.dts_errors, 0, "dts not monotonic");
    let n = ((end - start) as usize).min(f.frame_counters.len());
    let want: Vec<Option<u32>> = (start..end).map(Some).collect();
    assert_eq!(f.frame_counters[..n], want, "{start}..{end} {path:?}");
    assert!(
        f.frame_counters[n..]
            .iter()
            .all(|c| c.is_some_and(|c| c >= end)),
        "{:?}",
        f.frame_counters
    );
    let gaps: Vec<i64> = f.video_pts_us[..n]
        .windows(2)
        .map(|w| w[1] - w[0])
        .collect();
    let step = gaps[gaps.len() / 2];
    assert!(
        gaps.iter().all(|g| (g - step).abs() <= 1000),
        "uneven {start}..{end} {path:?}: {gaps:?}"
    );
}

type Raw = (Option<i64>, Option<i64>, bool, Vec<u8>);

/// (pts, dts, key, bytes) of the video packets, in decode order.
fn packets(path: &Path) -> Vec<Raw> {
    let mut input = ff::format::input(path).unwrap();
    let video = input
        .streams()
        .best(ff::media::Type::Video)
        .unwrap()
        .index();
    input
        .packets()
        .filter(|(s, _)| s.index() == video)
        .map(|(_, p)| (p.pts(), p.dts(), p.is_key(), p.data().unwrap().to_vec()))
        .collect()
}

#[test]
fn choose_encoder_picks_libx264_for_h264_and_unsupported_for_vp9() {
    if !x264_or_skip() {
        return;
    }
    let h264 = fixture(Kind::ClosedGop, Cont::Mp4);
    assert_eq!(
        choose_encoder(&params(&h264.path)),
        Ok(EncoderChoice {
            codec: "h264".into(),
            encoder: "libx264".into()
        })
    );
    let vp9 = encoded(
        "v.webm",
        30,
        "30",
        &["-c:v", "libvpx-vp9", "-cpu-used", "8"],
    );
    assert_eq!(
        choose_encoder(&params(&vp9.path)),
        Err(UnsupportedReason::CodecNotSupported)
    );
}

#[test]
fn boundary_frames_matches_the_cut_plan() {
    if !x264_or_skip() {
        return;
    }
    let src = fixture(Kind::ClosedGop, Cont::Mp4);
    for (start, end) in [(10, 200), (45, 50), (59, 61)] {
        let VideoMethod::BoundaryReencode { frames, .. } = plan(&src, start, end).method else {
            panic!("expected a boundary re-encode");
        };
        let n = boundary_frames(
            &src.v,
            src.origin,
            frame_time(&src, start),
            frame_time(&src, end),
        );
        assert_eq!(n, frames);
        assert_eq!(n, end.min((start / 30 + 1) * 30) - start);
    }
    assert_eq!(
        boundary_frames(
            &src.v,
            src.origin,
            frame_time(&src, 30),
            frame_time(&src, 90)
        ),
        0
    );
}

/// Field values printed by `trace_headers` for every SPS in the file.
fn sps_fields(path: &Path) -> Vec<std::collections::BTreeMap<String, i64>> {
    let out = Command::new(ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "verbose", "-i"])
        .arg(path)
        .args([
            "-map",
            "0:v",
            "-c",
            "copy",
            "-bsf:v",
            "trace_headers",
            "-f",
            "null",
            "-",
        ])
        .output()
        .unwrap();
    let mut all = Vec::new();
    let mut inside = false;
    for line in String::from_utf8_lossy(&out.stderr).lines() {
        let Some((_, rest)) = line.split_once("] ") else {
            continue;
        };
        if rest.starts_with("Sequence Parameter Set") {
            inside = true;
            all.push(std::collections::BTreeMap::new());
        } else if !rest.starts_with(|c: char| c.is_ascii_digit()) {
            inside = false;
        } else if inside {
            let words: Vec<&str> = rest.split_whitespace().collect();
            if let (Some(name), Some(value)) = (words.get(1), words.last())
                && let Ok(value) = value.parse()
            {
                all.last_mut().unwrap().insert(name.to_string(), value);
            }
        }
    }
    all
}

#[test]
fn encoder_params_match_source_sps_fields() {
    if !x264_or_skip() {
        return;
    }
    let src = encoded(
        "tags.mp4",
        120,
        "30",
        &[
            "-vf",
            "setsar=4/3",
            "-c:v",
            "libx264",
            "-profile:v",
            "main",
            "-level",
            "3.1",
            "-pix_fmt",
            "yuv420p",
            "-color_range",
            "tv",
            "-color_primaries",
            "smpte170m",
            "-color_trc",
            "smpte170m",
            "-colorspace",
            "smpte170m",
            "-x264-params",
            "keyint=30:min-keyint=30:scenecut=0:open-gop=0:bframes=2:ref=4",
        ],
    );
    let out = splice(&src, 40, 110, Container::Mp4);
    let source = sps_fields(&src.path);
    let source = &source[0];
    let all = sps_fields(&out.path);
    let ours = all
        .iter()
        .find(|s| s["seq_parameter_set_id"] != source["seq_parameter_set_id"])
        .expect("an SPS with an id the source does not use");
    for field in [
        "profile_idc",
        "level_idc",
        "max_num_ref_frames",
        "pic_width_in_mbs_minus1",
        "pic_height_in_map_units_minus1",
        "frame_cropping_flag",
        "frame_crop_bottom_offset",
        "frame_mbs_only_flag",
        "aspect_ratio_idc",
        "video_full_range_flag",
        "colour_primaries",
        "transfer_characteristics",
        "matrix_coefficients",
    ] {
        assert_eq!(ours.get(field), source.get(field), "{field}");
    }
}

#[test]
fn a_splice_onto_an_open_gop_keyframe_is_refused() {
    if !x264_or_skip() {
        return;
    }
    let src = open_gop("open.mp4");
    let cut = plan(&src, 40, 130);
    assert!(open_gop_join(&src.v, src.origin, &cut));
    // Ending before the next keyframe copies nothing after our frames.
    assert!(!open_gop_join(&src.v, src.origin, &plan(&src, 40, 55)));
    let d = dir();
    let mut out = muxer(&src, &d.path().join("o.mp4"), Container::Mp4);
    let r = write_boundary(
        &src.path,
        &src.v,
        src.origin,
        &cut,
        &choose_encoder(&params(&src.path)).unwrap(),
        &mut out,
        Timestamp::new(0, src.v.time_base),
        &never,
    );
    assert_eq!(r, Err(MediaError::Unsupported));
}

#[test]
fn splice_h264_closed_gop_decodes_clean_no_green() {
    if !x264_or_skip() {
        return;
    }
    for cont in [Container::Mp4, Container::Mkv] {
        let src = fixture(Kind::ClosedGop, Cont::Mp4);
        let out = splice(&src, 40, 200, cont);
        assert_frames(&out.path, 40, 200);
    }
}

#[test]
fn splice_with_b_frames_decodes_clean() {
    if !x264_or_skip() {
        return;
    }
    let src = fixture(Kind::BFrames, Cont::Mp4);
    let out = splice(&src, 47, 133, Container::Mp4);
    assert_frames(&out.path, 47, 133);
}

#[test]
fn splice_that_ends_before_the_next_keyframe_is_all_reencoded() {
    if !x264_or_skip() {
        return;
    }
    let src = fixture(Kind::BFrames, Cont::Mp4);
    let out = splice(&src, 40, 55, Container::Mp4);
    assert_frames(&out.path, 40, 55);
    let tail = tail_cut(&src.v, src.origin, &out.cut);
    assert_eq!(tail.drop, vec![tail.first_pos]);
    assert_eq!(tail.end_pos, tail.first_pos + 1);
}

#[test]
fn splice_from_a_ts_source_decodes_clean() {
    if !x264_or_skip() {
        return;
    }
    let src = closed_b("closed.ts");
    for cont in [Container::MpegTs, Container::Mp4, Container::Mkv] {
        let out = splice(&src, 40, 130, cont);
        assert_frames(&out.path, 40, 130);
    }
}

#[test]
fn splice_h264_ntsc_and_10bit_if_encoder_supports() {
    if !x264_or_skip() {
        return;
    }
    let ntsc = fixture(Kind::Ntsc2997, Cont::Mp4);
    let out = splice(&ntsc, 40, 100, Container::Mp4);
    assert_frames(&out.path, 40, 100);
    let ten = encoded(
        "ten.mp4",
        120,
        "30",
        &[
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p10le",
            "-x264-params",
            CLOSED_GOP,
        ],
    );
    let out = splice(&ten, 40, 100, Container::Mp4);
    assert_frames(&out.path, 40, 100);
}

#[test]
fn splice_interlaced_keeps_field_order() {
    if !x264_or_skip() {
        return;
    }
    let src = fixture(Kind::Interlaced, Cont::Mp4);
    let out = splice(&src, 40, 100, Container::Mp4);
    assert_frames(&out.path, 40, 100);
    let sps = sps_fields(&out.path);
    assert!(sps.iter().all(|s| s["frame_mbs_only_flag"] == 0));
}

/// The encoded and the copied frames are both whole, so one crop fits them.
#[test]
fn a_splice_of_a_cropped_source_is_cropped_alike_on_both_sides() {
    let crop = sharpcut_testmedia::Cut {
        top: 0,
        bottom: 10,
        left: 0,
        right: 16,
    };
    for (name, cont) in [("a.mp4", Container::Mp4), ("a.mkv", Container::Mkv)] {
        // Cut at whole milliseconds, which is all Matroska can say.
        let whole = closed_b(name);
        let d = dir();
        let path = d.path().join(name);
        sharpcut_testmedia::set_crop(&whole.path, &path, crop);
        let src = load(path, (None, Some(d)));
        let out = splice(&src, 45, 105, cont);
        assert_frames(&out.path, 45, 105);
        let video = probe(&out.path).unwrap().video.unwrap();
        assert_eq!((video.width, video.height), (304, 170), "{name}");
        assert_eq!((video.crop.right, video.crop.bottom), (16, 10), "{name}");
        assert_shown_alike(&src.path, &out.path, 45, (304, 170));
    }
}

/// Cropping on the left makes a decoder choose between whole columns and aligned rows.
#[test]
fn a_splice_of_a_source_cropped_on_the_left_in_its_stream() {
    if !x265_or_skip() {
        return;
    }
    let hevc = hevc_source(
        "b.mp4",
        120,
        "yuv420p",
        "keyint=30:min-keyint=30:scenecut=0:open-gop=0",
        &[],
    );
    for (whole, filter) in [
        (closed_b("a.mp4"), "h264_metadata"),
        (hevc, "hevc_metadata"),
    ] {
        let d = dir();
        let path = d.path().join("cropped.mp4");
        let bottom = if filter == "h264_metadata" { 12 } else { 4 };
        let crop = format!("{filter}=crop_left=8:crop_right=0:crop_top=0:crop_bottom={bottom}");
        let status = Command::new(ffmpeg_bin())
            .args(["-v", "error", "-i"])
            .arg(&whole.path)
            .args(["-c", "copy", "-bsf:v", &crop])
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success());
        let src = load(path, (None, Some(d)));
        let video = probe(&src.path).unwrap().video.unwrap();
        assert_eq!((video.width, video.height), (312, 180), "{filter}");
        let out = splice(&src, 45, 105, Container::Mp4);
        assert_shown_alike(&src.path, &out.path, 45, (312, 180));
    }
}

/// The picture does not move at the join: `out` shows what `src` does `from` that frame on.
fn assert_shown_alike(src: &Path, out: &Path, from: usize, size: (u32, u32)) {
    let shown = |path: &Path| {
        let mut demux = Demuxer::open(path, None).unwrap();
        let tb = demux.info().video.as_ref().unwrap().time_base;
        let mut dec = VideoDecoder::new(demux.video_parameters(), tb, HwPreference::Off).unwrap();
        let mut frames = Vec::new();
        loop {
            let packet = demux.read().unwrap();
            let end = packet.is_none();
            match packet {
                Some(p) => dec.send(p).unwrap(),
                None => dec.drain(),
            }
            while let Some(f) = dec.receive().unwrap() {
                let VideoPicture::Rgba {
                    width,
                    height,
                    data,
                } = f.picture
                else {
                    panic!("expected rgba");
                };
                assert_eq!((width, height), size, "{path:?} frame {}", frames.len());
                frames.push(data);
            }
            if end {
                return frames;
            }
        }
    };
    let (want, got) = (shown(src).split_off(from), shown(out));
    assert!(got.len() >= 60, "{out:?}");
    for (n, (a, b)) in want.iter().zip(&got).take(60).enumerate() {
        assert!(psnr(a, b, false) > 35.0, "{out:?} frame {n}");
    }
}

#[test]
fn dts_strictly_increasing_across_splice_point() {
    if !x264_or_skip() {
        return;
    }
    for src in [fixture(Kind::BFrames, Cont::Mp4), closed_b("dts.mp4")] {
        for cont in [Container::Mp4, Container::Mov, Container::MpegTs] {
            let out = splice(&src, 40, 110, cont);
            let p = packets(&out.path);
            let dts: Vec<i64> = p.iter().filter_map(|p| p.1).collect();
            assert!(dts.windows(2).all(|w| w[1] > w[0]), "{cont:?} {dts:?}");
            assert!(p.iter().all(|p| p.0.zip(p.1).is_none_or(|(p, d)| p >= d)));
        }
    }
}

#[test]
fn copied_part_packets_are_bit_identical_to_source() {
    if !x264_or_skip() {
        return;
    }
    let src = closed_b("copy.mp4");
    let out = splice(&src, 40, 130, Container::Mp4);
    let tail = tail_cut(&src.v, src.origin, &out.cut);
    let source = packets(&src.path);
    let want: Vec<&Vec<u8>> = (tail.first_pos..tail.end_pos)
        .filter(|i| !tail.drop.contains(i))
        .map(|i| &source[i].3)
        .collect();
    assert!(want.len() > 60);
    let got = packets(&out.path);
    let got: Vec<&Vec<u8>> = got[got.len() - want.len()..].iter().map(|p| &p.3).collect();
    assert_eq!(got, want);
}

fn luma_frames(path: &Path) -> Vec<Vec<u8>> {
    let mut input = ff::format::input(path).unwrap();
    let stream = input.streams().best(ff::media::Type::Video).unwrap();
    let index = stream.index();
    let mut dec = ff::codec::context::Context::from_parameters(stream.parameters())
        .unwrap()
        .decoder()
        .video()
        .unwrap();
    let mut frames = Vec::new();
    let mut frame = ff::frame::Video::empty();
    let mut take = |dec: &mut ff::decoder::Video| {
        while dec.receive_frame(&mut frame).is_ok() {
            let (w, h, s) = (
                frame.width() as usize,
                frame.height() as usize,
                frame.stride(0),
            );
            frames.push(
                (0..h)
                    .flat_map(|y| frame.data(0)[y * s..y * s + w].to_vec())
                    .collect(),
            );
        }
    };
    for (s, p) in input.packets() {
        if s.index() == index {
            dec.send_packet(&p).unwrap();
            take(&mut dec);
        }
    }
    dec.send_eof().unwrap();
    take(&mut dec);
    frames
}

#[test]
fn boundary_quality_psnr_over_35db_vs_source_decode() {
    if !x264_or_skip() {
        return;
    }
    let src = encoded(
        "noise.mp4",
        90,
        "30",
        &[
            "-vf",
            "noise=alls=8:allf=t",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-x264-params",
            OPEN_GOP,
        ],
    );
    let out = splice(&src, 35, 60, Container::Mp4);
    let source = luma_frames(&src.path);
    let got = luma_frames(&out.path);
    assert_eq!(got.len(), 25);
    for (i, (a, b)) in got.iter().zip(&source[35..60]).enumerate() {
        let mse = a
            .iter()
            .zip(b)
            .map(|(&a, &b)| (a as f64 - b as f64).powi(2))
            .sum::<f64>()
            / a.len() as f64;
        let psnr = 10.0 * (255.0f64 * 255.0 / mse.max(1e-9)).log10();
        assert!(psnr > 35.0, "frame {i}: {psnr:.1} dB");
    }
}

#[test]
fn cancel_during_encode_cleans_up_encoder() {
    if !x264_or_skip() {
        return;
    }
    let src = fixture(Kind::ClosedGop, Cont::Mp4);
    let cut = plan(&src, 35, 100);
    let d = dir();
    let choice = choose_encoder(&params(&src.path)).unwrap();
    for after in [0, 3, 20, 40] {
        let calls = AtomicU32::new(0);
        let cancel = move || calls.fetch_add(1, Ordering::Relaxed) >= after;
        let mut out = muxer(&src, &d.path().join("c.mp4"), Container::Mp4);
        let r = write_boundary(
            &src.path,
            &src.v,
            src.origin,
            &cut,
            &choice,
            &mut out,
            Timestamp::new(0, src.v.time_base),
            &cancel,
        );
        assert_eq!(r, Err(MediaError::Cancelled), "after {after}");
    }
}

/// Counters as the app's player decodes them, from `from_key` if given.
fn player_counters(path: &Path, hw: HwPreference, seek_to: Option<Timestamp>) -> Vec<Option<u32>> {
    let mut demux = Demuxer::open(path, None).unwrap();
    let tb = demux.info().video.as_ref().unwrap().time_base;
    let mut dec = VideoDecoder::new(demux.video_parameters(), tb, hw).unwrap();
    dec.set_download(true);
    let mut out = Vec::new();
    let take = |dec: &mut VideoDecoder, out: &mut Vec<Option<u32>>| {
        while let Some(f) = dec.receive().unwrap() {
            let VideoPicture::Rgba {
                width,
                height,
                data,
            } = f.picture
            else {
                panic!("not downloaded");
            };
            // RGB back to studio luma, so that the counter levels match.
            let luma: Vec<u8> = data
                .chunks(4)
                .map(|p| (16 + (p[1] as u32 * 219 + 127) / 255) as u8)
                .collect();
            let (w, h) = (width as usize, height as usize);
            out.push(read_counter_luma8(&luma, w, w, h));
        }
    };
    if let Some(t) = seek_to {
        // Decode a little of the start first, as a player that then seeks would.
        for _ in 0..8 {
            let p = demux.read().unwrap().unwrap();
            dec.send(p).unwrap();
            take(&mut dec, &mut out);
        }
        demux.seek_to_keyframe(t).unwrap();
        dec.flush();
        out.clear();
    }
    while let Some(p) = demux.read().unwrap() {
        if p.kind == StreamKind::Video {
            dec.send(p).unwrap();
            take(&mut dec, &mut out);
        }
    }
    dec.drain();
    take(&mut dec, &mut out);
    out
}

#[test]
fn mkv_and_mp4_output_both_play_in_libav_and_in_player_decode_path() {
    if !x264_or_skip() {
        return;
    }
    let want: Vec<Option<u32>> = (40..130).map(Some).collect();
    for src in [fixture(Kind::BFrames, Cont::Mp4), closed_b("play.mp4")] {
        for cont in [Container::Mp4, Container::Mkv] {
            let out = splice(&src, 40, 130, cont);
            assert_frames(&out.path, 40, 130);
            for hw in [HwPreference::Off, HwPreference::Auto] {
                let got = player_counters(&out.path, hw, None);
                // Reference frames past the end of the copied tail are expected.
                let got: Vec<_> = got
                    .into_iter()
                    .filter(|c| c.is_none_or(|c| c < 130))
                    .collect();
                assert_eq!(got, want, "{cont:?} {hw:?}");
                // A player that has seen our parameter sets seeks to a copied keyframe.
                let t = frame_time(&src, 50);
                let got = player_counters(&out.path, hw, Some(t));
                let got: Vec<_> = got
                    .into_iter()
                    .filter(|c| c.is_none_or(|c| c < 130))
                    .collect();
                assert!(got.len() >= 40, "{cont:?} {hw:?} {got:?}");
                assert_eq!(got, want[want.len() - got.len()..], "{cont:?} {hw:?}");
            }
        }
    }
}

#[test]
fn frames_keep_their_output_times_after_a_position_offset() {
    if !x264_or_skip() {
        return;
    }
    let src = fixture(Kind::BFrames, Cont::Mp4);
    let cut = plan(&src, 40, 55);
    let d = dir();
    let path = d.path().join("offset.mp4");
    let mut out = muxer(&src, &path, Container::Mp4);
    let choice = choose_encoder(&params(&src.path)).unwrap();
    write_boundary(
        &src.path,
        &src.v,
        src.origin,
        &cut,
        &choice,
        &mut out,
        Timestamp::new(2, Rational::new(1, 1)),
        &never,
    )
    .unwrap();
    out.finish().unwrap();
    let f = inspect(&path);
    let us: BTreeSet<i64> = f.video_pts_us.iter().copied().collect();
    let first = *us.first().unwrap();
    assert!((2_000_000..=2_100_000).contains(&first), "{first}");
    assert_eq!(us.len(), 15);
}

/// Every plane of every frame the software decoder returns, in output order.
fn planes(path: &Path) -> Vec<Vec<u8>> {
    let mut input = ff::format::input(path).unwrap();
    let stream = input.streams().best(ff::media::Type::Video).unwrap();
    let index = stream.index();
    let mut dec = ff::codec::context::Context::from_parameters(stream.parameters())
        .unwrap()
        .decoder()
        .video()
        .unwrap();
    let mut frames = Vec::new();
    let mut frame = ff::frame::Video::empty();
    let mut take = |dec: &mut ff::decoder::Video| {
        while dec.receive_frame(&mut frame).is_ok() {
            let deep = format!("{:?}", frame.format()).contains("10");
            let mut all = Vec::new();
            for i in 0..3 {
                let w = frame.plane_width(i) as usize * if deep { 2 } else { 1 };
                let s = frame.stride(i);
                for y in 0..frame.plane_height(i) as usize {
                    all.extend_from_slice(&frame.data(i)[y * s..y * s + w]);
                }
            }
            frames.push(all);
        }
    };
    for (s, p) in input.packets() {
        if s.index() == index {
            dec.send_packet(&p).unwrap();
            take(&mut dec);
        }
    }
    dec.send_eof().unwrap();
    take(&mut dec);
    frames
}

fn psnr(a: &[u8], b: &[u8], deep: bool) -> f64 {
    assert_eq!(a.len(), b.len());
    let sample = |d: &[u8]| -> Vec<f64> {
        if deep {
            d.chunks(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]) as f64)
                .collect()
        } else {
            d.iter().map(|&v| v as f64).collect()
        }
    };
    let (a, b) = (sample(a), sample(b));
    let mse = a.iter().zip(&b).map(|(a, b)| (a - b).powi(2)).sum::<f64>() / a.len() as f64;
    let max: f64 = if deep { 1023.0 } else { 255.0 };
    10.0 * (max * max / mse.max(1e-9)).log10()
}

/// Output frame index of the first copied frame.
fn join_frame(src: &Src, out: &Out, start: u32, end: u32) -> usize {
    let encoded = boundary_frames(
        &src.v,
        src.origin,
        frame_time(src, start),
        frame_time(src, end),
    ) as usize;
    assert!(matches!(
        out.cut.method,
        VideoMethod::BoundaryReencode { .. }
    ));
    encoded
}

/// Every frame of `[start, end)` against the source's: copied ones bit for bit.
fn assert_exact(src: &Src, source: &[Vec<u8>], out: &Out, start: u32, end: u32, deep: bool) {
    let what = format!("{start}..{end} {:?} {:?}", src.path, out.path);
    assert_frames(&out.path, start, end);
    let got = planes(&out.path);
    let n = (end - start) as usize;
    assert!(got.len() >= n, "{what}: {} frames", got.len());
    let join = join_frame(src, out, start, end).min(n);
    for i in 0..n {
        let want = &source[start as usize + i];
        if i < join {
            let q = psnr(&got[i], want, deep);
            assert!(q > 35.0, "{what}: encoded frame {i}: {q:.1} dB");
        } else {
            assert!(&got[i] == want, "{what}: copied frame {i} differs");
        }
    }
}

fn hevc_source(name: &str, frames: u32, pix: &str, x265: &str, more: &[&str]) -> Src {
    let params = format!("keyint=30:min-keyint=30:scenecut=0:log-level=error:{x265}");
    let mut args = vec!["-vf", "noise=alls=8:allf=t", "-c:v", "libx265"];
    args.extend(["-pix_fmt", pix, "-x265-params", &params]);
    args.extend(more);
    encoded(name, frames, "30", &args)
}

const X265_SHAPES: [(&str, &str); 4] = [
    ("closed", "open-gop=0:bframes=4:b-adapt=0:b-pyramid=1"),
    ("open", "open-gop=1:bframes=4:b-adapt=0:b-pyramid=1"),
    ("flat", "open-gop=1:bframes=3:b-adapt=0:b-pyramid=0"),
    ("radl", "open-gop=0:bframes=4:b-adapt=0:radl=2"),
];

/// NAL types of the video packets.
fn nal_types(path: &Path) -> BTreeSet<u8> {
    let out = Command::new(ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "verbose", "-i"])
        .arg(path)
        .args(["-map", "0:v", "-c", "copy", "-bsf:v", "trace_headers"])
        .args(["-f", "null", "-"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stderr)
        .lines()
        .filter(|l| l.contains("nal_unit_type"))
        .filter_map(|l| l.split_whitespace().last()?.parse().ok())
        .collect()
}

#[test]
fn choose_encoder_picks_libx265_for_hevc() {
    if !x265_or_skip() {
        return;
    }
    let want = Ok(EncoderChoice {
        codec: "hevc".into(),
        encoder: "libx265".into(),
    });
    for kind in [Kind::OpenGopHevc, Kind::Hdr10Hevc10] {
        let src = fixture(kind, Cont::Mp4);
        assert_eq!(choose_encoder(&params(&src.path)), want);
    }
}

#[test]
fn hevc_interlaced_is_refused() {
    if !x265_or_skip() {
        return;
    }
    let src = fixture(Kind::OpenGopHevc, Cont::Mp4);
    let mut p = params(&src.path);
    // SAFETY: a plain field of parameters we own.
    unsafe { (*p.as_mut_ptr()).field_order = ff::ffi::AVFieldOrder::AV_FIELD_TT };
    assert_eq!(
        choose_encoder(&p),
        Err(UnsupportedReason::ParamsCannotMatch)
    );
}

fn hevc_matrix(pix: &str, deep: bool) {
    if !x265_or_skip() {
        return;
    }
    for (name, shape) in X265_SHAPES {
        for ext in ["mp4", "mkv", "ts"] {
            let src = hevc_source(&format!("{name}.{ext}"), 120, pix, shape, &[]);
            let source = planes(&src.path);
            assert_eq!(source.len(), 120);
            // Just after a keyframe, mid GOP, and just before the next one. Starts
            // that Matroska's milliseconds round up.
            for (start, end) in [(32, 100), (47, 100), (59, 95), (41, 56)] {
                for cont in [Container::Mp4, Container::Mkv, Container::MpegTs] {
                    let out = splice(&src, start, end, cont);
                    assert_exact(&src, &source, &out, start, end, deep);
                }
            }
        }
    }
}

#[test]
fn hevc_splices_are_frame_exact_8bit() {
    hevc_matrix("yuv420p", false);
}

#[test]
fn hevc_splices_are_frame_exact_10bit() {
    hevc_matrix("yuv420p10le", true);
}

#[test]
fn hevc_open_gop_sources_really_have_leading_pictures() {
    if !x265_or_skip() {
        return;
    }
    let src = hevc_source("o.mp4", 90, "yuv420p", X265_SHAPES[1].1, &[]);
    let types = nal_types(&src.path);
    assert!(types.contains(&21), "no CRA: {types:?}");
    assert!(
        types.contains(&8) || types.contains(&9),
        "no RASL: {types:?}"
    );
}

#[test]
fn hevc_422_and_444_splice_exactly() {
    if !x265_or_skip() {
        return;
    }
    for (pix, deep) in [("yuv422p10le", true), ("yuv444p", false)] {
        let src = hevc_source("c.mp4", 90, pix, X265_SHAPES[1].1, &[]);
        let source = planes(&src.path);
        let out = splice(&src, 40, 80, Container::Mp4);
        // The counter reader is 4:2:0 only.
        let got = planes(&out.path);
        let join = join_frame(&src, &out, 40, 80);
        assert!(got.len() >= 40);
        for i in 0..40 {
            if i < join {
                assert!(psnr(&got[i], &source[40 + i], deep) > 35.0, "{pix} {i}");
            } else {
                assert!(got[i] == source[40 + i], "{pix}: copied frame {i} differs");
            }
        }
    }
}

#[test]
fn hevc_videotoolbox_sources_splice_exactly() {
    if !cfg!(target_os = "macos") || !x265_or_skip() {
        return;
    }
    for (pix, deep) in [("yuv420p", false), ("p010le", true)] {
        for ext in ["mp4", "mov", "ts"] {
            let src = encoded(
                &format!("vt.{ext}"),
                120,
                "30",
                &[
                    "-vf",
                    "noise=alls=8:allf=t",
                    "-c:v",
                    "hevc_videotoolbox",
                    "-pix_fmt",
                    pix,
                    "-g",
                    "30",
                    "-b:v",
                    "8M",
                ],
            );
            let source = planes(&src.path);
            for cont in [Container::Mp4, Container::Mkv, Container::MpegTs] {
                let out = splice(&src, 40, 100, cont);
                assert_exact(&src, &source, &out, 40, 100, deep);
            }
        }
    }
}

/// Field values printed by `trace_headers` for every unit titled `unit`.
fn unit_fields(path: &Path, unit: &str) -> Vec<std::collections::BTreeMap<String, i64>> {
    let out = Command::new(ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "verbose", "-i"])
        .arg(path)
        .args(["-map", "0:v", "-c", "copy", "-bsf:v", "trace_headers"])
        .args(["-f", "null", "-"])
        .output()
        .unwrap();
    let mut all: Vec<std::collections::BTreeMap<String, i64>> = Vec::new();
    let mut inside = false;
    for line in String::from_utf8_lossy(&out.stderr).lines() {
        let Some((_, rest)) = line.split_once("] ") else {
            continue;
        };
        if rest.starts_with(|c: char| c.is_ascii_digit()) {
            let words: Vec<&str> = rest.split_whitespace().collect();
            if inside
                && let (Some(name), Some(value)) = (words.get(1), words.last())
                && let Ok(value) = value.parse()
            {
                all.last_mut().unwrap().insert(name.to_string(), value);
            }
        } else {
            inside = rest.starts_with(unit);
            if inside {
                all.push(std::collections::BTreeMap::new());
            }
        }
    }
    all
}

const HDR10: &str = "open-gop=1:bframes=3:hdr10=1:repeat-headers=1:colorprim=bt2020:\
transfer=smpte2084:colormatrix=bt2020nc:range=limited:chromaloc=2:\
master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1):max-cll=1000,400";

#[test]
fn hevc_boundary_keeps_profile_level_vui_and_hdr_messages() {
    if !x265_or_skip() {
        return;
    }
    let src = hevc_source("hdr.mp4", 90, "yuv420p10le", HDR10, &["-vf", "setsar=4/3"]);
    let out = splice(&src, 40, 80, Container::Mp4);
    let sets = unit_fields(&out.path, "Sequence Parameter Set");
    let source = &unit_fields(&src.path, "Sequence Parameter Set")[0];
    let ours = sets
        .iter()
        .find(|s| s["sps_seq_parameter_set_id"] != source["sps_seq_parameter_set_id"])
        .expect("an SPS with an id the source does not use");
    for field in [
        "general_profile_idc",
        "general_level_idc",
        "general_tier_flag",
        "chroma_format_idc",
        "bit_depth_luma_minus8",
        "pic_width_in_luma_samples",
        "pic_height_in_luma_samples",
        "aspect_ratio_idc",
        "sar_width",
        "sar_height",
        "video_full_range_flag",
        "colour_primaries",
        "transfer_characteristics",
        "matrix_coefficients",
        "chroma_sample_loc_type_top_field",
    ] {
        assert_eq!(ours.get(field), source.get(field), "{field}");
    }
    for unit in ["Mastering Display Colour Volume", "Content Light Level"] {
        let want = unit_fields(&src.path, unit);
        let got = unit_fields(&out.path, unit);
        assert!(!want.is_empty(), "{unit}: none in the source");
        // Ours lead the stream, before the source's on the copied keyframe.
        assert!(got.len() >= 2, "{unit}: {}", got.len());
        assert_eq!(got[0], want[0], "{unit}");
    }
}

/// (tag, parameter set NAL types and ids) of the output's `hvcC`.
fn hvcc(path: &Path) -> (String, Vec<u8>) {
    let p = params(path);
    // SAFETY: extradata holds extradata_size bytes while `p` lives.
    let (tag, data) = unsafe {
        let raw = &*p.as_ptr();
        (
            raw.codec_tag.to_le_bytes(),
            std::slice::from_raw_parts(raw.extradata, raw.extradata_size as usize),
        )
    };
    let mut types = Vec::new();
    let mut at = 23;
    for _ in 0..data[22] {
        let kind = data[at] & 0x3f;
        let n = u16::from_be_bytes([data[at + 1], data[at + 2]]);
        at += 3;
        for _ in 0..n {
            types.push(kind);
            at += 2 + u16::from_be_bytes([data[at], data[at + 1]]) as usize;
        }
    }
    (String::from_utf8_lossy(&tag).into_owned(), types)
}

#[test]
fn hevc_mp4_output_lists_both_parameter_sets_in_an_hvc1_entry() {
    if !x265_or_skip() {
        return;
    }
    for name in ["a.mp4", "a.ts"] {
        let more: &[&str] = if name.ends_with("mp4") {
            &["-tag:v", "hvc1"]
        } else {
            &[]
        };
        let src = hevc_source(name, 90, "yuv420p", X265_SHAPES[1].1, more);
        for cont in [Container::Mp4, Container::Mov] {
            let out = splice(&src, 40, 80, cont);
            let (tag, types) = hvcc(&out.path);
            assert_eq!(tag, "hvc1");
            for kind in [32, 33, 34] {
                assert_eq!(types.iter().filter(|&&t| t == kind).count(), 2, "{types:?}");
            }
        }
    }
}

#[test]
fn hevc_exact_cut_of_an_exact_cut_still_matches() {
    if !x265_or_skip() {
        return;
    }
    let first = hevc_source("a.mp4", 150, "yuv420p", X265_SHAPES[1].1, &[]);
    let once = splice(&first, 10, 140, Container::Mp4);
    let mut again = load(once.path.clone(), (None, None));
    // The squeezed reference frames at the end skew the average rate.
    again.fps = first.fps;
    let source = planes(&again.path);
    let twice = splice(&again, 5, 100, Container::Mp4);
    assert_frames(&twice.path, 15, 110);
    let got = planes(&twice.path);
    let join = join_frame(&again, &twice, 5, 100);
    for i in join..95 {
        assert!(got[i] == source[5 + i], "copied frame {i} differs");
    }
}

#[test]
fn hevc_splices_play_in_the_player_decode_path() {
    if !x265_or_skip() {
        return;
    }
    let want: Vec<Option<u32>> = (40..100).map(Some).collect();
    for pix in ["yuv420p", "yuv420p10le"] {
        let src = hevc_source("p.mp4", 120, pix, X265_SHAPES[1].1, &[]);
        for cont in [Container::Mp4, Container::Mkv, Container::MpegTs] {
            let out = splice(&src, 40, 100, cont);
            for hw in [HwPreference::Off, HwPreference::Auto] {
                let got: Vec<_> = player_counters(&out.path, hw, None)
                    .into_iter()
                    .filter(|c| c.is_none_or(|c| c < 100))
                    .collect();
                assert_eq!(got, want, "{cont:?} {hw:?}");
            }
        }
    }
}

/// HDR10+ payload of frame `n`: T.35, USA, Samsung, provider oriented code 1,
/// application 4. The zeros need emulation prevention.
fn plus_body(n: u32) -> Vec<u8> {
    let mut b = vec![0xb5, 0x00, 0x3c, 0x00, 0x01, 0x04, 0x01, 0, 0, 1];
    b.extend([0x40 | (n >> 6) as u8, 0x40 | (n & 63) as u8]);
    b
}

fn emulation_prevented(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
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

fn without_prevention(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut zeros = 0;
    for &b in data {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

/// A Dolby Vision RPU NAL: a profile 8 header, then the frame number.
fn rpu(n: u32, use_prev: bool) -> Vec<u8> {
    let mut bits: Vec<u8> = Vec::new();
    let mut put = |v: u32, len: u32| {
        bits.extend((0..len).rev().map(|i| (v >> i) as u8 & 1));
    };
    put(0x19, 8);
    put(2, 6); // rpu_type
    put(18, 11); // rpu_format
    put(1, 4); // vdr_rpu_profile
    put(0, 4); // vdr_rpu_level
    put(1, 1); // vdr_seq_info_present
    put(0, 1); // chroma resampling filter
    put(0, 2); // coefficient_data_type
    put(24, 9); // ue(23)
    put(1, 2); // normalized_idc
    put(0, 1); // full range
    put(3, 3); // ue(2): base layer depth
    put(3, 3); // ue(2): enhancement layer depth
    put(5, 5); // ue(4): vdr depth
    put(0, 1);
    put(0, 3);
    put(0, 1);
    put(1, 1); // disable_residual
    put(1, 1); // dm metadata present
    put(u32::from(use_prev), 1);
    put(0x40 | (n >> 6), 8);
    put(0x40 | (n & 63), 8);
    put(0, 24);
    bits.resize(bits.len().next_multiple_of(8), 0);
    bits.extend([1, 0, 0, 0, 0, 0, 0, 0]);
    let payload: Vec<u8> = bits
        .chunks(8)
        .map(|c| c.iter().fold(0, |v, b| v << 1 | b))
        .collect();
    let mut nal = vec![62 << 1, 1];
    nal.extend(emulation_prevented(&payload));
    nal
}

fn sei_nal(messages: &[(u8, Vec<u8>)]) -> Vec<u8> {
    let mut data = Vec::new();
    for (kind, body) in messages {
        data.extend([*kind, body.len() as u8]);
        data.extend_from_slice(body);
    }
    data.push(0x80);
    let mut nal = vec![39 << 1, 1];
    nal.extend(emulation_prevented(&data));
    nal
}

/// Sets the Dolby Vision configuration record of `p`.
fn dovi_config(p: &mut sharpcut_media::CodecParameters, profile: u8, el: u8, compression: u8) {
    // version 1.0, level 6, RPU and base layer present, HLG compatible.
    let record = [1u8, 0, profile, 6, 1, el, 1, 4, compression];
    // SAFETY: the side data is allocated by libav with room for the record.
    unsafe {
        let raw = p.as_mut_ptr();
        let sd = ff::ffi::av_packet_side_data_new(
            &mut (*raw).coded_side_data,
            &mut (*raw).nb_coded_side_data,
            ff::ffi::AVPacketSideDataType::AV_PKT_DATA_DOVI_CONF,
            record.len(),
            0,
        );
        assert!(!sd.is_null());
        std::ptr::copy_nonoverlapping(record.as_ptr(), (*sd).data, record.len());
    }
}

fn dovi_record(path: &Path) -> Option<Vec<u8>> {
    let p = params(path);
    // SAFETY: the entries and their data live as long as `p`.
    unsafe {
        let raw = &*p.as_ptr();
        (0..raw.nb_coded_side_data as usize)
            .map(|i| &*raw.coded_side_data.add(i))
            .find(|d| d.type_ == ff::ffi::AVPacketSideDataType::AV_PKT_DATA_DOVI_CONF)
            .map(|d| std::slice::from_raw_parts(d.data, d.size).to_vec())
    }
}

/// NAL units of a packet; MPEG-TS is Annex B, the others are length prefixed.
fn split_nals(data: &[u8], annexb: bool) -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> = Vec::new();
    if !annexb {
        let mut at = 0;
        while at + 4 <= data.len() {
            let len = u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) as usize;
            out.push(data[at + 4..at + 4 + len].to_vec());
            at += 4 + len;
        }
        return out;
    }
    let starts: Vec<usize> = (0..data.len().saturating_sub(2))
        .filter(|&i| data[i..i + 3] == [0, 0, 1])
        .collect();
    for (n, &s) in starts.iter().enumerate() {
        let mut to = starts.get(n + 1).copied().unwrap_or(data.len());
        while to > s + 3 && data[to - 1] == 0 {
            to -= 1;
        }
        out.push(data[s + 3..to].to_vec());
    }
    out
}

fn nal_kind(nal: &[u8]) -> u8 {
    (nal[0] >> 1) & 0x3f
}

/// What frame `n` of a source carries.
#[derive(Clone, Copy)]
struct Dynamic {
    rpu: bool,
    plus: bool,
    /// The frame whose RPU asks for the previous one.
    use_prev: Option<u32>,
    enhancement_layer: bool,
    config: bool,
}

const BOTH: Dynamic = Dynamic {
    rpu: true,
    plus: true,
    use_prev: None,
    enhancement_layer: false,
    config: true,
};

/// `src` rewritten with per-frame metadata, in the same container.
fn with_dynamic(src: &Src, ext: &str, d: Dynamic) -> Src {
    let dir = dir();
    let path = dir.path().join(format!("d.{ext}"));
    let cont = match ext {
        "mp4" => Container::Mp4,
        "mkv" => Container::Mkv,
        _ => Container::MpegTs,
    };
    let mut header = params(&src.path);
    if d.rpu && d.config {
        dovi_config(&mut header, 8, 0, 0);
    }
    let mut out = muxer_with(src, &path, cont, header);
    let mut times: Vec<i64> = src.v.packets.iter().map(|p| p.pts.unwrap()).collect();
    times.sort_unstable();
    let mut input = ff::format::input(&src.path).unwrap();
    for (stream, p) in input.packets() {
        if stream.index() != src.v.stream {
            continue;
        }
        let n = times.binary_search(&p.pts().unwrap()).unwrap() as u32;
        // The input is the plain MP4; the MPEG-TS muxer converts.
        let mut nals = split_nals(p.data().unwrap(), false);
        if d.plus {
            let first = nals.iter().position(|n| nal_kind(n) < 32).unwrap();
            // Frame 0 shares its NAL with another message.
            let mut messages = vec![(4, plus_body(n))];
            if n.is_multiple_of(30) {
                messages.insert(0, (144, vec![3, 232, 1, 144]));
            }
            nals.insert(first, sei_nal(&messages));
        }
        if d.rpu {
            nals.push(rpu(n, d.use_prev == Some(n)));
        }
        if d.enhancement_layer {
            nals.push(vec![63 << 1, 1, 0x80]);
        }
        let mut data = Vec::new();
        for nal in nals {
            data.extend((nal.len() as u32).to_be_bytes());
            data.extend(nal);
        }
        let mut new = ff::Packet::copy(&data);
        new.set_pts(p.pts());
        new.set_dts(p.dts());
        new.set_duration(p.duration());
        new.set_flags(p.flags());
        out.write(src.v.stream, new, src.v.time_base).unwrap();
    }
    out.finish().unwrap();
    let mut made = load(path, (None, Some(dir)));
    made.fps = src.fps;
    made
}

/// HDR10+ payloads of a packet's SEI NALs.
fn plus_messages(nals: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for nal in nals.iter().filter(|n| nal_kind(n) == 39) {
        let data = without_prevention(&nal[2..]);
        let mut at = 0;
        let number = |at: &mut usize| {
            let mut n = 0;
            loop {
                *at += 1;
                n += data[*at - 1] as usize;
                if data[*at - 1] != 0xff {
                    return n;
                }
            }
        };
        while at + 1 < data.len() {
            let (kind, size) = (number(&mut at), number(&mut at));
            let body = data[at..at + size].to_vec();
            if kind == 4 && body.starts_with(&[0xb5, 0x00, 0x3c, 0x00, 0x01, 0x04]) {
                out.push(body);
            }
            at += size;
        }
    }
    out
}

/// Every output picture carries the metadata of the source frame it shows.
fn assert_metadata(path: &Path, d: Dynamic, what: &str) {
    let annexb = path.extension().unwrap() == "ts";
    let mut all = packets(path);
    all.sort_by_key(|p| p.0.unwrap());
    let shown = inspect(path).frame_counters;
    assert_eq!(all.len(), shown.len(), "{what}");
    let frames = all.len();
    for (at, (packet, counter)) in all.iter().zip(shown).enumerate() {
        let n = counter.unwrap();
        let nals = split_nals(&packet.3, annexb);
        let what = format!("{what}: frame {n}");
        let rpus: Vec<&Vec<u8>> = nals.iter().filter(|n| nal_kind(n) == 62).collect();
        let want: Vec<Vec<u8>> = d.rpu.then(|| rpu(n, false)).into_iter().collect();
        assert_eq!(rpus, want.iter().collect::<Vec<_>>(), "{what}: RPU");
        let want: Vec<Vec<u8>> = d.plus.then(|| plus_body(n)).into_iter().collect();
        assert_eq!(plus_messages(&nals), want, "{what}: HDR10+");
        // SEI ahead of the slices, the RPU after them, end of sequence last.
        let slice = |n: &Vec<u8>| nal_kind(n) < 32;
        let first = nals.iter().position(slice).unwrap();
        let last = nals.iter().rposition(slice).unwrap();
        for (i, nal) in nals.iter().enumerate() {
            match nal_kind(nal) {
                39 => assert!(i < first, "{what}: SEI after a slice"),
                62 => assert!(i > last, "{what}: RPU before a slice"),
                // Only the RPU follows it; the MPEG-TS parser hands it to the
                // next access unit.
                36 => assert!(
                    i > last && nals[i + 1..].iter().all(|n| nal_kind(n) == 62)
                        || annexb && i < first,
                    "{what}: EOS"
                ),
                _ => {}
            }
        }
        // libav only takes an RPU that ends the access unit. The exception: the
        // last picture of a TS with no next one to take the end of sequence.
        let end = nal_kind(&nals[nals.len() - 1]);
        if d.rpu && !(annexb && at == frames - 1 && end == 36) {
            assert_eq!(end, 62, "{what}: RPU not last");
        }
    }
}

fn dynamic_matrix(d: Dynamic) {
    if !x265_or_skip() {
        return;
    }
    for (name, shape) in &X265_SHAPES[..2] {
        let plain = hevc_source(&format!("{name}.mp4"), 120, "yuv420p10le", shape, &[]);
        let source = planes(&plain.path);
        // libav writes no Dolby Vision descriptor to MPEG-TS, so no TS source.
        let inputs: &[&str] = if d.rpu {
            &["mp4", "mkv"]
        } else {
            &["mp4", "mkv", "ts"]
        };
        for &ext in inputs {
            let src = with_dynamic(&plain, ext, d);
            for (start, end) in [(32, 100), (59, 95), (41, 56)] {
                for cont in [Container::Mp4, Container::Mkv, Container::MpegTs] {
                    let cut = plan(&src, start, end);
                    assert_eq!(join_block(&src.v, src.origin, &cut), None);
                    let out = splice(&src, start, end, cont);
                    let what = format!("{name}.{ext} {start}..{end} {cont:?}");
                    assert_exact(&src, &source, &out, start, end, true);
                    assert_metadata(&out.path, d, &what);
                    if d.rpu && cont != Container::MpegTs {
                        assert!(dovi_record(&src.path).is_some(), "{what}");
                        assert_eq!(dovi_record(&out.path), dovi_record(&src.path), "{what}");
                    }
                    // Copied packets are the source's, byte for byte.
                    let same = cont.ext() == ext && ext != "ts";
                    if same {
                        let join = join_frame(&src, &out, start, end);
                        let from = packets(&src.path);
                        let copied = packets(&out.path);
                        assert!(copied.len() >= join);
                        for p in &copied[join..] {
                            assert!(from.iter().any(|f| f.3 == p.3), "{what}: copy changed");
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn hevc_dolby_vision_rpus_follow_their_frames() {
    dynamic_matrix(Dynamic {
        plus: false,
        ..BOTH
    });
}

#[test]
fn hevc_hdr10_plus_messages_follow_their_frames() {
    dynamic_matrix(Dynamic { rpu: false, ..BOTH });
}

#[test]
fn hevc_dolby_vision_with_hdr10_plus_carries_both() {
    dynamic_matrix(BOTH);
}

#[test]
fn choose_encoder_takes_dolby_vision_profile_8_only() {
    if !x265_or_skip() {
        return;
    }
    let src = fixture(Kind::Hdr10Hevc10, Cont::Mp4);
    let ask = |profile, el, compression| {
        let mut p = params(&src.path);
        dovi_config(&mut p, profile, el, compression);
        choose_encoder(&p).map(|c| c.encoder)
    };
    assert_eq!(ask(8, 0, 0), Ok("libx265".into()));
    for (profile, el, compression) in [(4, 1, 0), (5, 0, 0), (7, 1, 0), (8, 1, 0), (8, 0, 1)] {
        assert_eq!(
            ask(profile, el, compression),
            Err(UnsupportedReason::DynamicHdr),
            "profile {profile} el {el} compression {compression}"
        );
    }
}

#[test]
fn hevc_dolby_vision_that_cannot_be_carried_is_refused() {
    if !x265_or_skip() {
        return;
    }
    let plain = hevc_source("h.mp4", 90, "yuv420p10le", X265_SHAPES[0].1, &[]);
    let rpu_only = Dynamic {
        plus: false,
        ..BOTH
    };
    for (what, d) in [
        (
            "enhancement layer",
            Dynamic {
                enhancement_layer: true,
                ..rpu_only
            },
        ),
        (
            "no configuration record",
            Dynamic {
                config: false,
                ..rpu_only
            },
        ),
        (
            "keyframe RPU that needs the previous one",
            Dynamic {
                use_prev: Some(0),
                ..rpu_only
            },
        ),
    ] {
        let src = with_dynamic(&plain, "mp4", d);
        let cut = plan(&src, 10, 25);
        assert_eq!(
            join_block(&src.v, src.origin, &cut),
            Some(UnsupportedReason::DynamicHdr),
            "{what}"
        );
    }
}

/// Seen only while decoding, so the export fails rather than guess.
#[test]
fn hevc_dolby_vision_rpu_needing_the_previous_one_mid_gop_fails() {
    if !x265_or_skip() {
        return;
    }
    let plain = hevc_source("h.mp4", 90, "yuv420p10le", X265_SHAPES[0].1, &[]);
    let src = with_dynamic(
        &plain,
        "mp4",
        Dynamic {
            plus: false,
            use_prev: Some(12),
            ..BOTH
        },
    );
    let cut = plan(&src, 10, 25);
    assert_eq!(join_block(&src.v, src.origin, &cut), None);
    let choice = choose_encoder(&params(&src.path)).unwrap();
    let d = dir();
    let mut out = muxer(&src, &d.path().join("o.mp4"), Container::Mp4);
    let at = Timestamp::new(0, src.v.time_base);
    let result = write_boundary(
        &src.path, &src.v, src.origin, &cut, &choice, &mut out, at, &never,
    );
    assert_eq!(result, Err(MediaError::Unsupported));
}

/// The same output through `copy_part`, as an export writes it.
#[test]
fn hevc_exact_cut_with_the_real_copier_keeps_dynamic_metadata() {
    if !x265_or_skip() {
        return;
    }
    let plain = hevc_source("o.mp4", 120, "yuv420p10le", X265_SHAPES[1].1, &[]);
    let src = with_dynamic(&plain, "mp4", BOTH);
    let index = PacketIndex {
        streams: vec![src.v.clone()],
    };
    let mut boxes = Vec::new();
    for cont in [Container::Mp4, Container::Mov, Container::Mkv] {
        let cut = plan(&src, 40, 100);
        let choice = choose_encoder(&params(&src.path)).unwrap();
        let mut header = params(&src.path);
        add_parameter_sets(&src.path, &src.v, &cut, &choice, &mut header, &never).unwrap();
        let d = dir();
        let name = match cont {
            Container::Mp4 => "o.mp4",
            Container::Mov => "o.mov",
            _ => "o.mkv",
        };
        let path = d.path().join(name);
        let mut out = muxer_with(&src, &path, cont, header);
        let at = Timestamp::new(0, src.v.time_base);
        write_boundary(
            &src.path, &src.v, src.origin, &cut, &choice, &mut out, at, &never,
        )
        .unwrap();
        let tail = tail_cut(&src.v, src.origin, &cut);
        let part = PartCopy {
            video_stream: src.v.stream,
            video: &tail,
            audio: Vec::new(),
            passthrough: Vec::new(),
            index: &index,
            start: cut.actual_start,
            end: frame_time(&src, 100),
        };
        let mut reader = SourceReader::open(&src.path, &[src.v.stream]).unwrap();
        let mut clock = StreamClock::default();
        copy_part(
            &mut reader,
            &part,
            &mut out,
            &mut clock,
            &never,
            &mut |_| {},
        )
        .unwrap();
        out.finish().unwrap();
        assert_frames(&path, 40, 100);
        assert_metadata(&path, BOTH, &format!("{cont:?}"));
        assert_eq!(dovi_record(&path), dovi_record(&src.path), "{cont:?}");
        if cont != Container::Mkv {
            let data = std::fs::read(&path).unwrap();
            let at = data.windows(4).position(|w| w == b"dvvC").unwrap();
            boxes.push(data[at - 4..at + 28].to_vec());
        }
    }
    // Ours in the MOV is what libav writes in the MP4.
    assert_eq!(boxes[0], boxes[1]);
}
