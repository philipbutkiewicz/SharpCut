//! After an export: the source is listed or moved to the trash only when the run ended well.

#[path = "support/gate.rs"]
mod gate;
mod support;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gate::Gate;
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::disposal::{Keep, Removal, Trasher};
use sharpcut_engine::export::types::*;
use sharpcut_engine::session::{
    DisposalCommand, DisposalEvent, Session, SessionDeps, SessionEvent, TestHooks, UiCommand,
};
use sharpcut_engine::settings::AfterMode;
use sharpcut_media::export::{Container, CutMode, SnapMode};
use sharpcut_testmedia::{Cont, Kind, generate};
use support::{RecordingSink, ms};

const WAIT: Duration = Duration::from_secs(30);

#[derive(Default)]
struct Bin {
    trashed: Mutex<Vec<PathBuf>>,
}

impl Trasher for Bin {
    fn available(&self, _: &Path) -> Option<bool> {
        Some(true)
    }

    fn trash(&self, path: &Path) -> io::Result<()> {
        self.trashed.lock().unwrap().push(path.into());
        fs::remove_file(path)
    }

    fn delete(&self, path: &Path) -> io::Result<()> {
        fs::remove_file(path)
    }
}

struct Rig {
    session: Session,
    events: Receiver<SessionEvent>,
    media: PathBuf,
    _dir: tempfile::TempDir,
    gate: Gate,
    bin: Arc<Bin>,
}

impl Rig {
    fn new() -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let fixture = generate(Kind::ClosedGop, Cont::Mp4);
        let media = dir
            .path()
            .canonicalize()
            .unwrap()
            .join(fixture.path.file_name().unwrap());
        fs::copy(&fixture.path, &media).unwrap();
        let sink = RecordingSink::new();
        let (tx, events) = channel();
        let tx = Mutex::new(tx);
        let session = Session::new(SessionDeps {
            sink: sink.clone(),
            audio: Box::new(NullBackend::new()),
            config_dir: dir.path().join("cfg"),
            data_dir: dir.path().join("data"),
            on_event: Box::new(move |e| {
                let _ = tx.lock().unwrap().send(e);
            }),
        });
        sink.attach(session.clock());
        let (gate, bin) = (Gate::default(), Arc::new(Bin::default()));
        session.set_test_hooks(TestHooks {
            executor: Some(Arc::new(gate.clone())),
            trasher: Some(bin.clone()),
            ..Default::default()
        });
        let rig = Rig {
            session,
            events,
            media,
            _dir: dir,
            gate,
            bin,
        };
        rig.session
            .send(UiCommand::OpenMedia(vec![rig.media.clone()]));
        rig.until(|e| matches!(e, SessionEvent::SegmentsChanged(..)).then_some(()));
        rig.edit(1000, UiCommand::InsertCut);
        rig.edit(3000, UiCommand::SetEnd);
        rig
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

    fn start(&self, after: AfterMode) {
        self.session.send(UiCommand::ExportStart(ExportRequest {
            request_id: 1,
            mode: ExportMode::Merge,
            cut_mode: CutMode::Keyframe,
            snap: SnapMode::Before,
            container: Container::Mp4,
            same_as_source: false,
            chapters: false,
            template: "${FILENAME}-merged${EXT}".into(),
            location: OutputLocation::NextToSource,
            working_folder: None,
            on_exists: OnExists::AutoNumber,
            consent: Default::default(),
            streams: Default::default(),
            segments: None,
            write_log: false,
            after,
            reencode: None,
        }));
        self.gate.wait_reached();
    }

    fn disposal(&self) -> DisposalEvent {
        self.until(|e| match e {
            SessionEvent::Disposal(d) => Some(d.clone()),
            _ => None,
        })
    }

    fn no_disposal_event(&self) {
        let quiet = Duration::from_millis(500);
        while let Ok(e) = self.events.recv_timeout(quiet) {
            assert!(!matches!(e, SessionEvent::Disposal(_)), "{e:?}");
        }
    }

    fn close_project(&self) {
        self.session.send(UiCommand::Close);
        std::thread::sleep(Duration::from_millis(500));
    }
}

#[test]
fn delete_mode_asks_and_moves_the_source_to_the_trash_on_yes() {
    let rig = Rig::new();
    rig.start(AfterMode::Delete);
    rig.close_project();
    rig.gate.open();
    let DisposalEvent::Confirm(confirm) = rig.disposal() else {
        panic!("no question");
    };
    assert_eq!(confirm.files.len(), 1);
    assert_eq!(confirm.files[0].path, rig.media);
    assert!(rig.media.exists(), "nothing happens before the answer");
    rig.session
        .send(UiCommand::Disposal(DisposalCommand::Answer {
            run: confirm.run,
            delete: true,
        }));
    let DisposalEvent::Removed { results, .. } = rig.disposal() else {
        panic!("no result");
    };
    assert_eq!(results[0].result, Removal::Trashed);
    assert!(!rig.media.exists());
    assert_eq!(rig.bin.trashed.lock().unwrap().len(), 1);
}

#[test]
fn delete_mode_deletes_nothing_on_cancel() {
    let rig = Rig::new();
    rig.start(AfterMode::Delete);
    rig.close_project();
    rig.gate.open();
    let DisposalEvent::Confirm(confirm) = rig.disposal() else {
        panic!("no question");
    };
    rig.session
        .send(UiCommand::Disposal(DisposalCommand::Answer {
            run: confirm.run,
            delete: false,
        }));
    rig.no_disposal_event();
    assert!(rig.media.exists());
    assert!(rig.bin.trashed.lock().unwrap().is_empty());
}

#[test]
fn a_source_still_open_is_kept_and_said_so() {
    let rig = Rig::new();
    rig.start(AfterMode::Delete);
    rig.gate.open();
    let DisposalEvent::NoneLeft { kept, .. } = rig.disposal() else {
        panic!("expected nothing to delete");
    };
    assert_eq!(kept, vec![(rig.media.clone(), Keep::Open)]);
    assert!(rig.media.exists());
}

#[test]
fn list_mode_writes_the_list_next_to_the_output_and_deletes_nothing() {
    let rig = Rig::new();
    rig.start(AfterMode::SaveList);
    rig.close_project();
    rig.gate.open();
    let DisposalEvent::Listed { list, count, .. } = rig.disposal() else {
        panic!("no list");
    };
    assert_eq!(count, 1);
    assert_eq!(list.parent().unwrap(), rig.media.parent().unwrap());
    assert!(list.to_string_lossy().ends_with("-merged-delete-list.txt"));
    assert_eq!(
        fs::read_to_string(&list).unwrap(),
        format!("{}\n", rig.media.display())
    );
    assert!(rig.media.exists());
}

#[test]
fn keep_mode_says_nothing() {
    let rig = Rig::new();
    rig.start(AfterMode::Keep);
    rig.close_project();
    rig.gate.open();
    rig.no_disposal_event();
    assert!(rig.media.exists());
}

#[test]
fn a_cancelled_export_keeps_its_source() {
    let rig = Rig::new();
    rig.start(AfterMode::Delete);
    rig.close_project();
    rig.session.send(UiCommand::ExportCancel);
    let DisposalEvent::NoneLeft { kept, .. } = rig.disposal() else {
        panic!("a cancelled export must not ask");
    };
    assert_eq!(kept[0].1, Keep::Unfinished);
    assert!(rig.media.exists());
}

#[test]
fn the_choice_is_remembered_in_the_settings() {
    let rig = Rig::new();
    rig.start(AfterMode::SaveList);
    let seen = rig.until(|e| match e {
        SessionEvent::SettingsChanged(s) => Some(s.after.export),
        _ => None,
    });
    assert_eq!(seen, AfterMode::SaveList);
}
