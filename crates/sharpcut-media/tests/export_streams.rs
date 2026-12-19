use sharpcut_media::export::StreamType;
use sharpcut_media::export::index::scan_packets;
use sharpcut_media::export::streams::probe_streams;
use sharpcut_testmedia::{Cont, Kind, generate, x264_or_skip};

fn non_idr_keys(kind: Kind, cont: Cont) -> (usize, usize) {
    let f = generate(kind, cont);
    let index = scan_packets(&f.path, &|| false).unwrap();
    let keys: Vec<_> = index.streams[0].packets.iter().filter(|p| p.key).collect();
    (keys.iter().filter(|p| p.non_idr).count(), keys.len())
}

#[test]
fn open_gop_keyframes_are_marked_non_idr() {
    if !x264_or_skip() {
        return;
    }
    for cont in [Cont::Mp4, Cont::Ts] {
        let (non_idr, keys) = non_idr_keys(Kind::OpenGopH264, cont);
        assert!(keys > 2 && non_idr == keys - 1, "{non_idr} of {keys}");
        assert_eq!(non_idr_keys(Kind::ClosedGop, cont).0, 0);
    }
}

#[test]
fn every_stream_is_listed_with_its_parameters() {
    if !x264_or_skip() {
        return;
    }
    let f = generate(Kind::SubtitleTrack, Cont::Mkv);
    let s = probe_streams(&f.path).unwrap();
    let kinds: Vec<StreamType> = s.iter().map(|s| s.kind).collect();
    assert_eq!(
        kinds,
        [StreamType::Video, StreamType::Audio, StreamType::Subtitle]
    );
    assert_eq!((s[0].width, s[0].height), (320, 180));
    assert_eq!(s[0].pix_fmt, "yuv420p");
    assert_eq!(s[0].frame_rate.num / s[0].frame_rate.den, 30);
    assert!(!s[0].extradata.is_empty() && !s[0].hdr);
    assert_eq!((s[1].sample_rate, s[1].channels), (48_000, 1));
}

fn remux(args: &[&str], name: &str, dir: &std::path::Path) -> std::path::PathBuf {
    let f = generate(Kind::ClosedGop, Cont::Mp4);
    let out = dir.join(name);
    let split = args.iter().position(|a| *a == "--").unwrap();
    let ok = std::process::Command::new(sharpcut_testmedia::ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "error"])
        .args(&args[..split])
        .arg("-i")
        .arg(&f.path)
        .args(&args[split + 1..])
        .args(["-c", "copy"])
        .arg(&out)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    out
}

#[test]
fn display_metadata_is_probed_from_the_container() {
    if !x264_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let display = |args: &[&str], name: &str| {
        let path = remux(args, name, dir.path());
        probe_streams(&path).unwrap()[0].display.clone()
    };
    let plain = display(&["--"], "plain.mp4");
    let turned = display(&["-display_rotation", "90", "--"], "turned.mp4");
    let wide = display(&["--", "-aspect", "4:3"], "wide.mp4");
    assert_ne!(plain.rotation, turned.rotation);
    assert_eq!(plain.sar, (1, 1));
    assert_eq!(wide.sar, (3, 4));
}
