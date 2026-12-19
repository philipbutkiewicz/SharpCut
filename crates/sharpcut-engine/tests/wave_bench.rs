//! Waveform timing on real files, the service first so that it meets a cold file: `SHARPCUT_BENCH_WAVE` lists them, separated by `;`.
//! `cargo test -p sharpcut-engine --release --test wave_bench -- --ignored --nocapture`

#![cfg(unix)]

use std::path::Path;
use std::thread::sleep;
use std::time::{Duration, Instant};

use sharpcut_engine::previews::{PreviewConfig, PreviewService};
use sharpcut_media::adec::{AudioDecoder, AudioFormat};
use sharpcut_media::{Demuxer, StreamKind};

const S: i64 = 1_000_000;

fn cpu() -> Duration {
    let mut u = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // SAFETY: getrusage fills the struct.
    let u = unsafe {
        libc::getrusage(libc::RUSAGE_SELF, u.as_mut_ptr());
        u.assume_init()
    };
    let t = |v: libc::timeval| Duration::new(v.tv_sec as u64, v.tv_usec as u32 * 1000);
    t(u.ru_utime) + t(u.ru_stime)
}

/// Seconds and CPU seconds of a closure.
fn timed<T>(f: impl FnOnce() -> T) -> (T, f64, f64) {
    let (c, t) = (cpu(), Instant::now());
    let r = f();
    (r, t.elapsed().as_secs_f64(), (cpu() - c).as_secs_f64())
}

fn demux_only(path: &Path) -> (u64, u64) {
    let mut d = Demuxer::open(path, None).unwrap();
    d.keep_only(StreamKind::Audio);
    let mut n = 0;
    while let Ok(Some(p)) = d.read() {
        n += u64::from(p.kind == StreamKind::Audio);
    }
    (d.position(), n)
}

fn demux_decode(path: &Path) -> u64 {
    let mut d = Demuxer::open(path, None).unwrap();
    d.keep_only(StreamKind::Audio);
    let t = d
        .info()
        .audio_tracks
        .iter()
        .position(|t| t.default)
        .unwrap_or(0);
    let (rate, channels) = (
        d.info().audio_tracks[t].sample_rate,
        d.info().audio_tracks[t].channels,
    );
    let mut dec = AudioDecoder::new(
        d.audio_track_parameters(t).unwrap().1,
        d.audio_time_base().unwrap(),
        AudioFormat {
            sample_rate: rate,
            channels,
        },
    )
    .unwrap();
    let mut samples = 0;
    while let Ok(Some(p)) = d.read() {
        if p.kind == StreamKind::Audio && dec.send(p).is_ok() {
            while let Ok(Some(c)) = dec.receive() {
                samples += c.samples.len() as u64;
            }
        }
    }
    samples
}

/// Seconds to the first visible peaks and to the whole waveform, with the CPU spent.
fn service(path: &Path, idle: bool) -> (f64, f64, f64) {
    let scratch = std::env::var_os("SHARPCUT_SCRATCH").map(std::path::PathBuf::from);
    let dir = match scratch {
        Some(s) => tempfile::tempdir_in(s),
        None => tempfile::tempdir(),
    }
    .unwrap();
    let mut svc = PreviewService::new(
        dir.path().join("cache"),
        PreviewConfig {
            thumbnails: false,
            waveform: true,
            cache_limit: 1 << 30,
        },
    );
    if let Some(n) = std::env::var("SHARPCUT_BENCH_THREADS")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        svc.set_wave_threads(n);
    }
    let (c, began) = (cpu(), Instant::now());
    svc.set_focus(vec![(0, 0, 30 * S)], (0, 0));
    if !idle {
        svc.set_playing(true);
    }
    svc.set_files(&[path.to_path_buf()], None);
    let mut first = None;
    while !svc.waveform_finished(0) {
        if first.is_none() && svc.peak(0, 0, 30 * S).is_some() {
            first = Some(began.elapsed().as_secs_f64());
        }
        assert!(
            began.elapsed() < Duration::from_secs(3600),
            "never finished"
        );
        sleep(Duration::from_millis(2));
    }
    let total = began.elapsed().as_secs_f64();
    let used = (cpu() - c).as_secs_f64();
    let after = cpu();
    sleep(Duration::from_secs(1));
    assert!(
        (cpu() - after) < Duration::from_millis(30),
        "busy after finishing"
    );
    svc.set_files(&[], None);
    while svc.workers() != 0 {
        sleep(Duration::from_millis(5));
    }
    (first.unwrap_or(total), total, used)
}

#[test]
#[ignore = "needs SHARPCUT_BENCH_WAVE"]
fn waveform_timing() {
    let Some(list) = std::env::var("SHARPCUT_BENCH_WAVE").ok() else {
        return;
    };
    println!(
        "file | demux s (MiB read, packets) | +decode s (cpu) | wave first s | wave full s | wave cpu s"
    );
    for path in list.split(';').map(Path::new) {
        let (first, full, used) = service(path, true);
        let ((bytes, packets), demux, _) = timed(|| demux_only(path));
        let (_, both, both_cpu) = timed(|| demux_decode(path));
        println!(
            "{} | {demux:.2} ({} MiB, {packets}) | {both:.2} ({both_cpu:.2}) | {first:.3} | {full:.2} | {used:.2}",
            path.file_name().unwrap().to_string_lossy(),
            bytes >> 20,
        );
    }
}
