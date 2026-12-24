mod support;

use sharpcut_media::adec::{AudioChunk, AudioDecoder, AudioFormat};
use sharpcut_media::{Demuxer, Rational, StreamKind, Timestamp};
use support::{Sample, generate};

const TB1: Rational = Rational::new(1, 1);

fn stream_tb(path: &std::path::Path) -> Rational {
    ffmpeg_next::init().unwrap();
    let ctx = ffmpeg_next::format::input(path).unwrap();
    let idx = sharpcut_media::probe(path).unwrap().audio_tracks[0].index;
    let tb = ctx.stream(idx).unwrap().time_base();
    Rational::new(tb.numerator(), tb.denominator())
}

fn open(sample: Sample, out: AudioFormat) -> (support::Generated, Demuxer, AudioDecoder) {
    let s = generate(sample);
    let d = Demuxer::open(&s.path, None).unwrap();
    let tb = stream_tb(&s.path);
    let dec = AudioDecoder::new(d.audio_parameters().unwrap(), tb, out).unwrap();
    (s, d, dec)
}

fn decode_all(d: &mut Demuxer, dec: &mut AudioDecoder) -> Vec<AudioChunk> {
    let mut out = Vec::new();
    while let Some(p) = d.read().unwrap() {
        if p.kind != StreamKind::Audio {
            continue;
        }
        dec.send(p).unwrap();
        while let Some(c) = dec.receive().unwrap() {
            out.push(c);
        }
    }
    dec.drain();
    while let Some(c) = dec.receive().unwrap() {
        out.push(c);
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

fn interleaved(chunks: &[AudioChunk]) -> Vec<f32> {
    chunks
        .iter()
        .flat_map(|c| c.samples.iter().copied())
        .collect()
}

#[test]
fn decodes_to_48k_stereo_with_dominant_440() {
    let fmt = AudioFormat {
        sample_rate: 48000,
        channels: 2,
    };
    let (_s, mut d, mut dec) = open(Sample::AvH264, fmt);
    let chunks = decode_all(&mut d, &mut dec);
    assert!(chunks.iter().all(|c| c.format == fmt));
    let all = interleaved(&chunks);
    let expected = 6.0 * 48000.0 * 2.0;
    assert!(
        (all.len() as f64 - expected).abs() / expected < 0.01,
        "got {}",
        all.len()
    );
    let tone = goertzel(&all, 2, 48000.0, 440.0);
    for other in [330.0, 550.0, 880.0, 1000.0] {
        assert!(tone > 20.0 * goertzel(&all, 2, 48000.0, other), "{other}");
    }
}

#[test]
fn mono_44k_has_half_the_interleaved_count() {
    let stereo = AudioFormat {
        sample_rate: 44100,
        channels: 2,
    };
    let mono = AudioFormat {
        sample_rate: 44100,
        channels: 1,
    };
    let (_a, mut d1, mut dec1) = open(Sample::AvH264, stereo);
    let (_b, mut d2, mut dec2) = open(Sample::AvH264, mono);
    let n_stereo = interleaved(&decode_all(&mut d1, &mut dec1)).len();
    let n_mono = interleaved(&decode_all(&mut d2, &mut dec2)).len();
    let expected = 6.0 * 44100.0;
    assert!((n_mono as f64 - expected).abs() / expected < 0.01);
    assert!((n_stereo as f64 / 2.0 - n_mono as f64).abs() <= 2.0);
}

#[test]
fn mono_source_upmixes_to_stereo() {
    let fmt = AudioFormat {
        sample_rate: 48000,
        channels: 2,
    };
    let (_s, mut d, mut dec) = open(Sample::AvSecond, fmt);
    let all = interleaved(&decode_all(&mut d, &mut dec));
    assert!(!all.is_empty());
    let left: Vec<f32> = all.iter().step_by(2).copied().collect();
    let right: Vec<f32> = all.iter().skip(1).step_by(2).copied().collect();
    assert!(goertzel(&left, 1, 48000.0, 660.0) > 20.0 * goertzel(&left, 1, 48000.0, 440.0));
    assert!(goertzel(&right, 1, 48000.0, 660.0) > 20.0 * goertzel(&right, 1, 48000.0, 440.0));
}

#[test]
fn chunk_pts_are_contiguous() {
    let fmt = AudioFormat {
        sample_rate: 48000,
        channels: 2,
    };
    let (s, mut d, mut dec) = open(Sample::AvH264, fmt);
    let tb = stream_tb(&s.path);
    let chunks = decode_all(&mut d, &mut dec);
    assert!(chunks.len() > 2);
    for w in chunks.windows(2) {
        let frames = (w[0].samples.len() / 2) as i64;
        let expect = w[0].pts.pts
            + Timestamp::new(frames, Rational::new(1, 48000))
                .rescale(tb)
                .pts;
        let diff = Timestamp::new(w[1].pts.pts - expect, tb).to_seconds().abs();
        assert!(diff <= 1.0 / 48000.0 + 1e-9, "diff {diff}");
        assert_eq!(w[1].pts.tb.den, tb.den);
    }
}

#[test]
fn flush_restarts_pts_from_next_packet() {
    let fmt = AudioFormat {
        sample_rate: 48000,
        channels: 2,
    };
    let (s, mut d, mut dec) = open(Sample::AvH264, fmt);
    let tb = stream_tb(&s.path);
    let mut got = 0;
    while got < 5 {
        let p = d.read().unwrap().unwrap();
        if p.kind == StreamKind::Audio {
            dec.send(p).unwrap();
            while dec.receive().unwrap().is_some() {
                got += 1;
            }
        }
    }
    dec.flush();
    d.seek_to_keyframe(Timestamp::new(4, TB1)).unwrap();
    let first = loop {
        let p = d.read().unwrap().unwrap();
        if p.kind == StreamKind::Audio {
            break p;
        }
    };
    let packet_pts = first.pts.unwrap();
    dec.send(first).unwrap();
    let mut chunk = None;
    while chunk.is_none() {
        chunk = dec.receive().unwrap();
        if chunk.is_none() {
            let p = loop {
                let p = d.read().unwrap().unwrap();
                if p.kind == StreamKind::Audio {
                    break p;
                }
            };
            dec.send(p).unwrap();
        }
    }
    let diff = (chunk.unwrap().pts.to_seconds() - packet_pts.to_seconds()).abs();
    assert!(diff < 0.05, "diff {diff} tb {}", tb.den);
}

#[test]
fn set_output_mid_stream_keeps_decoding() {
    let a = AudioFormat {
        sample_rate: 48000,
        channels: 2,
    };
    let b = AudioFormat {
        sample_rate: 44100,
        channels: 1,
    };
    let (_s, mut d, mut dec) = open(Sample::AvH264, a);
    let mut before = 0;
    while before < 3 {
        let p = d.read().unwrap().unwrap();
        if p.kind == StreamKind::Audio {
            dec.send(p).unwrap();
            while dec.receive().unwrap().is_some() {
                before += 1;
            }
        }
    }
    dec.set_output(b).unwrap();
    let rest = decode_all(&mut d, &mut dec);
    assert!(!rest.is_empty());
    assert!(rest.iter().all(|c| c.format == b));
}

#[test]
fn input_that_stays_invalid_is_an_error() {
    let fmt = AudioFormat {
        sample_rate: 48000,
        channels: 2,
    };
    let (_s, mut d, mut dec) = open(Sample::AvH264, fmt);
    let mut failed = false;
    while let Some(p) = d.read().unwrap() {
        if p.kind == StreamKind::Video && dec.send(p).is_err() {
            failed = true;
            break;
        }
        while dec.receive().unwrap_or(None).is_some() {}
    }
    assert!(failed);
}

#[test]
fn the_resampler_tail_comes_out_on_drain() {
    let count = |sample_rate| {
        let fmt = AudioFormat {
            sample_rate,
            channels: 1,
        };
        let (_s, mut d, mut dec) = open(Sample::AvH264, fmt);
        interleaved(&decode_all(&mut d, &mut dec)).len() as f64
    };
    let want = count(48_000) * 44_100.0 / 48_000.0;
    let got = count(44_100);
    assert!((got - want).abs() <= 2.0, "{got} want {want}");
}

#[test]
fn set_output_mid_stream_keeps_pts_continuous() {
    let a = AudioFormat {
        sample_rate: 48000,
        channels: 2,
    };
    let b = AudioFormat {
        sample_rate: 44100,
        channels: 2,
    };
    let (_s, mut d, mut dec) = open(Sample::AvH264, a);
    let mut chunks = Vec::new();
    while let Some(p) = d.read().unwrap() {
        if p.kind != StreamKind::Audio {
            continue;
        }
        dec.send(p).unwrap();
        while let Some(c) = dec.receive().unwrap() {
            chunks.push(c);
        }
        if chunks.len() == 10 {
            dec.set_output(b).unwrap();
        }
    }
    for w in chunks.windows(2) {
        let frames = w[0].samples.len() as f64 / 2.0;
        let end = w[0].pts.to_seconds() + frames / w[0].format.sample_rate as f64;
        let gap = w[1].pts.to_seconds() - end;
        assert!(gap.abs() < 0.001, "{gap}");
    }
    assert_eq!(chunks.last().unwrap().format, b);
}

/// Codecs with an encoder delay, which the decoder drops: the time has to move with it.
#[test]
fn sound_keeps_its_time_in_every_codec() {
    let noise = support::Noise::new();
    let format = AudioFormat {
        sample_rate: 48000,
        channels: 1,
    };
    let mut wrong = Vec::new();
    for codec in ["libmp3lame", "libopus", "ac3", "eac3", "aac", "flac"] {
        for container in ["mp4", "mkv"] {
            let path = noise.clip(codec, container);
            let mut d = Demuxer::open(&path, None).unwrap();
            let new = |d: &Demuxer| {
                AudioDecoder::new(d.audio_parameters().unwrap(), stream_tb(&path), format).unwrap()
            };
            let mut dec = new(&d);
            for (what, seek, fresh) in [
                ("open", None, false),
                ("seek", Some(5), false),
                ("back to the start", Some(0), false),
                ("new decoder", Some(5), true),
            ] {
                if let Some(to) = seek {
                    d.seek_to_keyframe(Timestamp::new(to, TB1)).unwrap();
                    dec.flush();
                }
                if fresh {
                    dec = new(&d);
                }
                let mut chunks: Vec<AudioChunk> = Vec::new();
                while chunks.iter().map(|c| c.samples.len()).sum::<usize>() < 20_000 {
                    let p = d.read().unwrap().unwrap();
                    if p.kind == StreamKind::Audio {
                        dec.send(p).unwrap();
                        while let Some(c) = dec.receive().unwrap() {
                            chunks.push(c);
                        }
                    }
                }
                let from = 10_000;
                let at = chunks[0].pts.to_seconds() + from as f64 / 48000.0;
                let late = noise.late_ms(&interleaved(&chunks)[from..], at);
                // Matroska rounds to a millisecond.
                if late.abs() > if container == "mp4" { 0.05 } else { 1.05 } {
                    wrong.push((codec, container, what, late));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "late by ms: {wrong:?}");
}
