use sharpcut_previews::{Peak, PreviewError, Waveform};

#[test]
fn header_fields_and_peaks_survive_a_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.scwave");
    let mut w = Waveform::new(48_000, 100, 5000);
    w.add(0, Peak { min: -10, max: 20 });
    w.add(
        4999,
        Peak {
            min: -127,
            max: 127,
        },
    );
    w.write(&path).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(&bytes[..8], b"SCWAVE\x1a\0");
    assert_eq!(bytes[8..10], 1u16.to_le_bytes(), "version");
    assert_eq!(bytes[10..12], 1u16.to_le_bytes(), "channels");
    assert_eq!(bytes[12..16], 48_000u32.to_le_bytes(), "sample rate");
    assert_eq!(bytes[16..20], 100u32.to_le_bytes(), "peaks per second");
    let r = Waveform::read(&path).unwrap();
    assert_eq!(r, w);
    assert_eq!(r.sample_rate(), 48_000);
    assert_eq!(r.len(), 5000);
}

#[test]
fn bins_not_computed_are_told_apart_from_silence() {
    let mut w = Waveform::new(8000, 100, 100);
    assert_eq!(w.range(0, 100), None);
    w.add(3, Peak { min: 0, max: 0 });
    assert_eq!(w.range(0, 100), Some(Peak { min: 0, max: 0 }));
    assert_eq!(w.range(4, 100), None);
    assert!(w.has(3) && !w.has(4));
}

#[test]
fn coarse_levels_answer_like_the_base() {
    let n = 100_000;
    let mut w = Waveform::new(8000, 100, n);
    for i in 0..n {
        let v = (i % 251) as i32 - 125;
        w.add(
            i,
            Peak {
                min: v.min(0) as i8,
                max: v.max(0) as i8,
            },
        );
    }
    w.add(77_777, Peak { min: -127, max: 0 });
    for (a, b) in [(0, n), (1, 17), (300, 70_000), (77_000, 78_000)] {
        let mut lo = i8::MAX;
        let mut hi = i8::MIN;
        for i in a..b {
            let p = w.range(i, i + 1).unwrap();
            lo = lo.min(p.min);
            hi = hi.max(p.max);
        }
        assert_eq!(w.range(a, b), Some(Peak { min: lo, max: hi }), "{a}..{b}");
    }
    assert!(w.levels() >= 3);
}

#[test]
fn damaged_and_hostile_files_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.scwave");
    let mut w = Waveform::new(8000, 100, 1000);
    w.add(1, Peak { min: -1, max: 1 });
    w.write(&path).unwrap();
    let good = std::fs::read(&path).unwrap();
    let check = |bytes: &[u8], want: PreviewError| {
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(Waveform::read(&path).unwrap_err(), want);
    };
    check(b"nonsense", PreviewError::BadMagic);
    check(&good[..good.len() - 1], PreviewError::Truncated);
    let mut v = good.clone();
    v[8] = 9;
    check(&v, PreviewError::BadHeader);
    // A huge bin count must not be allocated.
    let mut v = good.clone();
    v[24..28].copy_from_slice(&u32::MAX.to_le_bytes());
    check(&v, PreviewError::Truncated);
}
