use std::thread::sleep;
use std::time::{Duration, Instant};

use sharpcut_engine::{ClockMode, PlaybackClock};
use sharpcut_media::{Rational, Timestamp};

const MS: Rational = Rational::new(1, 1000);

fn ms(v: i64) -> Timestamp {
    Timestamp::new(v, MS)
}

fn millis(t: Timestamp) -> f64 {
    t.to_seconds() * 1000.0
}

// Scheduling stalls only ever make real elapsed time larger than the sleep, so
// the tolerance is measured against the real elapsed time, not a fixed bound.
fn assert_near(actual: Timestamp, expected_ms: f64, tol_ms: f64) {
    let got = millis(actual);
    assert!(
        (got - expected_ms).abs() <= tol_ms,
        "got {got} ms, expected {expected_ms} ms +- {tol_ms}"
    );
}

#[test]
fn extrapolates_from_audio_progress_while_playing() {
    let c = PlaybackClock::new();
    c.reset(ms(10_000), 1);
    c.play();
    c.audio_progress(1, ms(10_500));
    let t0 = Instant::now();
    sleep(Duration::from_millis(50));
    let now = c.now();
    let elapsed = t0.elapsed().as_secs_f64() * 1000.0;
    assert_near(now, 10_500.0 + elapsed, 5.0);
}

#[test]
fn paused_clock_does_not_advance() {
    let c = PlaybackClock::new();
    c.reset(ms(2_000), 1);
    assert_eq!(c.now(), ms(2_000));
    sleep(Duration::from_millis(30));
    assert_eq!(c.now(), ms(2_000));
    c.play();
    sleep(Duration::from_millis(20));
    c.pause();
    let frozen = c.now();
    sleep(Duration::from_millis(30));
    assert_eq!(c.now(), frozen);
    assert!(millis(frozen) >= 2_020.0);
}

#[test]
fn stale_generation_progress_is_ignored() {
    let c = PlaybackClock::new();
    c.reset(ms(1_000), 5);
    c.play();
    c.audio_progress(4, ms(99_000));
    assert!(millis(c.now()) < 1_100.0);
    assert_eq!(c.generation(), 5);
}

#[test]
fn speed_scales_extrapolation() {
    let c = PlaybackClock::new();
    c.reset(ms(0), 1);
    c.set_speed(2.0);
    c.play();
    let t0 = Instant::now();
    sleep(Duration::from_millis(60));
    let now = c.now();
    let elapsed = t0.elapsed().as_secs_f64() * 1000.0;
    assert_near(now, elapsed * 2.0, 10.0);
}

#[test]
fn speed_change_does_not_jump() {
    let c = PlaybackClock::new();
    c.reset(ms(0), 1);
    c.play();
    sleep(Duration::from_millis(20));
    let before = millis(c.now());
    c.set_speed(4.0);
    let after = millis(c.now());
    assert!(after >= before && after - before < 5.0);
}

#[test]
fn system_clock_fallback_continues_without_jump() {
    let c = PlaybackClock::new();
    c.reset(ms(5_000), 1);
    c.play();
    c.audio_progress(1, ms(5_300));
    sleep(Duration::from_millis(20));
    let before = millis(c.now());
    c.use_system_clock();
    let after = millis(c.now());
    assert_eq!(c.mode(), ClockMode::System);
    assert!(
        after >= before && after - before < 1.0,
        "{before} -> {after}"
    );
    c.audio_progress(1, ms(1));
    assert!(millis(c.now()) >= after);
    sleep(Duration::from_millis(20));
    assert!(millis(c.now()) - after >= 19.0);
}

#[test]
fn reset_after_seek_returns_new_time_immediately() {
    let c = PlaybackClock::new();
    c.reset(ms(0), 1);
    c.play();
    sleep(Duration::from_millis(10));
    c.reset(ms(60_000), 2);
    assert_eq!(c.now(), ms(60_000));
    assert_eq!(c.generation(), 2);
    sleep(Duration::from_millis(20));
    assert_eq!(c.now(), ms(60_000));
}

#[test]
fn clones_share_state() {
    let c = PlaybackClock::new();
    let d = c.clone();
    c.reset(ms(7), 3);
    assert_eq!(d.generation(), 3);
    assert_eq!(d.now(), ms(7));
    assert_eq!(c.mode(), ClockMode::Audio);
}

#[test]
fn audio_clock_returns_without_a_jump() {
    let c = PlaybackClock::new();
    c.reset(ms(5_000), 1);
    c.play();
    c.use_system_clock();
    sleep(Duration::from_millis(20));
    let before = millis(c.now());
    c.use_audio_clock();
    let after = millis(c.now());
    assert_eq!(c.mode(), ClockMode::Audio);
    assert!(
        after >= before && after - before < 1.0,
        "{before} -> {after}"
    );
    c.audio_progress(1, ms(9_000));
    assert_near(c.now(), 9_000.0, 5.0);
}

#[test]
fn audio_behind_the_clock_holds_it_instead_of_stepping_back() {
    let c = PlaybackClock::new();
    c.reset(ms(1_000), 1);
    c.play();
    c.audio_progress(1, ms(1_500));
    let before = c.now();
    c.audio_progress(1, ms(1_400));
    assert!(c.now() >= before, "{:?} < {before:?}", c.now());
    sleep(Duration::from_millis(30));
    c.pause();
    assert!(c.now() >= before);
    c.reset(ms(200), 2);
    assert_eq!(c.now(), ms(200));
}
