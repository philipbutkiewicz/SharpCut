mod support;

use sharpcut_media::{
    IncompleteSignal, MediaError, Rational, Timestamp, probe, scan_keyframes,
    scan_keyframes_diagnostic,
};
use support::{Sample, generate};

const SEC: Rational = Rational::new(1, 1);

fn secs(t: Timestamp) -> f64 {
    t.to_seconds()
}

#[test]
fn probe_reports_video_info() {
    let s = generate(Sample::H264Gop25);
    let info = probe(&s.path).unwrap();
    let v = info.video.expect("video stream");
    assert_eq!((v.width, v.height), (320, 240));
    assert_eq!(v.codec, "h264");
    assert_eq!(v.pix_fmt, "yuv420p");
    let d = secs(info.duration.expect("duration"));
    assert!((d - 10.0).abs() <= 0.04, "duration {d}");
}

#[test]
fn keyframes_at_whole_seconds() {
    let s = generate(Sample::H264Gop25);
    let idx = scan_keyframes(&s.path).unwrap();
    assert!(idx.complete);
    assert_eq!(idx.keyframes.len(), 10);
    for (i, k) in idx.keyframes.iter().enumerate() {
        assert_eq!(*k, Timestamp::new(i as i64, SEC));
    }
}

#[test]
fn at_or_before_snaps_back() {
    let s = generate(Sample::H264Gop25);
    let idx = scan_keyframes(&s.path).unwrap();
    let t = Timestamp::new(34, Rational::new(1, 10));
    assert_eq!(idx.at_or_before(t), Some(Timestamp::new(3, SEC)));
    assert_eq!(idx.next_after(t), Some(Timestamp::new(4, SEC)));
    assert_eq!(
        idx.next_after(Timestamp::new(3, SEC)),
        Some(Timestamp::new(4, SEC))
    );
    assert_eq!(idx.at_or_before(Timestamp::new(-1, SEC)), None);
    assert_eq!(idx.next_after(Timestamp::new(9, SEC)), None);
}

#[test]
fn audio_only_has_no_video() {
    let s = generate(Sample::AudioOnly);
    let info = probe(&s.path).unwrap();
    assert!(info.video.is_none());
    assert_eq!(info.audio_streams, 1);
    assert!(scan_keyframes(&s.path).is_err());
}

#[test]
fn start_offset_is_reported() {
    let s = generate(Sample::StartOffset);
    let info = probe(&s.path).unwrap();
    assert_eq!(info.start, Timestamp::new(2, SEC));
    let idx = scan_keyframes(&s.path).unwrap();
    assert_eq!(idx.keyframes[0], Timestamp::new(2, SEC));
    // MKV has no stream duration, so the tail check is skipped.
    assert!(idx.complete);
}

#[test]
fn vfr_keyframes_still_found() {
    let s = generate(Sample::Vfr);
    let idx = scan_keyframes(&s.path).unwrap();
    assert!(idx.complete);
    assert!(idx.keyframes.len() >= 5, "found {}", idx.keyframes.len());
}

#[test]
fn truncated_file_gives_partial_index() {
    let s = generate(Sample::Truncated);
    // The MP4 demuxer ends cleanly here, so the tail check fires.
    let (idx, signal) = scan_keyframes_diagnostic(&s.path).unwrap();
    assert!(!idx.complete);
    assert!(!idx.keyframes.is_empty());
    assert_eq!(signal, Some(IncompleteSignal::ShortTail));
}

#[test]
fn short_cut_behaviour_is_documented() {
    // Within the 2 s slack, so undetected; see KeyframeIndex::complete.
    let s = generate(Sample::ShortCut);
    let (idx, signal) = scan_keyframes_diagnostic(&s.path).unwrap();
    eprintln!("short cut: complete={} signal={signal:?}", idx.complete);
    assert_eq!(idx.complete, signal.is_none());
    assert!(!idx.keyframes.is_empty());
}

#[test]
fn corrupt_middle_terminates() {
    let s = generate(Sample::Corrupt);
    let path = s.path.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(scan_keyframes_diagnostic(&path));
    });
    let r = rx
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("scan hung on a corrupt file");
    if let Ok((idx, signal)) = r
        && !idx.complete
    {
        assert_eq!(signal, Some(IncompleteSignal::DemuxerError));
    }
}

#[test]
fn japanese_path_with_space_works() {
    let s = generate(Sample::JapanesePath);
    assert!(probe(&s.path).unwrap().video.is_some());
    assert_eq!(scan_keyframes(&s.path).unwrap().keyframes.len(), 10);
}

#[test]
fn a_missing_file_is_told_apart() {
    let r = probe(std::path::Path::new("/nonexistent/x.mp4"));
    assert_eq!(r.err(), Some(MediaError::NotFound));
}

#[test]
fn a_file_that_is_not_media_is_told_apart() {
    let dir = tempfile::tempdir().unwrap();
    for (name, bytes) in [("text.mp4", &b"not a video"[..]), ("empty.mp4", &b""[..])] {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(probe(&path).err(), Some(MediaError::Unrecognized), "{name}");
    }
}

#[cfg(unix)]
#[test]
fn an_unreadable_file_is_told_apart() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("locked.mp4");
    std::fs::write(&path, b"x").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o0)).unwrap();
    // Root reads it anyway.
    if std::fs::File::open(&path).is_ok() {
        return;
    }
    assert_eq!(probe(&path).err(), Some(MediaError::Denied));
}
