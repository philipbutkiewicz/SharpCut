mod support;

use sharpcut_media::{
    Rational, Timestamp, VideoFrame, decode_frame_at, decode_frame_at_diagnostic, probe,
};
use support::{Sample, generate};

const SEC: Rational = Rational::new(1, 1);
const FRAME: Rational = Rational::new(1, 25);

fn mean_luma(f: &VideoFrame) -> f64 {
    let n = f.rgba.len() / 4;
    let sum: f64 = f
        .rgba
        .chunks(4)
        .map(|p| 0.299 * p[0] as f64 + 0.587 * p[1] as f64 + 0.114 * p[2] as f64)
        .sum();
    // swscale expands limited range Y to full range RGB; undo it to compare with the source luma.
    16.0 + sum / n as f64 * 219.0 / 255.0
}

fn secs(t: Timestamp) -> f64 {
    t.to_seconds()
}

fn assert_luma(f: &VideoFrame, n: i64) {
    // Y outside 16..=235 clips in the RGB conversion.
    let want = ((5 * n % 256) as f64).clamp(16.0, 235.0);
    let got = mean_luma(f);
    assert!(
        (got - want).abs() <= 4.0,
        "frame {n}: luma {got}, want {want}"
    );
}

#[test]
fn frame_at_exact_pts() {
    let s = generate(Sample::LumaCounter);
    let f = decode_frame_at(&s.path, Timestamp::new(37, FRAME)).unwrap();
    assert_eq!(f.pts, Timestamp::new(37, FRAME));
    assert!((secs(f.pts) - 1.48).abs() < 1e-9);
    assert_eq!((f.width, f.height), (64, 64));
    assert_eq!(f.rgba.len(), 64 * 64 * 4);
    assert_luma(&f, 37);
}

#[test]
fn target_between_frames_returns_next() {
    let s = generate(Sample::LumaCounter);
    let f = decode_frame_at(&s.path, Timestamp::new(5, Rational::new(1, 100))).unwrap();
    assert_eq!(f.pts, Timestamp::new(2, FRAME));
    assert_luma(&f, 2);
}

#[test]
fn target_past_end_returns_last_frame() {
    let s = generate(Sample::LumaCounter);
    let f = decode_frame_at(&s.path, Timestamp::new(100, SEC)).unwrap();
    assert_eq!(f.pts, Timestamp::new(49, FRAME));
    assert_luma(&f, 49);
}

#[test]
fn frame_after_keyframe_boundary() {
    let s = generate(Sample::LumaCounter);
    let f = decode_frame_at(&s.path, Timestamp::new(25, FRAME)).unwrap();
    assert_eq!(f.pts, Timestamp::new(25, FRAME));
    assert_luma(&f, 25);
}

#[test]
fn start_offset_file_uses_container_time() {
    let s = generate(Sample::StartOffset);
    let start = probe(&s.path).unwrap().start;
    assert_eq!(start, Timestamp::new(2, SEC));
    let target = Timestamp::new(start.rescale(FRAME).pts + 25, FRAME);
    let f = decode_frame_at(&s.path, target).unwrap();
    assert_eq!(f.pts, Timestamp::new(3, SEC));
}

#[test]
fn corrupt_packets_are_skipped() {
    let clean = generate(Sample::LumaCounter);
    let damaged = generate(Sample::CorruptLuma);
    let target = Timestamp::new(20, FRAME);
    let good = decode_frame_at(&clean.path, target).unwrap();
    assert_eq!(good.pts, target);

    let path = damaged.path.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(decode_frame_at(&path, target));
    });
    let f = rx
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("decode hung on a corrupt file")
        .unwrap();
    // Which frame survives depends on the encoder's bytes.
    assert!(f.pts > target && f.pts < Timestamp::new(50, FRAME));
    assert_ne!(f.rgba, good.rgba);
}

#[test]
fn seek_landing_past_target_retries_further_back() {
    let s = generate(Sample::MpegTs);
    let target = Timestamp::new(138, FRAME);
    let (f, seeks) = decode_frame_at_diagnostic(&s.path, target).unwrap();
    assert_eq!(f.pts, target);
    assert!(seeks >= 2, "seeks {seeks}");
}

#[test]
fn target_before_stream_start_does_not_retry() {
    let s = generate(Sample::MpegTs);
    let start = probe(&s.path).unwrap().start;
    assert!(start > Timestamp::new(1, SEC));
    let (f, seeks) =
        decode_frame_at_diagnostic(&s.path, Timestamp::new(1, Rational::new(1, 2))).unwrap();
    assert_eq!(seeks, 1);
    assert!(f.pts >= start);
}
