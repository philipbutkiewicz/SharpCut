//! Which working folder is used, whether it is usable, and the session that carries it.

mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use sharpcut_engine::MessageKey;
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::export::types::*;
use sharpcut_engine::project::Project;
use sharpcut_engine::session::{Session, SessionDeps, SessionEvent, UiCommand};
use sharpcut_engine::settings::{Settings, settings_path};
use sharpcut_engine::working_folder::{WorkingFolderSource, resolve, validate};
use sharpcut_media::export::{Container, CutMode, SnapMode};
use sharpcut_testmedia::{Cont, Kind, generate};
use support::{RecordingSink, ms};

const WAIT: Duration = Duration::from_secs(30);

#[test]
fn the_project_wins_then_the_setting_then_nothing() {
    let (own, default) = (Path::new("/own"), Path::new("/default"));
    let w = resolve(Some(own), Some(default));
    assert_eq!(
        (w.path.as_deref(), w.source),
        (Some(own), WorkingFolderSource::Project)
    );
    let w = resolve(None, Some(default));
    assert_eq!(
        (w.path.as_deref(), w.source),
        (Some(default), WorkingFolderSource::Setting)
    );
    let w = resolve(None, None);
    assert_eq!((w.path, w.source), (None, WorkingFolderSource::None));
    let w = resolve(Some(Path::new("")), Some(Path::new("")));
    assert_eq!(w.source, WorkingFolderSource::None);
}

#[test]
fn a_folder_that_exists_or_can_be_made_is_valid() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(validate(dir.path()), Ok(()));
    assert_eq!(validate(&dir.path().join("a").join("b")), Ok(()));
}

#[test]
fn a_file_is_not_a_folder() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("f");
    fs::write(&file, b"x").unwrap();
    assert_eq!(validate(&file), Err(MessageKey::WorkingFolderCreateFailed));
    assert_eq!(
        validate(&file.join("sub")),
        Err(MessageKey::WorkingFolderCreateFailed)
    );
}

#[cfg(unix)]
#[test]
fn a_read_only_folder_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let locked = dir.path().join("locked");
    fs::create_dir(&locked).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
    let root = fs::write(locked.join("probe"), b"").is_ok();
    let result = validate(&locked.join("new"));
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    if !root {
        assert_eq!(result, Err(MessageKey::WorkingFolderReadOnly));
    }
}

struct Rig {
    session: Session,
    events: Receiver<SessionEvent>,
    media: PathBuf,
    dir: tempfile::TempDir,
}

impl Rig {
    fn new(default: Option<PathBuf>) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("cfg");
        fs::create_dir_all(&cfg).unwrap();
        let mut settings = Settings::default();
        settings.export.working_folder = default;
        settings.save(&settings_path(&cfg)).unwrap();
        let fixture = generate(Kind::ClosedGop, Cont::Mp4);
        let media = dir.path().join(fixture.path.file_name().unwrap());
        fs::copy(&fixture.path, &media).unwrap();
        let sink = RecordingSink::new();
        let (tx, events) = channel();
        let tx = Mutex::new(tx);
        let session = Session::new(SessionDeps {
            sink: sink.clone(),
            audio: Box::new(NullBackend::new()),
            config_dir: cfg,
            data_dir: dir.path().join("data"),
            on_event: Box::new(move |e| {
                let _ = tx.lock().unwrap().send(e);
            }),
        });
        sink.attach(session.clock());
        let r = Rig {
            session,
            events,
            media,
            dir,
        };
        r.session.send(UiCommand::OpenMedia(vec![r.media.clone()]));
        r.until(|e| matches!(e, SessionEvent::SegmentsChanged(..)).then_some(()));
        r.edit(1000, UiCommand::InsertCut);
        r.edit(3000, UiCommand::SetEnd);
        r
    }

    fn until<T>(&self, mut pick: impl FnMut(&SessionEvent) -> Option<T>) -> T {
        loop {
            let e = self.events.recv_timeout(WAIT).expect("event");
            if let Some(found) = pick(&e) {
                return found;
            }
        }
    }

    fn edit(&self, at_ms: i64, command: UiCommand) {
        self.session.send(UiCommand::Seek {
            target: ms(at_ms),
            scrub: false,
        });
        self.session.send(command);
        self.until(|e| matches!(e, SessionEvent::SegmentsChanged(..)).then_some(()));
    }

    fn set(&self, folder: Option<PathBuf>) -> Option<PathBuf> {
        self.session.send(UiCommand::SetWorkingFolder(folder));
        self.until(|e| match e {
            SessionEvent::ProjectState(i) => Some(i.working_folder.clone()),
            _ => None,
        })
    }

    fn export(&self, req: ExportRequest) -> ExportReport {
        self.session.send(UiCommand::ExportStart(req));
        self.until(|e| match e {
            SessionEvent::ExportDone(_, r) => Some(r.clone()),
            _ => None,
        })
    }
}

fn request(location: OutputLocation) -> ExportRequest {
    ExportRequest {
        request_id: 1,
        mode: ExportMode::Separate,
        cut_mode: CutMode::Keyframe,
        snap: SnapMode::Before,
        container: Container::Mp4,
        same_as_source: false,
        chapters: false,
        template: "${FILENAME}-${SEG_NUM}${EXT}".into(),
        location,
        working_folder: None,
        on_exists: OnExists::AutoNumber,
        consent: Default::default(),
        streams: Default::default(),
        segments: None,
        write_log: false,
        after: sharpcut_engine::settings::AfterMode::Keep,
        reencode: None,
    }
}

fn exported(dir: &Path, source: &Path) -> usize {
    fs::read_dir(dir).map_or(0, |d| {
        d.filter(|e| {
            let n = e.as_ref().unwrap().file_name();
            let n = n.to_string_lossy().into_owned();
            n.ends_with(".mp4") && Some(n.as_str()) != source.file_name().and_then(|s| s.to_str())
        })
        .count()
    })
}

#[test]
fn an_export_lands_in_the_folder_set_for_the_project() {
    let r = Rig::new(None);
    let own = r.dir.path().join("own");
    assert_eq!(r.set(Some(own.clone())), Some(own.clone()));
    let report = r.export(request(OutputLocation::WorkingFolder));
    assert!(report.error.is_none(), "{report:?}");
    assert_eq!(exported(&own, &r.media), 1);
}

#[test]
fn the_project_folder_beats_the_setting_and_clearing_it_returns_to_the_setting() {
    let dir = tempfile::tempdir().unwrap();
    let default = dir.path().join("default");
    let r = Rig::new(Some(default.clone()));
    let own = r.dir.path().join("own");
    r.set(Some(own.clone()));
    assert!(
        r.export(request(OutputLocation::WorkingFolder))
            .error
            .is_none()
    );
    assert_eq!(
        (exported(&own, &r.media), exported(&default, &r.media)),
        (1, 0)
    );
    assert_eq!(r.set(None), None);
    assert!(
        r.export(request(OutputLocation::WorkingFolder))
            .error
            .is_none()
    );
    assert_eq!(
        (exported(&own, &r.media), exported(&default, &r.media)),
        (1, 1)
    );
}

#[test]
fn next_to_source_ignores_the_working_folder() {
    let r = Rig::new(None);
    let own = r.dir.path().join("own");
    r.set(Some(own.clone()));
    assert!(
        r.export(request(OutputLocation::NextToSource))
            .error
            .is_none()
    );
    assert_eq!(exported(&own, &r.media), 0);
    assert_eq!(exported(r.media.parent().unwrap(), &r.media), 1);
}

#[test]
fn a_folder_that_cannot_be_used_is_rejected_and_nothing_changes() {
    let r = Rig::new(None);
    let file = r.dir.path().join("f");
    fs::write(&file, b"x").unwrap();
    r.session.send(UiCommand::SetWorkingFolder(Some(file)));
    let k = r.until(|e| match e {
        SessionEvent::Rejected(k) => Some(k.clone()),
        _ => None,
    });
    assert_eq!(k, MessageKey::WorkingFolderCreateFailed);
    assert_eq!(r.set(None), None);
}

#[test]
fn setting_it_is_a_project_change_that_is_saved() {
    let r = Rig::new(None);
    let sidecar = r.media.with_extension("sharpcut");
    let own = r.dir.path().join("elsewhere");
    r.set(Some(own.clone()));
    let until = Instant::now() + WAIT;
    let project = loop {
        if let Ok(p) = Project::read(&sidecar)
            && p.working_folder.is_some()
        {
            break p;
        }
        assert!(Instant::now() < until, "not written");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(project.working_folder, Some(own));
    let text = fs::read_to_string(&sidecar).unwrap();
    assert!(text.contains("elsewhere"), "{text}");
}

#[test]
fn the_folder_comes_back_when_the_project_is_opened_again() {
    let r = Rig::new(None);
    let sidecar = r.media.with_extension("sharpcut");
    let own = r.dir.path().join("out");
    r.set(Some(own.clone()));
    let until = Instant::now() + WAIT;
    while Project::read(&sidecar).is_ok_and(|p| p.working_folder.is_none()) || !sidecar.exists() {
        assert!(Instant::now() < until, "not written");
        std::thread::sleep(Duration::from_millis(50));
    }
    r.session.send(UiCommand::Close);
    r.session.send(UiCommand::OpenProject(sidecar));
    let back = r.until(|e| match e {
        SessionEvent::ProjectState(i) if !i.clips.is_empty() => Some(i.working_folder.clone()),
        _ => None,
    });
    assert_eq!(back, Some(own));
}
