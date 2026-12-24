#[path = "../../sharpcut-media/tests/support/mod.rs"]
mod samples;
mod support;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, sleep};
use std::time::{Duration, Instant};

use samples::{Sample, generate};
use sharpcut_engine::audio::AudioBackend;
use sharpcut_engine::messages::MessageKey;
use sharpcut_engine::player::{ClipSpan, Command, Event, OpenKind, Player, PlayerSettings};
use sharpcut_engine::{ClipId, ClipInfo, Editor, FrameIndex, PlaybackClock};
use sharpcut_media::{Rational, Timestamp};
use support::{EventLog, Presented, RecordingSink, SharedNull, millis, ms, wait_until};

const WAIT: Duration = Duration::from_secs(10);
const A_US: i64 = 6_000_000;
const B_US: i64 = 4_000_000;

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

fn paths(list: &[&samples::Generated]) -> Vec<PathBuf> {
    list.iter().map(|g| g.path.clone()).collect()
}

impl Rig {
    fn open(&self, clips: Vec<PathBuf>, settings: PlayerSettings) -> Vec<ClipSpan> {
        let n = clips.len();
        self.player.send(Command::Open { clips, settings });
        assert!(
            self.log
                .wait_for(1, WAIT, |e| matches!(e, Event::Opened(_))),
            "no Opened: {:?}",
            self.log.errors()
        );
        assert!(
            self.log
                .wait_for(n, WAIT, |e| matches!(e, Event::FrameIndexReady { .. })),
            "frame indexes missing"
        );
        self.log
            .all()
            .into_iter()
            .find_map(|e| match e {
                Event::Opened(s) => Some(s),
                _ => None,
            })
            .unwrap()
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

    fn next_frame(&self, n: usize) -> Presented {
        self.wait_frames(n + 1)[n].clone()
    }

    fn wait_clock(&self, at_least_ms: i64) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while millis(self.clock.now()) < at_least_ms as f64 {
            assert!(
                Instant::now() < deadline,
                "clock stuck at {:?}",
                self.clock.now()
            );
            sleep(Duration::from_millis(2));
        }
    }

    fn ended(&self) -> usize {
        self.log.count(|e| matches!(e, Event::Ended))
    }
}

fn us(t: Timestamp) -> i64 {
    t.rescale(Rational::new(1, 1_000_000)).pts
}

fn height(f: &Presented) -> u32 {
    f.height.expect("software pictures")
}

/// Samples the clock on its own thread until stopped.
struct ClockProbe {
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<Vec<(Instant, i64)>>>,
}

impl ClockProbe {
    fn start(clock: PlaybackClock) -> ClockProbe {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let handle = thread::spawn(move || {
            let mut out = Vec::new();
            while !flag.load(Ordering::Acquire) {
                out.push((Instant::now(), us(clock.now())));
                sleep(Duration::from_millis(2));
            }
            out
        });
        ClockProbe {
            stop,
            handle: Some(handle),
        }
    }

    fn finish(mut self) -> Vec<(Instant, i64)> {
        self.stop.store(true, Ordering::Release);
        self.handle.take().unwrap().join().unwrap()
    }
}

/// Largest backward step of the sampled clock whose value lies in `range`.
fn max_back(clock: &[(Instant, i64)], range: std::ops::Range<i64>) -> i64 {
    clock
        .windows(2)
        .filter(|w| range.contains(&w[1].1))
        .map(|w| w[0].1 - w[1].1)
        .max()
        .unwrap_or(0)
        .max(0)
}

/// The clock never steps back by more than 20 ms around `boundary` (or, on a
/// machine so loaded that steady playback does it too, by more than that
/// noise plus 10 ms), and never runs ahead of the wall time by much.
fn assert_clock_smooth(clock: &[(Instant, i64)], boundary: i64) {
    let window = boundary - 200_000..boundary + 300_000;
    let around = max_back(clock, window.clone());
    let steady = max_back(clock, 0..window.start).max(max_back(clock, window.end..i64::MAX));
    assert!(
        around <= 20_000.max(steady + 10_000),
        "clock stepped back {around} us around the boundary (steady {steady})"
    );
    for w in clock.windows(2) {
        let wall = w[1].0.duration_since(w[0].0).as_micros() as i64;
        let ahead = w[1].1 - w[0].1 - wall;
        assert!(
            ahead < 100_000,
            "clock jumped {ahead} us ahead at {}",
            w[1].1
        );
    }
}

fn goertzel(samples: &[f32], channels: usize, rate: f64, freq: f64) -> f64 {
    let w = 2.0 * std::f64::consts::PI * freq / rate;
    let coeff = 2.0 * w.cos();
    let (mut s1, mut s2) = (0.0f64, 0.0f64);
    let mut n = 0usize;
    for frame in samples.chunks(channels) {
        let s = frame[0] as f64 + coeff * s1 - s2;
        s2 = s1;
        s1 = s;
        n += 1;
    }
    let power = s1 * s1 + s2 * s2 - coeff * s1 * s2;
    power.sqrt() / n.max(1) as f64
}

#[test]
fn offsets_match_the_editor_for_clips_of_odd_durations() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let c = generate(Sample::TwoAudio);
    let r = rig();
    let spans = r.open(paths(&[&a, &b, &c]), software());
    assert_eq!(spans.len(), 3);
    let clips = spans
        .iter()
        .enumerate()
        .map(|(i, s)| ClipInfo {
            id: ClipId(i as u64),
            name: String::new(),
            duration: s.info.duration.unwrap(),
            frames: FrameIndex::new(vec![0], Rational::new(1, 25)),
        })
        .collect();
    let editor = Editor::with_clips(clips);
    for (i, s) in spans.iter().enumerate() {
        assert_eq!(s.index, i);
        assert_eq!(s.offset, editor.clip_offset(ClipId(i as u64)));
        assert_eq!(
            s.duration,
            s.info
                .duration
                .unwrap()
                .rescale(Rational::new(1, 1_000_000))
        );
    }
    assert_eq!(spans[0].offset.pts, 0);
    assert_eq!(
        spans[1].offset.pts, spans[0].duration.pts,
        "offsets are sums of rounded durations"
    );
}

#[test]
fn two_clips_play_gaplessly_with_one_ended_after_ten_seconds() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let r = rig();
    let spans = r.open(paths(&[&a, &b]), software());
    assert_eq!(spans[1].offset.pts, A_US);
    let started = Instant::now();
    let probe = ClockProbe::start(r.clock.clone());
    r.player.send(Command::Play);
    assert!(
        r.log
            .wait_for(1, Duration::from_secs(20), |e| matches!(e, Event::Ended)),
        "never ended"
    );
    let took = started.elapsed();
    sleep(Duration::from_millis(400));
    let clock = probe.finish();

    assert!(
        (Duration::from_millis(9_700)..Duration::from_millis(11_500)).contains(&took),
        "ended after {took:?}"
    );
    assert_eq!(r.ended(), 1, "Ended must arrive once");

    // (a) pts strictly increasing, no large gap, both sizes reach the sink
    let frames = r.sink.frames();
    for w in frames.windows(2) {
        assert!(
            w[1].pts > w[0].pts,
            "pts not increasing at {}",
            millis(w[1].pts)
        );
        if (5_700_000..6_300_000).contains(&us(w[1].pts)) {
            let gap = millis(w[1].pts) - millis(w[0].pts);
            assert!(gap <= 50.0, "gap of {gap} ms before {}", millis(w[1].pts));
        }
    }
    assert!(
        frames.len() >= 250,
        "{} frames over 10 s (expected 270)",
        frames.len()
    );
    let heights: Vec<u32> = frames.iter().map(height).collect();
    assert!(heights.contains(&240) && heights.contains(&180));
    let first_b = frames.iter().position(|f| height(f) == 180).unwrap();
    assert_eq!(us(frames[first_b].pts), A_US);
    assert!(frames[..first_b].iter().all(|f| height(f) == 240));
    assert!(frames[first_b..].iter().all(|f| height(f) == 180));
    assert_eq!(
        us(frames.last().unwrap().pts),
        A_US + B_US - 33_333,
        "last frame of the second clip"
    );

    // (b) the clock never runs backward across the boundary and follows the frames
    assert_clock_smooth(&clock, A_US);
    for f in &frames {
        let d = (millis(f.pts) - millis(f.clock)).abs();
        assert!(d < 40.0, "frame {} ms, clock off by {d} ms", millis(f.pts));
    }
    let across: Vec<_> = clock
        .iter()
        .filter(|(_, c)| (5_800_000..6_300_000).contains(c))
        .collect();
    assert!(across.len() > 50, "clock sampled across the boundary");

    // (d) decoders of the next clip open early, never more than two demuxers
    let stats = r.player.clip_stats();
    assert!(stats.max_demuxers <= 2, "{} demuxers", stats.max_demuxers);
    for kind in [OpenKind::Demuxer, OpenKind::VideoDecoder] {
        let open = stats
            .opens
            .iter()
            .find(|o| o.kind == kind && o.clip == 1)
            .unwrap_or_else(|| panic!("clip 1 {kind:?} never opened"));
        let lead = A_US - us(open.position);
        assert!(
            (1_000_000..=1_700_000).contains(&lead),
            "{kind:?} of clip 1 opened {lead} us before the boundary"
        );
    }
}

#[test]
fn audio_crosses_the_boundary_without_silence_and_changes_pitch() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let r = rig();
    r.open(paths(&[&a, &b]), software());
    let n = r.sink.len();
    r.player.send(Command::Seek {
        target: ms(4000),
        scrub: false,
    });
    r.next_frame(n);
    r.player.send(Command::Play);
    r.wait_clock(7_500);
    sleep(Duration::from_millis(300));
    r.player.send(Command::Pause);
    let log = r.audio.log();
    let rate = 48_000.0;

    let start = log
        .iter()
        .position(|e| e.media_time.is_some_and(|t| millis(t) >= 5_000.0))
        .expect("audio from 5 s");
    let stop = log
        .iter()
        .position(|e| e.media_time.is_some_and(|t| millis(t) >= 7_000.0))
        .expect("audio to 7 s");
    let mut run = 0usize;
    let mut longest = 0usize;
    let mut longest_at = 0.0;
    let mut entry_time = 0.0;
    let mut before = Vec::new();
    let mut after = Vec::new();
    for e in &log[start..stop] {
        let t = e.media_time.map(millis);
        if let Some(t) = t {
            entry_time = t;
        }
        for frame in e.samples.chunks(2) {
            if frame[0].abs() < 1e-3 && frame[1].abs() < 1e-3 {
                run += 1;
                if run > longest {
                    longest = run;
                    longest_at = entry_time;
                }
            } else {
                run = 0;
            }
        }
        match t {
            Some(t) if t < 5_900.0 => before.extend_from_slice(&e.samples),
            Some(t) if t > 6_100.0 => after.extend_from_slice(&e.samples),
            _ => {}
        }
    }
    let longest_ms = longest as f64 / rate * 1000.0;
    assert!(
        longest_ms <= 10.0,
        "silence of {longest_ms} ms near {longest_at} ms ({longest} frames)"
    );
    assert!(before.len() > 2 * 48_000 / 2 && after.len() > 2 * 48_000 / 2);
    let (a440, a660) = (
        goertzel(&before, 2, rate, 440.0),
        goertzel(&before, 2, rate, 660.0),
    );
    assert!(
        a440 > 0.02 && a440 > 10.0 * a660,
        "first clip {a440} {a660}"
    );
    let (b440, b660) = (
        goertzel(&after, 2, rate, 440.0),
        goertzel(&after, 2, rate, 660.0),
    );
    assert!(
        b660 > 0.02 && b660 > 10.0 * b440,
        "second clip {b440} {b660}"
    );
}

#[test]
fn seek_and_step_resolve_across_clips() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let r = rig();
    r.open(paths(&[&a, &b]), software());
    let n = r.sink.len();
    r.player.send(Command::Seek {
        target: ms(7000),
        scrub: false,
    });
    let f = r.next_frame(n);
    assert_eq!(us(f.pts), 7_000_000);
    assert_eq!(height(&f), 180);
    assert_eq!(us(r.clock.now()), 7_000_000);

    r.player.send(Command::Seek {
        target: ms(5960),
        scrub: false,
    });
    let last_a = r.next_frame(n + 1);
    assert_eq!(us(last_a.pts), 5_960_000);
    assert_eq!(height(&last_a), 240);

    r.player.send(Command::Step { forward: true });
    let first_b = r.next_frame(n + 2);
    assert_eq!(us(first_b.pts), A_US, "first frame of the second clip");
    assert_eq!(height(&first_b), 180);

    r.player.send(Command::Step { forward: false });
    let back = r.next_frame(n + 3);
    assert_eq!(us(back.pts), 5_960_000, "last frame of the first clip");
    assert_eq!(height(&back), 240);

    r.player.send(Command::Step { forward: true });
    r.player.send(Command::Step { forward: true });
    sleep(Duration::from_millis(400));
    let last = r.sink.frames().last().unwrap().clone();
    assert_eq!(
        us(last.pts),
        A_US + 33_333,
        "two steps from the last frame of the first clip"
    );
    assert_eq!(height(&last), 180);
}

#[test]
fn seeks_cross_in_both_directions_while_the_other_clip_is_open() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let r = rig();
    r.open(paths(&[&a, &b]), software());
    let n = r.sink.len();
    // Clip 1 is the pipeline: jump into clip 2, playing.
    r.player.send(Command::Play);
    r.wait_clock(300);
    r.player.send(Command::Seek {
        target: ms(8000),
        scrub: false,
    });
    let target = r.sink.frames();
    let _ = target;
    let deadline = Instant::now() + WAIT;
    let f = loop {
        let frames = r.sink.frames();
        if let Some(f) = frames[n..].iter().find(|f| us(f.pts) >= 8_000_000) {
            break f.clone();
        }
        assert!(Instant::now() < deadline, "no frame at 8 s");
        sleep(Duration::from_millis(5));
    };
    assert_eq!(us(f.pts), 8_000_000);
    assert_eq!(height(&f), 180);
    r.wait_clock(8_400);
    // Clip 2 is the pipeline: jump back into clip 1.
    let m = r.sink.len();
    r.player.send(Command::Seek {
        target: ms(2000),
        scrub: false,
    });
    let deadline = Instant::now() + WAIT;
    let g = loop {
        let frames = r.sink.frames();
        if let Some(f) = frames[m..].iter().find(|f| us(f.pts) < 3_000_000) {
            break f.clone();
        }
        assert!(Instant::now() < deadline, "no frame near 2 s");
        sleep(Duration::from_millis(5));
    };
    assert_eq!(us(g.pts), 2_000_000);
    assert_eq!(height(&g), 240);
    r.wait_clock(2_300);
    let all = r.sink.frames();
    let after: Vec<_> = all
        .iter()
        .skip_while(|f| us(f.pts) != 2_000_000 || height(f) != 240)
        .collect();
    for w in after.windows(2) {
        assert!(w[1].pts > w[0].pts);
    }
    assert!(r.log.errors().is_empty(), "{:?}", r.log.errors());
}

#[test]
fn scrubbing_across_the_boundary_lands_in_the_right_clip() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let r = rig();
    r.open(paths(&[&a, &b]), software());
    let n = r.sink.len();
    for t in [5_000, 7_500, 6_100, 2_000, 9_000] {
        r.player.send(Command::Seek {
            target: ms(t),
            scrub: true,
        });
        sleep(Duration::from_millis(150));
    }
    let frames = r.sink.frames();
    let last = frames.last().unwrap();
    assert!(frames.len() > n);
    assert_eq!(height(last), 180);
    assert!(
        us(last.pts) <= 9_000_000 && us(last.pts) >= 8_900_000,
        "{}",
        us(last.pts)
    );
}

#[test]
fn set_playlist_appends_during_playback_without_moving_the_clock() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let c = generate(Sample::VideoOnly);
    let r = rig();
    r.open(paths(&[&a, &b]), software());
    r.player.send(Command::Seek {
        target: ms(8500),
        scrub: false,
    });
    r.next_frame(r.sink.len());
    let n = r.sink.len();
    r.player.send(Command::Play);
    r.wait_clock(8_700);
    let before_clock = us(r.clock.now());
    let before_wall = Instant::now();
    r.player.send(Command::SetPlaylist {
        clips: paths(&[&a, &b, &c]),
    });
    sleep(Duration::from_millis(100));
    let after_clock = us(r.clock.now());
    let wall = before_wall.elapsed().as_micros() as i64;
    assert!(
        (after_clock - before_clock - wall).abs() < 40_000,
        "clock moved {} us in {wall} us",
        after_clock - before_clock
    );
    assert_eq!(
        r.log.count(|e| matches!(e, Event::Opened(_))),
        1,
        "no new Opened"
    );
    assert_eq!(r.ended(), 0);
    r.wait_clock(10_600);
    sleep(Duration::from_millis(150));
    let frames = r.sink.frames();
    let frames = &frames[n..];
    for w in frames.windows(2) {
        assert!(w[1].pts > w[0].pts);
        let gap = millis(w[1].pts) - millis(w[0].pts);
        assert!(gap <= 50.0, "dropped a frame before {}", millis(w[1].pts));
    }
    let third: Vec<_> = frames.iter().filter(|f| us(f.pts) >= 10_000_000).collect();
    assert!(third.len() > 10, "third clip frames: {}", third.len());
    assert_eq!(height(third[0]), 240);
    assert_eq!(us(third[0].pts), 10_000_000);
    assert!(
        r.log
            .wait_for(3, WAIT, |e| matches!(e, Event::FrameIndexReady { .. })),
        "index of the appended clip"
    );
    assert_eq!(r.ended(), 0);
}

#[test]
fn set_playlist_in_the_last_second_of_the_last_clip_is_not_too_late() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let c = generate(Sample::VideoOnly);
    let r = rig();
    r.open(paths(&[&a, &b]), software());
    r.player.send(Command::Seek {
        target: ms(9000),
        scrub: false,
    });
    r.next_frame(r.sink.len());
    r.player.send(Command::Play);
    r.wait_clock(9_750);
    r.player.send(Command::SetPlaylist {
        clips: paths(&[&a, &b, &c]),
    });
    r.wait_clock(10_500);
    assert_eq!(r.ended(), 0, "ended although a clip followed");
    let frames = r.sink.frames();
    assert!(
        frames
            .iter()
            .any(|f| us(f.pts) >= 10_000_000 && height(f) == 240)
    );
}

fn playlist_changes(r: &Rig) -> Vec<Vec<ClipSpan>> {
    r.log
        .all()
        .into_iter()
        .filter_map(|e| match e {
            Event::PlaylistChanged(s) => Some(s),
            _ => None,
        })
        .collect()
}

#[test]
fn set_playlist_reports_spans_and_never_opens() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let c = generate(Sample::TwoAudio);
    let r = rig();
    let spans = r.open(paths(&[&a, &b]), software());
    r.player.send(Command::SetPlaylist {
        clips: paths(&[&a, &b, &c]),
    });
    assert!(
        r.log
            .wait_for(1, WAIT, |e| matches!(e, Event::PlaylistChanged(_)))
    );
    let grown = playlist_changes(&r).remove(0);
    assert_eq!(grown.len(), 3);
    let clips = grown
        .iter()
        .enumerate()
        .map(|(i, s)| ClipInfo {
            id: ClipId(i as u64),
            name: String::new(),
            duration: s.info.duration.unwrap(),
            frames: FrameIndex::new(vec![0], Rational::new(1, 25)),
        })
        .collect();
    let editor = Editor::with_clips(clips);
    for (i, s) in grown.iter().enumerate() {
        assert_eq!(s.index, i);
        assert_eq!(s.offset, editor.clip_offset(ClipId(i as u64)));
    }
    assert_eq!(grown[0].offset, spans[0].offset);
    assert_eq!(grown[1].offset, spans[1].offset);

    r.player.send(Command::SetPlaylist {
        clips: paths(&[&a, &b]),
    });
    assert!(
        r.log
            .wait_for(2, WAIT, |e| matches!(e, Event::PlaylistChanged(_)))
    );
    assert_eq!(playlist_changes(&r)[1].len(), 2);
    assert_eq!(r.log.count(|e| matches!(e, Event::OpenStarted)), 1);
    assert_eq!(r.log.count(|e| matches!(e, Event::Opened(_))), 1);
    assert!(r.log.errors().is_empty());
}

#[test]
fn a_playlist_that_does_not_extend_the_loaded_one_is_rejected() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let c = generate(Sample::VideoOnly);
    let r = rig();
    r.open(paths(&[&a, &b]), software());
    r.player.send(Command::Seek {
        target: ms(5000),
        scrub: false,
    });
    r.next_frame(r.sink.len());
    r.player.send(Command::Play);
    r.wait_clock(5_300);
    for clips in [paths(&[&c, &b]), paths(&[&a, &c]), Vec::new(), paths(&[&c])] {
        r.player.send(Command::SetPlaylist { clips });
    }
    assert!(r.log.wait_for(4, WAIT, |e| matches!(e, Event::Error(_))));
    assert_eq!(
        r.log.errors(),
        vec![sharpcut_engine::MessageKey::PlayerBadPlaylist; 4]
    );
    r.wait_clock(6_600);
    assert_eq!(r.log.count(|e| matches!(e, Event::OpenStarted)), 1);
    assert_eq!(r.log.count(|e| matches!(e, Event::Opened(_))), 1);
    assert!(playlist_changes(&r).is_empty());
    let frames = r.sink.frames();
    assert!(frames.iter().any(|f| us(f.pts) >= A_US && height(f) == 180));
    assert_eq!(r.ended(), 0);
}

#[test]
fn an_undone_append_leaves_nothing_of_the_removed_clip_for_the_next_one() {
    let base = generate(Sample::AvSecond);
    let removed = generate(Sample::AvH264);
    let next = generate(Sample::AvSecond);
    let r = rig();
    r.open(paths(&[&base]), software());
    r.player.send(Command::Seek {
        target: ms(2900),
        scrub: false,
    });
    r.next_frame(r.sink.len());
    r.player.send(Command::Play);
    r.player.send(Command::SetPlaylist {
        clips: paths(&[&base, &removed]),
    });
    let deadline = Instant::now() + WAIT;
    while !r
        .player
        .clip_stats()
        .opens
        .iter()
        .any(|o| o.clip == 1 && o.kind == OpenKind::VideoDecoder)
    {
        assert!(
            Instant::now() < deadline,
            "the next decoder was never opened"
        );
        sleep(Duration::from_millis(5));
    }
    r.player.send(Command::SetPlaylist {
        clips: paths(&[&base]),
    });
    assert!(
        r.log
            .wait_for(2, WAIT, |e| matches!(e, Event::PlaylistChanged(_)))
    );
    let index_events = |r: &Rig| {
        r.log.count(|e| {
            matches!(
                e,
                Event::FrameIndexReady { clip: 1, .. } | Event::KeyframesReady { clip: 1, .. }
            )
        })
    };
    let at_undo = index_events(&r);
    sleep(Duration::from_millis(1500));
    assert_eq!(
        index_events(&r),
        at_undo,
        "a late index of the removed clip"
    );
    r.player.send(Command::SetPlaylist {
        clips: paths(&[&base, &next]),
    });
    assert!(
        r.log
            .wait_for(3, WAIT, |e| matches!(e, Event::PlaylistChanged(_)))
    );
    assert!(
        r.log.wait_for(at_undo + 2, WAIT, |e| {
            matches!(
                e,
                Event::FrameIndexReady { clip: 1, .. } | Event::KeyframesReady { clip: 1, .. }
            )
        }),
        "index of the new clip"
    );
    let index = r
        .log
        .all()
        .into_iter()
        .rev()
        .find_map(|e| match e {
            Event::FrameIndexReady { clip: 1, frames } => Some(frames),
            _ => None,
        })
        .unwrap();
    let step = index
        .snap(Timestamp::new(35, Rational::new(1, 1000)))
        .to_seconds();
    assert!(
        (step - 1.0 / 30.0).abs() < 0.001,
        "frame index of the removed 25 fps clip: {step}"
    );

    let n = r.sink.len();
    r.player.send(Command::Seek {
        target: ms(3500),
        scrub: false,
    });
    r.next_frame(n);
    r.player.send(Command::Play);
    r.wait_clock(5_200);
    r.player.send(Command::Pause);
    let frames = r.sink.frames();
    let after: Vec<_> = frames.iter().filter(|f| us(f.pts) >= 4_000_000).collect();
    assert!(after.len() > 10);
    assert!(
        after.iter().all(|f| height(f) == 180),
        "a picture of the removed clip"
    );
    let log = r.audio.log();
    assert_tone(&tone(&log, 4_300.0..5_100.0), 660.0, 440.0);
    assert!(r.log.errors().is_empty(), "{:?}", r.log.errors());
}

#[test]
fn an_undone_append_shortens_the_playlist() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let r = rig();
    r.open(paths(&[&a, &b]), software());
    r.player.send(Command::Play);
    r.wait_clock(500);
    r.player.send(Command::SetPlaylist {
        clips: paths(&[&a]),
    });
    assert!(
        r.log
            .wait_for(1, Duration::from_secs(10), |e| matches!(e, Event::Ended))
    );
    assert_eq!(r.ended(), 1);
    let frames = r.sink.frames();
    assert!(
        frames.iter().all(|f| height(f) == 240),
        "clip 2 was dropped"
    );
    assert_eq!(r.log.count(|e| matches!(e, Event::Opened(_))), 1);
}

#[test]
fn a_first_clip_with_two_audio_tracks_plays_into_the_next() {
    let a = generate(Sample::TwoAudio);
    let b = generate(Sample::AvSecond);
    let r = rig();
    let spans = r.open(paths(&[&a, &b]), software());
    assert_eq!(spans[0].info.audio_tracks.len(), 2);
    let boundary = us(spans[1].offset);
    let n = r.sink.len();
    r.player.send(Command::Seek {
        target: Timestamp::new(boundary - 1_500_000, Rational::new(1, 1_000_000)),
        scrub: false,
    });
    r.next_frame(n);
    r.player.send(Command::Play);
    r.wait_clock((boundary / 1000) + 600);
    let frames = r.sink.frames();
    assert!(frames.iter().any(|f| height(f) == 180));
    assert!(r.log.errors().is_empty(), "{:?}", r.log.errors());
    let log = r.audio.log();
    let rendered = log.iter().filter(|e| e.media_time.is_some()).count();
    assert!(rendered > 10);
}

#[test]
fn a_video_only_second_clip_keeps_the_clock_running_when_the_audio_ends() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::VideoOnly);
    let r = rig();
    r.open(paths(&[&a, &b]), software());
    let n = r.sink.len();
    r.player.send(Command::Seek {
        target: ms(4500),
        scrub: false,
    });
    r.next_frame(n);
    let probe = ClockProbe::start(r.clock.clone());
    r.player.send(Command::Play);
    r.wait_clock(7_500);
    let clock = probe.finish();
    assert_clock_smooth(&clock, A_US);
    let frames = r.sink.frames();
    let post: Vec<_> = frames.iter().filter(|f| us(f.pts) >= A_US).collect();
    assert!(post.len() > 20);
    for f in &post {
        assert!((millis(f.pts) - millis(f.clock)).abs() < 60.0);
    }
    assert!(r.log.errors().is_empty(), "{:?}", r.log.errors());
}

#[test]
fn a_video_only_first_clip_hands_over_to_audio_in_the_second() {
    let a = generate(Sample::VideoOnly);
    let b = generate(Sample::AvH264);
    let r = rig();
    let spans = r.open(paths(&[&a, &b]), software());
    let boundary = us(spans[1].offset);
    let n = r.sink.len();
    r.player.send(Command::Seek {
        target: Timestamp::new(boundary - 1_500_000, Rational::new(1, 1_000_000)),
        scrub: false,
    });
    r.next_frame(n);
    let probe = ClockProbe::start(r.clock.clone());
    r.player.send(Command::Play);
    r.wait_clock((boundary / 1000) + 1_500);
    let clock = probe.finish();
    assert_clock_smooth(&clock, boundary);
    let log = r.audio.log();
    let first = log
        .iter()
        .find_map(|e| e.media_time)
        .expect("audio of the second clip");
    assert!(
        us(first) >= boundary - 20_000,
        "audio started at {} us, before the second clip ({boundary})",
        us(first)
    );
    assert!(
        log.iter()
            .flat_map(|e| e.samples.iter())
            .any(|s| s.abs() > 0.05)
    );
    assert!(r.log.errors().is_empty(), "{:?}", r.log.errors());
}

#[test]
fn hardware_decode_settings_play_across_the_boundary() {
    #[cfg(target_os = "linux")]
    samples::register_renderer(true);
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let r = rig();
    r.open(paths(&[&a, &b]), PlayerSettings::default());
    r.player.send(Command::Seek {
        target: ms(5000),
        scrub: false,
    });
    r.next_frame(r.sink.len());
    let n = r.sink.len();
    r.player.send(Command::Play);
    r.wait_clock(7_000);
    let frames = r.sink.frames();
    let frames = &frames[n..];
    for w in frames.windows(2) {
        assert!(w[1].pts > w[0].pts);
        if (5_700_000..6_300_000).contains(&us(w[1].pts)) {
            assert!(millis(w[1].pts) - millis(w[0].pts) <= 50.0);
        }
    }
    assert!(frames.iter().any(|f| us(f.pts) >= A_US + 500_000));
    assert!(r.log.errors().is_empty(), "{:?}", r.log.errors());
}

/// H.264 this wide is refused by most GPUs, some of them only once decoding begins.
#[test]
fn playback_runs_into_a_clip_the_gpu_refuses() {
    #[cfg(target_os = "linux")]
    samples::register_renderer(true);
    let a = generate(Sample::AvH264);
    let dir = tempfile::tempdir().unwrap();
    let wide = dir.path().join("wide.mp4");
    let status = std::process::Command::new(samples::ffmpeg())
        .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi"])
        .args(["-i", "testsrc2=size=8320x240:rate=25:duration=3"])
        .args(["-c:v", "libx264", "-preset", "ultrafast"])
        .args(["-pix_fmt", "yuv420p"])
        .arg(&wide)
        .status()
        .unwrap();
    assert!(status.success());
    let r = rig();
    r.open(vec![a.path.clone(), wide], PlayerSettings::default());
    r.player.send(Command::Seek {
        target: ms(5000),
        scrub: false,
    });
    r.next_frame(r.sink.len());
    let n = r.sink.len();
    r.player.send(Command::Play);
    r.wait_clock(8_000);
    let frames = r.sink.frames();
    let times: Vec<i64> = frames[n..].iter().map(|f| us(f.pts)).collect();
    // Going to software may show the frame on screen once more.
    let again = times.windows(2).filter(|w| w[1] <= w[0]).count();
    assert!(again <= 1, "{times:?}");
    assert!(*times.last().unwrap() >= A_US + 1_500_000, "{times:?}");
    let notices = r
        .log
        .count(|e| matches!(e, Event::Notice(MessageKey::PlayerHwFallback)));
    assert!(notices <= 1, "{notices} notices");
    assert!(r.log.errors().is_empty(), "{:?}", r.log.errors());
}

#[test]
fn pausing_and_resuming_around_the_boundary_keeps_the_order() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let r = rig();
    r.open(paths(&[&a, &b]), software());
    r.player.send(Command::Seek {
        target: ms(5600),
        scrub: false,
    });
    r.next_frame(r.sink.len());
    let n = r.sink.len();
    r.player.send(Command::Play);
    r.wait_clock(5_900);
    r.player.send(Command::Pause);
    sleep(Duration::from_millis(300));
    let paused_at = r.sink.len();
    sleep(Duration::from_millis(300));
    assert_eq!(r.sink.len(), paused_at, "frames while paused");
    r.player.send(Command::Play);
    r.wait_clock(6_600);
    let frames = r.sink.frames();
    for w in frames[n..].windows(2) {
        assert!(w[1].pts > w[0].pts);
        if (5_700_000..6_300_000).contains(&us(w[1].pts)) {
            assert!(millis(w[1].pts) - millis(w[0].pts) <= 50.0);
        }
    }
    assert!(frames.iter().any(|f| us(f.pts) >= A_US && height(f) == 180));
}

#[test]
fn rapid_seeks_across_clips_end_on_the_last_target() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let r = rig();
    r.open(paths(&[&a, &b]), software());
    r.player.send(Command::Play);
    let mut x: u64 = 12345;
    for i in 0..300 {
        x = x
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let t = ((x >> 33) % 9_900) as i64;
        r.player.send(Command::Seek {
            target: ms(t),
            scrub: i % 3 != 0,
        });
        if i % 7 == 0 {
            sleep(Duration::from_millis(3));
        }
    }
    let n = r.sink.len();
    r.player.send(Command::Seek {
        target: ms(8000),
        scrub: false,
    });
    let deadline = Instant::now() + WAIT;
    loop {
        let frames = r.sink.frames();
        if frames[n..].iter().any(|f| us(f.pts) == 8_000_000) {
            break;
        }
        assert!(Instant::now() < deadline, "no frame at 8 s");
        sleep(Duration::from_millis(5));
    }
    sleep(Duration::from_millis(200));
    let frames = r.sink.frames();
    let last = frames.last().unwrap();
    assert!(
        us(last.pts) >= 8_000_000,
        "stale frame {} after the last seek",
        us(last.pts)
    );
    for w in frames.windows(2) {
        assert!(
            w[1].generation >= w[0].generation,
            "frame of an older generation"
        );
    }
    assert!(r.player.clip_stats().max_demuxers <= 2);
    assert!(r.log.errors().is_empty(), "{:?}", r.log.errors());
}

/// Interleaved stereo samples of the log entries whose media time is in `range` (ms).
fn tone(log: &[sharpcut_engine::audio::NullEntry], range: std::ops::Range<f64>) -> Vec<f32> {
    log.iter()
        .filter(|e| e.media_time.is_some_and(|t| range.contains(&millis(t))))
        .flat_map(|e| e.samples.iter().copied())
        .collect()
}

fn assert_tone(samples: &[f32], want: f64, other: f64) {
    assert!(samples.len() > 48_000 / 4, "only {} samples", samples.len());
    let (a, b) = (
        goertzel(samples, 2, 48_000.0, want),
        goertzel(samples, 2, 48_000.0, other),
    );
    assert!(a > 0.02 && a > 10.0 * b, "{want} Hz {a}, {other} Hz {b}");
}

#[test]
fn double_speed_plays_across_the_boundary_at_the_corrected_pitch() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let r = rig();
    r.open(paths(&[&a, &b]), software());
    r.player.send(Command::SetSpeed(2.0));
    let n = r.sink.len();
    let started = Instant::now();
    r.player.send(Command::Play);
    r.wait_clock(7_200);
    let frames = r.sink.frames();
    let first_b = frames[n..]
        .iter()
        .find(|f| us(f.pts) >= A_US)
        .expect("a frame of the second clip");
    let wall = first_b.at.duration_since(started).as_secs_f64();
    assert!(wall > 2.6, "boundary after {wall} s of wall time");
    // The pace of most seconds: a busy computer shows single frames late.
    let a = frames[n..].iter().filter(|f| us(f.pts) < A_US);
    let a: Vec<&Presented> = a.collect();
    let mut pace: Vec<f64> = (a.iter().enumerate())
        .filter_map(|(i, from)| {
            let to = a[i..]
                .iter()
                .find(|f| us(f.pts) >= us(from.pts) + 1_000_000)?;
            let media = (us(to.pts) - us(from.pts)) as f64 / 1e6;
            Some(media / to.at.duration_since(from.at).as_secs_f64())
        })
        .collect();
    pace.sort_by(f64::total_cmp);
    let usual = pace[pace.len() / 2];
    assert!((1.7..2.3).contains(&usual), "at {usual} times the speed");
    for w in frames[n..].windows(2) {
        assert!(w[1].pts > w[0].pts);
    }
    r.player.send(Command::Pause);
    let log = r.audio.log();
    assert_tone(&tone(&log, 4_500.0..5_800.0), 440.0, 660.0);
    assert_tone(&tone(&log, 6_300.0..7_100.0), 660.0, 440.0);
    assert!(r.log.errors().is_empty(), "{:?}", r.log.errors());
}

#[test]
fn the_audio_track_applies_to_the_first_clip_and_the_second_keeps_its_default() {
    let a = generate(Sample::TwoAudio);
    let b = generate(Sample::AvH264);
    let r = rig();
    let spans = r.open(paths(&[&a, &b]), software());
    assert_eq!(spans[0].info.audio_tracks.len(), 2);
    let boundary = us(spans[1].offset);
    r.player.send(Command::SetAudioTrack(1));
    let n = r.sink.len();
    r.player.send(Command::Seek {
        target: Timestamp::new(boundary - 2_000_000, Rational::new(1, 1_000_000)),
        scrub: false,
    });
    r.next_frame(n);
    r.player.send(Command::Play);
    r.wait_clock(boundary / 1000 + 1_400);
    r.player.send(Command::Pause);
    let log = r.audio.log();
    let at = boundary as f64 / 1000.0;
    assert_tone(&tone(&log, at - 1_500.0..at - 200.0), 880.0, 440.0);
    assert_tone(&tone(&log, at + 300.0..at + 1_300.0), 440.0, 880.0);
    assert!(r.log.errors().is_empty(), "{:?}", r.log.errors());
}

#[test]
fn a_seek_into_the_second_clip_at_double_speed_then_a_step_back_crosses_the_boundary() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let r = rig();
    r.open(paths(&[&a, &b]), software());
    r.player.send(Command::SetSpeed(2.0));
    let n = r.sink.len();
    r.player.send(Command::Seek {
        target: ms(7000),
        scrub: false,
    });
    let f = r.next_frame(n);
    assert_eq!(us(f.pts), 7_000_000);
    assert_eq!(height(&f), 180);
    r.player.send(Command::Seek {
        target: ms(6000),
        scrub: false,
    });
    let first_b = r.next_frame(n + 1);
    assert_eq!(us(first_b.pts), A_US);
    r.player.send(Command::Step { forward: false });
    let back = r.next_frame(n + 2);
    assert_eq!(us(back.pts), 5_960_000);
    assert_eq!(height(&back), 240);
    r.player.send(Command::Play);
    r.wait_clock(6_400);
    assert!(r.log.errors().is_empty(), "{:?}", r.log.errors());
}

#[test]
fn a_clip_that_cannot_be_opened_later_is_dropped_from_the_playlist() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let r = rig();
    r.open(paths(&[&a, &b]), software());
    std::fs::remove_file(&b.path).unwrap();
    r.player.send(Command::Seek {
        target: ms(8_000),
        scrub: false,
    });
    assert!(
        r.log
            .wait_for(1, WAIT, |e| matches!(e, Event::PlaylistChanged(_))),
        "{:?}",
        r.log.errors()
    );
    let spans = r.log.all().into_iter().find_map(|e| match e {
        Event::PlaylistChanged(s) => Some(s),
        _ => None,
    });
    assert_eq!(spans.unwrap().len(), 1);
    assert!(!r.log.errors().is_empty());
}

#[test]
fn audio_returns_when_a_playlist_change_ends_a_scrub() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let r = rig();
    r.open(paths(&[&a, &b]), software());
    r.player.send(Command::Play);
    for at in [8_000, 1_000] {
        let n = r.sink.len();
        r.player.send(Command::Seek {
            target: ms(at),
            scrub: true,
        });
        assert!(
            wait_until(WAIT, || {
                // Scrubbing shows the keyframe before the place asked for.
                let near = |f: &Presented| (us(f.pts) - at * 1000).abs() <= 1_000_000;
                r.sink.frames()[n..].iter().any(near) && r.audio.mute_calls().last() == Some(&true)
            }),
            "no muted scrub at {at}"
        );
    }
    r.player.send(Command::SetPlaylist {
        clips: paths(&[&a]),
    });
    assert!(
        wait_until(WAIT, || r.audio.mute_calls().last() == Some(&false)),
        "device still muted after the playlist change"
    );
}

#[test]
fn audio_appended_to_a_silent_playlist_is_heard() {
    let a = generate(Sample::VideoOnly);
    let b = generate(Sample::AvH264);
    let r = rig();
    let spans = r.open(paths(&[&a]), software());
    r.player.send(Command::SetPlaylist {
        clips: paths(&[&a, &b]),
    });
    let at = us(spans[0].duration) / 1000 + 500;
    r.player.send(Command::Seek {
        target: ms(at),
        scrub: false,
    });
    r.player.send(Command::Play);
    assert!(
        wait_until(WAIT, || {
            r.audio
                .log()
                .iter()
                .any(|e| e.samples.iter().any(|s| s.abs() > 0.05))
        }),
        "{:?}",
        r.log.errors()
    );
}
