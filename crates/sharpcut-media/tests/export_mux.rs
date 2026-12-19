use sharpcut_testmedia::ffmpeg_bin;
use std::path::{Path, PathBuf};
use std::process::Command;

use ffmpeg_next as ff;
use sharpcut_media::export::chapters::Chapter;
use sharpcut_media::export::containers::{
    Compat, check_stream, container_from_format_name, container_from_format_name_hint,
    offered_containers,
};
use sharpcut_media::export::mux::{Muxer, OutputStreamSpec};
use sharpcut_media::export::{Container, StreamType};
use sharpcut_media::{MediaError, Rational, Timestamp};
use tempfile::TempDir;

fn has_encoder(bin: &Path, name: &str) -> bool {
    let out = Command::new(bin)
        .args(["-hide_banner", "-encoders"])
        .output()
        .expect("run ffmpeg");
    String::from_utf8_lossy(&out.stdout).contains(name)
}

/// None means skip (an optional encoder is missing); libx264 absence fails.
fn tool(encoder: Option<&str>) -> Option<PathBuf> {
    let bin = ffmpeg_bin().clone();
    match encoder {
        Some("libx264") => {
            if !has_encoder(&bin, "libx264") {
                assert!(
                    std::env::var("SHARPCUT_ALLOW_NO_X264").as_deref() == Ok("1"),
                    "libx264 is missing: install it or set SHARPCUT_ALLOW_NO_X264=1"
                );
                eprintln!("SKIPPED: libx264 missing and SHARPCUT_ALLOW_NO_X264=1");
                return None;
            }
        }
        Some(e) if !has_encoder(&bin, e) => {
            eprintln!("SKIPPED: encoder {e} is not installed");
            return None;
        }
        _ => {}
    }
    Some(bin)
}

fn run(bin: &Path, args: &[&str]) {
    let out = Command::new(bin)
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .output()
        .expect("run ffmpeg");
    assert!(
        out.status.success(),
        "ffmpeg {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn avsrc(bin: &Path, dir: &Path, name: &str, extra: &[&str]) -> PathBuf {
    let out = dir.join(name);
    let mut args = vec![
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x180:rate=25:duration=3",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=44100:duration=3",
        "-c:v",
        "libx264",
        "-g",
        "25",
        "-pix_fmt",
        "yuv420p",
        "-c:a",
        "aac",
    ];
    args.extend_from_slice(extra);
    args.push(s(&out));
    run(bin, &args);
    out
}

struct Remux {
    inputs: Vec<(usize, StreamType)>,
}

fn kind_of(st: &ff::format::stream::Stream) -> StreamType {
    use ff::media::Type;
    if st
        .disposition()
        .contains(ff::format::stream::Disposition::ATTACHED_PIC)
    {
        return StreamType::AttachedPic;
    }
    match st.parameters().medium() {
        Type::Video => StreamType::Video,
        Type::Audio => StreamType::Audio,
        Type::Subtitle => StreamType::Subtitle,
        Type::Attachment => StreamType::Attachment,
        _ => StreamType::Data,
    }
}

fn tb(r: ff::Rational) -> Rational {
    Rational::new(r.numerator(), r.denominator())
}

/// Remuxes every supported stream; returns the kinds that were skipped.
fn remux(
    src: &Path,
    dst: &Path,
    container: Container,
    chapters: &[Chapter],
) -> Result<Remux, MediaError> {
    ff::init().unwrap();
    let mut input = ff::format::input(src).unwrap();
    let mut specs = Vec::new();
    let mut kept = Vec::new();
    for st in input.streams() {
        let kind = kind_of(&st);
        let params = st.parameters();
        if check_stream(container, kind, &params) != Compat::Ok {
            continue;
        }
        let attached_pic = if kind == StreamType::AttachedPic {
            // SAFETY: the stream is valid; attached_pic is an owned packet inside it.
            Some(unsafe {
                let p = &(*st.as_ptr()).attached_pic;
                std::slice::from_raw_parts(p.data, p.size as usize).to_vec()
            })
        } else {
            None
        };
        specs.push(OutputStreamSpec {
            source_index: st.index(),
            kind,
            params,
            src_tb: tb(st.time_base()),
            metadata: st
                .metadata()
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            attached_pic,
            disposition: 0,
        });
        kept.push((st.index(), kind));
    }
    let mut mux = Muxer::create(dst, container, &specs, chapters)?;
    let tbs: Vec<_> = input.streams().map(|s| tb(s.time_base())).collect();
    for (stream, pkt) in input.packets() {
        let idx = stream.index();
        if kept
            .iter()
            .any(|(i, k)| *i == idx && *k != StreamType::AttachedPic)
        {
            mux.write(idx, pkt, tbs[idx])?;
        }
    }
    mux.finish()?;
    Ok(Remux { inputs: kept })
}

fn decodes_clean(bin: &Path, f: &Path) {
    let out = Command::new(bin)
        .args(["-v", "error", "-i", s(f), "-f", "null", "-"])
        .output()
        .unwrap();
    assert!(
        out.stderr.is_empty() && out.status.success(),
        "decode errors: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn stream_summary(f: &Path) -> Vec<(StreamType, String)> {
    let input = ff::format::input(f).unwrap();
    input
        .streams()
        .map(|st| (kind_of(&st), st.parameters().id().name().to_string()))
        .collect()
}

#[test]
fn remux_h264_aac_mp4_to_mkv_keeps_streams_and_decodes_clean() {
    let Some(bin) = tool(Some("libx264")) else {
        return;
    };
    let dir = TempDir::new().unwrap();
    let src = avsrc(&bin, dir.path(), "in.mp4", &[]);
    let dst = dir.path().join("out.mkv");
    let r = remux(&src, &dst, Container::Mkv, &[]).unwrap();
    assert_eq!(r.inputs.len(), 2);
    assert_eq!(
        stream_summary(&dst),
        vec![
            (StreamType::Video, "h264".to_string()),
            (StreamType::Audio, "aac".to_string())
        ]
    );
    decodes_clean(&bin, &dst);
}

#[test]
fn remux_mkv_with_srt_to_mp4_reports_subtitle_unsupported() {
    ff::init().unwrap();
    let mut srt = ff::codec::Parameters::new();
    srt.set_medium(ff::media::Type::Subtitle);
    srt.set_id(ff::codec::Id::SUBRIP);
    assert_eq!(
        check_stream(Container::Mp4, StreamType::Subtitle, &srt),
        Compat::Unsupported
    );
    assert_eq!(
        check_stream(Container::Mkv, StreamType::Subtitle, &srt),
        Compat::Ok
    );
    let mut mt = ff::codec::Parameters::new();
    mt.set_medium(ff::media::Type::Subtitle);
    mt.set_id(ff::codec::Id::MOV_TEXT);
    assert_eq!(
        check_stream(Container::Mp4, StreamType::Subtitle, &mt),
        Compat::Ok
    );

    let Some(bin) = tool(Some("libx264")) else {
        return;
    };
    let dir = TempDir::new().unwrap();
    let srt_file = dir.path().join("s.srt");
    std::fs::write(&srt_file, "1\n00:00:00,500 --> 00:00:01,500\nhello\n\n").unwrap();
    let mkv = dir.path().join("in.mkv");
    run(
        &bin,
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x90:rate=25:duration=2",
            "-i",
            s(&srt_file),
            "-c:v",
            "libx264",
            "-c:s",
            "srt",
            s(&mkv),
        ],
    );
    let mp4 = dir.path().join("out.mp4");
    let r = remux(&mkv, &mp4, Container::Mp4, &[]).unwrap();
    assert_eq!(r.inputs.len(), 1, "subtitle is skipped, video kept");
    let kinds: Vec<_> = stream_summary(&mp4).into_iter().map(|x| x.0).collect();
    assert_eq!(kinds, vec![StreamType::Video]);
}

#[test]
fn webm_rejects_h264() {
    ff::init().unwrap();
    let mut p = ff::codec::Parameters::new();
    p.set_medium(ff::media::Type::Video);
    p.set_id(ff::codec::Id::H264);
    assert_eq!(
        check_stream(Container::WebM, StreamType::Video, &p),
        Compat::Unsupported
    );
    assert_eq!(
        check_stream(Container::Mp4, StreamType::Video, &p),
        Compat::Ok
    );
    p.set_id(ff::codec::Id::VP9);
    assert_eq!(
        check_stream(Container::WebM, StreamType::Video, &p),
        Compat::Ok
    );
}

#[test]
fn mpegts_capabilities_follow_its_codec_list() {
    ff::init().unwrap();
    let mut p = ff::codec::Parameters::new();
    p.set_medium(ff::media::Type::Video);
    p.set_id(ff::codec::Id::H264);
    assert_eq!(
        check_stream(Container::MpegTs, StreamType::Video, &p),
        Compat::Ok
    );
    p.set_medium(ff::media::Type::Subtitle);
    p.set_id(ff::codec::Id::SUBRIP);
    assert_eq!(
        check_stream(Container::MpegTs, StreamType::Subtitle, &p),
        Compat::Unsupported
    );
}

#[test]
fn format_names_map_to_containers() {
    assert_eq!(offered_containers().len(), 5);
    assert_eq!(
        container_from_format_name("matroska,webm"),
        Some(Container::Mkv)
    );
    assert_eq!(
        container_from_format_name("mpegts"),
        Some(Container::MpegTs)
    );
    assert_eq!(container_from_format_name("flv"), None);
    let mov = "mov,mp4,m4a,3gp,3g2,mj2";
    assert_eq!(container_from_format_name(mov), Some(Container::Mp4));
    assert_eq!(
        container_from_format_name_hint(mov, Some("mov")),
        Some(Container::Mov)
    );
    assert_eq!(
        container_from_format_name_hint(mov, Some("qt  ")),
        Some(Container::Mov)
    );
    assert_eq!(
        container_from_format_name_hint(mov, Some("isom")),
        Some(Container::Mp4)
    );
}

struct Hdr {
    primaries: i32,
    trc: i32,
    space: i32,
    range: i32,
    side: Vec<(i32, Vec<u8>)>,
}

fn hdr_of(f: &Path) -> Hdr {
    let input = ff::format::input(f).unwrap();
    let st = input.streams().best(ff::media::Type::Video).unwrap();
    let params = st.parameters();
    // SAFETY: the pointer is valid while `params` lives; side data entries are plain data.
    unsafe {
        let p = params.as_ptr();
        let mut side = Vec::new();
        for i in 0..(*p).nb_coded_side_data as usize {
            let sd = &*(*p).coded_side_data.add(i);
            let t = sd.type_ as i32;
            if t == ff::ffi::AVPacketSideDataType::AV_PKT_DATA_MASTERING_DISPLAY_METADATA as i32
                || t == ff::ffi::AVPacketSideDataType::AV_PKT_DATA_CONTENT_LIGHT_LEVEL as i32
            {
                side.push((t, std::slice::from_raw_parts(sd.data, sd.size).to_vec()));
            }
        }
        side.sort();
        Hdr {
            primaries: (*p).color_primaries as i32,
            trc: (*p).color_trc as i32,
            space: (*p).color_space as i32,
            range: (*p).color_range as i32,
            side,
        }
    }
}

/// mkv and mp4 store the same mastering values as different rationals.
fn same_side_data(a: &[(i32, Vec<u8>)], b: &[(i32, Vec<u8>)]) -> bool {
    let md = ff::ffi::AVPacketSideDataType::AV_PKT_DATA_MASTERING_DISPLAY_METADATA as i32;
    a.len() == b.len()
        && a.iter().zip(b).all(|((ta, da), (tb, db))| {
            if ta != tb || da.len() != db.len() {
                return false;
            }
            if *ta != md {
                return da == db;
            }
            let w =
                |d: &[u8], i: usize| i32::from_ne_bytes(d[i * 4..i * 4 + 4].try_into().unwrap());
            (0..10).all(|r| {
                let (n1, d1, n2, d2) = (
                    w(da, r * 2) as i64,
                    w(da, r * 2 + 1) as i64,
                    w(db, r * 2) as i64,
                    w(db, r * 2 + 1) as i64,
                );
                n1 * d2 == n2 * d1
            }) && da[80..] == db[80..]
        })
}

#[test]
fn hdr10_tags_and_side_data_survive_remux_mkv_to_mp4() {
    let Some(bin) = tool(Some("libx265")) else {
        return;
    };
    let dir = TempDir::new().unwrap();
    let mkv = dir.path().join("hdr.mkv");
    run(
        &bin,
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=25:duration=2",
            "-c:v",
            "libx265",
            "-pix_fmt",
            "yuv420p10le",
            "-tag:v",
            "hvc1",
            "-x265-params",
            "log-level=error:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1):max-cll=1000,400",
            s(&mkv),
        ],
    );
    // libx265 does not export side data, so inject it through the muxer under test.
    let plain = mkv;
    let mkv = dir.path().join("hdr_tagged.mkv");
    {
        ff::init().unwrap();
        let mut input = ff::format::input(&plain).unwrap();
        let st = input.streams().best(ff::media::Type::Video).unwrap();
        let mut params = st.parameters();
        // SAFETY: the parameters own their side data array; entries are written before use.
        unsafe {
            let p = params.as_mut_ptr();
            // AVMasteringDisplayMetadata: ten rationals, then has_primaries, has_luminance.
            let mut md = Vec::new();
            for (n, d) in [
                (34000_i32, 50000_i32),
                (16000, 50000),
                (13250, 50000),
                (34500, 50000),
                (7500, 50000),
                (3000, 50000),
                (15635, 50000),
                (16450, 50000),
                (1, 10000),
                (1000, 1),
            ] {
                md.extend_from_slice(&n.to_ne_bytes());
                md.extend_from_slice(&d.to_ne_bytes());
            }
            md.extend_from_slice(&1i32.to_ne_bytes());
            md.extend_from_slice(&1i32.to_ne_bytes());
            let put = |t, bytes: &[u8]| {
                let sd = ff::ffi::av_packet_side_data_new(
                    &mut (*p).coded_side_data,
                    &mut (*p).nb_coded_side_data,
                    t,
                    bytes.len(),
                    0,
                );
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), (*sd).data, bytes.len());
            };
            put(
                ff::ffi::AVPacketSideDataType::AV_PKT_DATA_MASTERING_DISPLAY_METADATA,
                &md,
            );
            let mut cll = 1000u32.to_ne_bytes().to_vec();
            cll.extend_from_slice(&400u32.to_ne_bytes());
            put(
                ff::ffi::AVPacketSideDataType::AV_PKT_DATA_CONTENT_LIGHT_LEVEL,
                &cll,
            );
        }
        let spec = OutputStreamSpec {
            source_index: st.index(),
            kind: StreamType::Video,
            params,
            src_tb: tb(st.time_base()),
            metadata: vec![],
            attached_pic: None,
            disposition: 0,
        };
        let idx = st.index();
        let t = tb(st.time_base());
        let mut mux = Muxer::create(&mkv, Container::Mkv, &[spec], &[]).unwrap();
        for (_, pkt) in input.packets() {
            mux.write(idx, pkt, t).unwrap();
        }
        mux.finish().unwrap();
    }
    let before = hdr_of(&mkv);
    assert_eq!(
        before.side.len(),
        2,
        "fixture has mastering display and light level"
    );
    assert_eq!(
        before.primaries,
        ff::ffi::AVColorPrimaries::AVCOL_PRI_BT2020 as i32
    );
    assert_eq!(
        before.trc,
        ff::ffi::AVColorTransferCharacteristic::AVCOL_TRC_SMPTE2084 as i32
    );
    for (name, c) in [("out.mp4", Container::Mp4), ("out.mov", Container::Mov)] {
        let dst = dir.path().join(name);
        remux(&mkv, &dst, c, &[]).unwrap();
        let after = hdr_of(&dst);
        assert_eq!(after.primaries, before.primaries, "{name}");
        assert_eq!(after.trc, before.trc, "{name}");
        assert_eq!(after.space, before.space, "{name}");
        assert_eq!(after.range, before.range, "{name}");
        assert!(same_side_data(&after.side, &before.side), "{name}");
    }
}

fn cover_size(f: &Path) -> Option<usize> {
    let input = ff::format::input(f).unwrap();
    input.streams().find_map(|st| {
        if st
            .disposition()
            .contains(ff::format::stream::Disposition::ATTACHED_PIC)
        {
            // SAFETY: attached_pic is an owned packet inside a valid stream.
            Some(unsafe { (*st.as_ptr()).attached_pic.size } as usize)
        } else {
            None
        }
    })
}

#[test]
fn attached_picture_survives_mp4_and_mkv() {
    let Some(bin) = tool(Some("libx264")) else {
        return;
    };
    let dir = TempDir::new().unwrap();
    let cover = dir.path().join("cover.png");
    run(
        &bin,
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=64x64:rate=1:duration=1",
            "-frames:v",
            "1",
            s(&cover),
        ],
    );
    let src = dir.path().join("in.mp4");
    run(
        &bin,
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x90:rate=25:duration=2",
            "-i",
            s(&cover),
            "-map",
            "0:v",
            "-map",
            "1:v",
            "-c:v:0",
            "libx264",
            "-c:v:1",
            "copy",
            "-disposition:v:1",
            "attached_pic",
            s(&src),
        ],
    );
    let want = cover_size(&src).expect("fixture has a cover");
    for (name, c) in [("o.mp4", Container::Mp4), ("o.mkv", Container::Mkv)] {
        let dst = dir.path().join(name);
        remux(&src, &dst, c, &[]).unwrap();
        assert_eq!(cover_size(&dst), Some(want), "{name}");
        let kinds: Vec<_> = stream_summary(&dst).into_iter().map(|x| x.0).collect();
        assert!(kinds.contains(&StreamType::Video), "{name}");
    }
}

fn chapters_of(f: &Path) -> Vec<(i64, String)> {
    let input = ff::format::input(f).unwrap();
    input
        .chapters()
        .map(|c| {
            let tb = c.time_base();
            let ms = c.start() * 1000 * tb.numerator() as i64 / tb.denominator() as i64;
            (ms, c.metadata().get("title").unwrap_or("").to_string())
        })
        .collect()
}

#[test]
fn chapters_roundtrip_mkv_mp4_mov() {
    let Some(bin) = tool(Some("libx264")) else {
        return;
    };
    let dir = TempDir::new().unwrap();
    let src = avsrc(&bin, dir.path(), "in.mp4", &[]);
    let t = |ms: i64| Timestamp::new(ms, Rational::new(1, 1000));
    let chapters = vec![
        Chapter {
            start: t(0),
            end: t(1000),
            title: "One".into(),
        },
        Chapter {
            start: t(1000),
            end: t(2000),
            title: "Two".into(),
        },
        Chapter {
            start: t(2000),
            end: t(3000),
            title: "Three".into(),
        },
    ];
    let want = vec![
        (0, "One".to_string()),
        (1000, "Two".into()),
        (2000, "Three".into()),
    ];
    for (name, c) in [
        ("o.mkv", Container::Mkv),
        ("o.mp4", Container::Mp4),
        ("o.mov", Container::Mov),
    ] {
        let dst = dir.path().join(name);
        remux(&src, &dst, c, &chapters).unwrap();
        assert_eq!(chapters_of(&dst), want, "{name}");
    }
}

#[test]
fn chapters_unsupported_container_is_ts() {
    assert!(!Container::MpegTs.supports_chapters());
    assert!(!Container::WebM.supports_chapters());
    assert!(Container::Mkv.supports_chapters());
}

#[test]
fn fail_after_bytes_returns_disk_full() {
    let Some(bin) = tool(Some("libx264")) else {
        return;
    };
    let dir = TempDir::new().unwrap();
    let src = avsrc(&bin, dir.path(), "in.mp4", &[]);
    ff::init().unwrap();
    let mut input = ff::format::input(&src).unwrap();
    let specs: Vec<_> = input
        .streams()
        .map(|st| OutputStreamSpec {
            source_index: st.index(),
            kind: kind_of(&st),
            params: st.parameters(),
            src_tb: tb(st.time_base()),
            metadata: vec![],
            attached_pic: None,
            disposition: 0,
        })
        .collect();
    let dst = dir.path().join("o.mkv");
    let mut mux = Muxer::create(&dst, Container::Mkv, &specs, &[]).unwrap();
    mux.fail_after_bytes(2000);
    let tbs: Vec<_> = input.streams().map(|s| tb(s.time_base())).collect();
    let mut err = None;
    for (stream, pkt) in input.packets() {
        if let Err(e) = mux.write(stream.index(), pkt, tbs[stream.index()]) {
            err = Some(e);
            break;
        }
    }
    assert_eq!(err, Some(MediaError::DiskFull));
}

#[test]
fn ntsc_time_base_not_degraded() {
    let Some(bin) = tool(Some("libx264")) else {
        return;
    };
    let dir = TempDir::new().unwrap();
    let src = dir.path().join("ntsc.mp4");
    run(
        &bin,
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x90:rate=30000/1001:duration=2",
            "-c:v",
            "libx264",
            s(&src),
        ],
    );
    let rate = |f: &Path| {
        let i = ff::format::input(f).unwrap();
        let st = i.streams().best(ff::media::Type::Video).unwrap();
        let r = st.avg_frame_rate();
        (r.numerator(), r.denominator())
    };
    assert_eq!(rate(&src), (30000, 1001));
    for (name, c) in [
        ("o.mkv", Container::Mkv),
        ("o.mp4", Container::Mp4),
        ("o.mov", Container::Mov),
        ("o.ts", Container::MpegTs),
    ] {
        let dst = dir.path().join(name);
        remux(&src, &dst, c, &[]).unwrap();
        assert_eq!(rate(&dst), (30000, 1001), "{name}");
    }
}

fn dispositions(f: &Path) -> Vec<(bool, bool)> {
    use ff::format::stream::Disposition;
    let input = ff::format::input(f).unwrap();
    input
        .streams()
        .map(|st| {
            let d = st.disposition();
            (
                d.contains(Disposition::DEFAULT),
                d.contains(Disposition::FORCED),
            )
        })
        .collect()
}

fn spec_of(st: &ff::format::stream::Stream) -> OutputStreamSpec {
    OutputStreamSpec {
        source_index: st.index(),
        kind: kind_of(st),
        params: st.parameters(),
        src_tb: tb(st.time_base()),
        metadata: vec![],
        attached_pic: None,
        // SAFETY: the stream is valid.
        disposition: unsafe { (*st.as_ptr()).disposition },
    }
}

fn copy_all(src: &Path, dst: &Path, c: Container, chapters: &[Chapter]) {
    let mut input = ff::format::input(src).unwrap();
    let specs: Vec<_> = input.streams().map(|st| spec_of(&st)).collect();
    let mut mux = Muxer::create(dst, c, &specs, chapters).unwrap();
    for (st, pkt) in input.packets() {
        mux.write(st.index(), pkt, tb(st.time_base())).unwrap();
    }
    mux.finish().unwrap();
}

#[test]
fn default_and_forced_dispositions_survive_remux() {
    let Some(bin) = tool(Some("libx264")) else {
        return;
    };
    ff::init().unwrap();
    let dir = TempDir::new().unwrap();
    let srt = dir.path().join("s.srt");
    std::fs::write(&srt, "1\n00:00:00,500 --> 00:00:01,500\nhello\n\n").unwrap();
    let src = dir.path().join("in.mkv");
    run(
        &bin,
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x90:rate=25:duration=2",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=220:duration=2",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=880:duration=2",
            "-i",
            s(&srt),
            "-i",
            s(&srt),
            "-map",
            "0",
            "-map",
            "1",
            "-map",
            "2",
            "-map",
            "3",
            "-map",
            "4",
            "-c:v",
            "libx264",
            "-c:a",
            "aac",
            "-c:s",
            "srt",
            "-disposition:a:0",
            "0",
            "-disposition:a:1",
            "default",
            "-disposition:s:0",
            "0",
            "-disposition:s:1",
            "default+forced",
            "-default_mode",
            "passthrough",
            s(&src),
        ],
    );
    let want = dispositions(&src);
    assert_eq!(
        &want[1..],
        &[(false, false), (true, false), (false, false), (true, true)]
    );
    let dst = dir.path().join("out.mkv");
    copy_all(&src, &dst, Container::Mkv, &[]);
    assert_eq!(dispositions(&dst), want);
}

#[test]
fn chapter_title_with_nul_does_not_panic() {
    let Some(bin) = tool(Some("libx264")) else {
        return;
    };
    ff::init().unwrap();
    let dir = TempDir::new().unwrap();
    let src = avsrc(&bin, dir.path(), "in.mp4", &[]);
    let t = |ms| Timestamp::new(ms, Rational::new(1, 1000));
    let chapter = Chapter {
        start: t(0),
        end: t(1000),
        title: "a\0b".into(),
    };
    let dst = dir.path().join("o.mkv");
    copy_all(&src, &dst, Container::Mkv, &[chapter]);
    assert_eq!(chapters_of(&dst), vec![(0, "ab".to_string())]);
}

#[test]
fn empty_packet_is_skipped() {
    let Some(bin) = tool(Some("libx264")) else {
        return;
    };
    ff::init().unwrap();
    let dir = TempDir::new().unwrap();
    let src = avsrc(&bin, dir.path(), "in.mp4", &[]);
    let input = ff::format::input(&src).unwrap();
    let specs: Vec<_> = input.streams().map(|st| spec_of(&st)).collect();
    let dst = dir.path().join("o.mkv");
    let mut mux = Muxer::create(&dst, Container::Mkv, &specs, &[]).unwrap();
    let r = mux.write(0, ff::Packet::empty(), Rational::new(1, 1000));
    assert_eq!(r, Ok(()));
}

#[test]
fn mpegts_keeps_klv_data() {
    ff::init().unwrap();
    let mut p = ff::codec::Parameters::new();
    p.set_medium(ff::media::Type::Data);
    p.set_id(ff::codec::Id::SMPTE_KLV);
    assert_eq!(
        check_stream(Container::MpegTs, StreamType::Data, &p),
        Compat::Ok
    );
    let dir = TempDir::new().unwrap();
    let dst = dir.path().join("k.ts");
    let spec = OutputStreamSpec {
        source_index: 0,
        kind: StreamType::Data,
        params: p,
        src_tb: Rational::new(1, 90000),
        metadata: vec![],
        attached_pic: None,
        disposition: 0,
    };
    let mut mux = Muxer::create(&dst, Container::MpegTs, &[spec], &[]).unwrap();
    for i in 0..5 {
        let mut pkt = ff::Packet::copy(&[0x06, 0x0E, 0x2B, 0x34, 1, 2, 3, 4]);
        pkt.set_pts(Some(i * 9000));
        pkt.set_dts(Some(i * 9000));
        mux.write(0, pkt, Rational::new(1, 90000)).unwrap();
    }
    mux.finish().unwrap();
    assert_eq!(
        stream_summary(&dst),
        vec![(StreamType::Data, "klv".to_string())]
    );
}
