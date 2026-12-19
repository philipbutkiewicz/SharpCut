//! Opening and scrubbing while previews are being made. `SHARPCUT_BENCH_MEDIA`
//! measures a real file instead of the generated one.

mod support;

use std::path::{Path, PathBuf};
use std::process::Command as Process;
use std::sync::mpsc;
use std::thread::sleep;
use std::time::{Duration, Instant};

use sharpcut_engine::player::{Command, Event, Player, PlayerSettings};
use sharpcut_engine::previews::{PreviewConfig, PreviewService};
use support::{RecordingSink, SharedNull, ms};

const ROUNDS: usize = 9;

fn media(dir: &Path) -> PathBuf {
    if let Some(p) = std::env::var_os("SHARPCUT_BENCH_MEDIA") {
        return p.into();
    }
    let path = dir.join("m.mp4");
    let status = Process::new(sharpcut_testmedia::ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args([
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=1280x720:rate=25:duration=120",
        ])
        .args(["-f", "lavfi", "-i", "sine=duration=120"])
        .args([
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "50",
            "-c:a",
            "aac",
        ])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    path
}

fn median(mut v: Vec<Duration>) -> Duration {
    v.sort();
    v[v.len() / 2]
}

/// Median times from `Open` to the first frame and from a scrub to its frame.
fn measure(path: &Path, previews: Option<&mut PreviewService>) -> (Duration, Duration) {
    let sink = RecordingSink::new();
    let (tx, rx) = mpsc::channel();
    let player = Player::new(
        sink.clone(),
        Box::new(SharedNull::new()),
        Box::new(move |e: Event| {
            let _ = tx.send(e);
        }),
    );
    sink.attach(player.clock());
    let frame_after = |n: usize, began: Instant| {
        while sink.len() <= n {
            assert!(began.elapsed() < Duration::from_secs(20), "no frame");
            sleep(Duration::from_micros(200));
        }
        began.elapsed()
    };
    let mut opens = Vec::new();
    for _ in 0..ROUNDS {
        let (n, began) = (sink.len(), Instant::now());
        player.send(Command::Open {
            clips: vec![path.to_path_buf()],
            settings: PlayerSettings {
                hardware_decode: false,
                ..PlayerSettings::default()
            },
        });
        opens.push(frame_after(n, began));
        player.send(Command::Close);
        sleep(Duration::from_millis(50));
    }
    player.send(Command::Open {
        clips: vec![path.to_path_buf()],
        settings: PlayerSettings {
            hardware_decode: false,
            ..PlayerSettings::default()
        },
    });
    while !matches!(
        rx.recv_timeout(Duration::from_secs(20)),
        Ok(Event::FrameIndexReady { .. })
    ) {}
    sleep(Duration::from_millis(300));
    let mut scrubs = Vec::new();
    let mut previews = previews;
    for i in 0..ROUNDS * 2 {
        // Longer than the pause after a seek, so the workers are busy again.
        sleep(Duration::from_millis(450));
        if let Some(p) = previews.as_deref_mut() {
            p.activity();
        }
        let (n, began) = (sink.len(), Instant::now());
        player.send(Command::Seek {
            target: ms(((i * 37) % 100) as i64 * 1000 + 700),
            scrub: true,
        });
        scrubs.push(frame_after(n, began));
    }
    (median(opens), median(scrubs))
}

#[test]
fn opening_and_scrubbing_are_not_slowed_by_generation() {
    let dir = tempfile::tempdir().unwrap();
    let path = media(dir.path());
    let ext = path.extension().unwrap().to_string_lossy().into_owned();
    // Enough separate files to keep the workers busy for the whole measurement.
    let others: Vec<PathBuf> = (0..60)
        .map(|i| {
            let p = dir.path().join(format!("copy{i}.{ext}"));
            std::fs::copy(&path, &p).unwrap();
            p
        })
        .collect();
    let quiet = measure(&path, None);
    let mut previews = PreviewService::new(
        dir.path().join("cache"),
        PreviewConfig {
            thumbnails: true,
            waveform: true,
            cache_limit: 1 << 30,
        },
    );
    previews.set_files(&others, None);
    let busy = measure(&path, Some(&mut previews));
    assert!(previews.workers() > 0, "generation ended too early");
    eprintln!(
        "open {:?} -> {:?}, scrub {:?} -> {:?} (without -> with generation)",
        quiet.0, busy.0, quiet.1, busy.1
    );
    let slack = |d: Duration| d + d / 2 + Duration::from_millis(30);
    assert!(
        busy.0 < slack(quiet.0),
        "open {:?} -> {:?}",
        quiet.0,
        busy.0
    );
    assert!(
        busy.1 < slack(quiet.1),
        "scrub {:?} -> {:?}",
        quiet.1,
        busy.1
    );
}
