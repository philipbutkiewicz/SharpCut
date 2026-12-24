#[path = "../../sharpcut-media/tests/support/mod.rs"]
mod samples;
mod support;

use std::path::Path;
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

use samples::{Sample, generate};
use sharpcut_engine::audio::AudioBackend;
use sharpcut_engine::audio::AudioSettings;
use sharpcut_engine::messages::MessageKey;
use sharpcut_engine::player::{Command, Event, Player, PlayerSettings};
use sharpcut_engine::{ClockMode, PlaybackClock};
use support::{
    EventLog, FailingBackend, MICROS, RecordingSink, SharedNull, millis, ms, wait_until,
};

const FRAME_MS: f64 = 40.0;

struct Rig {
    player: Player,
    sink: Arc<RecordingSink>,
    log: EventLog,
    clock: PlaybackClock,
}

fn rig_with(backend: Box<dyn AudioBackend>) -> Rig {
    let sink = RecordingSink::new();
    let log = EventLog::default();
    let player = Player::new(sink.clone(), backend, log.callback());
    let clock = player.clock();
    sink.attach(clock.clone());
    Rig {
        player,
        sink,
        log,
        clock,
    }
}

fn rig() -> Rig {
    rig_with(Box::new(SharedNull::new()))
}

fn software() -> PlayerSettings {
    PlayerSettings {
        hardware_decode: false,
        ..PlayerSettings::default()
    }
}

impl Rig {
    fn open(&self, path: &Path, settings: PlayerSettings) {
        self.player.send(Command::Open {
            clips: vec![path.to_path_buf()],
            settings,
        });
    }

    fn opened(&self, n: usize) -> bool {
        self.log.wait_for(n, Duration::from_secs(10), |e| {
            matches!(e, Event::Opened(_))
        })
    }
}

#[test]
fn plays_three_seconds_in_sync() {
    let s = generate(Sample::AvH264);
    let r = rig();
    r.open(&s.path, PlayerSettings::default());
    assert!(r.opened(1));
    r.player.send(Command::Play);
    sleep(Duration::from_secs(3));
    let frames = r.sink.frames();
    let late = r.player.clip_stats().late_frames as usize;
    assert!(
        (74..=76).contains(&(frames.len() + late)),
        "got {} frames, {late} were late",
        frames.len()
    );
    for w in frames.windows(2) {
        assert!(w[1].pts > w[0].pts, "pts not increasing");
    }
    for f in &frames {
        let d = (millis(f.pts) - millis(f.clock)).abs();
        assert!(d < 40.0, "frame at {} ms off by {d} ms", millis(f.pts));
    }
    assert_eq!(r.clock.mode(), ClockMode::Audio);
}

#[test]
fn audio_reaches_the_device_in_step_with_the_clock() {
    let s = generate(Sample::AvH264);
    let backend = SharedNull::new();
    let r = rig_with(Box::new(backend.clone()));
    r.open(&s.path, PlayerSettings::default());
    assert!(r.opened(1));
    sleep(Duration::from_millis(300));
    assert!(
        backend.log().iter().all(|e| e.media_time.is_none()),
        "audio leaked while paused"
    );
    r.player.send(Command::Play);
    assert!(wait_until(Duration::from_secs(10), || {
        backend
            .log()
            .iter()
            .filter(|e| e.media_time.is_some())
            .count()
            >= 10
    }));
    let log = backend.log();
    let first = log.iter().find_map(|e| e.media_time).expect("audio played");
    assert!(
        millis(first) < 150.0,
        "audio started at {} ms",
        millis(first)
    );
    let loud = log
        .iter()
        .flat_map(|e| e.samples.iter())
        .any(|s| s.abs() > 0.05);
    assert!(loud);
    let times: Vec<f64> = log
        .iter()
        .filter_map(|e| e.media_time)
        .map(millis)
        .collect();
    for w in times.windows(2) {
        assert!(w[1] >= w[0] - 1.0);
    }
}

#[test]
fn first_frame_is_shown_without_play() {
    let s = generate(Sample::AvH264);
    let r = rig();
    r.open(&s.path, PlayerSettings::default());
    assert!(r.opened(1));
    assert!(wait_until(Duration::from_secs(10), || r.sink.len() >= 1));
    sleep(Duration::from_millis(400));
    let frames = r.sink.frames();
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].pts, ms(0));
    assert_eq!(r.clock.now(), ms(0));
}

#[test]
fn pause_stops_frames_and_play_resumes_from_the_same_pts() {
    let s = generate(Sample::AvH264);
    let r = rig();
    r.open(&s.path, PlayerSettings::default());
    assert!(r.opened(1));
    r.player.send(Command::Play);
    assert!(wait_until(Duration::from_secs(10), || r.sink.len() >= 10));
    r.player.send(Command::Pause);
    sleep(Duration::from_millis(100));
    let at_pause = r.sink.frames();
    sleep(Duration::from_millis(500));
    let later = r.sink.frames();
    assert_eq!(at_pause.len(), later.len(), "frames after pause");
    let last = later.last().unwrap().pts;
    r.player.send(Command::Play);
    assert!(wait_until(Duration::from_secs(10), || r.sink.len() > later.len() + 5));
    let resumed = r.sink.frames();
    assert!(resumed.len() > later.len() + 5);
    let next = resumed[later.len()].pts;
    assert!(next > last);
    assert!(
        millis(next) - millis(last) < 3.0 * FRAME_MS,
        "resumed {} ms after {} ms",
        millis(next),
        millis(last)
    );
    for w in resumed.windows(2) {
        assert!(w[1].pts > w[0].pts);
    }
}

#[test]
fn video_only_uses_the_system_clock_without_notice() {
    let s = generate(Sample::VideoOnly);
    let r = rig();
    r.open(&s.path, software());
    assert!(r.opened(1));
    r.player.send(Command::Play);
    sleep(Duration::from_millis(800));
    assert_eq!(r.clock.mode(), ClockMode::System);
    assert!(r.log.notices().is_empty(), "{:?}", r.log.notices());
    let n = r.sink.len();
    assert!((18..=23).contains(&n), "got {n} frames");
}

/// The default output would be replaced without a word.
fn on_a_chosen_output() -> PlayerSettings {
    PlayerSettings {
        audio: AudioSettings {
            device: Some("a chosen output".into()),
            ..AudioSettings::default()
        },
        ..software()
    }
}

#[test]
fn audio_open_failure_continues_on_the_system_clock() {
    let s = generate(Sample::AvH264);
    let r = rig_with(Box::new(FailingBackend));
    r.open(&s.path, software());
    assert!(r.opened(1));
    assert_eq!(r.log.notices(), vec![MessageKey::PlayerAudioDeviceLost]);
    assert_eq!(r.clock.mode(), ClockMode::System);
    r.player.send(Command::Play);
    sleep(Duration::from_millis(1000));
    let n = r.sink.len();
    assert!((23..=27).contains(&n), "got {n} frames");
}

#[test]
fn device_lost_mid_play_switches_to_the_system_clock() {
    let s = generate(Sample::AvH264);
    let backend = SharedNull::new();
    let r = rig_with(Box::new(backend.clone()));
    r.open(&s.path, on_a_chosen_output());
    assert!(r.opened(1));
    r.player.send(Command::Play);
    assert!(wait_until(Duration::from_secs(10), || r.sink.len() >= 8));
    backend.lose_device();
    assert!(wait_until(Duration::from_secs(10), || r.clock.mode()
        == ClockMode::System));
    let before = r.sink.len();
    // 25 fps: 15 frames take 600 ms, so this needs at least half the real rate.
    assert!(
        wait_until(Duration::from_millis(1200), || r.sink.len() >= before + 15),
        "playback stalled"
    );
    assert_eq!(r.log.notices(), vec![MessageKey::PlayerAudioDeviceLost]);
}

#[test]
fn audio_only_file_reports_no_video() {
    let s = generate(Sample::AudioOnly);
    let r = rig();
    r.open(&s.path, PlayerSettings::default());
    assert!(
        r.log
            .wait_for(1, Duration::from_secs(5), |e| matches!(e, Event::Error(_)))
    );
    assert_eq!(r.log.errors(), vec![MessageKey::PlayerNoVideo]);
    assert_eq!(r.sink.len(), 0);
    assert_eq!(r.player.thread_count(), 0);
}

#[test]
fn missing_file_reports_open_failed() {
    let r = rig();
    r.open(
        Path::new("/nonexistent/nothing.mp4"),
        PlayerSettings::default(),
    );
    assert!(
        r.log
            .wait_for(1, Duration::from_secs(5), |e| matches!(e, Event::Error(_)))
    );
    assert_eq!(r.log.errors(), vec![MessageKey::PlayerOpenFailed]);
}

#[test]
fn an_unreadable_clip_in_a_list_fails_the_whole_open() {
    let s = generate(Sample::AvH264);
    let r = rig();
    r.player.send(Command::Open {
        clips: vec![
            s.path.clone(),
            Path::new("/nonexistent/clip.mp4").to_path_buf(),
        ],
        settings: PlayerSettings::default(),
    });
    assert!(
        r.log
            .wait_for(1, Duration::from_secs(5), |e| matches!(e, Event::Error(_)))
    );
    assert_eq!(r.log.errors(), vec![MessageKey::PlayerOpenFailed]);
    assert_eq!(r.log.count(|e| matches!(e, Event::Opened(_))), 0);
}

#[test]
fn opening_a_second_file_replaces_the_first() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let r = rig();
    r.open(&a.path, software());
    assert!(r.opened(1));
    r.player.send(Command::Play);
    assert!(wait_until(Duration::from_secs(10), || r.sink.len() >= 8));
    assert_eq!(r.player.thread_count(), 3);
    r.open(&b.path, software());
    assert!(r.opened(2));
    assert_eq!(r.player.thread_count(), 3);
    let frames = r.sink.frames();
    let first_b = frames.iter().position(|f| f.height == Some(180)).unwrap();
    assert!(
        frames[first_b..].iter().all(|f| f.height == Some(180)),
        "a frame of the first file appeared after the second opened"
    );
    assert_eq!(frames[first_b].pts, ms(0));
    let n = frames.len();
    sleep(Duration::from_millis(400));
    assert_eq!(r.sink.len(), n, "the second file was opened paused");
}

#[test]
fn dropping_the_player_while_playing_joins_in_time() {
    let s = generate(Sample::AvH264);
    let r = rig();
    r.open(&s.path, PlayerSettings::default());
    assert!(r.opened(1));
    r.player.send(Command::Play);
    assert!(wait_until(Duration::from_secs(10), || r.sink.len() >= 8));
    let t = Instant::now();
    drop(r.player);
    assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
}

#[test]
fn dropping_a_paused_player_with_full_queues_joins_in_time() {
    let s = generate(Sample::AvH264);
    let r = rig();
    r.open(&s.path, PlayerSettings::default());
    assert!(r.opened(1));
    sleep(Duration::from_millis(800));
    let t = Instant::now();
    drop(r.player);
    assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
}

#[test]
fn close_stops_every_thread() {
    let s = generate(Sample::AvH264);
    let r = rig();
    r.open(&s.path, PlayerSettings::default());
    assert!(r.opened(1));
    r.player.send(Command::Play);
    assert!(wait_until(Duration::from_secs(10), || r.sink.len() >= 5));
    r.player.send(Command::Close);
    assert!(
        wait_until(Duration::from_secs(1), || r.player.thread_count() == 0),
        "threads still alive"
    );
    let n = r.sink.len();
    sleep(Duration::from_millis(300));
    assert_eq!(r.sink.len(), n);
}

#[test]
fn opened_carries_spans_then_indexes_follow() {
    let s = generate(Sample::AvH264);
    let r = rig();
    r.open(&s.path, PlayerSettings::default());
    assert!(r.log.wait_for(1, Duration::from_secs(10), |e| matches!(
        e,
        Event::FrameIndexReady { .. }
    )));
    let events = r.log.all();
    let pos = |f: &dyn Fn(&Event) -> bool| events.iter().position(f).unwrap();
    let opened = pos(&|e| matches!(e, Event::Opened(_)));
    let keys = pos(&|e| matches!(e, Event::KeyframesReady { .. }));
    let frames = pos(&|e| matches!(e, Event::FrameIndexReady { .. }));
    assert!(opened < keys && keys < frames);
    assert!(r.sink.len() >= 1);
    let Event::Opened(spans) = &events[opened] else {
        unreachable!()
    };
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].index, 0);
    assert_eq!(spans[0].offset, ms(0));
    assert!((millis(spans[0].duration) - 6000.0).abs() < 100.0);
    assert_eq!(spans[0].duration.tb.den, MICROS.den);
    let Event::KeyframesReady { clip, index } = &events[keys] else {
        unreachable!()
    };
    assert_eq!(*clip, 0);
    assert!(index.complete);
    assert_eq!(index.keyframes.first().copied(), Some(ms(0)));
    assert!(index.keyframes.len() >= 2);
}

#[test]
fn seek_shows_the_frame_at_the_target() {
    let s = generate(Sample::AvH264);
    let r = rig();
    r.open(&s.path, software());
    assert!(r.opened(1));
    r.player.send(Command::Seek {
        target: ms(2010),
        scrub: false,
    });
    assert!(wait_until(Duration::from_secs(5), || r.sink.len() >= 2));
    let f = r.sink.frames();
    assert_eq!(f[1].pts, ms(2040));
    assert!(f[1].generation > f[0].generation);
    assert_eq!(r.clock.now(), ms(2040));
    sleep(Duration::from_millis(300));
    assert_eq!(r.sink.len(), 2);
}

#[test]
fn playing_to_the_end_emits_ended_once_and_play_restarts() {
    let s = generate(Sample::AvH264);
    let r = rig();
    r.open(&s.path, software());
    assert!(r.opened(1));
    r.player.send(Command::Seek {
        target: ms(5700),
        scrub: false,
    });
    r.player.send(Command::Play);
    assert!(
        r.log
            .wait_for(1, Duration::from_secs(5), |e| matches!(e, Event::Ended))
    );
    sleep(Duration::from_millis(300));
    assert_eq!(r.log.count(|e| matches!(e, Event::Ended)), 1);
    assert!(!matches!(
        r.log
            .all()
            .iter()
            .rev()
            .find(|e| matches!(e, Event::Clock { .. })),
        Some(Event::Clock { playing: true, .. })
    ));
    r.player.send(Command::Play);
    assert!(wait_until(Duration::from_secs(10), || {
        r.sink
            .frames()
            .iter()
            .rev()
            .take(5)
            .any(|p| millis(p.pts) < 1000.0)
    }));
}

fn audio_leading_video() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lead.mp4");
    let status = std::process::Command::new(samples::ffmpeg())
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args([
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=6:sample_rate=48000",
        ])
        .args(["-itsoffset", "4"])
        .args([
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:rate=25:duration=3",
        ])
        .args(["-c:a", "aac", "-c:v", "libx264", "-pix_fmt", "yuv420p"])
        .args(["-movflags", "+faststart"])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    (dir, path)
}

#[test]
fn audio_far_ahead_of_video_still_shows_the_first_frame_quickly() {
    let (_dir, path) = audio_leading_video();
    let r = rig();
    let t = Instant::now();
    r.open(&path, software());
    assert!(
        r.log
            .wait_for(1, Duration::from_secs(1), |e| matches!(e, Event::Opened(_))),
        "no first frame after {:?}",
        t.elapsed()
    );
    assert_eq!(r.sink.len(), 1);
}

#[test]
fn device_lost_while_the_audio_queue_is_full_does_not_stall_video() {
    let s = generate(Sample::AvH264);
    let backend = SharedNull::new();
    let r = rig_with(Box::new(backend.clone()));
    r.open(&s.path, on_a_chosen_output());
    assert!(r.opened(1));
    sleep(Duration::from_millis(800));
    backend.lose_device();
    r.player.send(Command::Play);
    // 25 frames take 1 s at 25 fps: at least half the real rate.
    assert!(
        wait_until(Duration::from_millis(2400), || r.sink.len() >= 25),
        "got {} frames",
        r.sink.len()
    );
    assert_eq!(r.player.thread_count(), 2);
}

#[test]
fn rapid_seeks_end_on_the_exact_frame_of_the_last_one() {
    let s = generate(Sample::AvH264);
    let r = rig();
    r.open(&s.path, software());
    assert!(r.opened(1));
    for round in 0..4 {
        for i in 0..150 {
            let target = (i * 397 + round * 131) % 5800;
            r.player.send(Command::Seek {
                target: ms(target),
                scrub: true,
            });
            sleep(Duration::from_millis((i % 4) as u64));
        }
        r.player.send(Command::Seek {
            target: ms(3480 + round * 40),
            scrub: false,
        });
        let want = ms(3480 + round * 40);
        assert!(
            wait_until(Duration::from_secs(5), || {
                r.sink.frames().last().is_some_and(|f| f.pts == want)
            }),
            "round {round}: last frame {:?}, wanted {:?}",
            r.sink.frames().last().map(|f| millis(f.pts)),
            millis(want)
        );
    }
    sleep(Duration::from_millis(300));
    let last = r.sink.frames().last().unwrap().pts;
    assert_eq!(last, ms(3480 + 3 * 40));
}

#[test]
fn ended_fires_after_every_seek_near_the_end() {
    let s = generate(Sample::AvH264);
    let r = rig();
    r.open(&s.path, software());
    assert!(r.opened(1));
    for n in 1..=8usize {
        r.player.send(Command::Seek {
            target: ms(5000 + (n as i64 % 4) * 280),
            scrub: false,
        });
        r.player.send(Command::Play);
        assert!(
            r.log
                .wait_for(n, Duration::from_secs(5), |e| matches!(e, Event::Ended)),
            "no Ended on round {n}"
        );
    }
}

#[test]
fn ended_waits_for_the_audio_and_silences_the_device() {
    let s = generate(Sample::AvH264);
    let backend = SharedNull::new();
    let r = rig_with(Box::new(backend.clone()));
    r.open(&s.path, software());
    assert!(r.opened(1));
    r.player.send(Command::Seek {
        target: ms(5600),
        scrub: false,
    });
    r.player.send(Command::Play);
    assert!(
        r.log
            .wait_for(1, Duration::from_secs(5), |e| matches!(e, Event::Ended))
    );
    assert!(millis(r.clock.now()) >= 5990.0, "{}", millis(r.clock.now()));
    sleep(Duration::from_millis(100));
    let mark = backend.log().len();
    sleep(Duration::from_millis(300));
    let log = backend.log();
    assert!(
        log[mark..]
            .iter()
            .all(|e| e.samples.iter().all(|s| *s == 0.0)),
        "device kept playing after Ended"
    );
}

#[test]
fn damaged_video_still_reaches_the_end() {
    let s = generate(Sample::Corrupt);
    let r = rig();
    r.open(&s.path, software());
    assert!(r.opened(1));
    r.player.send(Command::Play);
    assert!(
        r.log
            .wait_for(1, Duration::from_secs(20), |e| matches!(e, Event::Ended)),
        "playback hung on damaged data, errors {:?}",
        r.log.errors()
    );
}

#[test]
fn close_pauses_the_clock() {
    let s = generate(Sample::AvH264);
    let r = rig();
    r.open(&s.path, PlayerSettings::default());
    assert!(r.opened(1));
    r.player.send(Command::Play);
    assert!(wait_until(Duration::from_secs(10), || r.sink.len() >= 5));
    r.player.send(Command::Close);
    assert!(wait_until(Duration::from_secs(1), || r
        .player
        .thread_count()
        == 0));
    let at = r.clock.now();
    sleep(Duration::from_millis(200));
    assert_eq!(r.clock.now(), at);
}

#[test]
fn open_started_precedes_opened_once_per_open() {
    let s = generate(Sample::AvH264);
    let r = rig();
    r.open(&s.path, software());
    r.open(&s.path, software());
    assert!(r.opened(1));
    let ev = r.log.all();
    let started: Vec<usize> = (0..ev.len())
        .filter(|&i| matches!(ev[i], Event::OpenStarted))
        .collect();
    assert_eq!(started.len(), 2);
    let first_opened = ev
        .iter()
        .position(|e| matches!(e, Event::Opened(_)))
        .unwrap();
    assert!(started[0] < first_opened);
}

#[test]
fn the_clock_is_reported_while_commands_keep_arriving() {
    let s = generate(Sample::AvH264);
    let r = rig();
    r.open(&s.path, software());
    assert!(r.opened(1));
    r.player.send(Command::Play);
    let clocks = || r.log.count(|e| matches!(e, Event::Clock { .. }));
    assert!(wait_until(Duration::from_secs(10), || clocks() >= 1));
    let before = clocks();
    for i in 0..100 {
        r.player.send(Command::SetVolume((i % 10) as f32 / 10.0));
        sleep(Duration::from_millis(10));
    }
    let got = clocks() - before;
    assert!(got >= 5, "{got} clock events in a second");
}
