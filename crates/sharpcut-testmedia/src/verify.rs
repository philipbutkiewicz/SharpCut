use ff::ffi;
use ffmpeg_next as ff;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamKind {
    Video,
    Audio,
    Subtitle,
    Data,
    AttachedPic,
    Attachment,
}

#[derive(Clone, Debug)]
pub struct StreamFacts {
    pub index: usize,
    pub kind: StreamKind,
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub time_base: (i32, i32),
    pub avg_frame_rate: (i32, i32),
    pub sample_rate: u32,
    pub channels: u32,
    pub packets: usize,
    /// "progressive", "tt", "bb", "tb", "bt" or "unknown"
    pub field_order: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HdrFacts {
    pub mastering_display: bool,
    /// (max_cll, max_fall)
    pub content_light: Option<(u32, u32)>,
    pub color_primaries: String,
    pub color_transfer: String,
}

#[derive(Clone, Debug)]
pub struct Facts {
    pub streams: Vec<StreamFacts>,
    pub duration_us: i64,
    /// (start_us, end_us, title)
    pub chapters: Vec<(i64, i64, String)>,
    pub first_video_pts_us: Option<i64>,
    pub first_audio_pts_us: Option<i64>,
    /// Per decoded frame of the main video stream, in display order; None = unreadable (black, green, garbage).
    pub frame_counters: Vec<Option<u32>>,
    pub decode_errors: usize,
    /// Decoded pts of the main video stream.
    pub video_pts_us: Vec<i64>,
    /// End of the last decoded frame.
    pub video_end_us: Option<i64>,
    pub audio_samples: u64,
    pub audio_end_us: Option<i64>,
    /// Packets whose dts goes back within their stream (equal is fine: mkv dts are guessed).
    pub dts_errors: usize,
    pub truncated: bool,
    audio_rate: u32,
    audio_start_us: Option<i64>,
    pub hdr: Option<HdrFacts>,
    frame_hdr: (bool, Option<(u32, u32)>),
}

/// Reads the counter from an 8-bit luma plane; None when the markers or any bit level is off.
pub fn read_counter_luma8(luma: &[u8], stride: usize, w: usize, h: usize) -> Option<u32> {
    read_counter(|x, y| luma[y * stride + x] as u32, 255, w, h)
}

fn read_counter(px: impl Fn(usize, usize) -> u32, max: u32, w: usize, h: usize) -> Option<u32> {
    let bw = (w / 18).max(1);
    let sh = (h / 4).max(2);
    let scale = |v: u32| v * 255 / max;
    let mut bits = [0u32; 18];
    for (b, bit) in bits.iter_mut().enumerate() {
        let (x0, x1) = (b * bw + bw / 4, b * bw + bw - bw / 4);
        let (y0, y1) = (sh / 4, sh - sh / 4);
        let mut sum = 0u64;
        let mut n = 0u64;
        for y in y0..y1.max(y0 + 1) {
            for x in x0..x1.max(x0 + 1) {
                sum += px(x, y) as u64;
                n += 1;
            }
        }
        let mean = scale((sum / n) as u32);
        *bit = if mean >= 176 {
            1
        } else if mean <= 80 {
            0
        } else {
            return None;
        };
    }
    if bits[0] != 1 || bits[1] != 0 {
        return None;
    }
    // Everything outside the strip is flat grey; rows next to it ring, so start on the next macroblock.
    let below = sh.next_multiple_of(16).min(h);
    let grey = flat_grey(&px, max, (0, w), (below, h))
        && flat_grey(&px, max, (18 * bw + 8, w), (0, sh.saturating_sub(8)));
    grey.then(|| bits[2..].iter().fold(0, |acc, b| (acc << 1) | b))
}

/// Every 8x8 block of the area averages mid grey (or neutral chroma).
fn flat_grey(
    px: &impl Fn(usize, usize) -> u32,
    max: u32,
    xs: (usize, usize),
    ys: (usize, usize),
) -> bool {
    (ys.0..ys.1).step_by(8).all(|by| {
        (xs.0..xs.1).step_by(8).all(|bx| {
            let (mut sum, mut n) = (0u64, 0u64);
            for y in (by..ys.1.min(by + 8)).step_by(2) {
                for x in (bx..xs.1.min(bx + 8)).step_by(2) {
                    sum += px(x, y) as u64;
                    n += 1;
                }
            }
            (sum * 255 / n / max as u64).abs_diff(128) <= 10
        })
    })
}

fn rat(r: ff::Rational) -> (i32, i32) {
    (r.numerator(), r.denominator())
}

fn to_us(ts: i64, tb: ff::Rational) -> i64 {
    ts.saturating_mul(tb.numerator() as i64 * 1_000_000) / tb.denominator().max(1) as i64
}

fn kind_of(s: &ff::format::stream::Stream) -> StreamKind {
    use ff::media::Type::*;
    match s.parameters().medium() {
        Video => {
            if s.disposition()
                .contains(ff::format::stream::Disposition::ATTACHED_PIC)
            {
                StreamKind::AttachedPic
            } else {
                StreamKind::Video
            }
        }
        Audio => StreamKind::Audio,
        Subtitle => StreamKind::Subtitle,
        Attachment => StreamKind::Attachment,
        _ => StreamKind::Data,
    }
}

#[repr(C)]
struct ContentLight {
    max_cll: u32,
    max_fall: u32,
}

enum Dec {
    Video(ff::decoder::Video),
    Audio(ff::decoder::Audio),
}

/// Full decode: every video frame, audio to EOF.
pub fn inspect(path: &Path) -> Facts {
    ff::init().expect("ffmpeg init");
    let mut ictx = ff::format::input(path).expect("open fixture");
    let truncated = ictx.format().name() == "mpegts"
        && !std::fs::metadata(path)
            .expect("stat")
            .len()
            .is_multiple_of(188);
    let mut streams = Vec::new();
    let mut decs: Vec<Option<Dec>> = Vec::new();
    let mut main_video = None;
    let mut hdr = None;
    for s in ictx.streams() {
        let kind = kind_of(&s);
        let p = s.parameters();
        let raw = unsafe { &*p.as_ptr() };
        let name = unsafe {
            let c = ffi::avcodec_get_name(raw.codec_id);
            std::ffi::CStr::from_ptr(c).to_string_lossy().into_owned()
        };
        let field_order = match raw.field_order {
            ffi::AVFieldOrder::AV_FIELD_PROGRESSIVE => "progressive",
            ffi::AVFieldOrder::AV_FIELD_TT => "tt",
            ffi::AVFieldOrder::AV_FIELD_BB => "bb",
            ffi::AVFieldOrder::AV_FIELD_TB => "tb",
            ffi::AVFieldOrder::AV_FIELD_BT => "bt",
            _ => "unknown",
        };
        streams.push(StreamFacts {
            index: s.index(),
            kind,
            codec: name,
            width: raw.width.max(0) as u32,
            height: raw.height.max(0) as u32,
            time_base: rat(s.time_base()),
            avg_frame_rate: rat(s.avg_frame_rate()),
            sample_rate: raw.sample_rate.max(0) as u32,
            channels: raw.ch_layout.nb_channels.max(0) as u32,
            packets: 0,
            field_order: field_order.into(),
        });
        let ctx = ff::codec::context::Context::from_parameters(p).ok();
        let dec = match (kind, ctx) {
            (StreamKind::Video, Some(c)) if main_video.is_none() => {
                main_video = Some(s.index());
                let (mut mastering, mut cll) = (false, None);
                for i in 0..raw.nb_coded_side_data.max(0) as usize {
                    let sd = unsafe { &*raw.coded_side_data.add(i) };
                    match sd.type_ {
                        ffi::AVPacketSideDataType::AV_PKT_DATA_MASTERING_DISPLAY_METADATA => {
                            mastering = true
                        }
                        ffi::AVPacketSideDataType::AV_PKT_DATA_CONTENT_LIGHT_LEVEL => {
                            let l = unsafe { &*(sd.data as *const ContentLight) };
                            cll = Some((l.max_cll, l.max_fall));
                        }
                        _ => {}
                    }
                }
                hdr = Some(HdrFacts {
                    mastering_display: mastering,
                    content_light: cll,
                    color_primaries: format!("{:?}", raw.color_primaries),
                    color_transfer: format!("{:?}", raw.color_trc),
                });
                c.decoder().video().ok().map(Dec::Video)
            }
            (StreamKind::Audio, Some(c)) => c.decoder().audio().ok().map(Dec::Audio),
            _ => None,
        };
        decs.push(dec);
    }
    let duration_us = ictx.duration().max(0);
    let chapters = ictx
        .chapters()
        .map(|c| {
            (
                to_us(c.start(), c.time_base()),
                to_us(c.end(), c.time_base()),
                c.metadata().get("title").unwrap_or("").to_string(),
            )
        })
        .collect();

    let mut f = Facts {
        streams: Vec::new(),
        duration_us,
        chapters,
        first_video_pts_us: None,
        first_audio_pts_us: None,
        frame_counters: Vec::new(),
        decode_errors: 0,
        video_pts_us: Vec::new(),
        video_end_us: None,
        audio_samples: 0,
        audio_end_us: None,
        dts_errors: 0,
        truncated,
        audio_rate: 0,
        audio_start_us: None,
        hdr: None,
        frame_hdr: (false, None),
    };
    let first_audio = streams
        .iter()
        .find(|s| s.kind == StreamKind::Audio)
        .map(|s| s.index);
    let min = |slot: &mut Option<i64>, v: i64| *slot = Some(slot.map_or(v, |o| o.min(v)));

    let tbs: Vec<ff::Rational> = ictx.streams().map(|s| s.time_base()).collect();
    let drain = |dec: &mut Dec, tb: ff::Rational, main_audio: bool, f: &mut Facts| match dec {
        Dec::Video(d) => {
            let mut fr = ff::frame::Video::empty();
            loop {
                match d.receive_frame(&mut fr) {
                    Ok(()) => {
                        if fr.flags().contains(ff::frame::Flags::CORRUPT)
                            || unsafe { (*fr.as_ptr()).decode_error_flags } != 0
                        {
                            f.decode_errors += 1;
                        }
                        f.frame_counters.push(frame_counter(&fr));
                        if let Some(ts) = fr.timestamp() {
                            f.video_pts_us.push(to_us(ts, tb));
                        }
                        frame_hdr(&fr, &mut f.frame_hdr);
                    }
                    Err(ff::Error::Eof) => break,
                    Err(ff::Error::Other { errno }) if errno == ffi::EAGAIN => break,
                    Err(_) => {
                        f.decode_errors += 1;
                        break;
                    }
                }
            }
        }
        Dec::Audio(d) => {
            let mut fr = ff::frame::Audio::empty();
            loop {
                match d.receive_frame(&mut fr) {
                    Ok(()) => {
                        if main_audio {
                            f.audio_samples += fr.samples() as u64;
                            f.audio_rate = fr.rate();
                            if let Some(ts) = fr.timestamp() {
                                let at = to_us(ts, tb);
                                let len = fr.samples() as i64 * 1_000_000 / fr.rate().max(1) as i64;
                                f.audio_start_us.get_or_insert(at);
                                f.audio_end_us = f.audio_end_us.max(Some(at + len));
                            }
                        }
                    }
                    Err(ff::Error::Eof) => break,
                    Err(ff::Error::Other { errno }) if errno == ffi::EAGAIN => break,
                    Err(_) => {
                        f.decode_errors += 1;
                        break;
                    }
                }
            }
        }
    };

    let mut counts = vec![0usize; streams.len()];
    let mut last_dts: Vec<Option<i64>> = vec![None; streams.len()];
    let mut packet = ff::Packet::empty();
    let mut read_errors = 0;
    // Not `packets()`: it hides read errors and stops at the first one.
    while read_errors < 100 {
        match packet.read(&mut ictx) {
            Ok(()) => {}
            Err(ff::Error::Eof) => break,
            Err(_) => {
                read_errors += 1;
                continue;
            }
        }
        let i = packet.stream();
        if i >= streams.len() {
            continue;
        }
        counts[i] += 1;
        if packet.is_corrupt() {
            f.decode_errors += 1;
        }
        if let Some(dts) = packet.dts() {
            if last_dts[i].is_some_and(|last| dts < last) {
                f.dts_errors += 1;
            }
            last_dts[i] = Some(dts);
        }
        if let Some(pts) = packet.pts().or(packet.dts()) {
            let us = to_us(pts, tbs[i]);
            if Some(i) == main_video {
                min(&mut f.first_video_pts_us, us);
            } else if Some(i) == first_audio {
                min(&mut f.first_audio_pts_us, us);
            }
        }
        if let Some(Some(dec)) = decs.get_mut(i) {
            let sent = match dec {
                Dec::Video(d) => d.send_packet(&packet),
                Dec::Audio(d) => d.send_packet(&packet),
            };
            if sent.is_err() {
                f.decode_errors += 1;
            }
            drain(dec, tbs[i], Some(i) == first_audio, &mut f);
        }
    }
    f.decode_errors += read_errors;
    for (i, dec) in decs.iter_mut().enumerate() {
        let Some(dec) = dec else { continue };
        let _ = match dec {
            Dec::Video(d) => d.send_eof(),
            Dec::Audio(d) => d.send_eof(),
        };
        drain(dec, tbs[i], Some(i) == first_audio, &mut f);
    }
    f.video_end_us = f.video_pts_us.last().map(|last| last + frame_gap(&f));
    for (s, n) in streams.iter_mut().zip(counts) {
        s.packets = n;
    }
    f.streams = streams;
    if let Some(h) = hdr.as_mut() {
        h.mastering_display |= f.frame_hdr.0;
        h.content_light = h.content_light.or(f.frame_hdr.1);
    }
    f.hdr = hdr.filter(|h| h.mastering_display || h.content_light.is_some());
    f
}

fn frame_hdr(fr: &ff::frame::Video, out: &mut (bool, Option<(u32, u32)>)) {
    let raw = unsafe { &*fr.as_ptr() };
    for i in 0..raw.nb_side_data.max(0) as usize {
        let sd = unsafe { &**raw.side_data.add(i) };
        match sd.type_ {
            ffi::AVFrameSideDataType::AV_FRAME_DATA_MASTERING_DISPLAY_METADATA => out.0 = true,
            ffi::AVFrameSideDataType::AV_FRAME_DATA_CONTENT_LIGHT_LEVEL => {
                let l = unsafe { &*(sd.data as *const ContentLight) };
                out.1 = Some((l.max_cll, l.max_fall));
            }
            _ => {}
        }
    }
}

fn frame_counter(fr: &ff::frame::Video) -> Option<u32> {
    let (w, h) = (fr.width() as usize, fr.height() as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let stride = fr.stride(0);
    let data = fr.data(0);
    use ff::format::Pixel::{YUV420P, YUV420P10BE, YUV420P10LE, YUVJ420P};
    let (max, be) = match fr.format() {
        YUV420P | YUVJ420P => (255, false),
        YUV420P10LE => (1023, false),
        YUV420P10BE => (1023, true),
        _ => return None,
    };
    let sample = |data: &[u8], stride: usize, x: usize, y: usize| -> u32 {
        if max == 255 {
            return data[y * stride + x] as u32;
        }
        let o = y * stride + x * 2;
        let v = [data[o], data[o + 1]];
        u32::from(if be {
            u16::from_be_bytes(v)
        } else {
            u16::from_le_bytes(v)
        })
    };
    let neutral = [1, 2].into_iter().all(|p| {
        let (d, s) = (fr.data(p), fr.stride(p));
        flat_grey(&|x, y| sample(d, s, x, y), max, (0, cw), (0, ch))
    });
    let luma = read_counter(|x, y| sample(data, stride, x, y), max, w, h);
    luma.filter(|_| neutral)
}

/// Median distance between decoded video frames.
fn frame_gap(f: &Facts) -> i64 {
    let mut gaps: Vec<i64> = f.video_pts_us.windows(2).map(|w| w[1] - w[0]).collect();
    gaps.sort_unstable();
    gaps.get(gaps.len() / 2).copied().unwrap_or(0)
}

pub fn assert_clean(f: &Facts) {
    assert!(
        f.streams.iter().any(|s| s.kind == StreamKind::Video) && !f.frame_counters.is_empty(),
        "no video frames"
    );
    assert!(!f.truncated, "file ends inside a packet");
    assert_eq!(f.decode_errors, 0, "decode errors");
    assert_eq!(f.dts_errors, 0, "dts not monotonic");
    let bad: Vec<usize> = f
        .frame_counters
        .iter()
        .enumerate()
        .filter(|(_, c)| c.is_none())
        .map(|(i, _)| i)
        .collect();
    assert!(
        bad.is_empty(),
        "unreadable frames (black/green/garbage) at {bad:?}"
    );
    let gap = frame_gap(f);
    let holes: Vec<i64> = f
        .video_pts_us
        .windows(2)
        .filter(|w| w[1] <= w[0] || (w[1] - w[0]) * 4 > gap * 7)
        .map(|w| w[0])
        .collect();
    assert!(
        holes.is_empty(),
        "missing or repeated frames after {holes:?} us"
    );
    if let (Some(start), Some(end)) = (f.audio_start_us, f.audio_end_us) {
        let decoded = f.audio_samples as i64 * 1_000_000 / f.audio_rate.max(1) as i64;
        assert!(
            (end - start - decoded).abs() < 100_000,
            "audio has holes: {decoded} us decoded over {} us",
            end - start
        );
    }
    let start = [f.first_video_pts_us, f.audio_start_us]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(0);
    let end = f.video_end_us.max(f.audio_end_us).unwrap_or(0);
    assert!(
        f.duration_us - (end - start) < 250_000,
        "truncated: header says {} us, decoded {} us",
        f.duration_us,
        end - start
    );
}

pub fn assert_frames(f: &Facts, expect: std::ops::Range<u32>) {
    let got: Vec<u32> = f
        .frame_counters
        .iter()
        .map(|c| c.unwrap_or(u32::MAX))
        .collect();
    let want: Vec<u32> = expect.collect();
    assert_eq!(got.len(), want.len(), "frame count");
    assert_eq!(got, want, "frame counters not contiguous");
}

/// Video lasts `expected_us`: checks the decoded frame count and the end of the last frame.
pub fn assert_duration(f: &Facts, expected_us: i64) {
    let gap = frame_gap(f);
    assert!(gap > 0, "not enough video frames");
    let first = f.video_pts_us[0];
    let got = f.video_end_us.unwrap_or(first) - first;
    assert!(
        (got - expected_us).abs() <= gap * 3 / 2,
        "video lasts {got} us, expected {expected_us} us"
    );
    let want = (expected_us + gap / 2) / gap;
    assert!(
        (f.frame_counters.len() as i64 - want).abs() <= 2,
        "{} frames, expected about {want}",
        f.frame_counters.len()
    );
}
