use std::cell::Cell;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

use ffmpeg_next as ff;
use sharpcut_media::MediaError;
use sharpcut_media::export::remux::remux;
use sharpcut_media::export::streams::{SourceStream, probe_streams};
use sharpcut_media::export::{Container, StreamType};
use sharpcut_testmedia::{Cont, Kind, ffmpeg_bin, generate, inspect, x264_or_skip};

fn run(dir: &Path, args: &[&str]) {
    let out = Command::new(ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn go(src: &Path, out: &Path, c: Container, drop: &[usize]) -> Result<(), MediaError> {
    let done = remux(src, out, c, drop, &|_| {}, &|| false)?;
    assert!(!done.source_short, "{src:?} is whole");
    Ok(())
}

/// Per stream: a hash of every packet payload, in file order.
fn payloads(path: &Path) -> Vec<Vec<u64>> {
    ff::init().unwrap();
    let mut ctx = ff::format::input(path).unwrap();
    let mut out = vec![Vec::new(); ctx.nb_streams() as usize];
    for (s, p) in ctx.packets() {
        let mut h = DefaultHasher::new();
        p.data().unwrap_or_default().hash(&mut h);
        out[s.index()].push(h.finish());
    }
    out
}

/// Per stream: pts in microseconds, sorted.
fn times(path: &Path) -> Vec<Vec<i64>> {
    ff::init().unwrap();
    let mut ctx = ff::format::input(path).unwrap();
    let mut out = vec![Vec::new(); ctx.nb_streams() as usize];
    for (s, p) in ctx.packets() {
        let tb = s.time_base();
        let t = p.pts().or(p.dts()).unwrap();
        out[s.index()].push((t as i128 * 1_000_000 * tb.0 as i128 / tb.1 as i128) as i64);
    }
    for v in &mut out {
        v.sort_unstable();
    }
    out
}

fn meta<'a>(s: &'a SourceStream, key: &str) -> Option<&'a str> {
    s.metadata
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str())
}

/// H.264, two audio tracks and subtitles, with chapters, languages, titles,
/// a rotation, a 4:3 pixel aspect and file tags.
fn rich(dir: &Path) -> PathBuf {
    let f = generate(Kind::TwoAudio, Cont::Mkv);
    std::fs::write(
        dir.join("meta.txt"),
        ";FFMETADATA1\ntitle=Holiday\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=4000\ntitle=One\n\
         [CHAPTER]\nTIMEBASE=1/1000\nSTART=4000\nEND=12000\ntitle=Two\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("s.srt"),
        "1\n00:00:01,000 --> 00:00:03,000\nHello\n",
    )
    .unwrap();
    run(
        dir,
        &[
            "-display_rotation",
            "90",
            "-i",
            f.path.to_str().unwrap(),
            "-i",
            "meta.txt",
            "-i",
            "s.srt",
            "-map",
            "0",
            "-map",
            "2",
            "-map_metadata",
            "1",
            "-map_chapters",
            "1",
            "-c",
            "copy",
            "-aspect",
            "4:3",
            "-metadata:s:a:0",
            "language=pol",
            "-metadata:s:a:0",
            "title=Lektor",
            "-metadata:s:a:1",
            "language=jpn",
            "-disposition:a:0",
            "0",
            "-disposition:a:1",
            "default",
            "-metadata:s:s:0",
            "language=eng",
            "rich.mkv",
        ],
    );
    dir.join("rich.mkv")
}

#[test]
fn mkv_to_mp4_keeps_packets() {
    if !x264_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("o.mp4");
    for kind in [Kind::TwoAudio, Kind::BFrames, Kind::Vfr] {
        let f = generate(kind, Cont::Mkv);
        go(&f.path, &out, Container::Mp4, &[]).unwrap();
        let (a, b) = (payloads(&f.path), payloads(&out));
        assert_eq!(a, b, "{kind:?}");
        for (x, y) in times(&f.path).iter().zip(times(&out)) {
            for (x, y) in x.iter().zip(y) {
                assert!((x - y).abs() <= 1000, "{kind:?} {x} {y}");
            }
        }
        let facts = inspect(&out);
        assert_eq!(facts.decode_errors, 0, "{kind:?}");
        assert_eq!(facts.dts_errors, 0, "{kind:?}");
    }
}

#[test]
fn every_container_pair_keeps_every_frame() {
    if !x264_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    for from in [Cont::Mp4, Cont::Mkv, Cont::Ts] {
        let f = generate(Kind::BFrames, from);
        let want = inspect(&f.path);
        for to in [
            Container::Mp4,
            Container::Mov,
            Container::Mkv,
            Container::MpegTs,
        ] {
            let out = dir.path().join(format!("{from:?}.{}", to.ext()));
            go(&f.path, &out, to, &[]).unwrap();
            let got = inspect(&out);
            assert_eq!(got.frame_counters, want.frame_counters, "{from:?} {to:?}");
            assert_eq!(got.decode_errors, 0, "{from:?} {to:?}");
            let gap = |f: &sharpcut_testmedia::Facts| {
                f.first_audio_pts_us.unwrap() - f.first_video_pts_us.unwrap()
            };
            assert!((gap(&got) - gap(&want)).abs() <= 1000, "{from:?} {to:?}");
        }
    }
}

#[test]
fn keeps_chapters_languages_and_rotation() {
    if !x264_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let src = rich(dir.path());
    let want = probe_streams(&src).unwrap();
    let want_facts = inspect(&src);
    assert_eq!(want_facts.chapters.len(), 2);
    assert_ne!(want[0].display.sar, (1, 1));
    for to in [Container::Mkv, Container::Mp4, Container::Mov] {
        let out = dir.path().join(format!("o.{}", to.ext()));
        // SRT does not go into MP4.
        let drop: &[usize] = if to == Container::Mkv { &[] } else { &[3] };
        go(&src, &out, to, drop).unwrap();
        let got = probe_streams(&out).unwrap();
        let got: Vec<_> = got.iter().filter(|s| s.kind != StreamType::Data).collect();
        assert_eq!(got.len(), want.len() - drop.len(), "{to:?}");
        assert_eq!(got[0].display.rotation, want[0].display.rotation, "{to:?}");
        assert_eq!(got[0].display.sar, want[0].display.sar, "{to:?}");
        for (w, g) in want.iter().zip(&got).skip(1) {
            assert_eq!(meta(g, "language"), meta(w, "language"), "{to:?}");
        }
        assert_eq!(
            got[1].disposition & ff::ffi::AV_DISPOSITION_DEFAULT,
            0,
            "{to:?}"
        );
        assert_ne!(
            got[2].disposition & ff::ffi::AV_DISPOSITION_DEFAULT,
            0,
            "{to:?}"
        );
        let facts = inspect(&out);
        assert_eq!(facts.chapters, want_facts.chapters, "{to:?}");
        let tags = sharpcut_media::export::streams::probe_metadata(&out).unwrap();
        assert!(
            tags.iter()
                .any(|(k, v)| k.eq_ignore_ascii_case("title") && v == "Holiday"),
            "{to:?} {tags:?}"
        );
        if to == Container::Mkv {
            assert_eq!(meta(got[1], "title"), Some("Lektor"));
        }
    }
}

#[test]
fn dropped_streams_are_absent_and_others_untouched() {
    if !x264_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let src = rich(dir.path());
    let out = dir.path().join("o.mkv");
    go(&src, &out, Container::Mkv, &[1, 3]).unwrap();
    let (a, b) = (payloads(&src), payloads(&out));
    assert_eq!(b, [a[0].clone(), a[2].clone()]);
    assert_eq!(
        meta(&probe_streams(&out).unwrap()[1], "language"),
        Some("jpn")
    );
}

fn pgs(dir: &Path) -> PathBuf {
    fn segment(out: &mut Vec<u8>, pts: u32, kind: u8, body: &[u8]) {
        out.extend(b"PG");
        out.extend(pts.to_be_bytes());
        out.extend(0u32.to_be_bytes());
        out.push(kind);
        out.extend((body.len() as u16).to_be_bytes());
        out.extend(body);
    }
    let mut sup = Vec::new();
    for pts in [90_000, 270_000] {
        // 320x180 composition with no objects.
        segment(
            &mut sup,
            pts,
            0x16,
            &[1, 64, 0, 180, 0x10, 0, 0, 0x80, 0, 0, 0],
        );
        segment(&mut sup, pts, 0x80, &[]);
    }
    std::fs::write(dir.join("s.sup"), sup).unwrap();
    let f = generate(Kind::ClosedGop, Cont::Mkv);
    run(
        dir,
        &[
            "-i",
            f.path.to_str().unwrap(),
            "-i",
            "s.sup",
            "-map",
            "0",
            "-map",
            "1",
            "-c",
            "copy",
            "pgs.mkv",
        ],
    );
    dir.join("pgs.mkv")
}

#[test]
fn unsupported_stream_not_dropped_is_an_error() {
    if !x264_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let src = pgs(dir.path());
    assert_eq!(probe_streams(&src).unwrap()[2].codec, "hdmv_pgs_subtitle");
    let out = dir.path().join("o.mp4");
    assert_eq!(
        go(&src, &out, Container::Mp4, &[]),
        Err(MediaError::Unsupported)
    );
    assert!(!out.exists());
    go(&src, &out, Container::Mp4, &[2]).unwrap();
    assert_eq!(probe_streams(&out).unwrap().len(), 2);
    assert_eq!(
        go(&src, &out, Container::Mp4, &[0, 1, 2]),
        Err(MediaError::Unsupported)
    );
}

#[test]
fn cover_art_and_attachments_survive() {
    if !x264_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let f = generate(Kind::ClosedGop, Cont::Mkv);
    run(
        dir.path(),
        &[
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:s=64x64",
            "-frames:v",
            "1",
            "cover_land.jpg",
        ],
    );
    std::fs::write(dir.path().join("f.ttf"), [7u8; 300]).unwrap();
    run(
        dir.path(),
        &[
            "-i",
            f.path.to_str().unwrap(),
            "-map",
            "0",
            "-c",
            "copy",
            "-attach",
            "cover_land.jpg",
            "-attach",
            "f.ttf",
            "-metadata:s:t:0",
            "mimetype=image/jpeg",
            "-metadata:s:t:1",
            "mimetype=font/ttf",
            "a.mkv",
        ],
    );
    let src = dir.path().join("a.mkv");
    let want = probe_streams(&src).unwrap();
    let pick = |s: &[SourceStream], kind| s.iter().find(|s| s.kind == kind).cloned().unwrap();

    let out = dir.path().join("o.mkv");
    go(&src, &out, Container::Mkv, &[]).unwrap();
    let got = probe_streams(&out).unwrap();
    assert_eq!(got.len(), want.len());
    let (w, g) = (
        pick(&want, StreamType::AttachedPic),
        pick(&got, StreamType::AttachedPic),
    );
    assert_eq!(g.attached_pic, w.attached_pic);
    assert_eq!(meta(&g, "filename"), meta(&w, "filename"));
    let (w, g) = (
        pick(&want, StreamType::Attachment),
        pick(&got, StreamType::Attachment),
    );
    assert_eq!(g.extradata, w.extradata);
    assert_eq!(meta(&g, "filename"), Some("f.ttf"));

    let font = pick(&want, StreamType::Attachment).index;
    let out = dir.path().join("o.mp4");
    assert_eq!(
        go(&src, &out, Container::Mp4, &[]),
        Err(MediaError::Unsupported)
    );
    go(&src, &out, Container::Mp4, &[font]).unwrap();
    let got = probe_streams(&out).unwrap();
    assert_eq!(
        pick(&got, StreamType::AttachedPic).attached_pic,
        pick(&want, StreamType::AttachedPic).attached_pic
    );
}

#[test]
fn cancel_returns_cancelled() {
    if !x264_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let f = generate(Kind::ClosedGop, Cont::Mkv);
    let out = dir.path().join("o.mp4");
    let calls = AtomicU32::new(0);
    let r = remux(&f.path, &out, Container::Mp4, &[], &|_| {}, &|| {
        calls.fetch_add(1, Ordering::Relaxed) > 20
    });
    assert_eq!(r, Err(MediaError::Cancelled));
    assert!(calls.load(Ordering::Relaxed) < 40);
}

#[test]
fn progress_rises_to_one() {
    if !x264_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let f = generate(Kind::ClosedGop, Cont::Mp4);
    let (last, calls) = (Cell::new(0.0f32), Cell::new(0));
    remux(
        &f.path,
        &dir.path().join("o.mkv"),
        Container::Mkv,
        &[],
        &|p| {
            assert!(p >= last.get() && p <= 1.0);
            last.set(p);
            calls.set(calls.get() + 1);
        },
        &|| false,
    )
    .unwrap();
    assert_eq!(last.get(), 1.0);
    assert!(calls.get() > 2);
}

#[test]
fn ts_with_negative_start_keeps_av_offset_within_1ms() {
    if !x264_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let f = generate(Kind::AudioOffset, Cont::Mp4);
    run(
        dir.path(),
        &[
            "-i",
            f.path.to_str().unwrap(),
            "-c",
            "copy",
            "-muxdelay",
            "0",
            "-muxpreload",
            "0",
            "-output_ts_offset",
            "-5",
            "-avoid_negative_ts",
            "disabled",
            "neg.ts",
        ],
    );
    let src = dir.path().join("neg.ts");
    let want = inspect(&src);
    assert!(want.first_video_pts_us.unwrap() < 0, "fixture start");
    let gap = |f: &sharpcut_testmedia::Facts| {
        f.first_audio_pts_us.unwrap() - f.first_video_pts_us.unwrap()
    };
    for to in [Container::Mp4, Container::Mkv, Container::MpegTs] {
        let out = dir.path().join(format!("o.{}", to.ext()));
        go(&src, &out, to, &[]).unwrap();
        let got = inspect(&out);
        assert!((gap(&got) - gap(&want)).abs() <= 1000, "{to:?}");
        assert_eq!(got.frame_counters, want.frame_counters, "{to:?}");
        // Matroska and TS also move the B-frame delay above zero.
        let max = if to == Container::Mp4 { 1000 } else { 100_000 };
        if to != Container::MpegTs {
            let first = got.first_video_pts_us.unwrap();
            assert!((0..=max).contains(&first), "{to:?} {first}");
        }
    }
}

#[test]
fn timestamp_reset_inside_a_ts_is_not_squashed() {
    if !x264_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let f = generate(Kind::ClosedGop, Cont::Ts);
    let one = std::fs::read(&f.path).unwrap();
    let src = dir.path().join("twice.ts");
    std::fs::write(&src, [one.as_slice(), one.as_slice()].concat()).unwrap();
    let out = dir.path().join("o.mp4");
    go(&src, &out, Container::Mp4, &[]).unwrap();
    for (i, t) in times(&out).iter().enumerate() {
        let span = t.last().unwrap() - t[0];
        assert!(
            (23_800_000..24_500_000).contains(&span),
            "stream {i}: {span}"
        );
    }
    let got = inspect(&out);
    let gap = got.first_audio_pts_us.unwrap() - got.first_video_pts_us.unwrap();
    assert!(gap.abs() < 100_000);
}

#[test]
fn chapter_track_of_an_mp4_source_needs_no_drop() {
    if !x264_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let src = rich(dir.path());
    let mp4 = dir.path().join("a.mp4");
    go(&src, &mp4, Container::Mp4, &[3]).unwrap();
    let want = inspect(&mp4).chapters;
    assert!(
        probe_streams(&mp4)
            .unwrap()
            .iter()
            .any(|s| s.kind == StreamType::Data)
    );
    for to in [Container::Mp4, Container::Mov, Container::Mkv] {
        let out = dir.path().join(format!("o.{}", to.ext()));
        go(&mp4, &out, to, &[]).unwrap();
        assert_eq!(inspect(&out).chapters, want, "{to:?}");
        let data = probe_streams(&out)
            .unwrap()
            .iter()
            .filter(|s| s.kind == StreamType::Data)
            .count();
        assert_eq!(data, usize::from(to != Container::Mkv), "{to:?}");
    }
}

#[test]
fn ts_refuses_rotation_and_container_only_aspect() {
    if !x264_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let f = generate(Kind::ClosedGop, Cont::Mp4);
    let f = f.path.to_str().unwrap();
    run(
        dir.path(),
        &["-display_rotation", "90", "-i", f, "-c", "copy", "r.mp4"],
    );
    run(
        dir.path(),
        &["-i", f, "-c", "copy", "-aspect", "4:3", "w.mp4"],
    );
    let out = dir.path().join("o.ts");
    for name in ["r.mp4", "w.mp4"] {
        let src = dir.path().join(name);
        assert_eq!(
            go(&src, &out, Container::MpegTs, &[]),
            Err(MediaError::Unsupported),
            "{name}"
        );
        go(&src, &dir.path().join("o.mkv"), Container::Mkv, &[]).unwrap();
    }
}
