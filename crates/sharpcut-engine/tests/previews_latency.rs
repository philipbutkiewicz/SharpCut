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
use sharpcut_media::{Demuxer, Timestamp};
use support::{MICROS, RecordingSink, SharedNull, ms};

const ROUNDS: usize = 9;
const BATCH: usize = 200;
/// How long generation may take to show itself on a loaded machine.
const PATIENCE: Duration = Duration::from_secs(60);

/// Previews in the making for hard links to one file: each name has a cache key
/// of its own, so each is made from scratch and takes next to no disk space.
struct Generation {
    service: PreviewService,
    source: PathBuf,
    length: Timestamp,
    audio: bool,
    linked: usize,
    /// What was made when the current step began.
    mark: (usize, usize),
    /// Steps of this phase in which thumbnails and the waveform got further.
    moved: (usize, usize),
}

impl Generation {
    fn refill(&mut self) {
        let ext = self.source.extension().unwrap().to_string_lossy();
        let files: Vec<PathBuf> = (self.linked..self.linked + BATCH)
            .map(|i| {
                let p = self.source.with_file_name(format!("link{i}.{ext}"));
                std::fs::hard_link(&self.source, &p).unwrap();
                p
            })
            .collect();
        self.linked += BATCH;
        self.service.set_files(&files, None);
    }

    /// New files once either worker is half way, leaving it half a batch for
    /// the next step. A step that gets through more than that fails the test.
    fn top_up(&mut self) {
        let half = BATCH / 2;
        if self.service.thumbnail_progress(half).0 > 0 || self.service.waveform_finished(half) {
            self.refill();
        }
    }

    /// Thumbnails, and ten second stretches of waveform, made of the batch.
    fn made(&self) -> (usize, usize) {
        let ten_seconds = 10_000_000;
        let thumbs = (0..BATCH)
            .map(|i| self.service.thumbnail_progress(i).0)
            .sum();
        let stretches = (0..BATCH)
            .flat_map(|i| {
                (0..self.length.pts)
                    .step_by(ten_seconds)
                    .map(move |t| (i, t))
            })
            .filter(|&(i, t)| self.service.peak(i, t, t).is_some())
            .count();
        (thumbs, stretches)
    }

    /// The workers start cold: nothing is timed before both have made something.
    fn wait_for_start(&self) {
        let began = Instant::now();
        loop {
            let (thumbs, stretches) = self.made();
            if thumbs > 0 && (stretches > 0 || !self.audio) {
                return;
            }
            assert!(began.elapsed() < PATIENCE, "generation never started");
            sleep(Duration::from_millis(10));
        }
    }

    fn begin_step(&mut self) {
        self.top_up();
        self.mark = self.made();
    }

    fn end_step(&mut self) {
        let made = self.made();
        self.moved.0 += usize::from(made.0 > self.mark.0);
        self.moved.1 += usize::from(made.1 > self.mark.1);
    }

    /// Two steps at least: work already in hand when a pause begins still
    /// shows up in one.
    fn has_moved(&self) -> bool {
        self.moved.0 >= 2 && (self.moved.1 >= 2 || !self.audio)
    }

    fn assert_moved(&mut self, phase: &str) {
        let moved = self.has_moved();
        let (thumbs, wave) = std::mem::take(&mut self.moved);
        assert!(
            moved,
            "no generation during the {phase}: thumbnails moved in {thumbs} steps, waveform in {wave}"
        );
    }

    fn assert_running(&self) {
        assert!(
            self.service.workers() > 0 && !self.service.waveform_finished(BATCH - 1),
            "generation ended too early"
        );
    }
}

impl Drop for Generation {
    // Workers are detached: wait, or they write into the deleted folder.
    fn drop(&mut self) {
        self.service.set_files(&[], None);
        let began = Instant::now();
        while self.service.workers() > 0 && began.elapsed() < Duration::from_secs(60) {
            sleep(Duration::from_millis(10));
        }
    }
}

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

/// A phase goes past its rounds while generation has yet to show itself in it.
fn another(done: usize, rounds: usize, previews: Option<&Generation>, began: Instant) -> bool {
    done < rounds || previews.is_some_and(|g| !g.has_moved() && began.elapsed() < PATIENCE)
}

/// Median times from `Open` to the first frame and from a scrub to its frame.
fn measure(path: &Path, mut previews: Option<&mut Generation>) -> (Duration, Duration) {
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
    let phase = Instant::now();
    while another(opens.len(), ROUNDS, previews.as_deref(), phase) {
        if let Some(g) = previews.as_deref_mut() {
            g.begin_step();
        }
        let (n, began) = (sink.len(), Instant::now());
        player.send(Command::Open {
            clips: vec![path.to_path_buf()],
            settings: PlayerSettings {
                hardware_decode: false,
                ..PlayerSettings::default()
            },
        });
        opens.push(frame_after(n, began));
        if let Some(g) = previews.as_deref() {
            g.assert_running();
        }
        player.send(Command::Close);
        sleep(Duration::from_millis(50));
        if let Some(g) = previews.as_deref_mut() {
            g.end_step();
        }
    }
    if let Some(g) = previews.as_deref_mut() {
        g.assert_moved("opens");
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
    let phase = Instant::now();
    while another(scrubs.len(), ROUNDS * 2, previews.as_deref(), phase) {
        let i = scrubs.len();
        if let Some(g) = previews.as_deref_mut() {
            g.begin_step();
        }
        // Longer than the pause after a seek, so the workers are busy again.
        sleep(Duration::from_millis(450));
        if let Some(g) = previews.as_deref_mut() {
            g.end_step();
            g.service.activity();
        }
        let (n, began) = (sink.len(), Instant::now());
        player.send(Command::Seek {
            target: ms(((i * 37) % 100) as i64 * 1000 + 700),
            scrub: true,
        });
        scrubs.push(frame_after(n, began));
        if let Some(g) = previews.as_deref() {
            g.assert_running();
        }
    }
    if let Some(g) = previews {
        g.assert_moved("scrubs");
    }
    (median(opens), median(scrubs))
}

#[test]
fn opening_and_scrubbing_are_not_slowed_by_generation() {
    let dir = tempfile::tempdir().unwrap();
    let mut path = media(dir.path());
    // A file given from outside is copied: links cannot cross file systems.
    if !path.starts_with(dir.path()) {
        let copy = dir
            .path()
            .join("m")
            .with_extension(path.extension().unwrap());
        std::fs::copy(&path, &copy).unwrap();
        path = copy;
    }
    let demuxer = Demuxer::open(&path, None).unwrap();
    let length = demuxer.info().duration.unwrap().rescale(MICROS);
    let audio = !demuxer.info().audio_tracks.is_empty();
    let quiet = measure(&path, None);
    let mut previews = Generation {
        service: PreviewService::new(
            dir.path().join("cache"),
            PreviewConfig {
                thumbnails: true,
                waveform: true,
                cache_limit: 1 << 30,
            },
        ),
        source: path.clone(),
        length,
        audio,
        linked: 0,
        mark: (0, 0),
        moved: (0, 0),
    };
    previews.refill();
    previews.wait_for_start();
    let busy = measure(&path, Some(&mut previews));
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
