mod support;

use std::process::Command;
use std::time::Duration;

use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::player::{Command as Cmd, Event, Player, PlayerSettings};
use sharpcut_testmedia::ffmpeg_bin;
use support::{EventLog, RecordingSink, ms};

#[test]
fn audio_longer_than_the_video_plays_to_its_end() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tail.mkv");
    let status = Command::new(ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args([
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x90:rate=25:duration=1",
        ])
        .args(["-f", "lavfi", "-i", "sine=duration=5"])
        .args(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac"])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    let log = EventLog::default();
    let player = Player::new(
        RecordingSink::new(),
        Box::new(NullBackend::new()),
        log.callback(),
    );
    player.send(Cmd::Open {
        clips: vec![path],
        settings: PlayerSettings {
            hardware_decode: false,
            ..PlayerSettings::default()
        },
    });
    player.send(Cmd::Play);
    assert!(log.wait_for(1, Duration::from_secs(20), |e| matches!(e, Event::Ended)));
    let at = player.clock().now().to_seconds();
    assert!(at >= 4.9, "ended at {at}");
}

#[test]
fn an_exact_seek_in_mpeg_ts_shows_the_frame_asked_for() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.ts");
    let status = Command::new(ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi"])
        .args(["-i", "testsrc2=size=160x120:rate=25:duration=20"])
        .args(["-c:v", "libx264", "-g", "25", "-pix_fmt", "yuv420p"])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    let log = EventLog::default();
    let sink = RecordingSink::new();
    let player = Player::new(sink.clone(), Box::new(NullBackend::new()), log.callback());
    player.send(Cmd::Open {
        clips: vec![path],
        settings: PlayerSettings {
            hardware_decode: false,
            ..PlayerSettings::default()
        },
    });
    assert!(log.wait_for(1, Duration::from_secs(20), |e| {
        matches!(e, Event::FrameIndexReady { .. })
    }));
    for (target, shown) in [
        (10_010, 10_040),
        (15_030, 15_040),
        (5_000, 5_000),
        (500, 520),
        (0, 0),
        (19_990, 19_960),
    ] {
        player.send(Cmd::Seek {
            target: ms(target),
            scrub: false,
        });
        assert!(player.frame_on_screen().is_some());
        let got = sink.frames().last().unwrap().pts.to_seconds();
        assert!(
            (got * 1000.0 - shown as f64).abs() < 1.0,
            "seek {target} shows {got}"
        );
    }
}
