use sharpcut_previews::{PreviewError, ScPreview, choose_frames_per_minute};
use std::path::{Path, PathBuf};
use std::process::Command;

const PY_TOOL_ENV: &str = "SHARPCUT_REF_PREVIEW_PY";

fn sample() -> ScPreview {
    ScPreview {
        frames_per_minute: 12,
        frames: vec![b"AAAA".to_vec(), b"BBBBBBBB".to_vec(), b"C".to_vec()],
    }
}

fn header_bytes(magic: &str, fields: &[&str], size: usize) -> Vec<u8> {
    let mut h = Vec::new();
    h.extend_from_slice(magic.as_bytes());
    h.push(0x1E);
    for f in fields {
        h.extend_from_slice(f.as_bytes());
        h.push(0x1E);
    }
    h.resize(size, 0);
    h
}

fn part_path(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".part");
    PathBuf::from(s)
}

#[test]
fn reads_python_written_v3() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/py_v3.scpreview");
    assert_eq!(ScPreview::read(&fixture).unwrap(), sample());
}

#[test]
fn round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("a.scpreview");
    sample().write(&p).unwrap();
    assert_eq!(ScPreview::read(&p).unwrap(), sample());
}

#[test]
fn writes_64k_header_and_dense_frames() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("a.scpreview");
    sample().write(&p).unwrap();
    let bytes = std::fs::read(&p).unwrap();
    assert_eq!(bytes.len(), 65536 + 13);
    assert_eq!(&bytes[..10], b"SCPREVIEW3");
    assert_eq!(&bytes[65536..], b"AAAABBBBBBBBC");
}

#[test]
fn reads_v2_with_32k_header() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("v2.scpreview");
    let mut bytes = header_bytes("SCPREVIEW2", &["12", "4", "8", "1"], 32768);
    bytes.extend_from_slice(b"AAAABBBBBBBBC");
    std::fs::write(&p, bytes).unwrap();
    assert_eq!(ScPreview::read(&p).unwrap(), sample());
}

#[test]
fn v2_read_then_written_becomes_v3() {
    let dir = tempfile::tempdir().unwrap();
    let v2 = dir.path().join("v2.scpreview");
    let mut bytes = header_bytes("SCPREVIEW2", &["12", "4", "8", "1"], 32768);
    bytes.extend_from_slice(b"AAAABBBBBBBBC");
    std::fs::write(&v2, bytes).unwrap();
    let out = dir.path().join("v3.scpreview");
    ScPreview::read(&v2).unwrap().write(&out).unwrap();
    let written = std::fs::read(&out).unwrap();
    assert_eq!(&written[..10], b"SCPREVIEW3");
    assert_eq!(written.len(), 65536 + 13);
    assert_eq!(ScPreview::read(&out).unwrap(), sample());
}

#[test]
fn bad_magic_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("bad.scpreview");
    let mut bytes = header_bytes("SCPREVIEW9", &["12"], 65536);
    bytes.extend_from_slice(b"xx");
    std::fs::write(&p, bytes).unwrap();
    assert_eq!(ScPreview::read(&p), Err(PreviewError::BadMagic));
    std::fs::write(&p, b"short").unwrap();
    assert_eq!(ScPreview::read(&p), Err(PreviewError::BadMagic));
}

#[test]
fn non_numeric_field_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("bad.scpreview");
    std::fs::write(&p, header_bytes("SCPREVIEW3", &["12", "4x"], 65536)).unwrap();
    assert_eq!(ScPreview::read(&p), Err(PreviewError::BadHeader));
}

#[test]
fn truncated_frame_data_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("a.scpreview");
    sample().write(&p).unwrap();
    let mut bytes = std::fs::read(&p).unwrap();
    bytes.pop();
    std::fs::write(&p, bytes).unwrap();
    assert_eq!(ScPreview::read(&p), Err(PreviewError::Truncated));
}

#[test]
fn hostile_header_does_not_allocate() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("hostile.scpreview");
    let mut bytes = header_bytes("SCPREVIEW3", &["12", "4294967296"], 65536);
    bytes.extend_from_slice(b"tiny");
    std::fs::write(&p, bytes).unwrap();
    let start = std::time::Instant::now();
    assert_eq!(ScPreview::read(&p), Err(PreviewError::Truncated));
    assert!(start.elapsed().as_secs() < 2);
}

#[test]
fn header_overflow_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("big.scpreview");
    let preview = ScPreview {
        frames_per_minute: 12,
        frames: vec![vec![1u8]; 40_000],
    };
    assert_eq!(
        preview.write(&p),
        Err(PreviewError::HeaderTooLarge { frames: 40_000 })
    );
    assert!(!p.exists());
    assert!(!part_path(&p).exists());
}

#[test]
fn existing_destination_untouched_when_header_too_large() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("keep.scpreview");
    std::fs::write(&p, b"precious").unwrap();
    let preview = ScPreview {
        frames_per_minute: 12,
        frames: vec![vec![1u8]; 40_000],
    };
    assert!(preview.write(&p).is_err());
    assert_eq!(std::fs::read(&p).unwrap(), b"precious");
    assert!(!part_path(&p).exists());
}

#[test]
fn zero_frames_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("empty.scpreview");
    let preview = ScPreview {
        frames_per_minute: 6,
        frames: vec![],
    };
    preview.write(&p).unwrap();
    assert_eq!(std::fs::metadata(&p).unwrap().len(), 65536);
    assert_eq!(ScPreview::read(&p).unwrap(), preview);
}

#[test]
fn zero_frames_per_minute_rejected_on_write() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("zero.scpreview");
    let preview = ScPreview {
        frames_per_minute: 0,
        frames: vec![],
    };
    assert_eq!(preview.write(&p), Err(PreviewError::InvalidFramesPerMinute));
    assert!(!p.exists());
    assert!(!part_path(&p).exists());
}

fn preview_of(fpm: u32, frames: usize, frame_len: usize) -> ScPreview {
    ScPreview {
        frames_per_minute: fpm,
        frames: vec![vec![1u8; frame_len]; frames],
    }
}

/// Whether the real writer accepts the header, so the limit is measured, not recomputed.
fn writer_accepts(fpm: u32, frames: usize, frame_len: usize) -> bool {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("probe.scpreview");
    match preview_of(fpm, frames, frame_len).write(&p) {
        Ok(()) => true,
        Err(PreviewError::HeaderTooLarge { .. }) => false,
        Err(e) => panic!("unexpected {e:?}"),
    }
}

fn frames_at(duration_secs: f64, fpm: u32) -> usize {
    (duration_secs / 60.0 * f64::from(fpm)).round() as usize
}

#[test]
fn choose_rate_lowers_for_long_files() {
    let duration = 20.0 * 3600.0;
    let fpm = choose_frames_per_minute(24, duration, 2);
    assert!((1..24).contains(&fpm));
    assert!(writer_accepts(fpm, frames_at(duration, fpm), 10));
    assert!(!writer_accepts(fpm + 1, frames_at(duration, fpm + 1), 10));
}

#[test]
fn choose_rate_at_digit_transition_9_to_10() {
    // 21841 frames at rate 10 need a 65537 byte header, but a one digit rate field
    // would wrongly make it 65536.
    let duration = 2184.1 * 60.0;
    assert_eq!(frames_at(duration, 10), 21841);
    assert!(!writer_accepts(10, 21841, 10));
    assert!(writer_accepts(10, 21840, 10));
    assert!(writer_accepts(9, frames_at(duration, 9), 10));
    assert_eq!(choose_frames_per_minute(10, duration, 2), 9);
    assert_eq!(choose_frames_per_minute(10, 2184.0 * 60.0, 2), 10);
}

#[test]
fn choose_rate_at_digit_transition_99_to_100() {
    let duration = 19656.6;
    assert_eq!(frames_at(duration, 100), 32761);
    assert!(!writer_accepts(100, 32761, 1));
    assert!(writer_accepts(100, 32760, 1));
    assert!(writer_accepts(99, frames_at(duration, 99), 1));
    assert_eq!(choose_frames_per_minute(100, duration, 1), 99);
}

#[test]
fn choose_rate_survives_infinite_and_nan_duration() {
    assert_eq!(choose_frames_per_minute(24, f64::INFINITY, 6), 1);
    // NaN counts as zero frames, so nothing limits the rate and the request is kept.
    assert_eq!(choose_frames_per_minute(24, f64::NAN, 6), 24);
}

#[test]
fn exactly_full_header_round_trips() {
    // 11 byte magic, "12" and its separator (3), then 2 bytes per one digit length:
    // 11 + 3 + 2 * 32761 = 65536.
    let preview = preview_of(12, 32761, 1);
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("full.scpreview");
    preview.write(&p).unwrap();
    let bytes = std::fs::read(&p).unwrap();
    assert_eq!(bytes.len(), 65536 + 32761);
    assert_eq!(bytes[65535], 0x1E);
    assert_eq!(ScPreview::read(&p).unwrap(), preview);
    assert_eq!(
        preview_of(12, 32762, 1).write(&p),
        Err(PreviewError::HeaderTooLarge { frames: 32762 })
    );
}

#[test]
fn bad_rate_fields_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("bad.scpreview");
    for rate in ["0", "-1", "+12", "4294967296", "18446744073709551616"] {
        std::fs::write(&p, header_bytes("SCPREVIEW3", &[rate, "1"], 65536)).unwrap();
        assert_eq!(
            ScPreview::read(&p),
            Err(PreviewError::BadHeader),
            "rate {rate}"
        );
    }
    std::fs::write(&p, header_bytes("SCPREVIEW3", &["12", "-1"], 65536)).unwrap();
    assert_eq!(ScPreview::read(&p), Err(PreviewError::BadHeader));
    std::fs::write(
        &p,
        header_bytes("SCPREVIEW3", &["12", "18446744073709551616"], 65536),
    )
    .unwrap();
    assert_eq!(ScPreview::read(&p), Err(PreviewError::BadHeader));
}

#[test]
fn choose_rate_keeps_requested_for_short_files() {
    assert_eq!(choose_frames_per_minute(24, 600.0, 5), 24);
}

#[test]
fn choose_rate_never_below_one() {
    assert_eq!(choose_frames_per_minute(24, 1.0e9, 5), 1);
    assert_eq!(choose_frames_per_minute(0, 60.0, 5), 1);
}

#[test]
fn frame_time_uses_rate() {
    let p = sample();
    assert_eq!(p.frame_time_secs(0), 0.0);
    assert_eq!(p.frame_time_secs(3), 15.0);
}

#[test]
fn part_file_renamed_and_absent_after_write() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("a.scpreview");
    sample().write(&p).unwrap();
    assert!(p.exists());
    assert!(!part_path(&p).exists());
}

// Run with SHARPCUT_REF_PREVIEW_PY=/path/to/SharpCutPreviewFile.py cargo test -p sharpcut-previews.
#[test]
fn python_reads_rust_written() {
    let Some(py_tool) = std::env::var_os(PY_TOOL_ENV).map(PathBuf::from) else {
        eprintln!("SKIP python_reads_rust_written: {PY_TOOL_ENV} is not set");
        return;
    };
    assert!(py_tool.exists(), "{PY_TOOL_ENV}: no file at {py_tool:?}");
    let python = if cfg!(windows) { "python" } else { "python3" };
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("rust.scpreview");
    sample().write(&p).unwrap();
    let script = "import sys, os\n\
        sys.path.insert(0, os.path.dirname(sys.argv[1]))\n\
        from SharpCutPreviewFile import SharpCutPreviewFile as F\n\
        f = F(sys.argv[2]); f.read()\n\
        print(f.frames_per_minute, [bytes(x).decode() for x in f.frames])\n";
    let out = Command::new(python)
        .args(["-I", "-c", script])
        .arg(&py_tool)
        .arg(&p)
        .output()
        .unwrap_or_else(|e| panic!("{python} is needed on PATH: {e}"));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "12 ['AAAA', 'BBBBBBBB', 'C']"
    );
}
