use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::sleep;
use std::time::Duration;

use sharpcut_engine::audio::{
    AudioBackend, AudioFeed, AudioSettings, AudioWriter, BitDepth, CpalBackend, NullBackend,
    list_devices,
};
use sharpcut_engine::{ClockMode, PlaybackClock};
use sharpcut_media::{Rational, Timestamp};

const MS: Rational = Rational::new(1, 1000);
const RATE: u32 = 48_000;

fn ms(v: i64) -> Timestamp {
    Timestamp::new(v, MS)
}

fn settings() -> AudioSettings {
    AudioSettings {
        device: None,
        sample_rate: Some(RATE),
        bit_depth: Some(BitDepth::F32),
        exclusive: false,
    }
}

struct Rig {
    clock: PlaybackClock,
    writer: AudioWriter,
    backend: NullBackend,
    lost: Arc<AtomicUsize>,
}

fn rig() -> Rig {
    let clock = PlaybackClock::new();
    let lost = Arc::new(AtomicUsize::new(0));
    let counter = lost.clone();
    let (writer, feed) = AudioFeed::new(
        clock.clone(),
        64,
        Box::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }),
    );
    let mut backend = NullBackend::new();
    let opened = backend.open(&settings(), feed).unwrap();
    assert_eq!(opened.format.sample_rate, RATE);
    assert_eq!(opened.format.channels, 2);
    Rig {
        clock,
        writer,
        backend,
        lost,
    }
}

fn push_ms(writer: &mut AudioWriter, start_ms: i64, gen_: u64, millis: usize, value: f32) {
    let frames = RATE as usize * millis / 1000;
    assert!(
        writer
            .push(ms(start_ms), gen_, vec![value; frames * 2])
            .is_ok()
    );
}

#[test]
fn consumes_at_the_negotiated_rate() {
    let mut r = rig();
    r.clock.reset(ms(0), 1);
    r.writer.set_generation(1);
    r.clock.play();
    for i in 0..30 {
        push_ms(&mut r.writer, i * 50, 1, 50, 0.25);
    }
    sleep(Duration::from_secs(1));
    let frames: usize = r
        .backend
        .log()
        .iter()
        .filter(|e| e.media_time.is_some())
        .map(|e| e.samples.len() / 2)
        .sum();
    let expected = RATE as f64;
    assert!(
        (frames as f64 - expected).abs() < expected * 0.05,
        "consumed {frames} frames"
    );
    r.backend.close();
}

#[test]
fn clock_follows_consumed_media_time() {
    let mut r = rig();
    r.clock.reset(ms(10_000), 1);
    r.writer.set_generation(1);
    r.clock.play();
    for i in 0..10 {
        push_ms(&mut r.writer, 10_000 + i * 50, 1, 50, 0.1);
    }
    sleep(Duration::from_millis(200));
    let now = r.clock.now().to_seconds();
    assert!((10.1..10.35).contains(&now), "now {now}");
    let log = r.backend.log();
    let first = log.iter().find(|e| e.media_time.is_some()).unwrap();
    assert_eq!(first.media_time.unwrap(), ms(10_000));
    assert!(first.samples.iter().all(|s| (*s - 0.1).abs() < 1e-6));
    r.backend.close();
}

#[test]
fn empty_ring_plays_silence_and_clock_extrapolates() {
    let mut r = rig();
    r.clock.reset(ms(0), 1);
    r.writer.set_generation(1);
    r.clock.play();
    push_ms(&mut r.writer, 0, 1, 20, 0.5);
    sleep(Duration::from_millis(100));
    let before = r.backend.log().len();
    sleep(Duration::from_millis(300));
    let log = r.backend.log();
    let tail = &log[before..];
    assert!(!tail.is_empty());
    assert!(
        tail.iter()
            .all(|e| e.media_time.is_none() && e.samples.iter().all(|s| *s == 0.0))
    );
    let now = r.clock.now().to_seconds();
    assert!(now > 0.35 && now < 0.6, "now {now}");
    assert_eq!(r.clock.mode(), ClockMode::Audio);
    r.backend.close();
}

#[test]
fn stale_generation_is_dropped() {
    let mut r = rig();
    r.clock.reset(ms(5_000), 2);
    r.writer.set_generation(2);
    r.clock.play();
    push_ms(&mut r.writer, 0, 1, 50, 0.9);
    push_ms(&mut r.writer, 5_000, 2, 50, 0.3);
    sleep(Duration::from_millis(150));
    let log = r.backend.log();
    assert!(
        log.iter()
            .flat_map(|e| e.samples.iter())
            .all(|s| (*s - 0.9).abs() > 1e-6)
    );
    assert!(log.iter().any(|e| e.media_time == Some(ms(5_000))));
    r.backend.close();
}

#[test]
fn volume_and_mute_scale_output() {
    let mut r = rig();
    r.clock.reset(ms(0), 1);
    r.writer.set_generation(1);
    r.clock.play();
    r.backend.set_volume(0.5);
    sleep(Duration::from_millis(50));
    for i in 0..20 {
        push_ms(&mut r.writer, i * 50, 1, 50, 1.0);
    }
    sleep(Duration::from_millis(600));
    let last = r
        .backend
        .log()
        .iter()
        .rev()
        .find(|e| e.media_time.is_some())
        .unwrap()
        .samples
        .clone();
    assert!((last[last.len() - 1] - 0.5).abs() < 0.01);
    r.backend.set_muted(true);
    for i in 20..40 {
        push_ms(&mut r.writer, i * 50, 1, 50, 1.0);
    }
    sleep(Duration::from_millis(600));
    let last = r
        .backend
        .log()
        .iter()
        .rev()
        .find(|e| e.media_time.is_some())
        .unwrap()
        .samples
        .clone();
    assert!(last[last.len() - 1].abs() < 0.01);
    r.backend.close();
}

#[test]
fn unusable_volumes_never_silence_or_poison_the_gain() {
    let mut r = rig();
    r.clock.reset(ms(0), 1);
    r.writer.set_generation(1);
    r.clock.play();
    r.backend.set_volume(0.5);
    r.backend.set_volume(f32::NAN);
    sleep(Duration::from_millis(50));
    for i in 0..10 {
        push_ms(&mut r.writer, i * 50, 1, 50, 1.0);
    }
    sleep(Duration::from_millis(300));
    let last = r
        .backend
        .log()
        .iter()
        .rev()
        .find(|e| e.media_time.is_some())
        .unwrap()
        .samples
        .clone();
    assert!((last[last.len() - 1] - 0.5).abs() < 0.01);
    r.backend.set_volume(7.0);
    r.backend.set_volume(-3.0);
    r.backend.set_volume(f32::INFINITY);
    sleep(Duration::from_millis(100));
    for i in 10..20 {
        push_ms(&mut r.writer, i * 50, 1, 50, 0.25);
    }
    sleep(Duration::from_millis(500));
    let log = r.backend.log();
    assert!(
        log.iter()
            .flat_map(|e| e.samples.iter())
            .all(|s| !s.is_nan())
    );
    let last = log
        .iter()
        .rev()
        .find(|e| e.media_time.is_some())
        .unwrap()
        .samples
        .clone();
    assert!(
        (last[last.len() - 1] - 0.25).abs() < 0.01,
        "{}",
        last[last.len() - 1]
    );
    r.backend.close();
}

#[test]
fn lose_device_invokes_on_lost_once() {
    let mut r = rig();
    r.backend.lose_device();
    r.backend.lose_device();
    sleep(Duration::from_millis(50));
    assert_eq!(r.lost.load(Ordering::SeqCst), 1);
    r.backend.close();
}

#[test]
#[ignore]
fn cpal_lists_devices() {
    let devices = list_devices();
    assert!(!devices.is_empty());
    assert_eq!(devices.iter().filter(|d| d.is_default).count(), 1);
    for d in &devices {
        println!("{d:?}");
    }
    let _ = CpalBackend::new();
}

#[cfg(target_os = "linux")]
mod sound_server {
    use std::process::Command;
    use std::sync::{Mutex, mpsc};

    use super::*;

    /// Both tests look for the one stream of this process.
    static ALONE: Mutex<()> = Mutex::new(());

    fn run(program: &str, args: &[&str]) -> String {
        let out = Command::new(program).args(args).output().unwrap();
        assert!(out.status.success(), "{program} {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn property<'a>(stream: &'a str, name: &str) -> Option<&'a str> {
        let line = stream.lines().find_map(|l| {
            let (key, value) = l.trim().split_once(" = ")?;
            (key == name).then_some(value)
        })?;
        Some(line.trim_matches('"'))
    }

    /// The PipeWire node of the stream this process plays.
    fn own_stream() -> Option<String> {
        let pid = std::process::id().to_string();
        run("pactl", &["list", "sink-inputs"])
            .split("Sink Input #")
            .find(|s| property(s, "application.process.id") == Some(&pid))
            .and_then(|s| property(s, "object.id"))
            .map(str::to_string)
    }

    struct Output {
        backend: CpalBackend,
        _writer: AudioWriter,
        lost: Arc<AtomicUsize>,
    }

    fn open(device: Option<&str>) -> Output {
        let lost = Arc::new(AtomicUsize::new(0));
        let counter = lost.clone();
        let on_lost = Box::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        let (writer, feed) = AudioFeed::new(PlaybackClock::new(), 4, on_lost);
        let mut backend = CpalBackend::new();
        let settings = AudioSettings {
            device: device.map(str::to_string),
            ..AudioSettings::default()
        };
        backend.open(&settings, feed).unwrap();
        Output {
            backend,
            _writer: writer,
            lost,
        }
    }

    /// Only libpulse writes the cookie file, so it is missing where nothing used it yet.
    #[test]
    #[ignore = "needs a PipeWire session"]
    fn devices_are_listed_without_a_cookie_file() {
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "cpal_lists_devices"])
            .env("HOME", "/nonexistent")
            .env_remove("PULSE_COOKIE")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }

    /// Freezing the session for a suspend interrupts system calls the same way.
    #[test]
    #[ignore = "needs a PipeWire session, pactl and pw-cli"]
    fn a_stopped_and_continued_program_keeps_its_output() {
        let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
        let mut o = open(None);
        sleep(Duration::from_millis(300));
        let me = std::process::id();
        let script = format!("kill -STOP {me}; sleep 1; kill -CONT {me}");
        let mut freezer = Command::new("sh").args(["-c", &script]).spawn().unwrap();
        sleep(Duration::from_secs(2));
        freezer.wait().unwrap();
        assert_eq!(o.lost.load(Ordering::SeqCst), 0);
        assert!(own_stream().is_some(), "nothing is playing");
        o.backend.close();
    }

    #[test]
    #[ignore = "needs a PipeWire session, pactl and pw-cli"]
    fn a_stream_the_server_ends_is_lost_and_still_closes() {
        let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
        let Output {
            mut backend,
            _writer,
            lost,
        } = open(None);
        let node = own_stream().expect("the stream is not on the server");
        assert_eq!(lost.load(Ordering::SeqCst), 0);
        run("pw-cli", &["destroy", &node]);
        sleep(Duration::from_secs(1));
        assert_eq!(lost.load(Ordering::SeqCst), 1);
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            backend.close();
            tx.send(()).unwrap();
        });
        assert!(
            rx.recv_timeout(Duration::from_secs(5)).is_ok(),
            "close hung"
        );
    }

    /// The server would move the stream to the default device.
    #[test]
    #[ignore = "needs a PipeWire session and pactl"]
    fn a_chosen_device_that_disappears_is_lost() {
        let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
        let sink = [
            "load-module",
            "module-null-sink",
            "sink_name=sharpcut_test",
            "sink_properties=device.description=SharpCutTest",
        ];
        let module = run("pactl", &sink);
        let mut o = open(Some("SharpCutTest"));
        sleep(Duration::from_millis(300));
        let before = o.lost.load(Ordering::SeqCst);
        run("pactl", &["unload-module", module.trim()]);
        sleep(Duration::from_secs(1));
        assert_eq!((before, o.lost.load(Ordering::SeqCst)), (0, 1));
        assert!(own_stream().is_none(), "it plays on another device");
        o.backend.close();
    }
}
