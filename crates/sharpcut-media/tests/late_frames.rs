//! What the player leaves out when it is late must not damage what it shows.

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;

use sharpcut_media::{Demuxer, HwPreference, Received, VideoDecoder, VideoPicture, Wanted};

const FRAMES: usize = 60;

fn make(out: &Path, codec_args: &[&str]) {
    let ok = Command::new(sharpcut_testmedia::ffmpeg_bin())
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg("testsrc2=size=320x240:rate=30:duration=2")
        .args(["-pix_fmt", "yuv420p"])
        .args(codec_args)
        .arg(out)
        .status()
        .unwrap()
        .success();
    assert!(ok);
}

fn bytes(picture: VideoPicture) -> Vec<u8> {
    match picture {
        VideoPicture::Rgba { data, .. } => data,
        VideoPicture::Hardware(_) => panic!("software decoding"),
    }
}

/// Pictures by time. `discard` says for each packet number whether to leave out what it can.
fn decode(path: &Path, discard: impl Fn(usize) -> bool) -> HashMap<i64, Vec<u8>> {
    let mut demux = Demuxer::open(path, None).unwrap();
    let tb = demux.info().video.as_ref().unwrap().time_base;
    let mut d = VideoDecoder::new(demux.video_parameters(), tb, HwPreference::Off).unwrap();
    let mut out = HashMap::new();
    let mut number = 0;
    let mut take = |d: &mut VideoDecoder| {
        while let Some(f) = d.receive().unwrap() {
            out.insert(f.pts.pts, bytes(f.picture));
        }
    };
    while let Some(p) = demux.read().unwrap() {
        if p.kind != sharpcut_media::StreamKind::Video {
            continue;
        }
        d.set_discard(discard(number));
        number += 1;
        d.send(p).unwrap();
        take(&mut d);
    }
    d.drain();
    take(&mut d);
    out
}

/// How many frames were left out; the others are as a full decode makes them.
fn left_out(codec_args: &[&str], name: &str, discard: impl Fn(usize) -> bool) -> usize {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    make(&path, codec_args);
    let all = decode(&path, |_| false);
    assert_eq!(all.len(), FRAMES);
    let some = decode(&path, discard);
    for (pts, picture) in &some {
        assert!(all[pts] == *picture, "damaged picture at {pts}");
    }
    FRAMES - some.len()
}

const H264: [&str; 4] = ["-c:v", "libx264", "-bf", "3"];
const HEVC: [&str; 6] = [
    "-c:v",
    "libx265",
    "-x265-params",
    "bframes=3:log-level=error",
    "-tag:v",
    "hvc1",
];

#[test]
fn discarding_leaves_the_other_pictures_whole() {
    for (args, name) in [
        (&H264[..], "a.mp4"),
        (&HEVC[..], "b.mp4"),
        (&H264[..], "c.ts"),
        (&HEVC[..], "d.ts"),
    ] {
        let n = left_out(args, name, |_| true);
        assert!(n > FRAMES / 5, "{name}: {n}");
        // On and off again in the middle of the groups.
        let some = left_out(args, name, |i| i / 7 % 2 == 0);
        assert!(some > 0 && some < n, "{name}: {some}");
    }
}

#[test]
fn nothing_is_discarded_from_temporal_layers_or_interlaced_video() {
    let layers = [
        "-c:v",
        "libx265",
        "-x265-params",
        "temporal-layers=3:bframes=3:log-level=error",
        "-tag:v",
        "hvc1",
    ];
    // Its first packet is of the base layer, so a few may go before the layers show.
    assert!(left_out(&layers, "a.mp4", |i| i > 8) == 0);
    let fields = [
        "-vf",
        "setfield=tff",
        "-c:v",
        "libx264",
        "-flags",
        "+ildct+ilme",
        "-bf",
        "3",
    ];
    assert_eq!(left_out(&fields, "b.mp4", |_| true), 0);
}

#[test]
fn a_passed_frame_is_not_converted_and_the_last_one_still_comes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.mp4");
    make(&path, &H264);
    let mut demux = Demuxer::open(&path, None).unwrap();
    let tb = demux.info().video.as_ref().unwrap().time_base;
    let mut d = VideoDecoder::new(demux.video_parameters(), tb, HwPreference::Off).unwrap();
    let (mut passed, mut pictures) = (Vec::new(), Vec::new());
    let mut take = |d: &mut VideoDecoder| {
        while let Some(r) = d.receive_if(|_| Wanted::No).unwrap() {
            match r {
                Received::Passed(t) => passed.push(t),
                Received::Picture(f) => pictures.push(f.pts),
            }
        }
    };
    while let Some(p) = demux.read().unwrap() {
        d.send(p).unwrap();
        take(&mut d);
    }
    d.drain();
    take(&mut d);
    assert_eq!(passed.len(), FRAMES);
    assert_eq!(pictures, passed[FRAMES - 1..]);
}

#[test]
fn a_passed_frame_can_still_be_had_before_the_next() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.mp4");
    make(&path, &H264);
    let whole = decode(&path, |_| false);
    let mut demux = Demuxer::open(&path, None).unwrap();
    let tb = demux.info().video.as_ref().unwrap().time_base;
    let mut d = VideoDecoder::new(demux.video_parameters(), tb, HwPreference::Off).unwrap();
    // Passes every other frame and takes it back when the next one comes.
    let (mut held, mut got) = (false, Vec::new());
    let mut take = |d: &mut VideoDecoder| loop {
        let want = if held { Wanted::Before } else { Wanted::No };
        match d.receive_if(|_| want).unwrap() {
            Some(Received::Passed(_)) => held = true,
            Some(Received::Picture(f)) => {
                held = false;
                got.push((f.pts.pts, bytes(f.picture)));
                let next = d.receive_if(|_| Wanted::Yes).unwrap();
                if let Some(Received::Picture(f)) = next {
                    got.push((f.pts.pts, bytes(f.picture)));
                }
            }
            None => break,
        }
    };
    while let Some(p) = demux.read().unwrap() {
        d.send(p).unwrap();
        take(&mut d);
    }
    d.drain();
    take(&mut d);
    assert_eq!(got.len(), FRAMES);
    assert!(got.windows(2).all(|w| w[0].0 < w[1].0));
    assert!(got.iter().all(|(pts, picture)| whole[pts] == *picture));
}
