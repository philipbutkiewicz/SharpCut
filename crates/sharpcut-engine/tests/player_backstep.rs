#[path = "../../sharpcut-media/tests/support/mod.rs"]
mod samples;
mod support;

use std::collections::{BTreeMap, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::{Duration, Instant};

use samples::{Sample, generate};
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::player::{
    Command as Cmd, Event, Player, PlayerSettings, PresentedFrame, VideoSink,
};
use sharpcut_media::{Demuxer, HwPreference, StreamKind, VideoDecoder, VideoPicture};
use sharpcut_testmedia::ffmpeg_bin;
use support::{EventLog, millis, ms};

const WAIT: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, Debug)]
struct Shown {
    ms: i64,
    generation: u64,
    /// Absent for hardware frames.
    pixels: Option<u64>,
}

#[derive(Default)]
struct Sink {
    frames: Mutex<Vec<Shown>>,
    /// Makes `present` take long enough that the next command overtakes it.
    slow: AtomicBool,
}

fn hash(picture: &VideoPicture) -> Option<u64> {
    match picture {
        VideoPicture::Rgba { data, .. } => {
            let mut h = DefaultHasher::new();
            data.hash(&mut h);
            Some(h.finish())
        }
        VideoPicture::Hardware(_) => None,
    }
}

impl VideoSink for Sink {
    fn present(&self, frame: PresentedFrame) {
        if self.slow.load(Ordering::SeqCst) {
            sleep(Duration::from_millis(100));
        }
        self.frames.lock().unwrap().push(Shown {
            ms: millis(frame.pts).round() as i64,
            generation: frame.generation,
            pixels: hash(&frame.picture),
        });
    }
}

struct Rig {
    player: Player,
    sink: Arc<Sink>,
}

impl Rig {
    fn open(clips: &[&Path], hardware: bool) -> Rig {
        let sink = Arc::new(Sink::default());
        let log = EventLog::default();
        let player = Player::new(sink.clone(), Box::new(NullBackend::new()), log.callback());
        player.send(Cmd::Open {
            clips: clips.iter().map(|p| p.to_path_buf()).collect(),
            settings: PlayerSettings {
                hardware_decode: hardware,
                ..PlayerSettings::default()
            },
        });
        assert!(log.wait_for(clips.len(), WAIT, |e| {
            matches!(e, Event::FrameIndexReady { .. })
        }));
        Rig { player, sink }
    }

    fn len(&self) -> usize {
        self.sink.frames.lock().unwrap().len()
    }

    fn frame(&self, n: usize) -> Shown {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(f) = self.sink.frames.lock().unwrap().get(n) {
                return *f;
            }
            assert!(Instant::now() < deadline, "no frame {n}");
            sleep(Duration::from_millis(1));
        }
    }

    fn after(&self, cmd: Cmd) -> Shown {
        let n = self.len();
        self.player.send(cmd);
        self.frame(n)
    }

    fn seek(&self, target_ms: i64) -> Shown {
        self.after(Cmd::Seek {
            target: ms(target_ms),
            scrub: false,
        })
    }

    fn step(&self, forward: bool) -> Shown {
        self.after(Cmd::Step { forward })
    }
}

fn encode(dir: &Path, name: &str, seconds: u32, extra: &[&str]) -> PathBuf {
    let path = dir.join(name);
    let source = format!("testsrc2=size=320x240:rate=25:duration={seconds}");
    let status = Command::new(ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi"])
        .args(["-i", &source, "-c:v", "libx264", "-pix_fmt", "yuv420p"])
        .args(extra)
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    path
}

/// Pixels of every frame, from one straight decode of the whole file.
fn reference(path: &Path) -> BTreeMap<i64, u64> {
    let mut demuxer = Demuxer::open(path, Some(usize::MAX)).unwrap();
    let tb = demuxer.info().video.as_ref().unwrap().time_base;
    let start = demuxer.info().start;
    let mut dec = VideoDecoder::new(demuxer.video_parameters(), tb, HwPreference::Off).unwrap();
    let mut out = BTreeMap::new();
    let mut take = |dec: &mut VideoDecoder| {
        while let Some(f) = dec.receive().unwrap() {
            let t = millis(f.pts) - millis(start);
            out.insert(t.round() as i64, hash(&f.picture).unwrap());
        }
    };
    while let Some(packet) = demuxer.read().unwrap() {
        if packet.kind == StreamKind::Video {
            dec.send(packet).unwrap();
            take(&mut dec);
        }
    }
    dec.drain();
    take(&mut dec);
    out
}

#[test]
fn repeated_back_steps_are_served_without_seeking_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = encode(dir.path(), "long.mp4", 6, &["-g", "250"]);
    for hardware in [false, true] {
        let r = Rig::open(&[&path], hardware);
        r.seek(4000);
        let first = r.step(false);
        assert_eq!(first.ms, 3960);
        for k in 2..=10 {
            let f = r.step(false);
            assert_eq!(f.ms, 4000 - 40 * k, "hardware={hardware}");
            assert_eq!(f.generation, first.generation, "step {k} seeked again");
        }
    }
}

#[test]
fn every_back_and_forward_step_shows_the_pixels_of_a_straight_decode() {
    let dir = tempfile::tempdir().unwrap();
    for (name, extra) in [
        ("closed.mp4", &["-g", "30", "-bf", "3"][..]),
        (
            "open.mp4",
            &["-g", "30", "-bf", "3", "-x264-params", "open-gop=1"][..],
        ),
    ] {
        let path = encode(dir.path(), name, 4, extra);
        let truth = reference(&path);
        let times: Vec<i64> = truth.keys().copied().collect();
        let r = Rig::open(&[&path], false);
        let base = times[0];
        let mut at = 75;
        let check = |f: Shown, at: usize| {
            assert_eq!(f.ms, times[at] - base, "{name} frame {at}");
            assert_eq!(f.pixels, Some(truth[&times[at]]), "{name} pixels of {at}");
        };
        check(r.seek(times[at] - base), at);
        // Past the depth of the cache and over two key frames, turning now and then.
        for (forward, count) in [(false, 25), (true, 6), (false, 30), (true, 40), (false, 75)] {
            for _ in 0..count {
                if (forward && at + 1 == times.len()) || (!forward && at == 0) {
                    break;
                }
                at = if forward { at + 1 } else { at - 1 };
                check(r.step(forward), at);
            }
        }
    }
}

#[test]
fn play_after_cached_back_steps_continues_from_the_frame_shown() {
    let s = generate(Sample::AvH264);
    let r = Rig::open(&[&s.path], false);
    r.seek(3000);
    for _ in 0..5 {
        r.step(false);
    }
    assert_eq!(r.player.frame_on_screen().unwrap().pts, ms(2800));
    assert_eq!(r.player.clock().now(), ms(2800));
    let n = r.len();
    r.player.send(Cmd::Play);
    let shown: Vec<i64> = (n..n + 4).map(|i| r.frame(i).ms).collect();
    r.player.send(Cmd::Pause);
    let from = if shown[0] == 2800 { 2800 } else { 2840 };
    assert_eq!(shown, (0..4).map(|k| from + 40 * k).collect::<Vec<_>>());
}

#[test]
fn back_steps_cross_a_clip_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let a = encode(dir.path(), "a.mp4", 2, &["-g", "250"]);
    let b = encode(dir.path(), "b.mp4", 2, &["-g", "250"]);
    let r = Rig::open(&[&a, &b], false);
    r.seek(2160);
    for k in 1..=12 {
        assert_eq!(r.step(false).ms, 2160 - 40 * k);
    }
    for k in 1..=12 {
        assert_eq!(r.step(true).ms, 1680 + 40 * k);
    }
}

impl Rig {
    /// Steps and plays at once, and returns the frame playback started from.
    fn play_right_after_a_step(&self, forward: bool) -> i64 {
        self.sink.slow.store(true, Ordering::SeqCst);
        let n = self.len();
        self.player.send(Cmd::Step { forward });
        self.player.send(Cmd::Play);
        sleep(Duration::from_millis(600));
        self.player.send(Cmd::Pause);
        self.player.frame_on_screen().unwrap();
        self.sink.slow.store(false, Ordering::SeqCst);
        let shown = self.sink.frames.lock().unwrap()[n..].to_vec();
        let played = shown.last().unwrap().generation;
        shown.iter().find(|f| f.generation == played).unwrap().ms
    }
}

#[test]
fn play_sent_right_after_a_cached_step_keeps_the_step() {
    let s = generate(Sample::AvH264);
    let r = Rig::open(&[&s.path], false);
    // The sample has a key frame every second: stay inside one group of frames.
    r.seek(3480);
    assert_eq!(r.play_right_after_a_step(false), 3440, "back");

    r.seek(3480);
    r.step(false);
    assert_eq!(r.play_right_after_a_step(true), 3480, "forward, cached");

    r.seek(3480);
    r.step(false);
    r.step(true);
    assert_eq!(r.play_right_after_a_step(true), 3520, "forward, decoded");
}

#[test]
fn play_right_after_a_back_step_from_the_end_does_not_restart() {
    let s = generate(Sample::AvH264);
    let r = Rig::open(&[&s.path], false);
    assert_eq!(r.seek(6000).ms, 5960);
    assert_eq!(r.play_right_after_a_step(false), 5920);
}
