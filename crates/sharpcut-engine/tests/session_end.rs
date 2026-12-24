//! The end of the file: the readout is the duration and play starts over.

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::{Duration, Instant};

use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::player::Event;
use sharpcut_engine::session::{Session, SessionDeps, SessionEvent, UiCommand};
use sharpcut_engine::settings::{Settings, settings_path};
use sharpcut_engine::{PlaybackClock, Segment};
use sharpcut_media::{Demuxer, StreamKind};
use sharpcut_testmedia::ffmpeg_bin;
use support::{MICROS, RecordingSink, wait_until};

const WAIT: Duration = Duration::from_secs(20);

struct Rig {
    session: Session,
    log: Arc<Mutex<Vec<SessionEvent>>>,
    sink: Arc<RecordingSink>,
    clock: PlaybackClock,
    /// Microseconds.
    total: i64,
    last_frame: i64,
    _dir: tempfile::TempDir,
}

fn last_frame_us(media: &Path) -> i64 {
    let mut d = Demuxer::open(media, Some(usize::MAX)).unwrap();
    let start = d.info().start.rescale(MICROS).pts;
    let mut last = 0;
    while let Some(p) = d.read().unwrap() {
        if p.kind == StreamKind::Video {
            let t = p.pts.or(p.dts).unwrap().rescale(MICROS).pts;
            last = last.max(t - start);
        }
    }
    last
}

fn rig(media: &[PathBuf]) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    Settings {
        autosave_project: false,
        select_cut_under_playhead: false,
        hardware_decode: false,
        ..Settings::default()
    }
    .save(&settings_path(&cfg))
    .unwrap();
    let sink = RecordingSink::new();
    let log: Arc<Mutex<Vec<SessionEvent>>> = Arc::default();
    let l = log.clone();
    let session = Session::new(SessionDeps {
        sink: sink.clone(),
        audio: Box::new(NullBackend::new()),
        config_dir: cfg,
        data_dir: dir.path().join("data"),
        on_event: Box::new(move |e| l.lock().unwrap().push(e)),
    });
    let clock = session.clock();
    sink.attach(clock.clone());
    let mut r = Rig {
        session,
        log,
        sink,
        clock,
        total: 0,
        last_frame: 0,
        _dir: dir,
    };
    r.session.send(UiCommand::OpenMedia(media.to_vec()));
    let spans = r.wait_log(0, |e| match e {
        SessionEvent::Player(Event::Opened(s)) => Some(s.clone()),
        _ => None,
    });
    r.wait_log(0, |e| {
        matches!(e, SessionEvent::SegmentsChanged(..)).then_some(())
    });
    let last = spans.last().unwrap();
    let offset = last.offset.rescale(MICROS).pts;
    r.total = offset + last.duration.rescale(MICROS).pts;
    r.last_frame = offset + last_frame_us(media.last().unwrap());
    r.still();
    r
}

impl Rig {
    fn wait_log<T>(&self, mark: usize, pick: impl Fn(&SessionEvent) -> Option<T>) -> T {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(found) = self.log.lock().unwrap()[mark..].iter().find_map(&pick) {
                return found;
            }
            assert!(Instant::now() < deadline, "event never came");
            sleep(Duration::from_millis(2));
        }
    }

    fn mark(&self) -> usize {
        self.log.lock().unwrap().len()
    }

    /// The frame on screen once every command sent so far has taken effect, in microseconds.
    fn still(&self) -> i64 {
        let deadline = Instant::now() + WAIT;
        // `None` while a decode outlasts the player's own limit.
        while self.session.frame_on_screen().is_none() {
            assert!(Instant::now() < deadline, "the player never settled");
            sleep(Duration::from_millis(2));
        }
        self.sink.frames().last().unwrap().pts.rescale(MICROS).pts
    }

    /// The player reports the time after the frame is up: a command is over once it has.
    fn wait_readout(&self, mark: usize, us: i64) {
        self.wait_log(mark, |e| {
            matches!(e, SessionEvent::Player(Event::Clock { position, .. }) if (position.pts - us).abs() <= 1)
                .then_some(())
        });
    }

    /// What the time readout shows.
    fn readout(&self) -> i64 {
        self.log
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find_map(|e| match e {
                SessionEvent::Player(Event::Clock { position, .. }) => Some(position.pts),
                _ => None,
            })
            .unwrap()
    }

    fn check_at_end(&self, what: &str) {
        let shown = self.still();
        assert!(
            (shown - self.last_frame).abs() < 1000,
            "{what}: screen {shown}, last frame {}",
            self.last_frame
        );
        wait_until(WAIT, || self.readout() == self.total);
        assert_eq!(self.readout(), self.total, "{what}: readout");
        assert_eq!(self.clock.now().rescale(MICROS).pts, self.total, "{what}");
    }

    fn check_play_restarts(&self, what: &str) {
        let n = self.sink.len();
        self.session.send(UiCommand::TogglePause);
        assert!(
            wait_until(WAIT, || self.sink.len() > n),
            "{what}: play showed nothing"
        );
        self.session.send(UiCommand::TogglePause);
        let first = self.sink.frames()[n..]
            .first()
            .map(|f| f.pts.rescale(MICROS).pts);
        assert!(
            first.is_some_and(|t| t < 100_000),
            "{what}: play showed {first:?}"
        );
    }

    fn go_to_end(&self) {
        let m = self.mark();
        self.session.send(UiCommand::GoToEnd);
        self.wait_readout(m, self.total);
    }

    fn step(&self, forward: bool) {
        let m = self.mark();
        self.session.send(UiCommand::Step { forward });
        let shown = self.still();
        self.wait_readout(m, shown);
    }

    fn drag_to_end(&self) {
        let target = sharpcut_media::Timestamp::new(self.total, MICROS);
        let m = self.mark();
        for scrub in [true, false] {
            self.session.send(UiCommand::Seek { target, scrub });
        }
        self.wait_readout(m, self.total);
    }

    fn segment(&self, c: UiCommand) -> Segment {
        let m = self.mark();
        self.session.send(c);
        self.wait_log(m, |e| match e {
            SessionEvent::SegmentsChanged(s, _) => Some(s.last().unwrap().clone()),
            SessionEvent::Rejected(k) => panic!("rejected: {k:?}"),
            _ => None,
        })
    }
}

/// `video` and `audio` are lengths in seconds.
fn media(name: &str, video: u32, audio: u32, extra: &[&str]) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    let v = format!("testsrc2=size=160x90:rate=25:duration={video}");
    let a = format!("sine=frequency=440:sample_rate=48000:duration={audio}");
    let mut cmd = Command::new(ffmpeg_bin());
    cmd.args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(["-f", "lavfi", "-i", &v]);
    if audio > 0 {
        cmd.args(["-f", "lavfi", "-i", &a, "-c:a", "aac"]);
    }
    cmd.args(["-c:v", "libx264", "-pix_fmt", "yuv420p"])
        .args(["-g", "250", "-bf", "3"])
        .args(extra)
        .arg(&path);
    assert!(cmd.status().unwrap().success());
    (dir, path)
}

fn end_of_file(media: &[PathBuf]) {
    let r = rig(media);
    r.go_to_end();
    r.check_at_end("go to end");
    r.check_play_restarts("go to end");

    r.still();
    r.drag_to_end();
    r.check_at_end("drag");
    r.check_play_restarts("drag");

    // Dragging while playing.
    let n = r.sink.len();
    r.session.send(UiCommand::Play);
    assert!(
        wait_until(Duration::from_secs(10), || r.sink.len() >= n + 5),
        "playback never started"
    );
    let m = r.mark();
    r.drag_to_end();
    r.wait_log(m, |e| {
        matches!(e, SessionEvent::Player(Event::Ended)).then_some(())
    });
    r.check_at_end("drag while playing");
    r.check_play_restarts("drag while playing");

    // Playing into the end.
    r.go_to_end();
    r.step(false);
    let m = r.mark();
    r.session.send(UiCommand::Play);
    r.wait_log(m, |e| {
        matches!(e, SessionEvent::Player(Event::Ended)).then_some(())
    });
    r.check_at_end("played to the end");

    // Stepping off the last frame.
    r.go_to_end();
    r.step(false);
    r.step(true);
    r.session.send(UiCommand::Step { forward: true });
    r.check_at_end("step forward");
    r.check_play_restarts("step forward");

    r.still();
    r.go_to_end();
    r.session.send(UiCommand::Pause);
    r.check_at_end("pause at end");
}

#[test]
fn the_end_with_long_gops_and_b_frames() {
    let (_d, p) = media("gop.mp4", 8, 8, &[]);
    end_of_file(&[p]);
}

#[test]
fn the_end_when_audio_outlasts_video() {
    let (_d, p) = media("long-audio.mp4", 4, 7, &[]);
    end_of_file(&[p]);
}

#[test]
fn the_end_when_video_outlasts_audio() {
    let (_d, p) = media("short-audio.mkv", 6, 3, &[]);
    end_of_file(&[p]);
}

#[test]
fn the_end_with_an_offset_start_in_mp4() {
    let (_d, p) = media("offset.mp4", 5, 5, &["-output_ts_offset", "2"]);
    end_of_file(&[p]);
}

#[test]
fn the_end_of_mpeg_ts() {
    let (_d, p) = media("clip.ts", 6, 6, &[]);
    end_of_file(&[p]);
}

#[test]
fn the_end_with_a_variable_frame_rate() {
    let (_d, p) = media(
        "vfr.mkv",
        6,
        0,
        &["-vf", "select='not(eq(mod(n,5),1))'", "-fps_mode", "vfr"],
    );
    end_of_file(&[p]);
}

#[test]
fn the_end_of_two_clips() {
    let (_a, a) = media("one.mp4", 3, 5, &[]);
    let (_b, b) = media("two.mp4", 4, 4, &[]);
    end_of_file(&[a, b]);
}

#[test]
fn a_segment_ending_at_the_file_end_takes_the_whole_file() {
    let (_d, p) = media("whole.mp4", 4, 4, &[]);
    let r = rig(&[p]);
    let inserted = r.segment(UiCommand::InsertCut);
    r.go_to_end();
    let cut = r.segment(UiCommand::SetEnd);
    assert_eq!(cut.end, inserted.end);
    assert!(cut.end.is_none_or(|e| e.rescale(MICROS).pts == r.total));
}
