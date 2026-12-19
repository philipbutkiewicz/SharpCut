#[path = "../../sharpcut-media/tests/support/mod.rs"]
mod samples;
mod support;

use std::path::Path;
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

use samples::{Sample, generate};
use sharpcut_engine::PlaybackClock;
use sharpcut_engine::audio::AudioBackend;
use sharpcut_engine::player::{Command, Event, Player, PlayerSettings};
use sharpcut_media::{Demuxer, StreamKind};
use support::{EventLog, Presented, RecordingSink, SharedNull, millis, ms};

struct Rig {
    player: Player,
    sink: Arc<RecordingSink>,
    log: EventLog,
    clock: PlaybackClock,
    audio: SharedNull,
}

fn rig() -> Rig {
    let audio = SharedNull::new();
    let sink = RecordingSink::new();
    let log = EventLog::default();
    let backend: Box<dyn AudioBackend> = Box::new(audio.clone());
    let player = Player::new(sink.clone(), backend, log.callback());
    let clock = player.clock();
    sink.attach(clock.clone());
    Rig {
        player,
        sink,
        log,
        clock,
        audio,
    }
}

fn software() -> PlayerSettings {
    PlayerSettings {
        hardware_decode: false,
        ..PlayerSettings::default()
    }
}

fn frame_index_ready(e: &Event) -> bool {
    matches!(e, Event::FrameIndexReady { .. })
}

const WAIT: Duration = Duration::from_secs(10);

impl Rig {
    fn open(&self, path: &Path, settings: PlayerSettings) {
        self.player.send(Command::Open {
            clips: vec![path.to_path_buf()],
            settings,
        });
        assert!(
            self.log
                .wait_for(1, WAIT, |e| matches!(e, Event::Opened(_)))
        );
        assert!(self.log.wait_for(1, WAIT, frame_index_ready));
    }

    fn seek(&self, target_ms: i64, scrub: bool) {
        self.player.send(Command::Seek {
            target: ms(target_ms),
            scrub,
        });
    }

    fn step(&self, forward: bool) {
        self.player.send(Command::Step { forward });
    }

    fn wait_frames(&self, n: usize) -> Vec<Presented> {
        let deadline = Instant::now() + WAIT;
        loop {
            let frames = self.sink.frames();
            if frames.len() >= n {
                return frames;
            }
            assert!(
                Instant::now() < deadline,
                "only {} of {n} frames",
                frames.len()
            );
            sleep(Duration::from_millis(2));
        }
    }

    /// Waits for a new frame after `n` and returns it.
    fn next_frame(&self, n: usize) -> Presented {
        self.wait_frames(n + 1)[n].clone()
    }

    fn settle(&self) {
        sleep(Duration::from_millis(250));
    }
}

fn pts_ms(f: &Presented) -> i64 {
    millis(f.pts).round() as i64
}

/// Timeline times in milliseconds of every video packet, in presentation order.
fn stream_pts(path: &Path) -> Vec<i64> {
    let mut d = Demuxer::open(path, Some(usize::MAX)).unwrap();
    let start = d.info().start;
    let mut out = Vec::new();
    while let Some(p) = d.read().unwrap() {
        if p.kind != StreamKind::Video {
            continue;
        }
        let t = p.pts.or(p.dts).unwrap();
        let local = t.pts as f64 / t.tb.den as f64 * t.tb.num as f64
            - start.pts as f64 / start.tb.den as f64 * start.tb.num as f64;
        out.push((local * 1000.0).round() as i64);
    }
    out.sort_unstable();
    out.dedup();
    out
}

#[test]
fn exact_seek_presents_the_frame_at_the_target_and_play_continues() {
    let s = generate(Sample::AvH264);
    let r = rig();
    r.open(&s.path, software());
    let n = r.sink.len();
    r.seek(3000, false);
    let f = r.next_frame(n);
    assert_eq!(f.pts, ms(3000));
    assert_eq!(r.clock.now(), ms(3000));
    r.player.send(Command::Play);
    let g = r.next_frame(n + 1);
    assert_eq!(g.pts, ms(3040));
}

#[test]
fn exact_seek_between_frames_presents_the_frame_at_or_after() {
    let s = generate(Sample::AvH264);
    let r = rig();
    r.open(&s.path, software());
    let n = r.sink.len();
    r.seek(3010, false);
    assert_eq!(r.next_frame(n).pts, ms(3040));
    r.seek(3040, false);
    assert_eq!(r.next_frame(n + 1).pts, ms(3040));
    r.seek(3041, false);
    assert_eq!(r.next_frame(n + 2).pts, ms(3080));
}

#[test]
fn steps_forward_and_back_land_on_real_frames_of_a_vfr_clip() {
    let s = generate(Sample::AvVfr);
    let list = stream_pts(&s.path);
    let r = rig();
    r.open(&s.path, software());
    let base = r.sink.len();
    assert_eq!(pts_ms(&r.sink.frames()[0]), list[0]);
    for (k, want) in list.iter().enumerate().skip(1).take(20) {
        r.step(true);
        let f = r.next_frame(base + k - 1);
        assert_eq!(pts_ms(&f), *want, "forward step {k}");
    }
    for k in (0..20).rev() {
        r.step(false);
        let f = r.next_frame(base + 20 + (19 - k));
        assert_eq!(pts_ms(&f), list[k], "back step to {k}");
    }
    for f in r.sink.frames() {
        assert!(
            list.contains(&pts_ms(&f)),
            "{} not in the stream",
            pts_ms(&f)
        );
    }
}

#[test]
fn rapid_steps_forward_are_not_lost() {
    let s = generate(Sample::AvH264);
    let list = stream_pts(&s.path);
    let r = rig();
    r.open(&s.path, software());
    for _ in 0..12 {
        r.step(true);
    }
    let deadline = Instant::now() + WAIT;
    while pts_ms(r.sink.frames().last().unwrap()) != list[12] {
        assert!(
            Instant::now() < deadline,
            "stuck at {:?}",
            r.sink.frames().last().map(pts_ms)
        );
        sleep(Duration::from_millis(5));
    }
    r.settle();
    assert_eq!(pts_ms(r.sink.frames().last().unwrap()), list[12]);
    assert_eq!(r.clock.now(), ms(list[12]));
}

#[test]
fn step_back_crosses_a_keyframe_and_step_at_the_ends_does_nothing() {
    let s = generate(Sample::AvH264);
    let r = rig();
    r.open(&s.path, software());
    let n = r.sink.len();
    r.step(false);
    r.settle();
    assert_eq!(r.sink.len(), n, "stepped back before the first frame");
    r.seek(1000, false);
    assert_eq!(r.next_frame(n).pts, ms(1000));
    r.step(false);
    assert_eq!(r.next_frame(n + 1).pts, ms(960));
    r.seek(100_000, false);
    let last = r.next_frame(n + 2);
    assert_eq!(last.pts, ms(5960));
    r.step(true);
    r.settle();
    assert_eq!(r.sink.len(), n + 3, "stepped past the last frame");
}

#[test]
fn start_offset_clip_begins_at_timeline_zero_and_negative_targets_clamp() {
    let s = generate(Sample::AvStartOffset);
    let r = rig();
    r.open(&s.path, software());
    assert_eq!(r.sink.frames()[0].pts, ms(0));
    let n = r.sink.len();
    r.seek(2000, false);
    assert_eq!(r.next_frame(n).pts, ms(2000));
    r.seek(-5000, false);
    assert_eq!(r.next_frame(n + 1).pts, ms(0));
    assert_eq!(r.clock.now(), ms(0));
    r.seek(-1000, true);
    assert_eq!(r.next_frame(n + 2).pts, ms(0));
    r.seek(1500, true);
    assert_eq!(r.next_frame(n + 3).pts, ms(1000));
}

#[test]
fn seek_past_the_end_shows_the_last_frame_and_play_restarts() {
    let s = generate(Sample::AvH264);
    let r = rig();
    r.open(&s.path, software());
    let n = r.sink.len();
    r.seek(100_000, false);
    assert_eq!(r.next_frame(n).pts, ms(5960));
    r.settle();
    assert_eq!(r.clock.now(), ms(6000));
    r.player.send(Command::Play);
    assert_eq!(r.next_frame(n + 1).pts, ms(0));
}

#[test]
fn scrub_presents_the_keyframe_without_decoding_forward() {
    let s = generate(Sample::AvH264);
    let r = rig();
    r.open(&s.path, software());
    let n = r.sink.len();
    r.seek(3900, true);
    assert_eq!(r.next_frame(n).pts, ms(3000));
    r.settle();
    assert_eq!(r.sink.len(), n + 1, "scrub decoded forward");
    assert_eq!(r.clock.now(), ms(3900));
}

#[test]
fn paused_seek_emits_clock_at_the_target_and_stays_paused() {
    let s = generate(Sample::AvH264);
    let r = rig();
    r.open(&s.path, software());
    let n = r.sink.len();
    r.seek(2000, false);
    r.next_frame(n);
    let clocks = |log: &EventLog| {
        log.all()
            .into_iter()
            .filter_map(|e| match e {
                Event::Clock { position, playing } => Some((position, playing)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert!(clocks(&r.log).contains(&(ms(2000), false)));
    r.settle();
    assert_eq!(r.sink.len(), n + 1);
    assert_eq!(r.clock.now(), ms(2000));
}

#[test]
fn scrub_mutes_the_device_and_the_exact_seek_restores_it() {
    let s = generate(Sample::AvH264);
    let r = rig();
    r.open(&s.path, software());
    r.player.send(Command::SetVolume(0.5));
    r.player.send(Command::Play);
    sleep(Duration::from_millis(300));
    let n = r.sink.len();
    r.seek(3900, true);
    r.next_frame(n);
    r.settle();
    assert_eq!(r.audio.mute_calls().last(), Some(&true));
    let at = r.audio.log().len();
    sleep(Duration::from_millis(300));
    assert!(
        r.audio.log()[at..].iter().all(|e| e.media_time.is_none()),
        "audio rendered while scrubbing"
    );
    r.seek(3900, false);
    r.settle();
    assert_eq!(r.audio.mute_calls().last(), Some(&false));
}

#[test]
fn a_storm_of_scrub_seeks_never_shows_an_older_generation() {
    let s = generate(Sample::AvH264);
    let r = rig();
    r.open(&s.path, software());
    r.player.send(Command::Play);
    sleep(Duration::from_millis(300));
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut last = 0;
    let start = Instant::now();
    for i in 0..300u32 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        last = (state % 5900) as i64;
        r.seek(last, true);
        while start.elapsed() < Duration::from_micros(333 * (i as u64 + 1)) {
            std::hint::spin_loop();
        }
    }
    let want = last / 1000 * 1000;
    let deadline = Instant::now() + WAIT;
    while pts_ms(r.sink.frames().last().unwrap()) != want {
        assert!(Instant::now() < deadline, "last frame never arrived");
        sleep(Duration::from_millis(5));
    }
    r.settle();
    let frames = r.sink.frames();
    for w in frames.windows(2) {
        assert!(
            w[1].generation >= w[0].generation,
            "generation {} after {}",
            w[1].generation,
            w[0].generation
        );
    }
    let last_frame = frames.last().unwrap();
    assert_eq!(pts_ms(last_frame), want);
    assert_eq!(last_frame.generation, r.clock.generation());
    assert_eq!(r.sink.len(), frames.len(), "frames kept arriving");

    let at = r.audio.log().len();
    r.seek(4000, false);
    let n = frames.len();
    assert_eq!(r.next_frame(n).pts, ms(4000));
    sleep(Duration::from_millis(600));
    let tail = r.audio.log()[at..].to_vec();
    assert!(
        tail.iter().any(|e| e.media_time.is_some()),
        "audio never resumed"
    );
    for e in &tail {
        if let Some(t) = e.media_time {
            assert!(millis(t) >= 3900.0, "stale audio at {} ms", millis(t));
        }
    }
}

#[test]
fn seek_while_playing_holds_the_clock_until_the_frame_is_up() {
    let s = generate(Sample::Hd1080);
    let r = rig();
    r.open(&s.path, software());
    r.player.send(Command::Play);
    sleep(Duration::from_millis(600));
    let before = r.sink.frames();
    let old = before.last().unwrap().generation;
    r.seek(3900, false);
    let deadline = Instant::now() + WAIT;
    let fresh = loop {
        let new: Vec<Presented> = r
            .sink
            .frames()
            .into_iter()
            .filter(|f| f.generation > old)
            .collect();
        if new.len() >= 12 {
            break new;
        }
        assert!(Instant::now() < deadline, "only {} new frames", new.len());
        sleep(Duration::from_millis(5));
    };
    assert_eq!(fresh[0].pts, ms(3920));
    assert!(
        fresh[0].clock <= ms(3920),
        "the clock ran on while decoding: {} ms",
        millis(fresh[0].clock)
    );
    for w in fresh[..12].windows(2) {
        assert_eq!(
            pts_ms(&w[1]) - pts_ms(&w[0]),
            40,
            "frame dropped for lateness after the seek"
        );
    }
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    sorted[((sorted.len() as f64 * p).ceil() as usize).saturating_sub(1)]
}

fn scrub_latencies(settings: PlayerSettings) -> Vec<f64> {
    let s = generate(Sample::Hd1080);
    let r = rig();
    r.open(&s.path, settings);
    let mut state = 0x2545_f491_4f6c_dd1du64;
    let mut out = Vec::new();
    for _ in 0..40 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let target = (state % 7900) as i64;
        let n = r.sink.len();
        let t0 = Instant::now();
        r.seek(target, true);
        let f = r.next_frame(n);
        out.push(f.at.duration_since(t0).as_secs_f64() * 1000.0);
        sleep(Duration::from_millis(30));
    }
    out.sort_by(|a, b| a.partial_cmp(b).unwrap());
    out
}

#[test]
fn scrub_latency_at_1080p_stays_low() {
    let lat = scrub_latencies(software());
    let (p50, p95) = (percentile(&lat, 0.5), percentile(&lat, 0.95));
    println!("scrub 1080p software: p50 {p50:.1} ms, p95 {p95:.1} ms");
    assert!(p95 < 400.0, "p95 {p95:.1} ms");
    let lat = scrub_latencies(PlayerSettings::default());
    let (p50, p95) = (percentile(&lat, 0.5), percentile(&lat, 0.95));
    println!("scrub 1080p default (hardware where available): p50 {p50:.1} ms, p95 {p95:.1} ms");
    assert!(p95 < 400.0, "p95 {p95:.1} ms");
}

#[test]
fn play_after_a_scrub_resumes_from_the_scrub_position() {
    let s = generate(Sample::AvH264);
    let r = rig();
    r.open(&s.path, software());
    let n = r.sink.len();
    r.seek(3900, true);
    assert_eq!(r.next_frame(n).pts, ms(3000));
    r.player.send(Command::Play);
    assert_eq!(r.next_frame(n + 1).pts, ms(3920));
    assert_eq!(r.next_frame(n + 2).pts, ms(3960));
    assert_eq!(r.audio.mute_calls().last(), Some(&false));
}

#[test]
fn stepping_after_playback_continues_from_the_frame_on_screen() {
    let s = generate(Sample::AvH264);
    let list = stream_pts(&s.path);
    let r = rig();
    r.open(&s.path, software());
    r.player.send(Command::Play);
    sleep(Duration::from_millis(700));
    r.player.send(Command::Pause);
    r.settle();
    let n = r.sink.len();
    let shown = pts_ms(r.sink.frames().last().unwrap());
    let at = list.iter().position(|&p| p == shown).unwrap();
    r.step(true);
    assert_eq!(pts_ms(&r.next_frame(n)), list[at + 1]);
    r.settle();
    r.step(false);
    r.step(false);
    r.settle();
    assert_eq!(pts_ms(r.sink.frames().last().unwrap()), list[at - 1]);
    assert_eq!(r.clock.now(), ms(list[at - 1]));
}

#[test]
fn a_step_after_a_scrub_starts_from_the_scrub_position() {
    let s = generate(Sample::AvH264);
    let r = rig();
    r.open(&s.path, software());
    for (forward, want) in [(true, 3560), (false, 3480)] {
        let n = r.sink.len();
        r.seek(3500, true);
        r.next_frame(n);
        r.step(forward);
        let deadline = Instant::now() + WAIT;
        while pts_ms(r.sink.frames().last().unwrap()) != want {
            assert!(
                Instant::now() < deadline,
                "at {:?}, want {want}",
                r.sink.frames().last().map(pts_ms)
            );
            sleep(Duration::from_millis(5));
        }
    }
}

#[test]
fn playing_a_vfr_clip_shows_its_own_frame_times() {
    let s = generate(Sample::AvVfr);
    let list = stream_pts(&s.path);
    let r = rig();
    r.open(&s.path, software());
    r.player.send(Command::Play);
    let shown: Vec<i64> = r.wait_frames(20).iter().map(pts_ms).collect();
    assert!(shown.windows(2).all(|w| w[1] > w[0]), "{shown:?}");
    assert!(shown.iter().all(|t| list.contains(t)), "{shown:?}");
}
