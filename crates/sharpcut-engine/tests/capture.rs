//! Saving the frame at the playhead.

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::{Duration, Instant};

use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::capture::{self, CaptureJob, file_name, output_dir};
use sharpcut_engine::messages::MessageKey;
use sharpcut_engine::player::Event;
use sharpcut_engine::session::{Session, SessionDeps, SessionEvent, UiCommand};
use sharpcut_engine::settings::{ExportSettings, Settings, settings_path};
use sharpcut_media::{ImageFormat, Rational, Timestamp};
use sharpcut_testmedia::ffmpeg_bin;
use support::{RecordingSink, ms};

const WAIT: Duration = Duration::from_secs(20);

fn ffmpeg(args: &[&str], out: &Path) {
    let status = Command::new(ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .arg(out)
        .status()
        .unwrap();
    assert!(status.success(), "ffmpeg {args:?}");
}

/// One second of each colour, 25 fps, BT.709.
fn colours(dir: &Path, name: &str, three: [&str; 3]) -> PathBuf {
    let path = dir.join(name);
    let input = |c: &str| format!("color=c={c}:s=64x48:r=25:d=1,format=rgb24");
    ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            &input(three[0]),
            "-f",
            "lavfi",
            "-i",
            &input(three[1]),
            "-f",
            "lavfi",
            "-i",
            &input(three[2]),
            "-filter_complex",
            "[0][1][2]concat=n=3,scale=out_color_matrix=bt709:out_range=tv,format=yuv420p",
            "-c:v",
            "libx264",
            "-colorspace",
            "bt709",
            "-g",
            "10",
        ],
        &path,
    );
    path
}

const RED: [u8; 3] = [0xC8, 0x32, 0x32];
const GREEN: [u8; 3] = [0x32, 0xC8, 0x32];
const BLUE: [u8; 3] = [0x32, 0x32, 0xC8];
const YELLOW: [u8; 3] = [0xC8, 0xC8, 0x32];
const CYAN: [u8; 3] = [0x32, 0xC8, 0xC8];
const MAGENTA: [u8; 3] = [0xC8, 0x32, 0xC8];

fn hex(c: [u8; 3]) -> String {
    format!("0x{:02X}{:02X}{:02X}", c[0], c[1], c[2])
}

fn make(dir: &Path, name: &str, c: [[u8; 3]; 3]) -> PathBuf {
    colours(dir, name, [&hex(c[0]), &hex(c[1]), &hex(c[2])])
}

/// The middle pixel of a picture file.
fn middle(path: &Path) -> [u8; 3] {
    let out = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-i"])
        .arg(path)
        .args([
            "-vf",
            "crop=1:1:iw/2:ih/2",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "-",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{path:?} does not decode");
    [out.stdout[0], out.stdout[1], out.stdout[2]]
}

fn near(got: [u8; 3], want: [u8; 3]) {
    for (g, w) in got.iter().zip(want) {
        assert!(
            (i32::from(*g) - i32::from(w)).abs() <= 5,
            "got {got:?}, want {want:?}"
        );
    }
}

fn job(source: &Path, seconds: f64, dir: &Path) -> CaptureJob {
    CaptureJob {
        source: source.to_path_buf(),
        at: Timestamp::new((seconds * 1000.0) as i64, Rational::new(1, 1000)),
        format: ImageFormat::Png,
        dir: dir.to_path_buf(),
    }
}

#[test]
fn the_engine_saves_the_frame_without_a_session() {
    let dir = tempfile::tempdir().unwrap();
    let file = make(dir.path(), "clip.mp4", [RED, GREEN, BLUE]);
    let out = dir.path().join("shots");
    for (t, want, name) in [
        (0.0, RED, "clip-00-00-00.000.png"),
        (1.5, GREEN, "clip-00-00-01.500.png"),
        (2.96, BLUE, "clip-00-00-02.960.png"),
    ] {
        let path = capture::capture(&job(&file, t, &out)).unwrap();
        assert_eq!(path, out.join(name));
        near(middle(&path), want);
    }
}

#[test]
fn a_taken_name_is_numbered_and_never_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let file = make(dir.path(), "clip.mp4", [RED, GREEN, BLUE]);
    let taken = dir.path().join("clip-00-00-01.000.png");
    std::fs::write(&taken, b"mine").unwrap();
    let a = capture::capture(&job(&file, 1.0, dir.path())).unwrap();
    let b = capture::capture(&job(&file, 1.0, dir.path())).unwrap();
    assert_eq!(a, dir.path().join("clip-00-00-01.000-2.png"));
    assert_eq!(b, dir.path().join("clip-00-00-01.000-3.png"));
    assert_eq!(std::fs::read(&taken).unwrap(), b"mine");
}

#[test]
fn jpeg_is_written_with_its_extension() {
    let dir = tempfile::tempdir().unwrap();
    let file = make(dir.path(), "clip.mp4", [RED, GREEN, BLUE]);
    let mut j = job(&file, 0.5, dir.path());
    j.format = ImageFormat::Jpeg;
    let path = capture::capture(&j).unwrap();
    assert_eq!(path.extension().unwrap(), "jpg");
    near(middle(&path), RED);
}

#[test]
fn failures_have_their_own_messages() {
    let dir = tempfile::tempdir().unwrap();
    let file = make(dir.path(), "clip.mp4", [RED, GREEN, BLUE]);
    let missing = capture::capture(&job(&dir.path().join("gone.mp4"), 0.0, dir.path()));
    assert_eq!(missing, Err(MessageKey::CaptureFailed));
    let blocked = dir.path().join("a-file");
    std::fs::write(&blocked, b"").unwrap();
    let r = capture::capture(&job(&file, 0.0, &blocked.join("inside")));
    assert_eq!(r, Err(MessageKey::CaptureNotWritten));
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        2,
        "nothing else is left behind"
    );
}

#[test]
fn names_follow_the_source_and_the_time() {
    let t = Timestamp::new(3_723_456, Rational::new(1, 1000));
    assert_eq!(
        file_name(Path::new("/v/My Clip.mkv"), t, ImageFormat::Png),
        "My Clip-01-02-03.456.png"
    );
    assert_eq!(
        file_name(
            Path::new("https://host/path/talk.mp4?token=1"),
            t,
            ImageFormat::Jpeg
        ),
        "talk-01-02-03.456.jpg"
    );
}

#[test]
fn the_folder_is_next_to_the_source_or_the_working_folder() {
    let mut export = ExportSettings::default();
    assert_eq!(
        output_dir(Path::new("/v/a/clip.mp4"), &export),
        PathBuf::from("/v/a")
    );
    export.location = sharpcut_engine::export::types::OutputLocation::WorkingFolder;
    export.working_folder = Some(PathBuf::from("/w"));
    assert_eq!(
        output_dir(Path::new("/v/a/clip.mp4"), &export),
        PathBuf::from("/w")
    );
    export.working_folder = None;
    assert_eq!(
        output_dir(Path::new("/v/a/clip.mp4"), &export),
        PathBuf::from("/v/a"),
        "an unset working folder falls back to the source"
    );
    let url = Path::new("https://host/clip.mp4");
    export.working_folder = Some(PathBuf::from("/w"));
    assert_eq!(output_dir(url, &export), PathBuf::from("/w"));
    export.working_folder = None;
    assert!(output_dir(url, &export).is_absolute());
}

struct Rig {
    session: Session,
    log: Arc<Mutex<Vec<SessionEvent>>>,
    sink: Arc<RecordingSink>,
    _dir: tempfile::TempDir,
}

impl Rig {
    fn new(settings: Settings) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("cfg");
        std::fs::create_dir_all(&cfg).unwrap();
        Settings {
            autosave_project: false,
            hardware_decode: false,
            ..settings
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
        Rig {
            session,
            log,
            sink,
            _dir: dir,
        }
    }

    fn wait<T>(&self, mark: usize, pick: impl Fn(&SessionEvent) -> Option<T>) -> T {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(found) = self.log.lock().unwrap()[mark..].iter().find_map(&pick) {
                return found;
            }
            assert!(Instant::now() < deadline, "event never came");
            sleep(Duration::from_millis(2));
        }
    }

    fn open(&self, files: &[&Path], add: bool) {
        let m = self.log.lock().unwrap().len();
        let files: Vec<PathBuf> = files.iter().map(|p| p.to_path_buf()).collect();
        self.session.send(if add {
            UiCommand::AddMedia(files)
        } else {
            UiCommand::OpenMedia(files)
        });
        self.wait(m, |e| {
            matches!(e, SessionEvent::SegmentsChanged(..)).then_some(())
        });
        sleep(Duration::from_millis(400));
    }

    fn capture(&self) -> PathBuf {
        let m = self.log.lock().unwrap().len();
        self.session.send(UiCommand::CaptureFrame);
        self.wait(m, |e| match e {
            SessionEvent::Captured(p) => Some(p.clone()),
            SessionEvent::Rejected(k) => panic!("rejected: {k:?}"),
            _ => None,
        })
    }

    fn seek(&self, at_ms: i64) {
        self.session.send(UiCommand::Seek {
            target: ms(at_ms),
            scrub: false,
        });
        sleep(Duration::from_millis(500));
    }
}

#[test]
fn the_paused_frame_is_saved_next_to_the_source() {
    let dir = tempfile::tempdir().unwrap();
    let file = make(dir.path(), "clip.mp4", [RED, GREEN, BLUE]);
    let r = Rig::new(Settings::default());
    r.open(&[&file], false);
    for (at, want) in [(0, RED), (1480, GREEN), (2960, BLUE)] {
        r.seek(at);
        let path = r.capture();
        assert_eq!(
            path.parent().unwrap().canonicalize().unwrap(),
            dir.path().canonicalize().unwrap()
        );
        near(middle(&path), want);
    }
    assert!(dir.path().join("clip-00-00-01.480.png").exists());
}

#[test]
fn the_clip_under_the_playhead_is_the_one_saved() {
    let dir = tempfile::tempdir().unwrap();
    let a = make(dir.path(), "first.mp4", [RED, GREEN, BLUE]);
    let b = make(dir.path(), "second.mp4", [YELLOW, CYAN, MAGENTA]);
    let r = Rig::new(Settings::default());
    r.open(&[&a], false);
    r.open(&[&b], true);
    r.seek(500);
    near(middle(&r.capture()), RED);
    r.seek(3000 + 1500);
    let path = r.capture();
    assert!(
        path.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("second-00-00-01.5")
    );
    near(middle(&path), CYAN);
    r.seek(5990);
    near(middle(&r.capture()), MAGENTA);
}

#[test]
fn a_playing_video_is_captured_at_the_position_it_has() {
    let dir = tempfile::tempdir().unwrap();
    let file = make(dir.path(), "clip.mp4", [RED, GREEN, BLUE]);
    let r = Rig::new(Settings::default());
    r.open(&[&file], false);
    r.seek(1100);
    r.session.send(UiCommand::Play);
    sleep(Duration::from_millis(300));
    let path = r.capture();
    r.session.send(UiCommand::Pause);
    near(middle(&path), GREEN);
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        name.as_str() > "clip-00-00-01.100" && name.as_str() < "clip-00-00-02.000",
        "{name}"
    );
    let _ = &r.sink;
}

#[test]
fn the_format_setting_and_the_working_folder_are_used() {
    let dir = tempfile::tempdir().unwrap();
    let shots = dir.path().join("shots");
    let file = make(dir.path(), "clip.mp4", [RED, GREEN, BLUE]);
    let mut settings = Settings::default();
    settings.export.capture_format = ImageFormat::Jpeg;
    settings.export.location = sharpcut_engine::export::types::OutputLocation::WorkingFolder;
    settings.export.working_folder = Some(shots.clone());
    let r = Rig::new(settings);
    r.open(&[&file], false);
    let path = r.capture();
    assert_eq!(path.parent().unwrap(), shots);
    assert_eq!(path.extension().unwrap(), "jpg");
}

#[test]
fn the_projects_working_folder_wins_over_the_setting() {
    let dir = tempfile::tempdir().unwrap();
    let (default, own) = (dir.path().join("default"), dir.path().join("own"));
    let file = make(dir.path(), "clip.mp4", [RED, GREEN, BLUE]);
    let mut settings = Settings::default();
    settings.export.location = sharpcut_engine::export::types::OutputLocation::WorkingFolder;
    settings.export.working_folder = Some(default);
    let r = Rig::new(settings);
    r.open(&[&file], false);
    let m = r.log.lock().unwrap().len();
    r.session
        .send(UiCommand::SetWorkingFolder(Some(own.clone())));
    r.wait(m, |e| match e {
        SessionEvent::ProjectState(i) => i.working_folder.is_some().then_some(()),
        _ => None,
    });
    let path = r.capture();
    assert_eq!(path.parent().unwrap(), own);
}

#[test]
fn nothing_open_is_rejected() {
    let r = Rig::new(Settings::default());
    r.session.send(UiCommand::CaptureFrame);
    let k = r.wait(0, |e| match e {
        SessionEvent::Rejected(k) => Some(k.clone()),
        _ => None,
    });
    assert_eq!(k, MessageKey::EditNoVideo);
}

#[test]
fn a_remote_source_saves_to_the_working_folder() {
    let dir = tempfile::tempdir().unwrap();
    let shots = dir.path().join("shots");
    let file = make(dir.path(), "clip.mp4", [RED, GREEN, BLUE]);
    let server = sharpcut_testmedia::net::Server::http();
    server.put("/clip.mp4", std::fs::read(&file).unwrap());
    let mut settings = Settings::default();
    settings.export.working_folder = Some(shots.clone());
    let r = Rig::new(settings);
    let m = r.log.lock().unwrap().len();
    r.session.send(UiCommand::OpenUrl {
        url: PathBuf::from(server.url("/clip.mp4")),
        credentials: None,
        add: false,
        download: false,
    });
    r.wait(m, |e| {
        matches!(e, SessionEvent::Player(Event::Opened(..))).then_some(())
    });
    sleep(Duration::from_millis(400));
    r.seek(1500);
    let path = r.capture();
    assert_eq!(path.parent().unwrap(), shots);
    assert!(
        path.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("clip-00-00-01.5")
    );
    near(middle(&path), GREEN);
}
