#[path = "../../sharpcut-media/tests/support/mod.rs"]
mod samples;
mod support;

use std::f64::consts::PI;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::sleep;
use std::time::{Duration, Instant};

use samples::{Sample, generate};
use sharpcut_engine::audio::{
    AudioBackend, AudioFeed, AudioSettings, Interrupter, NullBackend, NullEntry, OpenedAudio,
};
use sharpcut_engine::messages::MessageKey;
use sharpcut_engine::player::{Command, Event, Player, PlayerSettings};
use sharpcut_engine::{ClockMode, PlaybackClock};
use support::{EventLog, RecordingSink, SharedNull, millis, wait_until};

const RATE: usize = 48_000;

struct Rig {
    player: Player,
    sink: Arc<RecordingSink>,
    log: EventLog,
    clock: PlaybackClock,
    backend: SharedNull,
}

fn rig() -> Rig {
    let backend = SharedNull::new();
    let boxed: Box<dyn AudioBackend> = Box::new(backend.clone());
    let sink = RecordingSink::new();
    let log = EventLog::default();
    let player = Player::new(sink.clone(), boxed, log.callback());
    let clock = player.clock();
    sink.attach(clock.clone());
    Rig {
        player,
        sink,
        log,
        clock,
        backend,
    }
}

impl Rig {
    fn open(&self, sample: Sample) -> samples::Generated {
        self.open_with(sample, false)
    }

    fn open_with(&self, sample: Sample, hardware_decode: bool) -> samples::Generated {
        let s = generate(sample);
        let opened = self.log.count(|e| matches!(e, Event::Opened(_)));
        self.player.send(Command::Open {
            clips: vec![s.path.clone()],
            settings: PlayerSettings {
                hardware_decode,
                ..PlayerSettings::default()
            },
        });
        assert!(self.log.wait_for(opened + 1, Duration::from_secs(10), |e| {
            matches!(e, Event::Opened(_))
        }));
        s
    }

    /// Waits until the clock has played up to `at_ms`.
    fn wait_clock(&self, at_ms: f64) {
        assert!(
            wait_until(Duration::from_secs(10), || millis(self.clock.now())
                >= at_ms),
            "clock never reached {at_ms} ms"
        );
    }

    /// Waits until the device has consumed `n` samples after the first `skip` entries.
    fn wait_consumed(&self, skip: usize, n: usize) {
        assert!(
            wait_until(Duration::from_secs(10), || {
                consumed_after(&self.backend, skip).len() >= n
            }),
            "device never consumed {n} samples"
        );
    }

    fn exact(&self, at_ms: i64) {
        self.player.send(Command::Seek {
            target: support::ms(at_ms),
            scrub: false,
        });
    }

    /// Dominant tone of the last 300 ms the device consumed.
    fn tone_now(&self) -> f64 {
        let all = consumed_after(&self.backend, 0);
        dominant(&all[all.len() - RATE * 300 / 1000 * 2..])
    }

    /// Waits for the device to be playing `hz`, then asserts it keeps playing it.
    fn assert_tone(&self, hz: f64) {
        let window = RATE * 300 / 1000 * 2;
        let reached = wait_until(Duration::from_secs(10), || {
            let all = consumed_after(&self.backend, 0);
            all.len() >= window && dominant(&all[all.len() - window..]) == hz
        });
        assert!(reached, "never settled on {hz} Hz");
        sleep(Duration::from_millis(300));
        assert_eq!(self.tone_now(), hz);
    }

    fn errors(&self) -> Vec<MessageKey> {
        self.log.errors()
    }
}

fn goertzel(samples: &[f32], channels: usize, rate: usize, freq: f64) -> f64 {
    let w = 2.0 * PI * freq / rate as f64;
    let coeff = 2.0 * w.cos();
    let (mut s1, mut s2) = (0.0f64, 0.0f64);
    for frame in samples.chunks(channels) {
        let s0 = frame[0] as f64 + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    s1 * s1 + s2 * s2 - coeff * s1 * s2
}

fn consumed_after(backend: &SharedNull, skip_entries: usize) -> Vec<f32> {
    backend
        .log()
        .iter()
        .skip(skip_entries)
        .filter(|e| e.media_time.is_some())
        .flat_map(|e| e.samples.iter().copied())
        .collect()
}

fn dominant(samples: &[f32]) -> f64 {
    let low = goertzel(samples, 2, RATE, 220.0);
    let high = goertzel(samples, 2, RATE, 880.0);
    if low > high { 220.0 } else { 880.0 }
}

fn check_pacing(r: &Rig, speed: f64) {
    let frames = r.sink.frames();
    assert!(frames.len() > 10, "only {} frames", frames.len());
    for w in frames.windows(2) {
        assert!(w[1].pts > w[0].pts, "pts not increasing");
    }
    let tolerance = 40.0 * speed.max(1.0);
    for f in frames.iter().skip(1) {
        let d = (millis(f.pts) - millis(f.clock)).abs();
        assert!(
            d < tolerance,
            "frame at {} ms off by {d} ms at {speed}x",
            millis(f.pts)
        );
    }
}

fn run_speed(speed: f64, wall_ms: u64) -> (f64, Rig) {
    let r = rig();
    let _s = r.open(Sample::AvH264);
    r.player.send(Command::SetSpeed(speed));
    sleep(Duration::from_millis(100));
    let start = Instant::now();
    r.player.send(Command::Play);
    sleep(Duration::from_millis(wall_ms));
    let advanced = millis(r.clock.now());
    let elapsed = start.elapsed().as_secs_f64() * 1000.0;
    assert!(r.errors().is_empty(), "{:?}", r.errors());
    (advanced / elapsed, r)
}

#[test]
fn double_speed_advances_the_clock_twice_as_fast() {
    let r = rig();
    let _s = r.open(Sample::AvH264);
    r.player.send(Command::SetSpeed(2.0));
    sleep(Duration::from_millis(100));
    r.player.send(Command::Play);
    sleep(Duration::from_secs(3));
    let now = millis(r.clock.now());
    assert!((5500.0..=6500.0).contains(&now), "clock at {now} ms");
    check_pacing(&r, 2.0);
    assert_eq!(r.clock.mode(), ClockMode::Audio);
}

#[test]
fn half_speed_advances_the_clock_proportionally() {
    let (ratio, r) = run_speed(0.5, 3000);
    assert!((0.45..=0.56).contains(&ratio), "ratio {ratio}");
    check_pacing(&r, 0.5);
}

#[test]
fn quadruple_speed_advances_the_clock_proportionally() {
    let (ratio, r) = run_speed(4.0, 1200);
    assert!((3.6..=4.4).contains(&ratio), "ratio {ratio}");
    check_pacing(&r, 4.0);
}

#[test]
fn speed_change_while_playing_keeps_source_media_time_on_the_audio() {
    let r = rig();
    let _s = r.open(Sample::AvH264);
    r.player.send(Command::Play);
    r.wait_clock(400.0);
    r.player.send(Command::SetSpeed(2.0));
    sleep(Duration::from_millis(1500));
    let log = r.backend.log();
    let times: Vec<f64> = log
        .iter()
        .filter_map(|e| e.media_time)
        .map(millis)
        .collect();
    for w in times.windows(2) {
        assert!(
            w[1] >= w[0] - 1.0,
            "audio time went back {} -> {}",
            w[0],
            w[1]
        );
    }
    let last = *times.last().unwrap();
    assert!(last > 1800.0, "audio media time only reached {last} ms");
    assert!(r.errors().is_empty());
}

#[test]
fn out_of_range_speed_is_rejected_and_the_speed_kept() {
    let r = rig();
    let _s = r.open(Sample::AvH264);
    r.player.send(Command::SetSpeed(2.0));
    r.player.send(Command::SetSpeed(5.0));
    r.player.send(Command::SetSpeed(f64::NAN));
    r.player.send(Command::SetSpeed(0.1));
    assert!(r.log.wait_for(3, Duration::from_secs(5), |e| {
        matches!(e, Event::Error(MessageKey::PlayerBadSpeed))
    }));
    let start = Instant::now();
    r.player.send(Command::Play);
    sleep(Duration::from_millis(1000));
    let ratio = millis(r.clock.now()) / (start.elapsed().as_secs_f64() * 1000.0);
    assert!((1.8..=2.2).contains(&ratio), "speed not kept: {ratio}");
}

#[test]
fn audio_track_switch_changes_the_tone_without_stopping_video() {
    let r = rig();
    let _s = r.open(Sample::TwoAudio);
    r.player.send(Command::Play);
    r.wait_consumed(0, RATE * 2);
    let before = consumed_after(&r.backend, 0);
    let tail = &before[before.len() - RATE / 2 * 2..];
    assert_eq!(dominant(tail), 220.0);
    let entries = r.backend.log().len();
    let frames_before = r.sink.len();
    r.player.send(Command::SetAudioTrack(1));
    sleep(Duration::from_millis(1000));
    let after = consumed_after(&r.backend, entries);
    let skip = RATE * 100 / 1000 * 2;
    let window = &after[skip..skip + RATE * 200 / 1000 * 2];
    assert_eq!(dominant(window), 880.0);
    assert!(r.sink.len() >= frames_before + 20, "video stalled");
    let frames = r.sink.frames();
    for w in frames.windows(2) {
        assert!(w[1].pts > w[0].pts, "video went back or repeated");
    }
    assert!(r.errors().is_empty(), "{:?}", r.errors());
    assert_eq!(r.clock.mode(), ClockMode::Audio);
}

#[test]
fn unknown_audio_track_is_an_error_and_keeps_the_current_one() {
    let r = rig();
    let _s = r.open(Sample::TwoAudio);
    r.player.send(Command::Play);
    r.wait_clock(400.0);
    r.player.send(Command::SetAudioTrack(7));
    assert!(r.log.wait_for(1, Duration::from_secs(5), |e| {
        matches!(e, Event::Error(MessageKey::PlayerBadAudioTrack))
    }));
    let entries = r.backend.log().len();
    r.wait_consumed(entries, RATE * 2);
    let after = consumed_after(&r.backend, entries);
    assert_eq!(dominant(&after[RATE..RATE * 2]), 220.0);
}

#[test]
fn lost_device_keeps_playing_and_a_later_reopen_restores_the_audio_clock() {
    let r = rig();
    let _s = r.open(Sample::AvH264);
    r.player.send(Command::SetAudioSettings(chosen()));
    r.player.send(Command::Play);
    r.wait_clock(500.0);
    r.backend.lose_device();
    assert!(
        wait_until(Duration::from_secs(10), || {
            r.clock.mode() == ClockMode::System
                && r.log.notices() == vec![MessageKey::PlayerAudioDeviceLost]
        }),
        "device loss not reported, notices {:?}",
        r.log.notices()
    );
    let before = r.sink.len();
    sleep(Duration::from_millis(800));
    assert!(r.sink.len() >= before + 15, "playback stalled");
    for f in r.sink.frames().iter().skip(1) {
        let d = (millis(f.pts) - millis(f.clock)).abs();
        assert!(d < 40.0, "frame off by {d} ms");
    }
    let reopened_at = r.backend.log().len();
    r.player
        .send(Command::SetAudioSettings(AudioSettings::default()));
    assert!(
        wait_until(Duration::from_secs(10), || {
            r.clock.mode() == ClockMode::Audio
        }),
        "audio clock not restored"
    );
    assert_eq!(r.log.notices().len(), 1);
    assert!(
        wait_until(Duration::from_secs(10), || {
            r.backend.log()[reopened_at..]
                .iter()
                .any(|e| e.media_time.is_some())
        }),
        "no audio after reopen"
    );
    assert!(r.errors().is_empty(), "{:?}", r.errors());
}

#[test]
fn changing_the_sample_rate_keeps_the_av_offset_small() {
    let r = rig();
    let _s = r.open(Sample::AvH264);
    r.player.send(Command::Play);
    r.wait_clock(700.0);
    let mut samples = Vec::new();
    let started = Instant::now();
    r.player.send(Command::SetAudioSettings(AudioSettings {
        sample_rate: Some(44_100),
        ..AudioSettings::default()
    }));
    while started.elapsed() < Duration::from_millis(1200) {
        samples.push((Instant::now(), millis(r.clock.now())));
        sleep(Duration::from_millis(10));
    }
    for w in samples.windows(2) {
        let wall = w[1].0.duration_since(w[0].0).as_secs_f64() * 1000.0;
        let jump = (w[1].1 - w[0].1 - wall).abs();
        assert!(jump < 40.0, "clock jumped {jump} ms");
    }
    for f in r.sink.frames().iter().skip(1) {
        let d = (millis(f.pts) - millis(f.clock)).abs();
        assert!(d < 40.0, "frame off by {d} ms");
    }
    let log = r.backend.log();
    let last = log.iter().rev().find(|e| e.media_time.is_some()).unwrap();
    let audio_ms = millis(last.media_time.unwrap());
    let clock_ms = millis(r.clock.now());
    assert!(
        (clock_ms - audio_ms).abs() < 400.0 && clock_ms > 1800.0,
        "audio {audio_ms} clock {clock_ms}"
    );
    assert_eq!(r.clock.mode(), ClockMode::Audio);
    assert!(r.errors().is_empty(), "{:?}", r.errors());
}

#[test]
fn mute_silences_the_samples_without_stopping_progress() {
    let r = rig();
    let _s = r.open(Sample::AvH264);
    r.player.send(Command::Play);
    r.wait_clock(500.0);
    r.player.send(Command::SetMuted(true));
    sleep(Duration::from_millis(200));
    let entries = r.backend.log().len();
    let at = millis(r.clock.now());
    sleep(Duration::from_millis(800));
    let quiet = consumed_after(&r.backend, entries);
    assert!(quiet.len() > RATE, "too few samples");
    assert!(quiet.iter().all(|s| *s == 0.0), "audible while muted");
    assert!(millis(r.clock.now()) > at + 600.0);
    r.player.send(Command::SetMuted(false));
    let entries = r.backend.log().len();
    assert!(
        wait_until(Duration::from_secs(10), || {
            consumed_after(&r.backend, entries)
                .iter()
                .any(|s| s.abs() > 0.05)
        }),
        "still silent after unmuting"
    );
}

#[test]
fn nan_volume_is_ignored() {
    let r = rig();
    let _s = r.open(Sample::AvH264);
    r.player.send(Command::SetVolume(f32::NAN));
    r.player.send(Command::Play);
    assert!(
        wait_until(Duration::from_secs(10), || {
            consumed_after(&r.backend, 0).iter().any(|s| s.abs() > 0.05)
        }),
        "never audible"
    );
    let first = consumed_after(&r.backend, 0)
        .iter()
        .position(|s| s.abs() > 0.05)
        .unwrap();
    r.wait_consumed(0, first + RATE);
    let samples = consumed_after(&r.backend, 0);
    assert!(samples.iter().all(|s| !s.is_nan()));
    assert!(samples.iter().any(|s| s.abs() > 0.05));
}

#[test]
fn speed_persists_across_a_seek_and_audio_keeps_its_pitch() {
    let r = rig();
    let _s = r.open(Sample::AvH264);
    r.player.send(Command::SetSpeed(2.0));
    r.player.send(Command::Play);
    r.wait_clock(800.0);
    let frames_before = r.sink.len();
    r.player.send(Command::Seek {
        target: support::ms(1500),
        scrub: false,
    });
    assert!(
        wait_until(Duration::from_secs(10), || {
            r.sink.frames()[frames_before..]
                .iter()
                .any(|f| (1480.0..=1520.0).contains(&millis(f.pts)))
        }),
        "the seek's own frame never arrived"
    );
    r.wait_clock(1500.0);
    let entries = r.backend.log().len();
    let t0 = Instant::now();
    let c0 = millis(r.clock.now());
    sleep(Duration::from_millis(1000));
    let ratio = (millis(r.clock.now()) - c0) / (t0.elapsed().as_secs_f64() * 1000.0);
    assert!(
        (1.8..=2.2).contains(&ratio),
        "speed lost after seek: {ratio}"
    );
    let after = consumed_after(&r.backend, entries);
    assert!(after.len() > RATE, "too little audio after the seek");
    let powers = [220.0, 440.0, 880.0].map(|f| goertzel(&after, 2, RATE, f));
    assert!(powers[1] > powers[0] * 5.0 && powers[1] > powers[2] * 5.0);
    assert!(r.errors().is_empty(), "{:?}", r.errors());
}

#[test]
fn audio_track_survives_a_scrub_and_is_heard_after_the_exact_seek() {
    let r = rig();
    let _s = r.open(Sample::TwoAudio);
    r.player.send(Command::Play);
    r.wait_clock(500.0);
    r.player.send(Command::SetAudioTrack(1));
    sleep(Duration::from_millis(300));
    r.player.send(Command::Seek {
        target: support::ms(2500),
        scrub: true,
    });
    sleep(Duration::from_millis(200));
    let at = r.backend.log().len();
    sleep(Duration::from_millis(400));
    assert!(
        r.backend.log()[at..].iter().all(|e| e.media_time.is_none()),
        "audio rendered while scrubbing"
    );
    r.player.send(Command::Seek {
        target: support::ms(2500),
        scrub: false,
    });
    sleep(Duration::from_millis(200));
    let entries = r.backend.log().len();
    r.wait_consumed(entries, RATE / 2 + 1);
    let after = consumed_after(&r.backend, entries);
    assert!(after.len() > RATE / 2, "no audio after the exact seek");
    assert_eq!(dominant(&after[..RATE / 2]), 880.0);
    assert!(r.errors().is_empty(), "{:?}", r.errors());
}

#[test]
fn track_chosen_right_before_an_exact_seek_is_not_lost() {
    let r = rig();
    let _s = r.open(Sample::TwoAudio);
    r.player.send(Command::Play);
    r.wait_clock(300.0);
    r.player.send(Command::SetAudioTrack(1));
    r.exact(2000);
    r.assert_tone(880.0);
    assert!(r.errors().is_empty(), "{:?}", r.errors());
}

#[test]
fn track_chosen_right_before_a_scrub_and_exact_seek_is_not_lost() {
    let r = rig();
    let _s = r.open(Sample::TwoAudio);
    r.player.send(Command::Play);
    r.wait_clock(300.0);
    r.player.send(Command::SetAudioTrack(1));
    r.player.send(Command::Seek {
        target: support::ms(2500),
        scrub: true,
    });
    sleep(Duration::from_millis(200));
    r.exact(2500);
    r.assert_tone(880.0);
}

#[test]
fn back_to_back_track_changes_end_on_the_last_one() {
    let r = rig();
    let _s = r.open(Sample::TwoAudio);
    r.player.send(Command::Play);
    r.wait_clock(300.0);
    r.player.send(Command::SetAudioTrack(1));
    r.player.send(Command::SetAudioTrack(0));
    r.assert_tone(220.0);
    r.player.send(Command::SetAudioTrack(0));
    r.player.send(Command::SetAudioTrack(1));
    r.assert_tone(880.0);
}

#[test]
fn track_chosen_right_after_a_seek_is_applied() {
    let r = rig();
    let _s = r.open(Sample::TwoAudio);
    r.player.send(Command::Play);
    r.wait_clock(300.0);
    r.exact(1500);
    r.player.send(Command::SetAudioTrack(1));
    r.assert_tone(880.0);
}

#[test]
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", windows)),
    ignore = "needs hardware decoding, which this platform lacks"
)]
fn hardware_override_applies_to_the_next_open_only() {
    #[cfg(target_os = "linux")]
    if !samples::register_renderer(true) {
        eprintln!("SKIPPED hardware_override_applies_to_the_next_open_only: no VAAPI device");
        return;
    }
    let r = rig();
    r.player.send(Command::SetHardwareDecode(false));
    let _a = r.open_with(Sample::AvH264, true);
    assert!(
        wait_until(Duration::from_secs(10), || r.sink.len() >= 1),
        "no frame after the first open"
    );
    let frames = r.sink.frames();
    assert!(!frames.is_empty());
    assert!(
        frames.iter().all(|f| f.height.is_some()),
        "override ignored"
    );
    let before = r.sink.len();
    let _b = r.open_with(Sample::AvH264, true);
    assert!(
        wait_until(Duration::from_secs(10), || r.sink.len() > before),
        "no frame after the second open"
    );
    let frames = r.sink.frames();
    assert!(frames.len() > before);
    assert!(
        frames[before..].iter().any(|f| f.height.is_none()),
        "override still shadows PlayerSettings"
    );
}

#[test]
fn unmuting_during_a_scrub_keeps_the_device_silent() {
    let r = rig();
    let _s = r.open(Sample::AvH264);
    r.player.send(Command::SetMuted(true));
    r.player.send(Command::Play);
    assert!(wait_until(Duration::from_secs(10), || r.sink.len() >= 3));
    r.player.send(Command::Seek {
        target: support::ms(2500),
        scrub: true,
    });
    sleep(Duration::from_millis(200));
    r.player.send(Command::SetMuted(false));
    sleep(Duration::from_millis(200));
    let at = r.backend.log().len();
    sleep(Duration::from_millis(400));
    let log = r.backend.log();
    assert!(
        log[at..]
            .iter()
            .all(|e| e.samples.iter().all(|s| *s == 0.0)),
        "audible while scrubbing"
    );
    r.exact(2500);
    assert!(
        wait_until(Duration::from_secs(10), || {
            consumed_after(&r.backend, at)
                .iter()
                .any(|s| s.abs() > 0.05)
        }),
        "silent after the exact seek"
    );
}

#[test]
fn a_rewind_after_the_end_does_not_end_the_video_twice() {
    let r = rig();
    let _s = r.open(Sample::TwoAudio);
    r.player.send(Command::SetSpeed(4.0));
    r.player.send(Command::Play);
    assert!(
        r.log
            .wait_for(1, Duration::from_secs(8), |e| matches!(e, Event::Ended))
    );
    sleep(Duration::from_millis(200));
    let frames = r.sink.len();
    r.player.send(Command::SetAudioTrack(1));
    sleep(Duration::from_millis(800));
    assert_eq!(r.log.count(|e| matches!(e, Event::Ended)), 1);
    assert_eq!(r.sink.len(), frames, "video re-presented after the rewind");
    assert!(r.errors().is_empty(), "{:?}", r.errors());
}

#[test]
fn interleaved_speed_device_and_seek_commands_never_stick_the_clock() {
    let r = rig();
    let _s = r.open(Sample::AvH264);
    r.player.send(Command::Play);
    let mut x: u64 = 0x2545_F491_4F6C_DD1D;
    for _ in 0..60 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        match x % 5 {
            0 => r.player.send(Command::SetSpeed(if x.is_multiple_of(2) {
                2.0
            } else {
                1.0
            })),
            1 => r.player.send(Command::SetAudioSettings(AudioSettings {
                sample_rate: Some(if x.is_multiple_of(2) { 44_100 } else { 48_000 }),
                ..AudioSettings::default()
            })),
            2 => r.exact((x % 4000) as i64),
            3 => r.player.send(Command::Seek {
                target: support::ms((x % 4000) as i64),
                scrub: true,
            }),
            _ => r.player.send(Command::SetSpeed(0.5)),
        }
        sleep(Duration::from_millis(x % 12));
    }
    sleep(Duration::from_millis(300));
    r.player.send(Command::SetSpeed(1.0));
    r.exact(1000);
    sleep(Duration::from_millis(500));
    let n = r.sink.len();
    let c = millis(r.clock.now());
    sleep(Duration::from_millis(1000));
    assert!(r.sink.len() >= n + 15, "frames stopped");
    assert!(millis(r.clock.now()) > c + 800.0, "clock stuck");
    assert_eq!(r.clock.mode(), ClockMode::Audio);
}

#[test]
fn a_device_reopened_during_a_scrub_stays_muted() {
    let r = rig();
    let _s = r.open(Sample::AvH264);
    r.player.send(Command::Play);
    r.player.send(Command::Seek {
        target: support::ms(2500),
        scrub: true,
    });
    r.player
        .send(Command::SetAudioSettings(AudioSettings::default()));
    sleep(Duration::from_millis(200));
    assert_eq!(r.backend.mute_calls().last(), Some(&true));
}

/// A device another program holds, and a count of how often it is open.
struct BusyDevice(
    SharedNull,
    Arc<std::sync::atomic::AtomicIsize>,
    Arc<std::sync::atomic::AtomicIsize>,
);

impl AudioBackend for BusyDevice {
    fn open(
        &mut self,
        settings: &AudioSettings,
        feed: AudioFeed,
    ) -> Result<OpenedAudio, MessageKey> {
        let mut opened = self.0.open(settings, feed)?;
        if settings.exclusive {
            opened.fallback = Some(MessageKey::AudioExclusiveBusy);
        }
        self.1.store(1, Ordering::SeqCst);
        self.2.fetch_add(1, Ordering::SeqCst);
        Ok(opened)
    }

    fn set_volume(&mut self, v: f32) {
        self.0.set_volume(v);
    }

    fn set_muted(&mut self, muted: bool) {
        self.0.set_muted(muted);
    }

    fn close(&mut self) {
        self.1.store(0, Ordering::SeqCst);
        self.0.close();
    }
}

fn busy_rig() -> (
    Rig,
    Arc<std::sync::atomic::AtomicIsize>,
    Arc<std::sync::atomic::AtomicIsize>,
) {
    let backend = SharedNull::new();
    let held = Arc::new(std::sync::atomic::AtomicIsize::new(0));
    let opens = Arc::new(std::sync::atomic::AtomicIsize::new(0));
    let boxed: Box<dyn AudioBackend> =
        Box::new(BusyDevice(backend.clone(), held.clone(), opens.clone()));
    let sink = RecordingSink::new();
    let log = EventLog::default();
    let player = Player::new(sink.clone(), boxed, log.callback());
    let clock = player.clock();
    sink.attach(clock.clone());
    let rig = Rig {
        player,
        sink,
        log,
        clock,
        backend,
    };
    (rig, held, opens)
}

#[test]
fn falling_back_to_the_mixer_is_announced() {
    let (r, _, _) = busy_rig();
    let _s = r.open(Sample::AvH264);
    assert_eq!(r.log.notices(), vec![]);
    r.player.send(Command::SetAudioSettings(AudioSettings {
        exclusive: true,
        ..AudioSettings::default()
    }));
    assert!(r.log.wait_for(1, Duration::from_secs(5), |e| {
        matches!(e, Event::Notice(MessageKey::AudioExclusiveBusy))
    }));
}

#[test]
fn a_suspended_device_is_closed_until_resumed() {
    let (r, held, _) = busy_rig();
    let _s = r.open(Sample::AvH264);
    assert_eq!(held.load(Ordering::SeqCst), 1);
    r.player.send(Command::SuspendAudio);
    assert!(
        wait_until(Duration::from_secs(10), || {
            held.load(Ordering::SeqCst) == 0 && r.clock.mode() == ClockMode::System
        }),
        "device not released on suspend"
    );
    // Settings applied meanwhile wait for the device to be free again.
    r.player
        .send(Command::SetAudioSettings(AudioSettings::default()));
    sleep(Duration::from_millis(200));
    assert_eq!(held.load(Ordering::SeqCst), 0);
    r.player.send(Command::ResumeAudio);
    assert!(
        wait_until(Duration::from_secs(10), || {
            held.load(Ordering::SeqCst) == 1 && r.clock.mode() == ClockMode::Audio
        }),
        "device not retaken on resume"
    );
    assert_eq!(r.log.notices(), vec![]);
    assert!(r.errors().is_empty(), "{:?}", r.errors());
}

#[test]
fn unrelated_settings_updates_do_not_retake_an_exclusive_device() {
    let (r, _, opens) = busy_rig();
    let _s = r.open(Sample::AvH264);
    let exclusive = AudioSettings {
        exclusive: true,
        ..AudioSettings::default()
    };
    for _ in 0..3 {
        r.player.send(Command::SetAudioSettings(exclusive.clone()));
    }
    sleep(Duration::from_millis(400));
    assert_eq!(opens.load(Ordering::SeqCst), 2);
}

/// Waits for the system in `open` until it is interrupted.
struct StuckBackend(Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>);

impl AudioBackend for StuckBackend {
    fn open(&mut self, _: &AudioSettings, _: AudioFeed) -> Result<OpenedAudio, MessageKey> {
        let (interrupted, changed) = &*self.0;
        let guard = interrupted.lock().unwrap();
        drop(changed.wait_while(guard, |done| !*done).unwrap());
        Err(MessageKey::AudioOpenFailed)
    }

    fn set_volume(&mut self, _: f32) {}

    fn set_muted(&mut self, _: bool) {}

    fn close(&mut self) {}

    fn interrupter(&self) -> Interrupter {
        let state = self.0.clone();
        Box::new(move || {
            *state.0.lock().unwrap() = true;
            state.1.notify_all();
        })
    }
}

#[test]
fn dropping_the_player_does_not_wait_for_a_device_that_hangs() {
    let s = generate(Sample::AvH264);
    let player = Player::new(
        RecordingSink::new(),
        Box::new(StuckBackend(Arc::default())),
        EventLog::default().callback(),
    );
    player.send(Command::Open {
        clips: vec![s.path.clone()],
        settings: PlayerSettings::default(),
    });
    sleep(Duration::from_millis(500));
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        drop(player);
        tx.send(()).unwrap();
    });
    assert!(rx.recv_timeout(Duration::from_secs(5)).is_ok());
}

/// Codecs with an encoder delay, against flac without one.
#[test]
fn sound_is_played_at_its_time_in_every_codec() {
    let noise = samples::Noise::new();
    let mut wrong = Vec::new();
    for (codec, containers) in [
        ("flac", ["mp4", "mkv"]),
        ("aac", ["mp4", "mkv"]),
        ("libmp3lame", ["mp4", "mkv"]),
        ("libopus", ["mp4", "mkv"]),
        ("ac3", ["mp4", "mkv"]),
        ("pcm_s16le", ["avi", "mkv"]),
    ] {
        for container in containers {
            let r = rig();
            r.player.send(Command::Open {
                clips: vec![noise.clip(codec, container)],
                settings: PlayerSettings::default(),
            });
            assert!(r.log.wait_for(1, Duration::from_secs(10), |e| {
                matches!(e, Event::Opened(_))
            }));
            r.player.send(Command::Play);
            for (what, seek) in [("open", None), ("seek", Some(5000)), ("start", Some(0))] {
                let before = r.backend.log().len();
                if let Some(at) = seek {
                    r.exact(at);
                }
                let from = (seek.unwrap_or(0) + 300) as f64;
                let late = || {
                    let log = r.backend.log();
                    let played: Vec<_> = log[before..]
                        .iter()
                        .filter_map(|e| Some((millis(e.media_time?), &e.samples)))
                        .skip_while(|(at, _)| !(from..from + 1000.0).contains(at))
                        .collect();
                    let at = played.first()?.0;
                    let left: Vec<f32> = (played.iter())
                        .flat_map(|(_, s)| s.iter().step_by(2).copied())
                        .collect();
                    (left.len() > RATE / 4).then(|| noise.late_ms(&left, at / 1000.0))
                };
                assert!(
                    wait_until(Duration::from_secs(10), || late().is_some()),
                    "{codec} {container} {what}: nothing played"
                );
                let late = late().unwrap();
                println!("{codec} {container} {what}: {late:+.2} ms");
                if late.abs() > 1.05 {
                    wrong.push((codec, container, what, late));
                }
            }
            assert!(r.errors().is_empty(), "{:?}", r.errors());
        }
    }
    assert!(wrong.is_empty(), "late by ms: {wrong:?}");
}

/// Outputs that come and go: every open is a device of its own.
#[derive(Clone, Default)]
struct Outputs(Arc<std::sync::Mutex<OutputsState>>);

#[derive(Default)]
struct OutputsState {
    opened: Vec<NullBackend>,
    /// Nothing is left to open.
    none: bool,
    /// Defaults that cannot be opened.
    broken: Vec<&'static str>,
    /// What the last open left behind when it failed.
    listening: Option<NullBackend>,
    /// Counts the opens that failed.
    failed: usize,
    /// What the next device runs at.
    rate: Option<u32>,
    /// The next devices are gone before they take any sound.
    stillborn: bool,
    /// The next open reports the loss of the device before it, as a late listener would.
    late_loss: bool,
    /// What the system default is called, and what it was at each open.
    default: &'static str,
    opened_on: Vec<&'static str>,
    /// The default moves again while the next device is being opened.
    moves_during_open: Option<&'static str>,
    /// Every next device reports a moved default before it asks for sound.
    moves_on_open: bool,
    /// The next device reports a default the user picked before it asks for sound.
    picked_on_open: Option<&'static str>,
    /// Taking a device can move the default, as a hog does.
    moves_itself: bool,
    /// The next open fails, and the default moves there while it runs.
    fails_moving_to: Option<&'static str>,
    /// The next open waits here twice: once it runs, and before it ends.
    held: Option<Arc<std::sync::Barrier>>,
    /// Kept from device to device, as the real backend does.
    volume: Option<f32>,
    muted: bool,
}

impl Outputs {
    fn state(&self) -> std::sync::MutexGuard<'_, OutputsState> {
        self.0.lock().unwrap()
    }

    fn opens(&self) -> usize {
        self.state().opened.len()
    }

    /// The user picks another system default; the old device stays.
    fn switch_default(&self, to: &'static str) {
        let mut state = self.state();
        state.default = to;
        let last = state.listening.as_ref().or(state.opened.last());
        last.unwrap().move_default();
    }

    fn fails(&self) -> usize {
        self.state().failed
    }

    /// The default the last device was opened on.
    fn on(&self) -> &'static str {
        self.state().opened_on.last().copied().unwrap_or_default()
    }

    fn lose(&self) {
        self.state().opened.last().unwrap().lose_device();
    }

    /// What the device opened last has consumed.
    fn log(&self) -> Vec<NullEntry> {
        self.state().opened.last().map_or(Vec::new(), |d| d.log())
    }

    fn heard(&self) -> Vec<f32> {
        (self.log().into_iter())
            .filter(|e| e.media_time.is_some())
            .flat_map(|e| e.samples)
            .collect()
    }
}

impl AudioBackend for Outputs {
    fn open(
        &mut self,
        settings: &AudioSettings,
        feed: AudioFeed,
    ) -> Result<OpenedAudio, MessageKey> {
        let held = self.state().held.take();
        if let Some(held) = held {
            held.wait();
            held.wait();
        }
        let mut state = self.state();
        state.listening = None;
        let on = state.default;
        if state.none || (settings.device.is_none() && state.broken.contains(&on)) {
            let mut device = NullBackend::new();
            device.fail_on_open();
            if state.moves_itself {
                device.moves_default_itself();
            }
            let failed = device.open(settings, feed);
            state.listening = Some(device);
            state.failed += 1;
            return failed;
        }
        if std::mem::take(&mut state.late_loss) {
            state.opened.last().unwrap().lose_device();
        }
        if let Some(to) = state.fails_moving_to.take() {
            state.default = to;
            let mut gone = NullBackend::new();
            gone.move_on_open();
            gone.fail_on_open();
            return gone.open(settings, feed);
        }
        let mut device = NullBackend::new();
        let picked = state.picked_on_open.take();
        if let Some(to) = picked {
            state.default = to;
        }
        if state.moves_on_open || picked.is_some() {
            device.move_on_open();
        }
        if state.moves_itself {
            device.moves_default_itself();
        }
        device.set_volume(state.volume.unwrap_or(1.0));
        device.set_muted(state.muted);
        if state.stillborn {
            device.lose_on_open();
        }
        let opened = device.open(
            &AudioSettings {
                sample_rate: state.rate,
                ..settings.clone()
            },
            feed,
        );
        let on = state.default;
        state.opened_on.push(on);
        if let Some(to) = state.moves_during_open.take() {
            state.default = to;
            device.move_default();
        }
        state.opened.push(device);
        opened
    }

    fn set_volume(&mut self, v: f32) {
        let mut state = self.state();
        state.volume = Some(v);
        if let Some(d) = state.opened.last_mut() {
            d.set_volume(v);
        }
    }

    fn set_muted(&mut self, muted: bool) {
        let mut state = self.state();
        state.muted = muted;
        if let Some(d) = state.opened.last_mut() {
            d.set_muted(muted);
        }
    }

    fn close(&mut self) {
        let mut state = self.state();
        if let Some(d) = state.opened.last_mut() {
            d.close();
        }
        if let Some(d) = &mut state.listening {
            d.close();
        }
    }
}

struct Switching {
    r: Rig,
    out: Outputs,
    _s: samples::Generated,
}

fn switching(sample: Sample) -> Switching {
    switching_on(sample, Outputs::default())
}

fn switching_on(sample: Sample, out: Outputs) -> Switching {
    let sink = RecordingSink::new();
    let log = EventLog::default();
    let player = Player::new(sink.clone(), Box::new(out.clone()), log.callback());
    let clock = player.clock();
    sink.attach(clock.clone());
    let r = Rig {
        player,
        sink,
        log,
        clock,
        backend: SharedNull::new(),
    };
    let s = r.open(sample);
    Switching { r, out, _s: s }
}

impl Switching {
    fn play_to(&self, at_ms: f64) {
        self.r.player.send(Command::Play);
        self.r.wait_clock(at_ms);
    }

    /// The device number `n` is open and has played `ms` of sound.
    fn wait_device(&self, n: usize, ms: usize) {
        assert!(
            wait_until(Duration::from_secs(10), || {
                self.out.opens() == n && self.out.heard().len() >= RATE * ms / 1000 * 2
            }),
            "device {n} played nothing, {} opened, notices {:?}",
            self.out.opens(),
            self.r.log.notices()
        );
    }

    /// Sound and picture are where the clock is.
    fn assert_in_step(&self) {
        assert_eq!(self.r.clock.mode(), ClockMode::Audio);
        let from = self.r.sink.len();
        sleep(Duration::from_millis(500));
        let clock = millis(self.r.clock.now());
        let log = self.out.log();
        let audio = log.iter().rev().find_map(|e| e.media_time).unwrap();
        assert!(
            (millis(audio) - clock).abs() < 150.0 * self.r.clock.speed(),
            "audio {} clock {clock}",
            millis(audio)
        );
        let frames = self.r.sink.frames();
        assert!(frames.len() > from + 5, "video stalled");
        for f in &frames[from..] {
            let d = (millis(f.pts) - millis(f.clock)).abs();
            assert!(
                d < 40.0 * self.r.clock.speed().max(1.0),
                "frame off by {d} ms"
            );
        }
    }

    /// The default is on `to`, which cannot be opened, and that has been said.
    fn fall_silent(&self, to: &'static str) {
        self.out.state().broken.push(to);
        self.out.switch_default(to);
        let lost = vec![MessageKey::PlayerAudioDeviceLost];
        assert!(wait_until(Duration::from_secs(10), || {
            self.r.clock.mode() == ClockMode::System && self.r.log.notices() == lost
        }));
    }

    /// Nothing was said but that the output was lost, once.
    fn assert_said_once(&self) {
        assert_eq!(self.r.log.notices(), [MessageKey::PlayerAudioDeviceLost]);
        assert!(self.r.errors().is_empty(), "{:?}", self.r.errors());
    }

    fn wait_fails(&self, n: usize) {
        let failed = wait_until(Duration::from_secs(10), || self.out.fails() == n);
        assert!(failed, "{} opens failed", self.out.fails());
    }

    fn assert_silent_switch(&self) {
        assert_eq!(self.r.log.notices(), vec![]);
        assert!(self.r.errors().is_empty(), "{:?}", self.r.errors());
    }
}

fn chosen() -> AudioSettings {
    AudioSettings {
        device: Some("a chosen output".into()),
        ..AudioSettings::default()
    }
}

fn peak(samples: &[f32]) -> f32 {
    samples.iter().fold(0.0, |a, s| a.max(s.abs()))
}

#[test]
fn a_lost_default_output_moves_to_the_new_default_without_a_notice() {
    let t = switching(Sample::TwoAudio);
    t.r.player.send(Command::SetAudioTrack(1));
    t.r.player.send(Command::SetSpeed(2.0));
    t.r.player.send(Command::SetVolume(0.5));
    t.play_to(800.0);
    t.wait_device(1, 300);
    let started = Instant::now();
    let before = millis(t.r.clock.now());
    t.out.lose();
    t.wait_device(2, 500);
    let after = millis(t.r.clock.now());
    let most = before + started.elapsed().as_secs_f64() * 1000.0 * 2.0 + 500.0;
    assert!(after >= before && after < most, "{before} {after} {most}");
    let heard = t.out.heard();
    let tail = &heard[heard.len() - RATE * 300 / 1000 * 2..];
    assert_eq!(dominant(tail), 880.0, "the audio track was not kept");
    // The tone is at 1/8 of full scale: half volume stays under that, full volume does not.
    assert!((0.03..0.07).contains(&peak(tail)), "volume {}", peak(tail));
    assert_eq!(t.r.clock.speed(), 2.0);
    t.assert_in_step();
    t.assert_silent_switch();
}

#[test]
fn the_new_default_output_may_have_another_rate() {
    let t = switching(Sample::AvH264);
    t.play_to(700.0);
    t.out.state().rate = Some(44_100);
    t.out.lose();
    t.wait_device(2, 500);
    t.assert_in_step();
    t.assert_silent_switch();
}

#[test]
fn a_muted_player_stays_muted_on_the_new_default_output() {
    let t = switching(Sample::AvH264);
    t.r.player.send(Command::SetMuted(true));
    t.play_to(500.0);
    t.out.lose();
    t.wait_device(2, 300);
    assert_eq!(peak(&t.out.heard()), 0.0);
    t.assert_silent_switch();
}

#[test]
fn a_lost_default_output_with_no_successor_is_announced_once() {
    let t = switching(Sample::AvH264);
    t.play_to(500.0);
    t.out.state().none = true;
    t.out.lose();
    assert!(wait_until(Duration::from_secs(10), || {
        t.r.clock.mode() == ClockMode::System && !t.r.log.notices().is_empty()
    }));
    let before = t.r.sink.len();
    sleep(Duration::from_millis(600));
    assert!(t.r.sink.len() >= before + 10, "playback stalled");
    assert_eq!(t.r.log.notices(), vec![MessageKey::PlayerAudioDeviceLost]);
    assert!(t.r.errors().is_empty(), "{:?}", t.r.errors());
}

#[test]
fn an_output_lost_as_the_file_is_closed_is_not_announced() {
    let t = switching(Sample::AvH264);
    t.play_to(500.0);
    let held = Arc::new(std::sync::Barrier::new(2));
    t.out.state().none = true;
    t.out.state().held = Some(held.clone());
    t.out.lose();
    held.wait();
    t.r.player.send(Command::Close);
    held.wait();
    // The first answer comes after the failed open, the second after what the open reported.
    for _ in 0..2 {
        t.r.player.frame_on_screen();
    }
    sleep(Duration::from_millis(100));
    t.assert_silent_switch();
}

#[test]
fn a_lost_chosen_output_is_announced_and_not_replaced() {
    let t = switching(Sample::AvH264);
    t.r.player.send(Command::SetAudioSettings(chosen()));
    t.play_to(500.0);
    t.wait_device(2, 100);
    t.out.lose();
    assert!(wait_until(Duration::from_secs(10), || {
        t.r.clock.mode() == ClockMode::System && !t.r.log.notices().is_empty()
    }));
    sleep(Duration::from_millis(400));
    assert_eq!(t.out.opens(), 2);
    assert_eq!(t.r.log.notices(), vec![MessageKey::PlayerAudioDeviceLost]);
}

#[test]
fn a_default_output_lost_while_paused_is_replaced_and_plays_from_there() {
    let t = switching(Sample::AvH264);
    t.play_to(800.0);
    t.r.player.send(Command::Pause);
    sleep(Duration::from_millis(300));
    let at = millis(t.r.clock.now());
    t.out.lose();
    assert!(wait_until(Duration::from_secs(10), || t.out.opens() == 2));
    sleep(Duration::from_millis(400));
    assert_eq!(millis(t.r.clock.now()), at);
    assert_eq!(peak(&t.out.heard()), 0.0, "sound while paused");
    t.r.player.send(Command::Play);
    t.wait_device(2, 300);
    let first = t.out.log().iter().find_map(|e| e.media_time).unwrap();
    assert!((millis(first) - at).abs() < 150.0, "{at} {}", millis(first));
    t.assert_in_step();
    t.assert_silent_switch();
}

#[test]
fn a_default_output_lost_twice_in_a_row_is_replaced_twice() {
    let t = switching(Sample::AvH264);
    t.play_to(500.0);
    t.out.lose();
    t.wait_device(2, 20);
    t.out.lose();
    t.wait_device(3, 500);
    t.assert_in_step();
    t.assert_silent_switch();
}

#[test]
fn outputs_that_die_before_taking_any_sound_are_not_reopened_for_ever() {
    let t = switching(Sample::AvH264);
    t.play_to(500.0);
    t.out.state().stillborn = true;
    t.out.lose();
    assert!(wait_until(Duration::from_secs(10), || {
        !t.r.log.notices().is_empty()
    }));
    sleep(Duration::from_millis(400));
    assert_eq!(t.out.opens(), 2);
    assert_eq!(t.r.log.notices(), vec![MessageKey::PlayerAudioDeviceLost]);
    assert_eq!(t.r.clock.mode(), ClockMode::System);
}

#[test]
fn a_late_loss_of_an_earlier_output_is_ignored() {
    let t = switching(Sample::AvH264);
    t.play_to(500.0);
    t.out.state().late_loss = true;
    t.r.player
        .send(Command::SetAudioSettings(AudioSettings::default()));
    t.wait_device(2, 500);
    sleep(Duration::from_millis(300));
    assert_eq!(t.out.opens(), 2);
    t.assert_silent_switch();
}

#[test]
fn playback_follows_a_new_default_output_without_a_notice() {
    let t = switching(Sample::AvH264);
    t.play_to(700.0);
    t.out.state().rate = Some(44_100);
    t.out.switch_default("b");
    t.wait_device(2, 500);
    assert_eq!(t.out.on(), "b");
    t.assert_in_step();
    t.assert_silent_switch();
}

#[test]
fn several_changes_of_the_default_in_a_row_end_on_the_last() {
    let t = switching(Sample::AvH264);
    t.play_to(500.0);
    for to in ["b", "c", "d"] {
        t.out.switch_default(to);
    }
    assert!(wait_until(Duration::from_secs(10), || t.out.on() == "d"));
    sleep(Duration::from_millis(400));
    assert_eq!(t.out.on(), "d");
    assert!(t.out.opens() <= 4, "{}", t.out.opens());
    t.assert_in_step();
    t.assert_silent_switch();
}

#[test]
fn a_default_that_moves_while_it_is_being_opened_is_followed_too() {
    let t = switching(Sample::AvH264);
    t.play_to(500.0);
    t.out.state().moves_during_open = Some("c");
    t.out.switch_default("b");
    assert!(wait_until(Duration::from_secs(10), || t.out.on() == "c"));
    t.wait_device(3, 500);
    t.assert_in_step();
    t.assert_silent_switch();
}

/// Before the output has asked for any sound, unlike a loss.
#[test]
fn a_default_that_moves_right_after_opening_is_followed() {
    let t = switching(Sample::AvH264);
    t.out.state().moves_during_open = Some("b");
    t.r.player
        .send(Command::SetAudioSettings(AudioSettings::default()));
    assert!(wait_until(Duration::from_secs(10), || t.out.on() == "b"));
    t.play_to(500.0);
    t.assert_in_step();
    t.assert_silent_switch();
}

#[test]
fn a_chosen_output_never_moves() {
    let t = switching(Sample::AvH264);
    t.r.player.send(Command::SetAudioSettings(chosen()));
    t.play_to(500.0);
    t.wait_device(2, 100);
    t.out.switch_default("b");
    sleep(Duration::from_millis(400));
    assert_eq!(t.out.opens(), 2);
    t.assert_in_step();
    t.assert_silent_switch();
}

// The stand-in has no exclusive mode: this covers the setting only.
#[test]
fn the_exclusive_setting_does_not_stop_the_following() {
    let t = switching(Sample::AvH264);
    let exclusive = AudioSettings {
        exclusive: true,
        ..AudioSettings::default()
    };
    t.r.player.send(Command::SetAudioSettings(exclusive));
    t.play_to(500.0);
    t.wait_device(2, 100);
    t.out.switch_default("b");
    t.wait_device(3, 500);
    assert_eq!(t.out.on(), "b");
    t.assert_in_step();
    t.assert_silent_switch();
}

/// Exclusive mode, on its own output and playing; two devices opened.
fn exclusive_switching(moves_itself: bool) -> Switching {
    let t = switching(Sample::AvH264);
    t.out.state().moves_itself = moves_itself;
    let exclusive = AudioSettings {
        exclusive: true,
        ..AudioSettings::default()
    };
    t.r.player.send(Command::SetAudioSettings(exclusive));
    t.play_to(500.0);
    t.wait_device(2, 100);
    t
}

/// A rate change takes a while: the user can pick another one before the first sound.
#[test]
fn a_pick_made_while_the_new_default_is_being_taken_is_followed() {
    let t = exclusive_switching(true);
    t.out.state().picked_on_open = Some("d");
    t.out.switch_default("c");
    t.wait_device(4, 500);
    assert_eq!(t.out.on(), "d");
    t.assert_in_step();
    t.assert_silent_switch();
}

/// Hogging moves the default by itself, so following every report could go on for ever.
#[test]
fn an_output_opened_for_an_unasked_change_does_not_follow_another() {
    let t = exclusive_switching(true);
    t.out.state().moves_on_open = true;
    t.out.switch_default("b");
    t.wait_device(4, 500);
    sleep(Duration::from_millis(400));
    assert_eq!(t.out.opens(), 4);
    t.assert_in_step();
    // Once it plays, a change is the user's again.
    t.out.state().moves_on_open = false;
    t.out.switch_default("c");
    t.wait_device(5, 500);
    assert_eq!(t.out.on(), "c");
    t.assert_silent_switch();
}

#[test]
fn where_nothing_moves_the_default_by_itself_quick_picks_end_on_the_last() {
    let t = exclusive_switching(false);
    t.out.state().picked_on_open = Some("c");
    t.out.switch_default("b");
    t.wait_device(4, 500);
    assert_eq!(t.out.on(), "c");
    t.assert_in_step();
    t.assert_silent_switch();
}

#[test]
fn a_default_that_moves_during_a_failed_open_is_tried_without_a_notice() {
    let t = switching(Sample::AvH264);
    t.play_to(500.0);
    t.out.state().fails_moving_to = Some("c");
    t.out.switch_default("b");
    t.wait_device(2, 500);
    assert_eq!(t.out.on(), "c");
    t.assert_in_step();
    t.assert_silent_switch();
}

#[test]
fn a_successor_that_fails_while_the_default_moves_on_is_not_announced() {
    let t = switching(Sample::AvH264);
    t.play_to(500.0);
    t.out.state().fails_moving_to = Some("c");
    t.out.lose();
    t.wait_device(2, 500);
    assert_eq!(t.out.on(), "c");
    t.assert_in_step();
    t.assert_silent_switch();
}

#[test]
fn a_default_that_moves_while_a_file_fails_to_get_sound_is_tried() {
    let out = Outputs::default();
    out.state().fails_moving_to = Some("c");
    let t = switching_on(Sample::AvH264, out);
    t.play_to(500.0);
    t.wait_device(1, 500);
    assert_eq!(t.out.on(), "c");
    t.assert_in_step();
    t.assert_silent_switch();
}

#[test]
fn a_default_that_moves_while_paused_is_followed_and_plays_from_there() {
    let t = switching(Sample::AvH264);
    t.play_to(800.0);
    t.r.player.send(Command::Pause);
    sleep(Duration::from_millis(300));
    let at = millis(t.r.clock.now());
    t.out.switch_default("b");
    assert!(wait_until(Duration::from_secs(10), || t.out.opens() == 2));
    sleep(Duration::from_millis(400));
    assert_eq!(millis(t.r.clock.now()), at);
    assert_eq!(peak(&t.out.heard()), 0.0, "sound while paused");
    t.r.player.send(Command::Play);
    t.wait_device(2, 300);
    t.assert_in_step();
    t.assert_silent_switch();
}

#[test]
fn a_suspended_output_is_not_taken_back_by_a_change_of_the_default() {
    let t = switching(Sample::AvH264);
    t.play_to(500.0);
    t.r.player.send(Command::SuspendAudio);
    sleep(Duration::from_millis(200));
    t.out.switch_default("b");
    sleep(Duration::from_millis(300));
    assert_eq!(t.out.opens(), 1);
    t.r.player.send(Command::ResumeAudio);
    t.wait_device(2, 100);
    assert_eq!(t.out.on(), "b");
    t.assert_silent_switch();
}

#[test]
fn a_new_default_that_cannot_be_opened_is_announced_once() {
    let t = switching(Sample::AvH264);
    t.play_to(500.0);
    t.out.state().none = true;
    t.out.switch_default("b");
    t.out.switch_default("c");
    assert!(wait_until(Duration::from_secs(10), || {
        t.r.clock.mode() == ClockMode::System && !t.r.log.notices().is_empty()
    }));
    sleep(Duration::from_millis(300));
    assert_eq!(t.r.log.notices(), vec![MessageKey::PlayerAudioDeviceLost]);
}

#[test]
fn sound_comes_back_when_the_default_can_be_opened_again() {
    let t = switching(Sample::TwoAudio);
    t.r.player.send(Command::SetAudioTrack(1));
    t.r.player.send(Command::SetVolume(0.5));
    t.play_to(500.0);
    t.fall_silent("b");
    let before = millis(t.r.clock.now());
    sleep(Duration::from_millis(400));
    assert!(millis(t.r.clock.now()) > before + 200.0, "playback stalled");
    let at = millis(t.r.clock.now());
    t.out.switch_default("c");
    t.wait_device(2, 500);
    assert_eq!(t.out.on(), "c");
    let first = t.out.log().iter().find_map(|e| e.media_time).unwrap();
    assert!(millis(first) > at - 150.0, "{at} {}", millis(first));
    let heard = t.out.heard();
    let tail = &heard[heard.len() - RATE * 300 / 1000 * 2..];
    assert_eq!(dominant(tail), 880.0, "the audio track was not kept");
    assert!((0.03..0.07).contains(&peak(tail)), "volume {}", peak(tail));
    t.assert_in_step();
    t.assert_said_once();
    // A new loss is news again.
    t.out.switch_default("b");
    let twice = vec![MessageKey::PlayerAudioDeviceLost; 2];
    assert!(wait_until(Duration::from_secs(10), || {
        t.r.log.notices() == twice
    }));
}

#[test]
fn defaults_that_fail_one_after_the_other_are_announced_once() {
    for moves_itself in [false, true] {
        let t = switching(Sample::AvH264);
        t.out.state().moves_itself = moves_itself;
        t.play_to(500.0);
        t.out.state().broken = vec!["b", "c", "d"];
        t.fall_silent("b");
        t.wait_fails(1);
        for (n, to) in [(2, "c"), (3, "d"), (4, "b")] {
            t.out.switch_default(to);
            t.wait_fails(n);
        }
        t.out.switch_default("e");
        t.wait_device(2, 500);
        assert_eq!(t.out.on(), "e");
        t.assert_in_step();
        t.assert_said_once();
        assert_eq!(t.out.fails(), 4);
    }
}

#[test]
fn a_lost_output_without_a_successor_comes_back_with_the_next_default() {
    let t = switching(Sample::AvH264);
    t.play_to(500.0);
    t.out.state().none = true;
    t.out.lose();
    t.wait_fails(1);
    sleep(Duration::from_millis(200));
    t.out.state().none = false;
    t.out.switch_default("b");
    t.wait_device(2, 500);
    t.assert_in_step();
    t.assert_said_once();
}

#[test]
fn an_output_that_died_before_it_played_is_replaced_by_the_next_default() {
    let t = switching(Sample::AvH264);
    t.play_to(500.0);
    t.out.state().stillborn = true;
    t.out.lose();
    assert!(wait_until(Duration::from_secs(10), || {
        !t.r.log.notices().is_empty()
    }));
    assert_eq!(t.out.opens(), 2);
    t.out.state().stillborn = false;
    t.out.switch_default("b");
    t.wait_device(3, 500);
    t.assert_in_step();
    t.assert_said_once();
}

#[test]
fn defaults_that_die_before_they_play_are_no_news_while_it_is_silent() {
    let t = switching(Sample::AvH264);
    t.play_to(500.0);
    t.fall_silent("b");
    t.out.state().stillborn = true;
    for (n, to) in [(2, "c"), (3, "d")] {
        t.out.switch_default(to);
        assert!(wait_until(Duration::from_secs(10), || {
            t.out.opens() == n && t.r.clock.mode() == ClockMode::System
        }));
        t.r.player.frame_on_screen();
        sleep(Duration::from_millis(100));
        t.assert_said_once();
    }
    t.out.state().stillborn = false;
    t.out.switch_default("e");
    t.wait_device(4, 500);
    t.assert_in_step();
    t.assert_said_once();
    // It was heard, so losing it is news.
    t.out.state().none = true;
    t.out.lose();
    let twice = vec![MessageKey::PlayerAudioDeviceLost; 2];
    assert!(wait_until(Duration::from_secs(10), || {
        t.r.log.notices() == twice
    }));
}

#[test]
fn a_loss_is_news_again_for_new_settings_and_a_new_file() {
    let t = switching(Sample::AvH264);
    let said = |n: usize| {
        let all = vec![MessageKey::PlayerAudioDeviceLost; n];
        let done = wait_until(Duration::from_secs(10), || t.r.log.notices() == all);
        assert!(done, "{n}: {:?}", t.r.log.notices());
    };
    t.play_to(500.0);
    t.fall_silent("b");
    t.out.state().stillborn = true;
    t.r.player.send(Command::SetAudioSettings(chosen()));
    said(2);
    let _other = t.r.open(Sample::AvH264);
    said(3);
}

/// Resuming is no settings change.
#[test]
fn an_output_heard_before_a_suspend_is_missed_after_it() {
    let t = switching(Sample::AvH264);
    t.play_to(500.0);
    t.fall_silent("b");
    t.out.switch_default("c");
    t.wait_device(2, 300);
    t.r.player.send(Command::SuspendAudio);
    t.out.state().stillborn = true;
    t.r.player.send(Command::ResumeAudio);
    let twice = vec![MessageKey::PlayerAudioDeviceLost; 2];
    assert!(wait_until(Duration::from_secs(10), || {
        t.r.log.notices() == twice
    }));
}

#[test]
fn a_file_opened_without_sound_gets_it_with_the_next_default() {
    let out = Outputs::default();
    out.state().none = true;
    let t = switching_on(Sample::AvH264, out);
    t.play_to(500.0);
    assert!(wait_until(Duration::from_secs(10), || {
        !t.r.log.notices().is_empty()
    }));
    t.out.state().none = false;
    t.out.switch_default("b");
    t.wait_device(1, 500);
    t.assert_in_step();
    t.assert_said_once();
}

#[test]
fn a_closed_file_gets_no_output_back() {
    let t = switching(Sample::AvH264);
    t.play_to(500.0);
    t.fall_silent("b");
    t.r.player.send(Command::Close);
    t.r.player.frame_on_screen();
    t.out.switch_default("c");
    t.r.player.frame_on_screen();
    sleep(Duration::from_millis(200));
    assert_eq!(t.out.opens(), 1);
    t.assert_said_once();
}

#[test]
fn a_change_told_for_the_file_before_does_not_reopen_the_output() {
    let t = switching(Sample::AvH264);
    t.play_to(500.0);
    t.fall_silent("b");
    let stale = t.out.state().listening.take().unwrap();
    t.out.state().default = "c";
    let _other = t.r.open(Sample::TwoAudio);
    t.play_to(300.0);
    t.wait_device(2, 100);
    stale.move_default();
    sleep(Duration::from_millis(300));
    assert_eq!(t.out.opens(), 2);
    t.assert_in_step();
    t.assert_said_once();
}

#[test]
fn sound_comes_back_to_a_paused_file_when_it_plays_again() {
    let t = switching(Sample::AvH264);
    t.play_to(800.0);
    t.fall_silent("b");
    t.r.player.send(Command::Pause);
    sleep(Duration::from_millis(300));
    let at = millis(t.r.clock.now());
    t.out.switch_default("c");
    assert!(wait_until(Duration::from_secs(10), || t.out.opens() == 2));
    sleep(Duration::from_millis(400));
    assert_eq!(millis(t.r.clock.now()), at);
    assert_eq!(peak(&t.out.heard()), 0.0, "sound while paused");
    t.r.player.send(Command::Play);
    t.wait_device(2, 300);
    let first = t.out.log().iter().find_map(|e| e.media_time).unwrap();
    assert!((millis(first) - at).abs() < 150.0, "{at} {}", millis(first));
    t.assert_in_step();
    t.assert_said_once();
}

#[test]
fn a_suspended_player_does_not_take_the_new_default_until_resumed() {
    let t = switching(Sample::AvH264);
    t.play_to(500.0);
    t.fall_silent("b");
    t.r.player.send(Command::SuspendAudio);
    t.r.player.frame_on_screen();
    t.out.switch_default("c");
    sleep(Duration::from_millis(300));
    assert_eq!(t.out.opens(), 1);
    t.r.player.send(Command::ResumeAudio);
    t.wait_device(2, 100);
    assert_eq!(t.out.on(), "c");
    t.assert_said_once();
}

#[test]
fn a_chosen_output_that_fails_does_not_wait_for_the_default() {
    let t = switching(Sample::AvH264);
    t.play_to(500.0);
    t.out.state().none = true;
    t.r.player.send(Command::SetAudioSettings(chosen()));
    t.wait_fails(1);
    t.out.state().none = false;
    t.out.switch_default("b");
    sleep(Duration::from_millis(300));
    assert_eq!(t.out.opens(), 1);
    assert_eq!(t.r.clock.mode(), ClockMode::System);
}

/// One MKV with PCM tracks of the given channel counts, every channel an 880 Hz tone.
fn with_tracks(dir: &std::path::Path, name: &str, tracks: &[usize]) -> std::path::PathBuf {
    let path = dir.join(name);
    let mut cmd = std::process::Command::new(samples::ffmpeg());
    cmd.args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi"]);
    cmd.args(["-i", "testsrc2=size=160x90:rate=25:duration=3"]);
    for &n in tracks {
        let tones = vec!["0.5*sin(2*PI*880*t)"; n].join("|");
        cmd.args([
            "-f",
            "lavfi",
            "-i",
            &format!("aevalsrc={tones}:s=48000:d=3"),
        ]);
    }
    cmd.args(["-map", "0:v"]);
    for i in 1..=tracks.len() {
        cmd.args(["-map", &format!("{i}:a")]);
    }
    cmd.args([
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-c:a",
        "pcm_s16le",
    ]);
    assert!(cmd.arg(&path).status().unwrap().success());
    path
}

impl Rig {
    fn open_paths(&self, clips: Vec<std::path::PathBuf>) {
        let opened = self.log.count(|e| matches!(e, Event::Opened(_)));
        self.player.send(Command::Open {
            clips,
            settings: PlayerSettings {
                hardware_decode: false,
                ..PlayerSettings::default()
            },
        });
        assert!(self.log.wait_for(opened + 1, Duration::from_secs(10), |e| {
            matches!(e, Event::Opened(_))
        }));
    }

    fn wait_notices(&self, expected: &[MessageKey]) {
        assert!(
            wait_until(Duration::from_secs(10), || self.log.notices() == expected),
            "notices {:?}",
            self.log.notices()
        );
    }
}

const NINE: MessageKey = MessageKey::PlayerAudioUnplayable { channels: 9 };

#[test]
fn an_unplayable_track_is_reported_once_and_a_playable_one_is_still_heard() {
    let dir = tempfile::tempdir().unwrap();
    let path = with_tracks(dir.path(), "nine.mkv", &[9, 2]);
    let r = rig();
    r.open_paths(vec![path.clone()]);
    r.wait_notices(&[NINE]);
    r.player.send(Command::Play);
    r.wait_clock(500.0);
    assert!(r.sink.len() >= 8, "video stalled");
    r.player.send(Command::SetAudioTrack(1));
    assert!(
        wait_until(Duration::from_secs(10), || {
            consumed_after(&r.backend, 0).iter().any(|s| s.abs() > 0.3)
        }),
        "the stereo track was never heard"
    );
    r.player.send(Command::SetAudioTrack(0));
    r.player
        .send(Command::SetAudioSettings(AudioSettings::default()));
    r.exact(0);
    r.wait_clock(700.0);
    assert_eq!(r.log.notices(), vec![NINE]);
    assert!(r.errors().is_empty(), "{:?}", r.errors());
    r.open_paths(vec![path]);
    r.wait_notices(&[NINE, NINE]);
}

#[test]
fn an_unplayable_track_of_a_later_clip_is_reported_and_playable_counts_are_not() {
    let dir = tempfile::tempdir().unwrap();
    let ten = with_tracks(dir.path(), "ten.mkv", &[10]);
    let nine = with_tracks(dir.path(), "nine.mkv", &[9]);
    let r = rig();
    r.open_paths(vec![ten.clone()]);
    r.player.send(Command::Play);
    r.wait_clock(500.0);
    assert!(consumed_after(&r.backend, 0).iter().any(|s| s.abs() > 0.3));
    assert_eq!(r.log.notices(), vec![]);
    r.open_paths(vec![ten, nine]);
    r.player.send(Command::Play);
    r.wait_clock(2500.0);
    r.wait_notices(&[NINE]);
    r.wait_clock(3500.0);
    assert!(r.errors().is_empty(), "{:?}", r.errors());
}
