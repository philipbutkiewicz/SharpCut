//! A project of a newer version is reported and never touched.

#[path = "../../sharpcut-media/tests/support/mod.rs"]
mod samples;
mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::{Duration, Instant};

use samples::{Sample, generate};
use sharpcut_engine::ClipId;
use sharpcut_engine::MessageKey;
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::markers::{Marker, MarkerKind};
use sharpcut_engine::player::Event;
use sharpcut_engine::project::{Project, ProjectError};
use sharpcut_engine::session::{Session, SessionDeps, SessionEvent, UiCommand};
use sharpcut_engine::settings::{Settings, settings_path};
use sharpcut_engine::store::{MediaIdentity, ProjectStore};
use sharpcut_media::Rational;
use support::{RecordingSink, ms, wait_until};
use tempfile::TempDir;

const WAIT: Duration = Duration::from_secs(20);

/// The same with syntax this version cannot parse.
fn unparsable(clips: &[&Path]) -> String {
    newer(clips).replace(
        "output_fit: Fit(bars: Black, sizes: [1, 2])",
        "output_fit: @black",
    )
}

/// Both kinds of file a newer version may leave.
const KINDS: [fn(&[&Path]) -> String; 2] = [newer, unparsable];

/// A project of format 2, with fields this version does not know.
fn newer(clips: &[&Path]) -> String {
    let clips: Vec<String> = clips
        .iter()
        .enumerate()
        .map(|(i, path)| {
            format!(
                "(id: {i}, path: {:?}, size: 1, mtime_unix_ms: 1, duration: Some((3000, (1, 1000))), turn: Some(Quarter(1)))",
                path.to_string_lossy()
            )
        })
        .collect();
    format!(
        r#"(
    format_version: 2,
    clips: [{}],
    segments: [(clip: 0, start: (0, (1, 1000)), end: At((1000, (1, 1000))), name: "intro", color: (1, 2, 3), rotate: Clockwise, crop: Some((x: 0, y: 0, w: 10, h: 10)))],
    audio_track: None,
    view: (zoom: 1.0, scroll: 0.0, extra: {{"a": 1}}),
    output_fit: Fit(bars: Black, sizes: [1, 2]),
)
"#,
        clips.join(", ")
    )
}

struct Dirs {
    _tmp: TempDir,
    cfg: PathBuf,
    data: PathBuf,
    videos: PathBuf,
}

fn dirs(autosave: bool) -> Dirs {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let (cfg, data, videos) = (root.join("cfg"), root.join("data"), root.join("videos"));
    for d in [&cfg, &data, &videos] {
        fs::create_dir_all(d).unwrap();
    }
    Settings {
        autosave_project: autosave,
        select_cut_under_playhead: false,
        ..Settings::default()
    }
    .save(&settings_path(&cfg))
    .unwrap();
    Dirs {
        _tmp: tmp,
        cfg,
        data,
        videos,
    }
}

impl Dirs {
    fn video(&self, name: &str) -> PathBuf {
        let path = self.videos.join(name);
        fs::copy(&generate(Sample::AvH264).path, &path).unwrap();
        path
    }

    fn file(&self, name: &str, text: &str) -> PathBuf {
        let path = self.videos.join(name);
        fs::write(&path, text).unwrap();
        path
    }

    fn implicit(&self, media: &[&Path]) -> PathBuf {
        let ids: Vec<MediaIdentity> = media
            .iter()
            .map(|m| MediaIdentity::of(m).unwrap())
            .collect();
        let path = ProjectStore::new(self.data.clone()).implicit_path(&ids);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        path
    }

    /// Every file of the folders where projects live, but for the videos.
    fn projects(&self) -> Vec<String> {
        let mut names: Vec<String> = [self.videos.clone(), self.data.join("implicit")]
            .iter()
            .filter_map(|d| fs::read_dir(d).ok())
            .flatten()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.contains(".sharpcut"))
            .collect();
        names.sort();
        names
    }
}

struct App {
    session: Session,
    events: Arc<Mutex<Vec<SessionEvent>>>,
}

impl App {
    fn start(d: &Dirs) -> App {
        let events: Arc<Mutex<Vec<SessionEvent>>> = Arc::default();
        let seen = events.clone();
        let sink = RecordingSink::new();
        let session = Session::new(SessionDeps {
            sink: sink.clone(),
            audio: Box::new(NullBackend::new()),
            config_dir: d.cfg.clone(),
            data_dir: d.data.clone(),
            on_event: Box::new(move |e| seen.lock().unwrap().push(e)),
        });
        sink.attach(session.clock());
        App { session, events }
    }

    fn send(&self, c: UiCommand) {
        self.session.send(c);
    }

    fn mark(&self) -> usize {
        self.events.lock().unwrap().len()
    }

    fn after(&self, mark: usize) -> Vec<SessionEvent> {
        self.events.lock().unwrap()[mark..].to_vec()
    }

    fn wait(&self, mark: usize, what: &str, is: impl Fn(&SessionEvent) -> bool) {
        let end = Instant::now() + WAIT;
        while !self.events.lock().unwrap()[mark..].iter().any(&is) {
            assert!(Instant::now() < end, "no {what}: {:?}", self.after(mark));
            sleep(Duration::from_millis(10));
        }
    }

    /// Sends a command that opens something and returns where its events start.
    fn open(&self, c: UiCommand) -> usize {
        let m = self.mark();
        self.send(c);
        self.wait(m, "open", |e| matches!(e, SessionEvent::MarkersChanged(_)));
        m
    }

    fn open_video(&self, path: &Path) -> usize {
        self.open(UiCommand::OpenMedia(vec![path.to_path_buf()]))
    }

    fn cut(&self, from: i64, to: i64) {
        for (at, command) in [(from, UiCommand::InsertCut), (to, UiCommand::SetEnd)] {
            self.send(UiCommand::Seek {
                target: ms(at),
                scrub: false,
            });
            let m = self.mark();
            self.send(command);
            self.wait(m, "edit", |e| {
                matches!(e, SessionEvent::SegmentsChanged(..))
            });
        }
    }

    /// Until everything sent before has been carried out.
    fn settle(&self) {
        let m = self.mark();
        self.send(UiCommand::Close);
        self.wait(
            m,
            "close",
            |e| matches!(e, SessionEvent::ProjectState(i) if i.clips.is_empty()),
        );
    }

    fn segments(&self, mark: usize) -> usize {
        self.after(mark)
            .iter()
            .filter_map(|e| match e {
                SessionEvent::SegmentsChanged(s, _) => Some(s.len()),
                _ => None,
            })
            .next_back()
            .unwrap_or(0)
    }

    fn told(&self, mark: usize) -> usize {
        self.after(mark)
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    SessionEvent::Player(Event::Notice(MessageKey::SessionProjectNewer {
                        save: false
                    }))
                )
            })
            .count()
    }

    fn rejected(&self, mark: usize) -> Vec<MessageKey> {
        self.after(mark)
            .into_iter()
            .filter_map(|e| match e {
                SessionEvent::Rejected(k) => Some(k),
                _ => None,
            })
            .collect()
    }
}

fn on_disk(path: &Path, segments: usize) -> bool {
    wait_until(WAIT, || {
        Project::read(path).is_ok_and(|p| p.segments.len() == segments)
    })
}

fn unchanged(path: &Path, text: &str) {
    assert_eq!(
        fs::read_to_string(path).unwrap(),
        text,
        "{}",
        path.display()
    );
}

#[test]
fn a_newer_format_is_told_from_a_broken_one() {
    for kind in KINDS {
        let d = dirs(true);
        let video = d.video("a.mp4");
        let file = d.file("a.sharpcut", &kind(&[&video]));
        assert!(matches!(
            Project::read(&file),
            Err(ProjectError::UnsupportedVersion { found: 2 })
        ));
    }
}

#[test]
fn opening_a_newer_project_says_so_and_opens_nothing() {
    for kind in KINDS {
        let d = dirs(true);
        let video = d.video("a.mp4");
        let text = kind(&[&video]);
        let file = d.file("a.sharpcut", &text);
        let app = App::start(&d);
        for (name, content, key) in [
            (
                "a.sharpcut",
                None,
                MessageKey::SessionProjectNewer { save: false },
            ),
            (
                "zero.sharpcut",
                Some("(format_version: 0, clips: [], segments: [])"),
                MessageKey::SessionProjectUnreadable,
            ),
            (
                "none.sharpcut",
                Some("(clips: [], segments: [])"),
                MessageKey::SessionProjectUnreadable,
            ),
        ] {
            let path = match content {
                Some(content) => d.file(name, content),
                None => file.clone(),
            };
            let m = app.mark();
            app.send(UiCommand::OpenProject(path));
            app.wait(m, name, |e| matches!(e, SessionEvent::Rejected(_)));
            assert_eq!(app.rejected(m), [key], "{name}");
        }
        app.settle();
        unchanged(&file, &text);
        assert_eq!(
            d.projects(),
            ["a.sharpcut", "none.sharpcut", "zero.sharpcut"]
        );
    }
}

#[test]
fn a_video_beside_a_newer_project_opens_and_its_cuts_go_to_the_next_name() {
    for kind in KINDS {
        let d = dirs(true);
        let video = d.video("a.mp4");
        let text = kind(&[&video]);
        let file = d.file("a.sharpcut", &text);
        let app = App::start(&d);
        let m = app.open_video(&video);
        assert_eq!((app.segments(m), app.told(m)), (0, 1));
        app.cut(1000, 2000);
        let next = d.videos.join("a-2.sharpcut");
        assert!(on_disk(&next, 1));
        app.send(UiCommand::Save);
        app.settle();
        assert_eq!(app.told(m), 1);
        unchanged(&file, &text);
        assert_eq!(d.projects(), ["a-2.sharpcut", "a.sharpcut"]);

        // Another readable project beside the video is taken, so there is nothing to say.
        let m = app.open_video(&video);
        assert_eq!((app.segments(m), app.told(m)), (1, 0));
        app.settle();
        unchanged(&file, &text);
    }
}

#[test]
fn relink_and_save_as_leave_newer_projects_alone() {
    for kind in KINDS {
        let d = dirs(true);
        let (a, b) = (d.video("a.mp4"), d.video("b.mp4"));
        let (text_a, text_b) = (kind(&[&a]), kind(&[&b]));
        let file_a = d.file("a.sharpcut", &text_a);
        let file_b = d.file("b.sharpcut", &text_b);
        let app = App::start(&d);
        app.open_video(&a);
        app.cut(1000, 2000);
        let next = d.videos.join("a-2.sharpcut");
        assert!(on_disk(&next, 1));
        let m = app.mark();
        app.send(UiCommand::Relink {
            clip: ClipId(0),
            path: b.clone(),
        });
        app.wait(m, "relink", |e| {
            matches!(e, SessionEvent::MarkersChanged(_))
        });
        let m = app.mark();
        app.send(UiCommand::SaveAs(file_b.clone()));
        app.wait(m, "refusal", |e| matches!(e, SessionEvent::Rejected(_)));
        assert_eq!(
            app.rejected(m),
            [MessageKey::SessionProjectNewer { save: true }]
        );
        assert_eq!(Project::read(&next).unwrap().clips[0].path, b);

        fs::write(&next, &text_a).unwrap();
        let m = app.mark();
        app.send(UiCommand::Relink {
            clip: ClipId(0),
            path: a.clone(),
        });
        app.wait(m, "unsaved", |e| matches!(e, SessionEvent::Unsaved(true)));
        assert_eq!(
            app.rejected(m),
            [
                MessageKey::SessionAutosaveFailed,
                MessageKey::SessionProjectNewer { save: false }
            ]
        );
        app.settle();
        unchanged(&next, &text_a);
        unchanged(&file_a, &text_a);
        unchanged(&file_b, &text_b);
        assert_eq!(d.projects(), ["a-2.sharpcut", "a.sharpcut", "b.sharpcut"]);
    }
}

#[test]
fn a_newer_implicit_project_is_neither_set_aside_nor_written() {
    for kind in KINDS {
        let d = dirs(false);
        let video = d.video("a.mp4");
        let text = kind(&[&video]);
        let file = d.implicit(&[&video]);
        fs::write(&file, &text).unwrap();
        let app = App::start(&d);
        let m = app.open_video(&video);
        assert_eq!((app.segments(m), app.told(m)), (0, 1));
        assert_eq!(app.rejected(m), []);
        app.cut(1000, 2000);
        app.wait(m, "unsaved", |e| matches!(e, SessionEvent::Unsaved(true)));
        assert_eq!(app.rejected(m), [MessageKey::SessionAutosaveFailed]);
        app.settle();
        unchanged(&file, &text);
        assert_eq!(d.projects().len(), 1, "{:?}", d.projects());
    }
}

#[test]
fn a_newer_implicit_project_stays_when_the_cuts_go_beside_the_video() {
    for kind in KINDS {
        let d = dirs(true);
        let video = d.video("a.mp4");
        let text = kind(&[&video]);
        let file = d.implicit(&[&video]);
        fs::write(&file, &text).unwrap();
        let app = App::start(&d);
        let m = app.open_video(&video);
        assert_eq!(app.told(m), 1);
        app.cut(1000, 2000);
        assert!(on_disk(&d.videos.join("a.sharpcut"), 1));
        app.settle();
        unchanged(&file, &text);
        assert_eq!(d.projects().len(), 2, "{:?}", d.projects());
    }
}

#[test]
fn a_folder_with_a_newer_project_says_so_once() {
    let d = dirs(true);
    let videos = [d.video("a.mp4"), d.video("b.mp4")];
    let both = [videos[0].as_path(), videos[1].as_path()];
    let text = newer(&both);
    let folder = || UiCommand::OpenFolder {
        files: videos.to_vec(),
        skipped: 0,
        add: false,
    };
    let file = d.file("a.sharpcut", &text);
    let app = App::start(&d);
    let m = app.open(folder());
    app.wait(m, "both clips", |e| {
        matches!(e, SessionEvent::SegmentsChanged(s, _) if s.len() == 2)
            || matches!(e, SessionEvent::ProjectState(i) if i.clips.len() == 2)
    });
    assert_eq!(app.told(m), 1);
    app.settle();
    unchanged(&file, &text);

    // The same in the data folder, where a project goes that cannot go beside the videos.
    fs::remove_file(&file).unwrap();
    for name in d.projects() {
        let _ = fs::remove_file(d.videos.join(name));
    }
    let implicit = d.implicit(&both);
    fs::write(&implicit, &text).unwrap();
    let m = app.open(folder());
    assert_eq!(app.told(m), 1);
    app.settle();
    unchanged(&implicit, &text);
}

#[test]
fn a_project_that_turned_newer_while_open_is_not_written_over() {
    for kind in KINDS {
        let d = dirs(true);
        let video = d.video("a.mp4");
        let app = App::start(&d);
        app.open_video(&video);
        app.cut(1000, 2000);
        let file = d.videos.join("a.sharpcut");
        assert!(on_disk(&file, 1));
        let text = kind(&[&video]);
        fs::write(&file, &text).unwrap();
        let m = app.mark();
        app.cut(2200, 2600);
        app.wait(m, "unsaved", |e| matches!(e, SessionEvent::Unsaved(true)));
        assert_eq!(app.rejected(m), [MessageKey::SessionAutosaveFailed]);
        let m = app.mark();
        app.send(UiCommand::Save);
        app.wait(m, "failed save", |e| {
            matches!(
                e,
                SessionEvent::Rejected(MessageKey::SessionProjectNewer { save: true })
            )
        });
        app.settle();
        unchanged(&file, &text);
        assert_eq!(d.projects(), ["a.sharpcut"]);
    }
}

#[test]
fn an_implicit_project_that_turned_newer_is_not_removed_by_an_undo() {
    for kind in KINDS {
        let d = dirs(false);
        let (a, b) = (d.video("a.mp4"), d.video("b.mp4"));
        let file = d.implicit(&[&a]);
        let both = d.implicit(&[&a, &b]);
        let app = App::start(&d);
        app.open_video(&a);
        app.cut(1000, 2000);
        assert!(on_disk(&file, 1));
        app.send(UiCommand::AddMedia(vec![b.clone()]));
        assert!(wait_until(WAIT, || {
            Project::read(&both).is_ok_and(|p| p.clips.len() == 2)
        }));
        let text = kind(&[&a, &b]);
        fs::write(&both, &text).unwrap();
        let m = app.mark();
        app.send(UiCommand::Undo);
        app.wait(
            m,
            "one clip",
            |e| matches!(e, SessionEvent::ProjectState(i) if i.clips.len() == 1),
        );
        app.settle();
        unchanged(&both, &text);
    }
}

#[test]
fn markers_for_a_video_that_is_not_open_leave_a_newer_project_alone() {
    for kind in KINDS {
        let d = dirs(true);
        let video = d.video("a.mp4");
        let text = kind(&[&video]);
        let file = d.file("a.sharpcut", &text);
        let app = App::start(&d);
        let at = |t| Rational::new(t, 1);
        let m = app.mark();
        app.send(UiCommand::StoreMarkers {
            path: video.clone(),
            markers: vec![Marker {
                kind: MarkerKind::Object,
                start: at(1),
                end: at(2),
                label: "cat".into(),
                confidence: 0.9,
            }],
        });
        app.wait(m, "markers", |e| {
            matches!(
                e,
                SessionEvent::Player(Event::Notice(MessageKey::MarkersFound { .. }))
            )
        });
        unchanged(&file, &text);
        assert_eq!(d.projects(), ["a-2.sharpcut", "a.sharpcut"]);
    }
}

#[test]
fn a_folder_says_nothing_of_a_newer_project_it_would_not_have_taken() {
    let d = dirs(true);
    let videos = [d.video("a.mp4"), d.video("b.mp4")];
    // One clip only, and one whose clips cannot be counted.
    let one = newer(&[&videos[0]]);
    let unread = unparsable(&[&videos[0], &videos[1]]);
    let files = [d.file("a.sharpcut", &one), d.file("b.sharpcut", &unread)];
    let app = App::start(&d);
    let m = app.open(UiCommand::OpenFolder {
        files: videos.to_vec(),
        skipped: 0,
        add: false,
    });
    app.wait(
        m,
        "both clips",
        |e| matches!(e, SessionEvent::ProjectState(i) if i.clips.len() == 2),
    );
    assert_eq!(app.told(m), 0);
    app.settle();
    unchanged(&files[0], &one);
    unchanged(&files[1], &unread);
}

#[test]
fn an_added_clip_does_not_write_over_the_newer_project_of_the_new_list() {
    for kind in KINDS {
        let d = dirs(false);
        let (a, b) = (d.video("a.mp4"), d.video("b.mp4"));
        let both = d.implicit(&[&a, &b]);
        let text = kind(&[&a, &b]);
        fs::write(&both, &text).unwrap();
        let app = App::start(&d);
        app.open_video(&a);
        app.cut(1000, 2000);
        assert!(on_disk(&d.implicit(&[&a]), 1));
        let m = app.mark();
        app.send(UiCommand::AddMedia(vec![b.clone()]));
        app.wait(m, "unsaved", |e| matches!(e, SessionEvent::Unsaved(true)));
        assert_eq!(app.rejected(m), [MessageKey::SessionAutosaveFailed]);
        app.settle();
        unchanged(&both, &text);
    }
}

#[test]
fn a_newer_project_beside_the_video_is_mentioned_though_the_implicit_one_is_taken() {
    let d = dirs(false);
    let video = d.video("a.mp4");
    let app = App::start(&d);
    app.open_video(&video);
    app.cut(1000, 2000);
    assert!(on_disk(&d.implicit(&[&video]), 1));
    app.settle();
    let text = newer(&[&video]);
    let file = d.file("a.sharpcut", &text);
    let m = app.open_video(&video);
    assert_eq!((app.segments(m), app.told(m)), (1, 1));
    app.settle();
    unchanged(&file, &text);
}

#[test]
fn a_damaged_project_of_this_version_is_still_set_aside() {
    let d = dirs(false);
    let video = d.video("a.mp4");
    let file = d.implicit(&[&video]);
    for damaged in [
        &b"(format_version: 1, nonsense"[..],
        b"(format_version: 2, \xff",
    ] {
        fs::write(&file, damaged).unwrap();
        let app = App::start(&d);
        let m = app.open_video(&video);
        assert_eq!(app.rejected(m), [MessageKey::SessionProjectUnreadable]);
        assert!(!file.exists());
        app.settle();
    }
    assert_eq!(d.projects().len(), 2, "{:?}", d.projects());
}

/// The permission bits mean nothing to root.
#[cfg(unix)]
#[test]
fn a_project_that_cannot_be_looked_at_is_neither_set_aside_nor_written() {
    use std::os::unix::fs::PermissionsExt;

    let d = dirs(false);
    let video = d.video("a.mp4");
    let file = d.implicit(&[&video]);
    let text = newer(&[&video]);
    fs::write(&file, &text).unwrap();
    let mode = |bits| fs::set_permissions(&file, fs::Permissions::from_mode(bits)).unwrap();
    mode(0o000);
    if fs::read(&file).is_ok() {
        return;
    }
    let app = App::start(&d);
    let m = app.open_video(&video);
    assert_eq!(app.rejected(m), [MessageKey::SessionProjectUnreadable]);
    app.cut(1000, 2000);
    app.wait(m, "failed autosave", |e| {
        matches!(e, SessionEvent::Rejected(MessageKey::SessionAutosaveFailed))
    });
    app.settle();
    mode(0o600);
    unchanged(&file, &text);
    assert_eq!(d.projects().len(), 1, "{:?}", d.projects());
}
