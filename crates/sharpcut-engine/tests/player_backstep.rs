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
use sharpcut_engine::player::{
    Command as Cmd, Event, Player, PlayerSettings, PresentedFrame, VideoSink,
};
use sharpcut_media::{Demuxer, HwPreference, StreamKind, VideoDecoder, VideoPicture};
use sharpcut_testmedia::ffmpeg_bin;
use support::{EventLog, SharedNull, millis, ms};

const WAIT: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, Debug)]
struct Shown {
    ms: i64,
    generation: u64,
    at: Instant,
    /// Absent for hardware frames.
    pixels: Option<u64>,
}

#[derive(Default)]
struct Sink {
    frames: Mutex<Vec<Shown>>,
    /// Makes `present` take long enough that the next command overtakes it.
    slow: AtomicBool,
    /// Holds `present` after it stored the frame, until cleared: the frame is in but not answered.
    latch: AtomicBool,
    entered: AtomicBool,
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
            at: Instant::now(),
            pixels: hash(&frame.picture),
        });
        if self.latch.load(Ordering::SeqCst) {
            self.entered.store(true, Ordering::SeqCst);
            while self.latch.load(Ordering::SeqCst) {
                sleep(Duration::from_millis(1));
            }
        }
    }
}

struct Rig {
    player: Player,
    sink: Arc<Sink>,
    hold: Arc<AtomicBool>,
    log: EventLog,
    audio: SharedNull,
    clips: usize,
}

impl Rig {
    fn open(clips: &[&Path], hardware: bool) -> Rig {
        let rig = Rig::start(clips, hardware, false);
        rig.release();
        rig
    }

    /// Opens with the frame scan held back: steps run without a frame list until `release`.
    fn open_without_list(clips: &[&Path]) -> Rig {
        Rig::start(clips, false, true)
    }

    fn open_without_list_hw(clips: &[&Path], hardware: bool) -> Rig {
        Rig::start(clips, hardware, true)
    }

    fn release(&self) {
        self.hold.store(false, Ordering::SeqCst);
        assert!(self.log.wait_for(self.clips, WAIT, |e| {
            matches!(e, Event::FrameIndexReady { .. })
        }));
    }

    fn start(clips: &[&Path], hardware: bool, hold_scan: bool) -> Rig {
        let hold = Arc::new(AtomicBool::new(hold_scan));
        let sink = Arc::new(Sink::default());
        let log = EventLog::default();
        let audio = SharedNull::new();
        let player = Player::new(sink.clone(), Box::new(audio.clone()), log.callback());
        player.send(Cmd::Open {
            clips: clips.iter().map(|p| p.to_path_buf()).collect(),
            settings: PlayerSettings {
                hardware_decode: hardware,
                hold_scan: Some(hold.clone()),
                ..PlayerSettings::default()
            },
        });
        assert!(log.wait_for(1, WAIT, |e| matches!(e, Event::Opened(_))));
        Rig {
            player,
            sink,
            hold,
            log,
            audio,
            clips: clips.len(),
        }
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
fn back_steps_deep_in_a_long_group_are_served_without_seeking_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = encode(dir.path(), "deep.mp4", 10, &["-g", "250"]);
    let truth = reference(&path);
    let r = Rig::open(&[&path], false);
    r.seek(9800);
    let first = r.step(false);
    for k in 2..=120 {
        let f = r.step(false);
        assert_eq!(f.ms, 9800 - 40 * k, "step {k}");
        assert_eq!(f.generation, first.generation, "step {k} seeked again");
        assert_eq!(f.pixels, truth.get(&f.ms).copied(), "step {k}");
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
    let start = r.mark();
    r.player.send(Cmd::Play);
    r.frame(start.n + 3);
    r.player.send(Cmd::Pause);
    assert_eq!(r.frame(start.n).ms, 2800);
    r.plays_on_from(start, 2800, 4);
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
        wait_until("playback did not start", || self.len() >= n + 2);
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

impl Drop for Rig {
    fn drop(&mut self) {
        // A failed assertion must not leave the sink held.
        self.sink.latch.store(false, Ordering::SeqCst);
    }
}

fn wait_until(what: &str, cond: impl Fn() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !cond() {
        assert!(Instant::now() < deadline, "{what}");
        sleep(Duration::from_millis(2));
    }
}

/// Consecutive repeats of one frame collapsed.
fn dedup(run: Vec<i64>) -> Vec<i64> {
    let mut run = run;
    run.dedup();
    run
}

/// Where a run begins: the frames shown and the frames dropped as late before it.
#[derive(Clone, Copy)]
struct Start {
    n: usize,
    late: u64,
}

impl Rig {
    fn mark(&self) -> Start {
        Start {
            n: self.len(),
            late: self.player.clip_stats().late_frames,
        }
    }

    /// Of the frames shown since `start`, `count` play on from `from` in real time. A busy machine
    /// shows some too late to be of use: only those may be missing.
    fn plays_on_from(&self, start: Start, from: i64, count: usize) {
        let shown = self.sink.frames.lock().unwrap()[start.n..].to_vec();
        let run: Vec<i64> = shown.iter().map(|f| f.ms).collect();
        // A step's frame comes up again when playback starts from it.
        let first = shown
            .iter()
            .position(|f| f.ms == from)
            .unwrap_or_else(|| panic!("{from} not shown: {run:?}"));
        let first = first + shown[first..].iter().take_while(|f| f.ms == from).count() - 1;
        let played = &shown[first..];
        assert!(played.len() >= count, "{run:?}");
        // The null device takes a whole buffer at once.
        let buffer = self
            .audio
            .log()
            .iter()
            .filter(|e| e.media_time.is_some())
            .map(|e| e.samples.len() as f64 / 96.0)
            .fold(0.0, f64::max);
        let mut missing = 0;
        for w in played.windows(2) {
            assert!(
                w[1].ms > w[0].ms && (w[1].ms - w[0].ms) % 40 == 0,
                "{run:?}"
            );
            missing += (w[1].ms - w[0].ms) / 40 - 1;
            let wall = w[1].at.duration_since(played[0].at).as_secs_f64() * 1000.0;
            assert!(
                (w[1].ms - from) as f64 <= wall + buffer + 1.0,
                "{} came up {wall:.0} ms after {from}: {run:?}",
                w[1].ms
            );
        }
        let late = self.player.clip_stats().late_frames - start.late;
        assert!(missing as u64 <= late, "{late} were late: {run:?}");
    }

    /// Holds `present` after it stored the next frame, so that frame is not yet answered.
    fn hold_next_frame(&self) {
        self.sink.entered.store(false, Ordering::SeqCst);
        self.sink.latch.store(true, Ordering::SeqCst);
    }

    fn wait_held(&self) {
        wait_until("present never entered", || {
            self.sink.entered.load(Ordering::SeqCst)
        });
    }

    /// Seeks with the frame stored but not answered.
    fn seek_unanswered(&self, target_ms: i64) {
        self.hold_next_frame();
        self.player.send(Cmd::Seek {
            target: ms(target_ms),
            scrub: false,
        });
        self.wait_held();
    }

    /// Lets the held frame go and waits for `count` more frames than the held one.
    fn release_and_play(&self, n: usize, count: usize) {
        self.sink.latch.store(false, Ordering::SeqCst);
        wait_until("playback did not advance", || self.len() >= n + 1 + count);
        self.player.send(Cmd::Pause);
        self.player.frame_on_screen().unwrap();
    }

    /// The frames shown after the held frame, which is frame `n`.
    fn run_after(&self, n: usize) -> Vec<i64> {
        let shown = self.sink.frames.lock().unwrap()[n + 1..].to_vec();
        dedup(shown.iter().map(|f| f.ms).collect())
    }

    /// The control thread has taken every command sent before, without changing the state: a
    /// mute is passed on to the backend even when nothing changes.
    fn acked(&self) {
        let before = self.audio.mute_calls().len();
        self.player.send(Cmd::SetMuted(false));
        wait_until("the control thread is blocked", || {
            self.audio.mute_calls().len() > before
        });
    }

    /// The control thread has taken what was sent before: a pause shows in the clock epoch.
    fn processed(&self) {
        let before = self.player.clock().generation();
        self.player.send(Cmd::Pause);
        wait_until("the control thread is blocked", || {
            self.player.clock().generation() != before
        });
    }
}

/// Steps and plays while the seek is held unanswered; returns where that starts, at the held
/// frame, and the run shown after it.
fn held_seek_steps_then_play(r: &Rig, target_ms: i64, steps: &[bool]) -> (Start, Vec<i64>) {
    let start = r.mark();
    r.seek_unanswered(target_ms);
    for &forward in steps {
        r.player.send(Cmd::Step { forward });
    }
    r.player.send(Cmd::Play);
    r.acked();
    r.release_and_play(start.n, 8);
    (start, r.run_after(start.n))
}

#[test]
fn step_then_play_while_the_seek_is_unanswered_plays_on_from_the_stepped_frame() {
    let s = generate(Sample::AvH264);
    let r = Rig::open(&[&s.path], false);
    let (start, run) = held_seek_steps_then_play(&r, 3480, &[false]);
    assert_eq!(run[0], 3440, "{run:?}");
    r.plays_on_from(start, 3440, 5);
    assert!(!run[1..].contains(&3400), "{run:?}");
}

#[test]
fn two_steps_then_play_apply_both_and_play_on() {
    let s = generate(Sample::AvH264);
    let r = Rig::open(&[&s.path], false);
    let (start, _) = held_seek_steps_then_play(&r, 3480, &[false, false]);
    r.plays_on_from(start, 3400, 5);
}

#[test]
fn two_steps_then_play_with_the_first_step_unanswered_play_on() {
    let s = generate(Sample::AvH264);
    let r = Rig::open(&[&s.path], false);
    r.seek(3480);
    let start = r.mark();
    r.hold_next_frame();
    r.player.send(Cmd::Step { forward: false });
    r.wait_held();
    r.player.send(Cmd::Step { forward: false });
    r.player.send(Cmd::Play);
    r.acked();
    r.release_and_play(start.n, 8);
    r.plays_on_from(start, 3400, 5);
}

#[test]
fn no_audio_runs_while_a_queued_step_holds_the_clock() {
    let s = generate(Sample::AvH264);
    let r = Rig::open(&[&s.path], false);
    r.seek(3480);
    let n = r.len();
    r.hold_next_frame();
    r.player.send(Cmd::Step { forward: false });
    r.wait_held();
    r.player.send(Cmd::Step { forward: false });
    r.player.send(Cmd::Play);
    r.acked();
    let heard = |r: &Rig| {
        r.audio
            .log()
            .iter()
            .filter(|e| e.media_time.is_some())
            .count()
    };
    let before = heard(&r);
    // A negative: audio would start within a few buffers.
    sleep(Duration::from_millis(300));
    assert_eq!(heard(&r), before, "audio ran while the clock was held");
    r.release_and_play(n, 8);
}

#[test]
fn forward_step_then_play_while_the_seek_is_unanswered_plays_on() {
    let s = generate(Sample::AvH264);
    let r = Rig::open(&[&s.path], false);
    let (start, run) = held_seek_steps_then_play(&r, 3480, &[true]);
    assert_eq!(run[0], 3520, "{run:?}");
    r.plays_on_from(start, 3520, 5);
}

#[test]
fn step_then_play_without_a_frame_list_applies_every_step() {
    let s = generate(Sample::AvH264);
    let r = Rig::open_without_list(&[&s.path]);
    let (start, _) = held_seek_steps_then_play(&r, 3480, &[false, false]);
    r.plays_on_from(start, 3400, 5);
}

#[test]
fn a_pause_before_the_steps_frame_leaves_the_step_shown_and_still() {
    let s = generate(Sample::AvH264);
    let r = Rig::open(&[&s.path], false);
    let n = r.len();
    r.seek_unanswered(3480);
    r.player.send(Cmd::Step { forward: false });
    r.player.send(Cmd::Play);
    r.processed();
    r.sink.latch.store(false, Ordering::SeqCst);
    wait_until("step not shown", || r.run_after(n).contains(&3440));
    sleep(Duration::from_millis(300));
    assert_eq!(r.run_after(n), vec![3440]);
    assert_eq!(r.player.frame_on_screen().unwrap().pts, ms(3440));
}

#[test]
fn a_seek_before_the_steps_frame_drops_the_step() {
    let s = generate(Sample::AvH264);
    let r = Rig::open(&[&s.path], false);
    let start = r.mark();
    r.seek_unanswered(3480);
    r.player.send(Cmd::Step { forward: false });
    r.player.send(Cmd::Play);
    r.player.send(Cmd::Seek {
        target: ms(1000),
        scrub: false,
    });
    r.acked();
    r.release_and_play(start.n, 6);
    let run = r.run_after(start.n);
    assert!(!run.contains(&3440), "{run:?}");
    r.plays_on_from(start, 1000, 4);
}

#[test]
fn step_forward_off_the_last_frame_then_play_restarts_like_a_settled_step() {
    let s = generate(Sample::AvH264);
    let settled = Rig::open(&[&s.path], false);
    assert_eq!(settled.seek(6000).ms, 5960);
    let want = settled.play_right_after_a_step(true);
    let r = Rig::open(&[&s.path], false);
    let (start, run) = held_seek_steps_then_play(&r, 6000, &[true]);
    assert_eq!(run[0], want, "{run:?}");
    r.plays_on_from(start, want, 5);
}

#[test]
fn a_queued_step_does_not_block_the_control_thread() {
    let s = generate(Sample::AvH264);
    let r = Rig::open(&[&s.path], false);
    r.seek_unanswered(3480);
    r.player.send(Cmd::Step { forward: false });
    r.player.send(Cmd::Play);
    let before = r.player.clock().generation();
    r.player.send(Cmd::Pause);
    let deadline = Instant::now() + Duration::from_millis(500);
    while r.player.clock().generation() == before {
        assert!(
            Instant::now() < deadline,
            "Pause not handled while a step is queued"
        );
        sleep(Duration::from_millis(5));
    }
}

#[test]
fn play_right_after_a_back_step_from_the_end_does_not_restart() {
    let s = generate(Sample::AvH264);
    let r = Rig::open(&[&s.path], false);
    assert_eq!(r.seek(6000).ms, 5960);
    assert_eq!(r.play_right_after_a_step(false), 5920);
}

fn encode_timed(
    dir: &Path,
    name: &str,
    setpts: &str,
    frames: u32,
    rate: u32,
    extra: &[&str],
) -> PathBuf {
    let path = dir.join(name);
    let source = format!(
        "testsrc2=size=160x120:rate={rate}:duration={}",
        frames / rate
    );
    let filter = format!("settb=1/1000,setpts='({setpts})/TB'");
    let status = Command::new(ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi"])
        .args(["-i", &source, "-vf", &filter, "-fps_mode", "passthrough"])
        .args(["-enc_time_base", "1/1000"])
        .args([
            "-c:v", "libx264", "-pix_fmt", "yuv420p", "-preset", "veryfast",
        ])
        .args(extra)
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    path
}

impl Rig {
    /// The frame a step brings up, if one does.
    fn try_step(&self, forward: bool) -> Option<Shown> {
        let n = self.len();
        self.player.send(Cmd::Step { forward });
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if let Some(f) = self.sink.frames.lock().unwrap().get(n) {
                return Some(*f);
            }
            sleep(Duration::from_millis(1));
        }
        None
    }

    /// Steps from the frame on screen through `route` (indexes into `times`, each one step from
    /// the one before), checking time and pixels.
    fn walk(
        &self,
        label: &str,
        times: &[i64],
        truth: &BTreeMap<i64, u64>,
        base: i64,
        route: &[usize],
    ) {
        for pair in route.windows(2) {
            let forward = pair[1] > pair[0];
            let shown = self
                .try_step(forward)
                .unwrap_or_else(|| panic!("{label}: no frame for the step to {}", pair[1]));
            assert_eq!(
                shown.ms,
                times[pair[1]] - base,
                "{label}: step to {}",
                pair[1]
            );
            assert_eq!(
                shown.pixels,
                Some(truth[&times[pair[1]]]),
                "{label}: pixels of {}",
                pair[1]
            );
        }
    }
}

struct Truth {
    times: Vec<i64>,
    pixels: BTreeMap<i64, u64>,
    base: i64,
}

fn truth_of(path: &Path) -> Truth {
    let pixels = reference(path);
    let times: Vec<i64> = pixels.keys().copied().collect();
    let base = times[0];
    Truth {
        times,
        pixels,
        base,
    }
}

/// Steps over the last `tail` and the first `head` frames, in both directions.
fn edges(r: &Rig, label: &str, t: &Truth, head: usize, tail: usize) {
    let last = t.times.len() - 1;
    assert_eq!(
        r.seek(t.times[last - tail] - t.base).ms,
        t.times[last - tail] - t.base
    );
    let up: Vec<usize> = (last - tail..=last).collect();
    r.walk(
        &format!("{label} forward to the end"),
        &t.times,
        &t.pixels,
        t.base,
        &up,
    );
    let down: Vec<usize> = (0..=head).rev().collect();
    r.seek(t.times[head] - t.base);
    r.walk(
        &format!("{label} back to the start"),
        &t.times,
        &t.pixels,
        t.base,
        &down,
    );
    let up: Vec<usize> = (0..=head).collect();
    r.walk(
        &format!("{label} forward from the start"),
        &t.times,
        &t.pixels,
        t.base,
        &up,
    );
}

fn each_mode(path: &Path, label: &str, head: usize, tail: usize) {
    let t = truth_of(path);
    for with_list in [true, false] {
        let r = if with_list {
            Rig::open(&[path], false)
        } else {
            Rig::open_without_list(&[path])
        };
        edges(&r, &format!("{label}, list {with_list}"), &t, head, tail);
        if !with_list {
            r.release();
        }
    }
}

#[test]
fn steps_near_the_ends_of_a_variable_frame_rate_clip_skip_and_repeat_nothing() {
    let dir = tempfile::tempdir().unwrap();
    // Slow frames, then a burst of dense ones: the average period is far from the end's.
    let dense_end = encode_timed(
        dir.path(),
        "dense_end.mkv",
        "if(lt(N,50),N*0.1,5+(N-50)*0.01)",
        75,
        25,
        &["-g", "20", "-bf", "2"],
    );
    each_mode(&dense_end, "dense end", 12, 20);
    // Dense frames, then a slow tail: the last frames are far apart.
    let slow_end = encode_timed(
        dir.path(),
        "slow_end.mkv",
        "if(lt(N,50),N*0.01,0.5+(N-50)*0.25)",
        75,
        25,
        &["-g", "20", "-bf", "2"],
    );
    each_mode(&slow_end, "slow end", 12, 12);
    let mp4 = encode_timed(
        dir.path(),
        "dense_end.mp4",
        "if(lt(N,50),N*0.1,5+(N-50)*0.01)",
        75,
        25,
        &["-g", "20", "-bf", "0"],
    );
    each_mode(&mp4, "dense end mp4", 12, 20);
}

#[test]
fn steps_across_a_variable_frame_rate_clip_edge_skip_and_repeat_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let a = encode_timed(
        dir.path(),
        "a.mkv",
        "if(lt(N,40),N*0.1,4+(N-40)*0.01)",
        60,
        25,
        &["-g", "20", "-bf", "2"],
    );
    let b = encode_timed(
        dir.path(),
        "b.mkv",
        "if(lt(N,20),N*0.01,0.2+(N-20)*0.1)",
        60,
        25,
        &["-g", "20", "-bf", "2"],
    );
    let (ta, tb) = (truth_of(&a), truth_of(&b));
    let r = Rig::open(&[&a, &b], false);
    // The timeline of the clips, from stepping through them with the list.
    let mut seen = vec![r.seek(0).ms];
    while let Some(f) = r.try_step(true) {
        seen.push(f.ms);
    }
    assert_eq!(seen.len(), ta.times.len() + tb.times.len());
    let gaps = |t: &Truth| t.times.windows(2).map(|w| w[1] - w[0]).collect::<Vec<_>>();
    let na = ta.times.len();
    assert_eq!(
        seen[..na].iter().map(|v| v + ta.base).collect::<Vec<_>>(),
        ta.times
    );
    assert_eq!(
        seen[na..]
            .windows(2)
            .map(|w| w[1] - w[0])
            .collect::<Vec<_>>(),
        gaps(&tb)
    );
    for with_list in [true, false] {
        let r = if with_list {
            Rig::open(&[&a, &b], false)
        } else {
            Rig::open_without_list(&[&a, &b])
        };
        let join = na;
        r.seek(seen[join - 14]);
        for (k, expect) in seen[join - 13..join + 14].iter().enumerate() {
            let f = r
                .try_step(true)
                .unwrap_or_else(|| panic!("list {with_list}: no frame after {}", join - 14 + k));
            assert_eq!(
                f.ms, *expect,
                "list {with_list}: forward over the join, step {k}"
            );
        }
        for (k, expect) in seen[join - 14..join + 13].iter().enumerate().rev() {
            let f = r
                .try_step(false)
                .unwrap_or_else(|| panic!("list {with_list}: no frame before"));
            assert_eq!(
                f.ms, *expect,
                "list {with_list}: back over the join, step {k}"
            );
        }
        if !with_list {
            r.release();
        }
    }
}

#[test]
fn steps_in_sparse_mpeg_ts_show_the_frame_next_to_the_one_on_screen() {
    let dir = tempfile::tempdir().unwrap();
    // (name, frames, rate, timing, gop, b-frames)
    let cases: [(&str, u32, u32, &str, &str, &str); 5] = [
        ("one_fps", 16, 1, "N+if(gte(N,8),9,0)", "3", "0"),
        ("big_gop", 20, 1, "N+if(gte(N,8),60,0)", "30", "0"),
        ("reordered", 20, 1, "N+if(gte(N,10),30,0)", "5", "2"),
        (
            "two_gaps",
            24,
            1,
            "N+if(gte(N,6),20,0)+if(gte(N,14),40,0)",
            "4",
            "0",
        ),
        ("fast", 100, 25, "N*0.04+if(gte(N,50),12,0)", "25", "2"),
    ];
    for (name, frames, rate, timing, gop, bf) in cases {
        let ts = encode_timed(
            dir.path(),
            &format!("{name}.ts"),
            timing,
            frames,
            rate,
            &["-g", gop, "-bf", bf],
        );
        let t = truth_of(&ts);
        let last = t.times.len() - 1;
        for with_list in [true, false] {
            let r = if with_list {
                Rig::open(&[&ts], false)
            } else {
                Rig::open_without_list(&[&ts])
            };
            let label = format!("{name}, list {with_list}");
            for from in (1..=last).rev().step_by(if rate == 1 { 1 } else { 7 }) {
                r.seek(t.times[from] - t.base);
                let route: Vec<usize> = (0..=from.min(4)).map(|k| from - k).collect();
                r.walk(
                    &format!("{label} back from {from}"),
                    &t.times,
                    &t.pixels,
                    t.base,
                    &route,
                );
            }
            for from in (0..last).step_by(if rate == 1 { 1 } else { 7 }) {
                r.seek(t.times[from] - t.base);
                let route: Vec<usize> = (from..=last.min(from + 4)).collect();
                r.walk(
                    &format!("{label} forward from {from}"),
                    &t.times,
                    &t.pixels,
                    t.base,
                    &route,
                );
            }
            if !with_list {
                r.release();
            }
        }
    }
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

impl Rig {
    /// Milliseconds a step takes to show its frame.
    fn timed_step(&self, forward: bool) -> f64 {
        let started = Instant::now();
        self.try_step(forward).expect("a frame");
        started.elapsed().as_secs_f64() * 1000.0
    }
}

/// Run with `--ignored --nocapture`: prints how long steps take, with and without the frame list.
#[test]
#[ignore]
fn step_timings() {
    let dir = tempfile::tempdir().unwrap();
    let a = encode_timed(
        dir.path(),
        "a.mkv",
        "if(lt(N,40),N*0.1,4+(N-40)*0.01)",
        60,
        25,
        &["-g", "20", "-bf", "2"],
    );
    let b = encode_timed(
        dir.path(),
        "b.mkv",
        "if(lt(N,20),N*0.01,0.2+(N-20)*0.1)",
        60,
        25,
        &["-g", "20", "-bf", "2"],
    );
    let na = truth_of(&a).times.len();
    for with_list in [false, true] {
        let mut rows = Vec::new();
        for _ in 0..3 {
            let r = if with_list {
                Rig::open(&[&a, &b], false)
            } else {
                Rig::open_without_list(&[&a, &b])
            };
            let mut seen = vec![r.seek(0).ms];
            while let Some(f) = r.try_step(true) {
                seen.push(f.ms);
            }
            r.seek(seen[10]);
            rows.push((
                "mid forward",
                (0..15).map(|_| r.timed_step(true)).collect::<Vec<_>>(),
            ));
            rows.push(("mid back", (0..15).map(|_| r.timed_step(false)).collect()));
            r.seek(seen[na - 8]);
            rows.push((
                "forward over the join",
                (0..16).map(|_| r.timed_step(true)).collect(),
            ));
            rows.push((
                "back over the join",
                (0..16).map(|_| r.timed_step(false)).collect(),
            ));
            if !with_list {
                r.release();
            }
        }
        for name in [
            "mid forward",
            "mid back",
            "forward over the join",
            "back over the join",
        ] {
            let all: Vec<f64> = rows
                .iter()
                .filter(|r| r.0 == name)
                .flat_map(|r| r.1.clone())
                .collect();
            let worst = all.iter().cloned().fold(0.0, f64::max);
            eprintln!(
                "TIMING list={with_list} {name}: median {:.1} ms, worst {:.1} ms",
                median(all),
                worst
            );
        }
    }
}

/// Run with `--ignored --nocapture` and `SHARPCUT_TEST_MEDIA_DIR` set to a folder for the media:
/// steps over a clip join with no frame list, one 250-frame group of 1080p frames per clip.
#[test]
#[ignore]
fn long_gop_join_timings() {
    let Some(dir) = std::env::var_os("SHARPCUT_TEST_MEDIA_DIR").map(PathBuf::from) else {
        eprintln!("SHARPCUT_TEST_MEDIA_DIR is not set: the long-GOP media would go there");
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    let make = |name: &str| {
        let path = dir.join(name);
        if !path.exists() {
            let status = Command::new(ffmpeg_bin())
                .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi"])
                .args(["-i", "testsrc2=size=1920x1080:rate=25:duration=10"])
                .args([
                    "-c:v", "libx264", "-pix_fmt", "yuv420p", "-preset", "veryfast",
                ])
                .args(["-g", "250", "-bf", "2"])
                .arg(&path)
                .status()
                .unwrap();
            assert!(status.success());
        }
        path
    };
    let (a, b) = (make("a.mp4"), make("b.mp4"));
    for hardware in [false, true] {
        for with_list in [false, true] {
            let (mut fwd, mut back) = (Vec::new(), Vec::new());
            for _ in 0..5 {
                let r = if with_list {
                    Rig::open(&[&a, &b], hardware)
                } else {
                    Rig::open_without_list_hw(&[&a, &b], hardware)
                };
                r.seek(9960);
                fwd.push(r.timed_step(true));
                let first_of_b = r.sink.frames.lock().unwrap().last().unwrap().ms;
                r.seek(first_of_b);
                back.push(r.timed_step(false));
                if !with_list {
                    r.release();
                }
            }
            eprintln!(
                "LONGGOP hardware={hardware} list={with_list}: forward off clip 1 last frame {fwd:.0?} ms, back from clip 2 first frame {back:.0?} ms"
            );
        }
    }
}

#[test]
fn a_step_off_the_last_picture_of_a_clip_with_longer_audio_skips_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.mkv");
    let status = Command::new(ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi"])
        .args(["-i", "testsrc2=size=160x120:rate=25:duration=3"])
        .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=6"])
        .args([
            "-c:v", "libx264", "-pix_fmt", "yuv420p", "-g", "50", "-bf", "2",
        ])
        .arg(&a)
        .status()
        .unwrap();
    assert!(status.success());
    let b = encode(dir.path(), "b.mp4", 2, &["-g", "50"]);
    let listed = Rig::open(&[&a, &b], false);
    let mut seen = vec![listed.seek(0).ms];
    while let Some(f) = listed.try_step(true) {
        seen.push(f.ms);
    }
    assert!(seen.len() > 100);
    let join = seen.iter().position(|&m| m >= 3000).unwrap();
    let r = Rig::open_without_list(&[&a, &b]);
    r.seek(seen[join - 6]);
    for (k, expect) in seen[join - 5..join + 6].iter().enumerate() {
        let f = r
            .try_step(true)
            .unwrap_or_else(|| panic!("no frame after {k}"));
        assert_eq!(f.ms, *expect, "step {k}");
    }
    r.release();
}

/// Run with `--ignored --nocapture` and `SHARPCUT_TEST_MEDIA_DIR` set: back steps through one
/// 250-frame group of 1080p frames, each step timed, with and without the frame list.
#[test]
#[ignore]
fn deep_back_step_timings() {
    let Some(dir) = std::env::var_os("SHARPCUT_TEST_MEDIA_DIR").map(PathBuf::from) else {
        eprintln!("SHARPCUT_TEST_MEDIA_DIR is not set: the long-GOP media would go there");
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("deep.mp4");
    if !path.exists() {
        let status = Command::new(ffmpeg_bin())
            .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi"])
            .args(["-i", "testsrc2=size=1920x1080:rate=25:duration=10"])
            .args([
                "-c:v", "libx264", "-pix_fmt", "yuv420p", "-preset", "veryfast",
            ])
            .args(["-g", "250", "-bf", "2"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success());
    }
    for hardware in [false, true] {
        for with_list in [false, true] {
            let r = if with_list {
                Rig::open(&[&path], hardware)
            } else {
                Rig::open_without_list_hw(&[&path], hardware)
            };
            r.seek(9800);
            let times: Vec<f64> = (0..120).map(|_| r.timed_step(false)).collect();
            let slow = times.iter().filter(|t| **t > 50.0).count();
            let worst = times.iter().cloned().fold(0.0, f64::max);
            let total: f64 = times.iter().sum();
            eprintln!(
                "DEEPBACK hardware={hardware} list={with_list}: 120 back steps total {total:.0} ms, median {:.1} ms, worst {worst:.0} ms, {slow} over 50 ms, last frame {} ms",
                median(times),
                r.sink.frames.lock().unwrap().last().unwrap().ms
            );
            if !with_list {
                r.release();
            }
        }
    }
}
