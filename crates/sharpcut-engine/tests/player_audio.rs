#[path = "../../sharpcut-media/tests/support/mod.rs"]
mod samples;
mod support;

use std::f64::consts::PI;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::sleep;
use std::time::{Duration, Instant};

use samples::{Sample, generate};
use sharpcut_engine::audio::{AudioBackend, AudioFeed, AudioSettings, OpenedAudio};
use sharpcut_engine::messages::MessageKey;
use sharpcut_engine::player::{Command, Event, Player, PlayerSettings};
use sharpcut_engine::{ClockMode, PlaybackClock};
use support::{EventLog, RecordingSink, SharedNull, millis};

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
    sleep(Duration::from_millis(500));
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
    sleep(Duration::from_millis(1200));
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
    sleep(Duration::from_millis(500));
    r.player.send(Command::SetAudioTrack(7));
    assert!(r.log.wait_for(1, Duration::from_secs(5), |e| {
        matches!(e, Event::Error(MessageKey::PlayerBadAudioTrack))
    }));
    let entries = r.backend.log().len();
    sleep(Duration::from_millis(1200));
    let after = consumed_after(&r.backend, entries);
    assert_eq!(dominant(&after[RATE..RATE * 2]), 220.0);
}

#[test]
fn lost_device_keeps_playing_and_a_later_reopen_restores_the_audio_clock() {
    let r = rig();
    let _s = r.open(Sample::AvH264);
    r.player.send(Command::Play);
    sleep(Duration::from_millis(600));
    r.backend.lose_device();
    sleep(Duration::from_millis(200));
    assert_eq!(r.clock.mode(), ClockMode::System);
    assert_eq!(r.log.notices(), vec![MessageKey::PlayerAudioDeviceLost]);
    let before = r.sink.len();
    sleep(Duration::from_millis(800));
    assert!(r.sink.len() >= before + 15, "playback stalled");
    for f in r.sink.frames().iter().skip(1) {
        let d = (millis(f.pts) - millis(f.clock)).abs();
        assert!(d < 40.0, "frame off by {d} ms");
    }
    r.player
        .send(Command::SetAudioSettings(AudioSettings::default()));
    sleep(Duration::from_millis(600));
    assert_eq!(r.clock.mode(), ClockMode::Audio);
    assert_eq!(r.log.notices().len(), 1);
    let tail = r.backend.log();
    assert!(
        tail.iter().rev().take(40).any(|e| e.media_time.is_some()),
        "no audio after reopen"
    );
    assert!(r.errors().is_empty(), "{:?}", r.errors());
}

#[test]
fn changing_the_sample_rate_keeps_the_av_offset_small() {
    let r = rig();
    let _s = r.open(Sample::AvH264);
    r.player.send(Command::Play);
    sleep(Duration::from_millis(800));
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
    sleep(Duration::from_millis(600));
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
    sleep(Duration::from_millis(400));
    let entries = r.backend.log().len();
    sleep(Duration::from_millis(300));
    assert!(
        consumed_after(&r.backend, entries)
            .iter()
            .any(|s| s.abs() > 0.05)
    );
}

#[test]
fn nan_volume_is_ignored() {
    let r = rig();
    let _s = r.open(Sample::AvH264);
    r.player.send(Command::SetVolume(f32::NAN));
    r.player.send(Command::Play);
    sleep(Duration::from_millis(800));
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
    sleep(Duration::from_millis(500));
    r.player.send(Command::Seek {
        target: support::ms(1500),
        scrub: false,
    });
    sleep(Duration::from_millis(400));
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
    sleep(Duration::from_millis(600));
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
    sleep(Duration::from_millis(800));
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
    sleep(Duration::from_millis(400));
    r.player.send(Command::SetAudioTrack(1));
    r.exact(2000);
    sleep(Duration::from_millis(1200));
    assert_eq!(r.tone_now(), 880.0);
    assert!(r.errors().is_empty(), "{:?}", r.errors());
}

#[test]
fn track_chosen_right_before_a_scrub_and_exact_seek_is_not_lost() {
    let r = rig();
    let _s = r.open(Sample::TwoAudio);
    r.player.send(Command::Play);
    sleep(Duration::from_millis(400));
    r.player.send(Command::SetAudioTrack(1));
    r.player.send(Command::Seek {
        target: support::ms(2500),
        scrub: true,
    });
    sleep(Duration::from_millis(200));
    r.exact(2500);
    sleep(Duration::from_millis(1200));
    assert_eq!(r.tone_now(), 880.0);
}

#[test]
fn back_to_back_track_changes_end_on_the_last_one() {
    let r = rig();
    let _s = r.open(Sample::TwoAudio);
    r.player.send(Command::Play);
    sleep(Duration::from_millis(400));
    r.player.send(Command::SetAudioTrack(1));
    r.player.send(Command::SetAudioTrack(0));
    sleep(Duration::from_millis(1200));
    assert_eq!(r.tone_now(), 220.0);
    r.player.send(Command::SetAudioTrack(0));
    r.player.send(Command::SetAudioTrack(1));
    sleep(Duration::from_millis(1200));
    assert_eq!(r.tone_now(), 880.0);
}

#[test]
fn track_chosen_right_after_a_seek_is_applied() {
    let r = rig();
    let _s = r.open(Sample::TwoAudio);
    r.player.send(Command::Play);
    sleep(Duration::from_millis(400));
    r.exact(1500);
    r.player.send(Command::SetAudioTrack(1));
    sleep(Duration::from_millis(1200));
    assert_eq!(r.tone_now(), 880.0);
}

#[test]
#[cfg_attr(
    not(any(target_os = "macos", windows)),
    ignore = "needs hardware decoding, which this platform lacks"
)]
fn hardware_override_applies_to_the_next_open_only() {
    let r = rig();
    r.player.send(Command::SetHardwareDecode(false));
    let _a = r.open_with(Sample::AvH264, true);
    sleep(Duration::from_millis(400));
    let frames = r.sink.frames();
    assert!(!frames.is_empty());
    assert!(
        frames.iter().all(|f| f.height.is_some()),
        "override ignored"
    );
    let before = r.sink.len();
    let _b = r.open_with(Sample::AvH264, true);
    sleep(Duration::from_millis(400));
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
    sleep(Duration::from_millis(300));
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
    sleep(Duration::from_millis(800));
    assert!(
        consumed_after(&r.backend, at)
            .iter()
            .any(|s| s.abs() > 0.05)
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
    sleep(Duration::from_millis(300));
    assert_eq!(held.load(Ordering::SeqCst), 0);
    assert_eq!(r.clock.mode(), ClockMode::System);
    // Settings applied meanwhile wait for the device to be free again.
    r.player
        .send(Command::SetAudioSettings(AudioSettings::default()));
    sleep(Duration::from_millis(200));
    assert_eq!(held.load(Ordering::SeqCst), 0);
    r.player.send(Command::ResumeAudio);
    sleep(Duration::from_millis(300));
    assert_eq!(held.load(Ordering::SeqCst), 1);
    assert_eq!(r.clock.mode(), ClockMode::Audio);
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
