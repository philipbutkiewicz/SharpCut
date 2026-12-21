//! The tool commands through a real Session.

mod support;

use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::export::types::OnExists;
use sharpcut_engine::session::{Session, SessionDeps, SessionEvent, UiCommand};
use sharpcut_engine::tools::*;
use sharpcut_media::export::Container;
use sharpcut_media::remote;
use sharpcut_testmedia::net::Server;
use sharpcut_testmedia::{Cont, Kind, generate};

struct Rig {
    session: Session,
    events: Receiver<SessionEvent>,
    media: PathBuf,
    _dir: tempfile::TempDir,
}

fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let media = dir.path().join("clip.mp4");
    fs::copy(&generate(Kind::ClosedGop, Cont::Mp4).path, &media).unwrap();
    let (tx, events) = channel();
    let tx = Mutex::new(tx);
    let session = Session::new(SessionDeps {
        sink: support::RecordingSink::new(),
        audio: Box::new(NullBackend::new()),
        config_dir: dir.path().join("cfg"),
        data_dir: dir.path().join("data"),
        on_event: Box::new(move |e| {
            let _ = tx.lock().unwrap().send(e);
        }),
    });
    Rig {
        session,
        events,
        media,
        _dir: dir,
    }
}

impl Rig {
    fn send(&self, c: ToolCommand) {
        self.session.send(UiCommand::Tools(c));
    }

    fn until<T>(&self, mut pick: impl FnMut(ToolEvent) -> Option<T>) -> T {
        loop {
            let e = self
                .events
                .recv_timeout(Duration::from_secs(30))
                .expect("event");
            if let SessionEvent::Tools(t) = e
                && let Some(found) = pick(t)
            {
                return found;
            }
        }
    }

    fn inspect(&self, id: u64, path: PathBuf) -> InputInfo {
        self.send(ToolCommand::Inspect {
            id,
            path,
            login: None,
        });
        self.until(|e| match e {
            ToolEvent::Inspected(n, r) if n == id => Some(*r.expect("inspected")),
            _ => None,
        })
    }
}

fn request(request_id: u64) -> ToolRequest {
    ToolRequest {
        request_id,
        inputs: vec![1],
        spec: ToolSpec::Remux {
            container: Container::Mkv,
            drop: Default::default(),
            skip: Default::default(),
        },
        dest: Destination::NextToSource,
        template: "${FILENAME}${EXT}".into(),
        on_exists: OnExists::AutoNumber,
        write_log: false,
        after: sharpcut_engine::settings::AfterMode::Keep,
    }
}

#[test]
fn inspect_and_preview_answer() {
    let r = rig();
    let info = r.inspect(1, r.media.clone());
    assert_eq!(info.name, "clip.mp4");
    r.send(ToolCommand::Preview(request(7)));
    assert_eq!(
        r.until(|e| match e {
            ToolEvent::Preview(p) => Some(p.request_id),
            _ => None,
        }),
        7
    );
}

#[test]
fn enqueue_writes_the_name_the_preview_showed() {
    let r = rig();
    r.inspect(1, r.media.clone());
    let timed = |id| {
        let mut req = request(id);
        req.template = "${EPOCH_MS}${EXT}".into();
        req
    };
    r.send(ToolCommand::Preview(timed(1)));
    let previewed = r.until(|e| match e {
        ToolEvent::Preview(p) => Some(p.outputs),
        _ => None,
    });
    std::thread::sleep(Duration::from_millis(20));
    r.send(ToolCommand::Enqueue(timed(2)));
    let written = r.until(|e| match e {
        ToolEvent::Jobs(views) => views.into_iter().find_map(|j| j.outputs.into_iter().next()),
        _ => None,
    });
    assert_eq!(vec![written], previewed);
}

#[test]
fn a_missing_input_fails_inspection() {
    let r = rig();
    r.send(ToolCommand::Inspect {
        id: 3,
        path: r.media.with_file_name("none.mp4"),
        login: None,
    });
    let failed = r.until(|e| match e {
        ToolEvent::Inspected(3, result) => Some(result.is_err()),
        _ => None,
    });
    assert!(failed);
}

#[test]
fn encoders_and_presets_are_listed_saved_and_deleted() {
    let r = rig();
    r.send(ToolCommand::DetectEncoders);
    let (mut encoders, mut presets) = (false, false);
    r.until(|e| {
        match e {
            ToolEvent::Encoders { list, .. } => encoders = !list.is_empty(),
            ToolEvent::Presets(p) => presets = p.is_empty(),
            _ => {}
        }
        (encoders && presets).then_some(())
    });
    let count = |want: usize| {
        r.until(|e| match e {
            ToolEvent::Presets(p) if p.len() == want => Some(()),
            _ => None,
        })
    };
    r.send(ToolCommand::SavePreset("small".into(), Default::default()));
    count(1);
    r.send(ToolCommand::DeletePreset("small".into()));
    count(0);
}

#[test]
fn chapters_without_a_project_answer_and_jobs_are_reported() {
    let r = rig();
    r.send(ToolCommand::Chapters(ChapterRequest {
        format: ChapterFormat::Csv,
        basis: TimeBasis::Merged,
        leading: None,
        default_name: "Chapter".into(),
    }));
    r.until(|e| matches!(e, ToolEvent::Chapters(_)).then_some(()));
    r.send(ToolCommand::ClearFinished);
    r.until(|e| matches!(e, ToolEvent::Jobs(ref j) if j.is_empty()).then_some(()));
}

#[test]
fn forgetting_a_url_input_closes_it() {
    let server = Server::http();
    server.put("/a.mp4", fs::read(&rig().media).unwrap());
    let r = rig();
    let info = r.inspect(1, server.url("/a.mp4").into());
    assert!(remote::source(&info.path).is_some());
    r.send(ToolCommand::Forget(1));
    r.send(ToolCommand::ClearFinished);
    r.until(|e| matches!(e, ToolEvent::Jobs(_)).then_some(()));
    assert!(remote::source(&info.path).is_none());
}

#[test]
fn an_enqueue_cancelled_before_it_is_queued_never_runs() {
    for cancel in [ToolCommand::CancelPending, ToolCommand::CancelAllJobs] {
        let r = rig();
        r.inspect(1, r.media.clone());
        r.send(ToolCommand::Enqueue(request(1)));
        r.send(cancel);
        std::thread::sleep(Duration::from_secs(1));
        let queued = r.events.try_iter().any(|e| match e {
            SessionEvent::Tools(ToolEvent::Enqueued(_)) => true,
            SessionEvent::Tools(ToolEvent::Jobs(j)) => !j.is_empty(),
            _ => false,
        });
        assert!(!queued);
        // A later Start is not affected.
        r.send(ToolCommand::Enqueue(request(2)));
        r.until(|e| matches!(e, ToolEvent::Enqueued(_)).then_some(()));
    }
}

#[test]
fn detection_queues_a_job_per_file_and_returns_markers() {
    use sharpcut_engine::tools::detect::DetectOptions;

    let r = rig();
    r.send(ToolCommand::Detect {
        inputs: vec![r.media.clone(), r.media.clone()],
        options: DetectOptions::default(),
    });
    let ids = r.until(|e| match e {
        ToolEvent::DetectQueued(ids) => Some(ids),
        _ => None,
    });
    assert_eq!(ids.len(), 2);
    for id in ids {
        let (job, path) = r.until(|e| match e {
            ToolEvent::Detected { job, path, .. } => Some((job, path)),
            _ => None,
        });
        assert_eq!((job, path), (id, r.media.clone()));
    }
}

#[test]
fn inspecting_a_missing_file_says_it_was_not_found() {
    let r = sharpcut_engine::tools::inspect::inspect(
        1,
        std::path::Path::new("/nonexistent/x.mp4"),
        None,
    );
    assert!(matches!(
        r,
        Err(sharpcut_engine::tools::InspectError::Failed(
            sharpcut_engine::MessageKey::MediaNotFound
        ))
    ));
}
