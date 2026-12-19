use sharpcut_media::adec::{AudioChunk, AudioFormat};
use sharpcut_media::tempo::TempoFilter;
use sharpcut_media::{MediaError, Rational, Timestamp};

const RATE: u32 = 48000;
const FMT: AudioFormat = AudioFormat {
    sample_rate: RATE,
    channels: 2,
};
const CHUNK: usize = 1024;

fn tone_chunks(seconds: u32, start_frame: u64) -> Vec<AudioChunk> {
    let total = (seconds * RATE) as usize;
    let mut out = Vec::new();
    let mut at = 0usize;
    while at < total {
        let n = CHUNK.min(total - at);
        let mut samples = Vec::with_capacity(n * 2);
        for i in at..at + n {
            let t = (start_frame as usize + i) as f32 / RATE as f32;
            let v = (2.0 * std::f32::consts::PI * 440.0 * t).sin() * 0.5;
            samples.push(v);
            samples.push(v);
        }
        out.push(AudioChunk {
            pts: Timestamp::new(
                start_frame as i64 + at as i64,
                Rational::new(1, RATE as i32),
            ),
            format: FMT,
            samples,
        });
        at += n;
    }
    out
}

fn goertzel(samples: &[f32], channels: usize, rate: f32, freq: f32) -> f32 {
    let w = 2.0 * std::f32::consts::PI * freq / rate;
    let coeff = 2.0 * w.cos();
    let (mut s1, mut s2) = (0.0f32, 0.0f32);
    for frame in samples.chunks_exact(channels) {
        let s0 = frame[0] + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    let n = (samples.len() / channels) as f32;
    (s1 * s1 + s2 * s2 - coeff * s1 * s2) / (n * n)
}

fn run(speed: f64, input: Vec<AudioChunk>) -> Vec<AudioChunk> {
    let mut f = TempoFilter::new(FMT, speed).unwrap();
    let mut out = Vec::new();
    for c in input {
        out.extend(f.process(c).unwrap());
    }
    out.extend(f.drain().unwrap());
    out
}

fn flat(chunks: &[AudioChunk]) -> Vec<f32> {
    chunks
        .iter()
        .flat_map(|c| c.samples.iter().copied())
        .collect()
}

fn assert_dominant_440(all: &[f32]) {
    let tone = goertzel(all, 2, RATE as f32, 440.0);
    for other in [330.0, 550.0, 880.0, 1000.0] {
        assert!(
            tone > goertzel(all, 2, RATE as f32, other) * 20.0,
            "{other}"
        );
    }
}

fn seconds_of(chunks: &[AudioChunk]) -> f64 {
    flat(chunks).len() as f64 / 2.0 / RATE as f64
}

#[test]
fn double_speed_halves_duration_keeps_pitch() {
    let out = run(2.0, tone_chunks(4, 0));
    let s = seconds_of(&out);
    assert!((s - 2.0).abs() / 2.0 < 0.03, "got {s}");
    assert_dominant_440(&flat(&out));
}

#[test]
fn half_speed_doubles_duration_keeps_pitch() {
    let out = run(0.5, tone_chunks(4, 0));
    let s = seconds_of(&out);
    assert!((s - 8.0).abs() / 8.0 < 0.03, "got {s}");
    assert_dominant_440(&flat(&out));
}

#[test]
fn extreme_speeds_work_through_chained_stages() {
    let slow = run(0.25, tone_chunks(2, 0));
    assert!((seconds_of(&slow) - 8.0).abs() / 8.0 < 0.03);
    assert_dominant_440(&flat(&slow));
    let fast = run(4.0, tone_chunks(4, 0));
    assert!((seconds_of(&fast) - 1.0).abs() < 0.05);
    assert_dominant_440(&flat(&fast));
}

#[test]
fn speed_range_is_enforced_including_nan_and_infinity() {
    for ok in [0.25, 1.0, 4.0] {
        assert!(TempoFilter::new(FMT, ok).is_ok(), "{ok}");
    }
    for bad in [
        0.2,
        4.5,
        0.0,
        -1.0,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ] {
        assert_eq!(
            TempoFilter::new(FMT, bad).err(),
            Some(MediaError::BadSpeed),
            "{bad}"
        );
    }
    let mut f = TempoFilter::new(FMT, 1.0).unwrap();
    for bad in [f64::NAN, 5.0, f64::INFINITY] {
        assert_eq!(f.set_speed(bad), Err(MediaError::BadSpeed));
    }
    assert!(f.set_speed(2.0).is_ok());
}

#[test]
fn unit_speed_is_bit_identical() {
    let input = tone_chunks(1, 777);
    let expected: Vec<(i64, Vec<u32>)> = input
        .iter()
        .map(|c| (c.pts.pts, c.samples.iter().map(|s| s.to_bits()).collect()))
        .collect();
    let out = run(1.0, input);
    let got: Vec<(i64, Vec<u32>)> = out
        .iter()
        .map(|c| (c.pts.pts, c.samples.iter().map(|s| s.to_bits()).collect()))
        .collect();
    assert_eq!(got, expected);
}

#[test]
fn mid_stream_speed_change_keeps_total_consistent() {
    let input = tone_chunks(4, 0);
    let half = input.len() / 2;
    let mut f = TempoFilter::new(FMT, 2.0).unwrap();
    let mut out = Vec::new();
    for (i, c) in input.into_iter().enumerate() {
        if i == half {
            f.set_speed(0.5).unwrap();
        }
        out.extend(f.process(c).unwrap());
    }
    out.extend(f.drain().unwrap());
    // 2 s at 2.0x then 2 s at 0.5x
    let expected = 1.0 + 4.0;
    let s = seconds_of(&out);
    assert!((s - expected).abs() / expected < 0.03, "got {s}");
    assert_dominant_440(&flat(&out));
}

#[test]
fn speed_change_to_and_from_unit_loses_nothing() {
    let input = tone_chunks(3, 0);
    let n = input.len();
    let mut f = TempoFilter::new(FMT, 2.0).unwrap();
    let mut out = Vec::new();
    for (i, c) in input.into_iter().enumerate() {
        if i == n / 3 {
            f.set_speed(1.0).unwrap();
        }
        if i == 2 * n / 3 {
            f.set_speed(2.0).unwrap();
        }
        out.extend(f.process(c).unwrap());
    }
    out.extend(f.drain().unwrap());
    let expected = 0.5 + 1.0 + 0.5;
    let s = seconds_of(&out);
    assert!((s - expected).abs() / expected < 0.03, "got {s}");
}

#[test]
fn output_pts_advances_in_source_time_at_double_speed() {
    let start = 96000u64;
    let out = run(2.0, tone_chunks(4, start));
    assert!(out.len() > 4);
    assert!((out[0].pts.pts - start as i64).abs() <= 1);
    for w in out.windows(2) {
        let frames = (w[0].samples.len() / 2) as i64;
        let delta = w[1].pts.rescale(Rational::new(1, RATE as i32)).pts
            - w[0].pts.rescale(Rational::new(1, RATE as i32)).pts;
        assert!(
            (delta - frames * 2).abs() <= 1,
            "delta {delta} frames {frames}"
        );
    }
    let last = out.last().unwrap();
    let end =
        last.pts.rescale(Rational::new(1, RATE as i32)).pts + (last.samples.len() / 2) as i64 * 2;
    let expected_end = start as i64 + 4 * RATE as i64;
    assert!(
        (end - expected_end).abs() < 3000,
        "end {end} vs {expected_end}"
    );
}

#[test]
fn output_pts_is_continuous_across_speed_change() {
    let input = tone_chunks(4, 0);
    let half = input.len() / 2;
    let mut f = TempoFilter::new(FMT, 2.0).unwrap();
    let mut out = Vec::new();
    for (i, c) in input.into_iter().enumerate() {
        if i == half {
            f.set_speed(0.5).unwrap();
        }
        out.extend(f.process(c).unwrap());
    }
    out.extend(f.drain().unwrap());
    let last = out.last().unwrap();
    let end = last.pts.pts + (last.samples.len() / 2) as i64 / 2;
    let expected = 4 * RATE as i64;
    assert!((end - expected).abs() < 3000, "end {end}");
    for w in out.windows(2) {
        assert!(w[1].pts.pts >= w[0].pts.pts);
    }
}

const RAMP_SCALE: f32 = 200_000.0;

fn ramp_chunks(seconds: u32) -> Vec<AudioChunk> {
    let total = (seconds * RATE) as usize;
    let mut out = Vec::new();
    let mut at = 0usize;
    while at < total {
        let n = CHUNK.min(total - at);
        let mut samples = Vec::with_capacity(n * 2);
        for i in at..at + n {
            let v = i as f32 / RAMP_SCALE;
            samples.push(v);
            samples.push(v);
        }
        out.push(AudioChunk {
            pts: Timestamp::new(at as i64, Rational::new(1, RATE as i32)),
            format: FMT,
            samples,
        });
        at += n;
    }
    out
}

#[test]
fn output_pts_tracks_source_through_unit_speed_segment() {
    let input = ramp_chunks(4);
    let n = input.len();
    let mut f = TempoFilter::new(FMT, 2.0).unwrap();
    let mut out = Vec::new();
    for (i, c) in input.into_iter().enumerate() {
        if i == n / 4 {
            f.set_speed(1.0).unwrap();
        }
        if i == 3 * n / 4 {
            f.set_speed(2.0).unwrap();
        }
        out.extend(f.process(c).unwrap());
    }
    out.extend(f.drain().unwrap());
    let mut prev = i64::MIN;
    for c in &out {
        let pts = c.pts.rescale(Rational::new(1, RATE as i32)).pts;
        assert!(pts >= prev, "pts went backward: {pts} after {prev}");
        prev = pts;
        let source_at = (c.samples[0] * RAMP_SCALE) as i64;
        assert!(
            (source_at - pts).abs() < 2000,
            "chunk pts {pts} but material is from {source_at}"
        );
    }
}

#[test]
fn zero_frame_chunk_is_skipped() {
    for speed in [1.0, 2.0] {
        let mut f = TempoFilter::new(FMT, speed).unwrap();
        let empty = AudioChunk {
            pts: Timestamp::new(0, Rational::new(1, RATE as i32)),
            format: FMT,
            samples: Vec::new(),
        };
        assert!(f.process(empty).unwrap().is_empty());
        let mut out = Vec::new();
        for c in tone_chunks(1, 5000) {
            out.extend(f.process(c).unwrap());
        }
        out.extend(f.drain().unwrap());
        assert!((out[0].pts.pts - 5000).abs() <= 1);
    }
}

#[test]
fn reuse_after_drain_reanchors_to_new_pts() {
    let mut f = TempoFilter::new(FMT, 2.0).unwrap();
    for c in tone_chunks(1, 0) {
        f.process(c).unwrap();
    }
    f.drain().unwrap();
    let mut out = Vec::new();
    for c in tone_chunks(1, 480_000) {
        out.extend(f.process(c).unwrap());
    }
    out.extend(f.drain().unwrap());
    assert!((out[0].pts.pts - 480_000).abs() <= 1);
}

#[test]
fn flush_discards_and_reanchors() {
    let mut f = TempoFilter::new(FMT, 2.0).unwrap();
    for c in tone_chunks(1, 0) {
        f.process(c).unwrap();
    }
    f.flush().unwrap();
    let mut out = Vec::new();
    for c in tone_chunks(1, 96_000) {
        out.extend(f.process(c).unwrap());
    }
    assert!((out[0].pts.pts - 96_000).abs() <= 1);
}
