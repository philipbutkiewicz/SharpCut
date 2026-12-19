//! Cut keys and stepping must agree with the frame on screen.

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::{Duration, Instant};

use sharpcut_engine::Segment;
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::player::Event;
use sharpcut_engine::session::{Session, SessionDeps, SessionEvent, UiCommand};
use sharpcut_engine::settings::{Settings, settings_path};
use sharpcut_testmedia::{Cont, Kind, ffmpeg_bin, generate};
use support::{MICROS, RecordingSink, ms};

const WAIT: Duration = Duration::from_secs(20);

struct Rig {
    session: Session,
    log: Arc<Mutex<Vec<SessionEvent>>>,
    sink: Arc<RecordingSink>,
    _dir: tempfile::TempDir,
}

fn rig(media: &Path) -> Rig {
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
    sink.attach(session.clock());
    let r = Rig {
        session,
        log,
        sink,
        _dir: dir,
    };
    r.session
        .send(UiCommand::OpenMedia(vec![media.to_path_buf()]));
    r.wait_log(0, |e| matches!(e, SessionEvent::SegmentsChanged(..)));
    r.still();
    r
}

impl Rig {
    fn mark(&self) -> usize {
        self.log.lock().unwrap().len()
    }

    fn wait_log<T>(&self, mark: usize, pick: impl Fn(&SessionEvent) -> T) -> T
    where
        T: Picked,
    {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(found) = self.log.lock().unwrap()[mark..]
                .iter()
                .map(&pick)
                .find(|p| p.found())
            {
                return found;
            }
            assert!(Instant::now() < deadline, "event never came");
            sleep(Duration::from_millis(2));
        }
    }

    fn segments(&self, c: UiCommand) -> Vec<Segment> {
        let m = self.mark();
        self.session.send(c);
        self.wait_log(m, |e| match e {
            SessionEvent::SegmentsChanged(s, _) => Some(s.clone()),
            SessionEvent::Rejected(k) => panic!("rejected: {k:?}"),
            _ => None,
        })
        .unwrap()
    }

    /// The frame on screen once nothing new has come for a while, in microseconds.
    fn still(&self) -> i64 {
        let mut n = self.sink.len();
        let mut since = Instant::now();
        let deadline = Instant::now() + WAIT;
        while since.elapsed() < Duration::from_millis(350) {
            sleep(Duration::from_millis(5));
            if self.sink.len() != n {
                n = self.sink.len();
                since = Instant::now();
            }
            assert!(Instant::now() < deadline);
        }
        self.sink.frames().last().unwrap().pts.rescale(MICROS).pts
    }

    /// Presses I, and checks the new cut against the frame on screen.
    fn check_insert(&self, what: &str, bad: &mut Vec<String>) {
        let segs = self.segments(UiCommand::InsertCut);
        let start = segs.last().unwrap().start.rescale(MICROS).pts;
        let shown = self.still();
        if start != shown {
            bad.push(format!("{what}: cut at {start}, screen at {shown}"));
        }
        self.segments(UiCommand::RemoveCut);
    }

    fn seek(&self, ms_: i64, scrub: bool) {
        self.session.send(UiCommand::Seek {
            target: ms(ms_),
            scrub,
        });
    }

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
}

trait Picked {
    fn found(&self) -> bool;
}

impl<T> Picked for Option<T> {
    fn found(&self) -> bool {
        self.is_some()
    }
}

impl Picked for bool {
    fn found(&self) -> bool {
        *self
    }
}

fn ffmpeg(args: &[&str], out: &Path) {
    let status = Command::new(ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .arg(out)
        .status()
        .unwrap();
    assert!(status.success());
}

fn clip(size: &str, rate: u32, gop: u32) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("long-gop.mp4");
    let src = format!("testsrc2=size={size}:rate={rate}:duration=12");
    let gop = gop.to_string();
    ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            &src,
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            &gop,
            "-keyint_min",
            &gop,
            "-sc_threshold",
            "0",
            "-pix_fmt",
            "yuv420p",
        ],
        &path,
    );
    (dir, path)
}

fn cut_keys_follow_the_screen(media: &Path) {
    let r = rig(media);
    let mut bad = Vec::new();
    for i in 0..8 {
        let at = 1010 + i * 737;
        r.seek(at, false);
        r.check_insert(&format!("seek {at}"), &mut bad);
    }
    for i in 0..10u64 {
        r.seek(500 + i as i64 * 600, false);
        r.still();
        r.session.send(UiCommand::Play);
        sleep(Duration::from_millis(150 + i * 13));
        r.session.send(UiCommand::Pause);
        r.check_insert(&format!("pause {i}"), &mut bad);
        let shown = r.still();
        if (r.readout() - shown).abs() > 1 {
            bad.push(format!(
                "pause {i}: readout {}, screen {shown}",
                r.readout()
            ));
        }
    }
    for (i, forward) in [true, true, false, false, false, true]
        .into_iter()
        .enumerate()
    {
        r.seek(3000 + i as i64 * 333, false);
        r.session.send(UiCommand::Step { forward });
        r.session.send(UiCommand::Step { forward });
        r.check_insert(&format!("step {i}"), &mut bad);
    }
    for i in 0..6 {
        for j in 0..5 {
            r.seek(1000 + i * 1300 + j * 111, true);
            sleep(Duration::from_millis(15));
        }
        r.seek(1000 + i * 1300 + 555, false);
        r.check_insert(&format!("scrub {i}"), &mut bad);
    }
    // ] takes the frame on screen as well.
    r.seek(1000, false);
    r.segments(UiCommand::InsertCut);
    for at in [2015, 3333, 4501] {
        r.seek(at, false);
        let end = r.segments(UiCommand::SetEnd)[0]
            .end
            .unwrap()
            .rescale(MICROS)
            .pts;
        let shown = r.still();
        if end != shown {
            bad.push(format!("] {at}: end {end}, screen {shown}"));
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

#[test]
fn cut_keys_follow_the_screen_at_25_fps() {
    let (_dir, path) = clip("320x180", 25, 250);
    cut_keys_follow_the_screen(&path);
}

#[test]
fn cut_keys_follow_the_screen_at_29_97_fps() {
    let f = generate(Kind::Ntsc2997, Cont::Mp4);
    cut_keys_follow_the_screen(&f.path);
}

#[test]
fn cut_keys_follow_the_screen_with_a_variable_frame_rate() {
    let f = generate(Kind::Vfr, Cont::Mp4);
    cut_keys_follow_the_screen(&f.path);
}

#[test]
fn every_quick_step_back_counts() {
    let (_dir, path) = clip("640x360", 30, 300);
    let r = rig(&path);
    for pause in [0, 5, 60] {
        r.seek(9000, false);
        assert_eq!(r.still(), 9_000_000);
        for _ in 0..10 {
            r.session.send(UiCommand::Step { forward: false });
            sleep(Duration::from_millis(pause));
        }
        assert_eq!(r.still(), 8_666_667, "presses {pause} ms apart");
    }
}

#[test]
fn holding_a_step_key_shows_frames_as_it_goes() {
    let (_dir, path) = clip("1920x1080", 25, 250);
    let r = rig(&path);
    for forward in [false, true] {
        let began = Instant::now();
        r.seek(9000, false);
        while r.sink.frames().last().unwrap().pts.rescale(MICROS).pts != 9_000_000 {
            assert!(began.elapsed() < WAIT, "seek not shown");
            sleep(Duration::from_millis(1));
        }
        // Without hardware a step decodes a whole GOP: a slow machine holds the key longer.
        let repeat = (began.elapsed() * 6 / 90).max(Duration::from_millis(33));
        r.still();
        let n = r.sink.len();
        for _ in 0..90 {
            r.session.send(UiCommand::Step { forward });
            sleep(repeat);
        }
        let during = r.sink.len() - n;
        assert!(during >= 4, "{during} frames while held, forward {forward}");
        let want = if forward {
            12_000_000 - 40_000
        } else {
            5_400_000
        };
        // The last jump can decode a whole GOP, longer than `still` waits.
        let deadline = Instant::now() + WAIT;
        while r.sink.frames().last().unwrap().pts.rescale(MICROS).pts != want
            && Instant::now() < deadline
        {
            sleep(Duration::from_millis(5));
        }
        assert_eq!(r.still(), want, "forward {forward}");
    }
}
