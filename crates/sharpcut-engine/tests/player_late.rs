//! Playback that cannot keep up: a sink that takes two frame times for each picture.

mod support;

use std::process::Command as Process;
use std::sync::Arc;
use std::thread::sleep;
use std::time::Duration;

use sharpcut_engine::player::{Command, Event, Player, PlayerSettings, PresentedFrame, VideoSink};
use support::{EventLog, RecordingSink, SharedNull, millis, wait_until};

const COST: Duration = Duration::from_millis(80);

struct SlowSink(Arc<RecordingSink>);

impl VideoSink for SlowSink {
    fn present(&self, frame: PresentedFrame) {
        sleep(COST);
        self.0.present(frame);
    }
}

#[test]
fn late_frames_are_passed_over_and_stepping_after_them_is_exact() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.mp4");
    let made = Process::new(sharpcut_testmedia::ffmpeg_bin())
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg("testsrc2=size=320x240:rate=25:duration=8")
        .args(["-f", "lavfi", "-i", "sine=duration=8", "-c:v", "libx264"])
        .args(["-pix_fmt", "yuv420p", "-bf", "3", "-shortest"])
        .arg(&path)
        .status()
        .unwrap();
    assert!(made.success());
    let shown = RecordingSink::new();
    let log = EventLog::default();
    let player = Player::new(
        Arc::new(SlowSink(shown.clone())),
        Box::new(SharedNull::new()),
        log.callback(),
    );
    let clock = player.clock();
    shown.attach(clock.clone());
    player.send(Command::Open {
        clips: vec![path],
        settings: PlayerSettings {
            hardware_decode: false,
            ..PlayerSettings::default()
        },
    });
    assert!(log.wait_for(1, Duration::from_secs(20), |e| matches!(
        e,
        Event::Opened(_)
    )));
    player.send(Command::Play);
    assert!(wait_until(Duration::from_secs(30), || millis(clock.now()) > 4000.0));
    player.send(Command::Pause);
    sleep(Duration::from_millis(500));
    let frames = shown.frames();
    let last = frames.last().unwrap();
    // Without passing over, the picture is at half the time of the sound.
    assert!(
        millis(last.pts) > 3000.0,
        "picture at {} ms",
        millis(last.pts)
    );
    assert!(player.clip_stats().late_frames > 10);
    for forward in [true, true, false] {
        let from = player.frame_on_screen().unwrap().pts;
        let count = shown.len();
        player.send(if forward {
            Command::Step { forward: true }
        } else {
            Command::Step { forward: false }
        });
        assert!(wait_until(Duration::from_secs(10), || shown.len() > count));
        sleep(Duration::from_millis(300));
        let to = player.frame_on_screen().unwrap().pts;
        let want = millis(from) + if forward { 40.0 } else { -40.0 };
        assert!(
            (millis(to) - want).abs() < 1.0,
            "{} to {}",
            millis(from),
            millis(to)
        );
    }
}
