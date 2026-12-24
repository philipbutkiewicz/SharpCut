use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use sharpcut_engine::export::types::OnExists;
use sharpcut_engine::fs_detect::system_probe;
use sharpcut_engine::job::JobCtx;
use sharpcut_engine::jobs::{
    After, AfterMode, JobId, JobKind, JobSpec, JobState, Protected, Queue, QueueMsg, Stage,
    TaskProgress, TaskReport, Work,
};
use sharpcut_engine::messages::MessageKey;
use sharpcut_engine::tools::common::Writer;

const WAIT: Duration = Duration::from_secs(5);

enum Cmd {
    Progress(f32),
    Protects(PathBuf, Sender<bool>),
    Finish(TaskReport),
    Panic,
}

struct Fake {
    name: &'static str,
    started: Sender<&'static str>,
    cmds: Receiver<Cmd>,
    retry: Option<Box<Fake>>,
}

impl Work for Fake {
    fn run(self: Box<Self>, ctx: &JobCtx<TaskProgress>, protected: &Protected) -> TaskReport {
        self.started.send(self.name).unwrap();
        loop {
            if ctx.cancel_check() {
                return TaskReport {
                    cancelled: true,
                    ..TaskReport::default()
                };
            }
            match self.cmds.recv_timeout(Duration::from_millis(5)) {
                Ok(Cmd::Progress(fraction)) => ctx.progress_now(TaskProgress {
                    transfer: None,
                    fraction,
                    stage: Stage::Encoding,
                    item: 0,
                    items: 1,
                }),
                Ok(Cmd::Protects(p, answer)) => answer.send(protected.contains(&p)).unwrap(),
                Ok(Cmd::Finish(r)) => return r,
                Ok(Cmd::Panic) => panic!("fake"),
                Err(_) => {}
            }
        }
    }

    fn software_retry(&self) -> Option<Box<dyn Work>> {
        // The test holds the retry's channel, so hand over a fresh box of it.
        let r = self.retry.as_ref()?;
        let (tx, rx) = channel();
        tx.send(Cmd::Finish(TaskReport::default())).unwrap();
        Some(Box::new(Fake {
            name: r.name,
            started: r.started.clone(),
            cmds: rx,
            retry: None,
        }))
    }
}

struct Rig {
    queue: Queue,
    msgs: Receiver<QueueMsg>,
    started_tx: Sender<&'static str>,
    started: Receiver<&'static str>,
}

impl Rig {
    fn new() -> Rig {
        let (tx, msgs) = channel();
        let (started_tx, started) = channel();
        let queue = Queue::new(Arc::new(move |m| {
            let _ = tx.send(m);
        }));
        Rig {
            queue,
            msgs,
            started_tx,
            started,
        }
    }

    fn fake(&self, name: &'static str) -> (Box<Fake>, Sender<Cmd>) {
        let (tx, cmds) = channel();
        let work = Fake {
            name,
            started: self.started_tx.clone(),
            cmds,
            retry: None,
        };
        (Box::new(work), tx)
    }

    fn push_work(&mut self, name: &str, inputs: &[&str], work: Box<dyn Work>) -> JobId {
        self.queue.push(JobSpec {
            kind: JobKind::Remux,
            title: name.to_string(),
            inputs: inputs.iter().map(PathBuf::from).collect(),
            work,
            after: None,
        })
    }

    fn push(&mut self, name: &'static str) -> (JobId, Sender<Cmd>) {
        let (work, tx) = self.fake(name);
        (self.push_work(name, &[], work), tx)
    }

    fn next_started(&self) -> &'static str {
        self.started.recv_timeout(WAIT).expect("nothing started")
    }

    fn nothing_started(&self) {
        assert!(
            self.started
                .recv_timeout(Duration::from_millis(100))
                .is_err()
        );
    }

    fn pump_finished(&mut self) -> (JobId, TaskReport) {
        loop {
            let m = self.msgs.recv_timeout(WAIT).expect("no message");
            if let Some((id, Some(r))) = self.queue.on_msg(m) {
                return (id, r);
            }
        }
    }

    fn state(&self, id: JobId) -> JobState {
        self.queue
            .views()
            .iter()
            .find(|v| v.id == id)
            .unwrap()
            .state
    }
}

fn done() -> Cmd {
    Cmd::Finish(TaskReport::default())
}

fn protects(tx: &Sender<Cmd>, path: &str) -> bool {
    let (answer, got) = channel();
    tx.send(Cmd::Protects(path.into(), answer)).unwrap();
    got.recv_timeout(WAIT).unwrap()
}

#[test]
fn runs_one_at_a_time_in_order() {
    let mut r = Rig::new();
    assert!(!r.queue.busy());
    let (a, ta) = r.push("a");
    let (b, tb) = r.push("b");
    let (c, tc) = r.push("c");
    assert!(a != b && b != c && a != c);
    assert!(r.queue.busy());
    assert_eq!(r.next_started(), "a");
    r.nothing_started();
    assert_eq!(r.state(a), JobState::Running);
    assert_eq!(r.state(b), JobState::Queued);
    assert_eq!(r.state(c), JobState::Queued);
    ta.send(done()).unwrap();
    assert_eq!(r.pump_finished().0, a);
    assert_eq!(r.state(a), JobState::Done);
    assert_eq!(r.next_started(), "b");
    assert_eq!(r.state(c), JobState::Queued);
    tb.send(done()).unwrap();
    assert_eq!(r.pump_finished().0, b);
    assert_eq!(r.next_started(), "c");
    tc.send(done()).unwrap();
    assert_eq!(r.pump_finished().0, c);
    assert!(!r.queue.busy());
}

#[test]
fn progress_and_result_reach_the_view() {
    let mut r = Rig::new();
    let (a, ta) = r.push("a");
    ta.send(Cmd::Progress(0.5)).unwrap();
    let m = r.msgs.recv_timeout(WAIT).unwrap();
    let (id, report) = r.queue.on_msg(m).unwrap();
    assert!(id == a && report.is_none());
    assert_eq!(r.queue.views()[0].progress.as_ref().unwrap().fraction, 0.5);
    ta.send(Cmd::Finish(TaskReport {
        outputs: vec!["/o.mp4".into()],
        error: Some(MessageKey::ExportMuxFailed),
        warnings: vec![MessageKey::ToolHdrMix],
        ..TaskReport::default()
    }))
    .unwrap();
    r.pump_finished();
    let v = &r.queue.views()[0];
    assert_eq!(v.state, JobState::Failed);
    assert_eq!(v.outputs, [PathBuf::from("/o.mp4")]);
    assert_eq!(v.error, Some(MessageKey::ExportMuxFailed));
    assert_eq!(v.warnings, [MessageKey::ToolHdrMix]);
    assert_eq!(v.title, "a");
    assert!(!v.can_retry_software);
}

#[test]
fn cancel_queued_never_runs() {
    let mut r = Rig::new();
    let (_, ta) = r.push("a");
    let (b, _tb) = r.push("b");
    let (_, tc) = r.push("c");
    r.queue.cancel(b);
    assert_eq!(r.state(b), JobState::Cancelled);
    assert_eq!(r.next_started(), "a");
    ta.send(done()).unwrap();
    r.pump_finished();
    assert_eq!(r.next_started(), "c");
    tc.send(done()).unwrap();
    r.pump_finished();
    r.nothing_started();
}

#[test]
fn cancel_running_sets_token_and_starts_next() {
    let mut r = Rig::new();
    let (a, _ta) = r.push("a");
    let (b, _tb) = r.push("b");
    assert_eq!(r.next_started(), "a");
    r.queue.cancel(a);
    let (id, report) = r.pump_finished();
    assert!(id == a && report.cancelled);
    assert_eq!(r.state(a), JobState::Cancelled);
    assert_eq!(r.next_started(), "b");
    assert_eq!(r.state(b), JobState::Running);
    r.queue.shutdown();
}

#[test]
fn cancel_all_starts_nothing_more() {
    let mut r = Rig::new();
    let (a, _ta) = r.push("a");
    let (b, _tb) = r.push("b");
    assert_eq!(r.next_started(), "a");
    r.queue.cancel_all();
    r.pump_finished();
    assert_eq!(r.state(a), JobState::Cancelled);
    assert_eq!(r.state(b), JobState::Cancelled);
    assert!(!r.queue.busy());
    r.nothing_started();
}

#[test]
fn panic_fails_job_and_queue_continues() {
    let mut r = Rig::new();
    let (a, ta) = r.push("a");
    let (_, tb) = r.push("b");
    ta.send(Cmd::Panic).unwrap();
    let (id, report) = r.pump_finished();
    assert_eq!(id, a);
    assert_eq!(
        report.error,
        Some(MessageKey::JobFailed { name: "a".into() })
    );
    assert_eq!(r.state(a), JobState::Failed);
    assert_eq!(r.next_started(), "a");
    assert_eq!(r.next_started(), "b");
    tb.send(done()).unwrap();
    r.pump_finished();
}

#[test]
fn protected_includes_later_queued_inputs() {
    let mut r = Rig::new();
    let (work, ta) = r.fake("a");
    r.push_work("a", &["/in/a.mp4"], work);
    assert!(protects(&ta, "/in/a.mp4"));
    assert!(!protects(&ta, "/in/b.mp4"));
    let (work, _tb) = r.fake("b");
    let b = r.push_work("b", &["/in/b.mp4"], work);
    assert!(protects(&ta, "/in/b.mp4"));
    r.queue.cancel(b);
    assert!(!protects(&ta, "/in/b.mp4"));
    r.queue.set_open_sources(vec!["/clip.mov".into()]);
    assert!(protects(&ta, "/clip.mov"));
    assert!(protects(&ta, "/in/a.mp4"));
    r.queue.set_open_sources(Vec::new());
    assert!(!protects(&ta, "/clip.mov"));
    r.queue.shutdown();
}

#[test]
fn protected_matches_the_same_file_under_another_name() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("Movie.mp4");
    std::fs::write(&source, b"x").unwrap();
    let insensitive = system_probe()
        .probe(dir.path())
        .unwrap()
        .profile
        .case_insensitive;
    let p = Protected::default();
    p.set(vec![source.clone(), dir.path().join("Gone.mp4")]);
    assert!(p.contains(&source));
    assert!(p.contains(&dir.path().join(".").join("Movie.mp4")));
    assert_eq!(p.contains(&dir.path().join("movie.MP4")), insensitive);
    assert_eq!(p.contains(&dir.path().join("gone.mp4")), insensitive);
    assert!(!p.contains(&dir.path().join("Movie (1).mp4")));
    #[cfg(unix)]
    {
        let link = dir.path().join("link.mp4");
        std::os::unix::fs::symlink(&source, &link).unwrap();
        assert!(p.contains(&link));
    }
}

fn hardware_failure() -> Cmd {
    Cmd::Finish(TaskReport {
        error: Some(MessageKey::ExportMuxFailed),
        retry_software: true,
        ..TaskReport::default()
    })
}

#[test]
fn retry_software_requeues_clone() {
    let mut r = Rig::new();
    let (mut work, ta) = r.fake("hw");
    work.retry = Some(r.fake("sw").0);
    let a = r.push_work("t", &["/in/a.mp4"], work);
    assert_eq!(r.queue.retry_software(a), None);
    ta.send(hardware_failure()).unwrap();
    r.pump_finished();
    assert!(r.queue.views()[0].can_retry_software);
    let b = r.queue.retry_software(a).unwrap();
    assert_ne!(a, b);
    assert_eq!(r.queue.retry_software(a), None);
    assert!(!r.queue.views()[0].can_retry_software);
    assert_eq!(r.queue.views()[1].title, "t");
    assert_eq!(r.next_started(), "hw");
    assert_eq!(r.next_started(), "sw");
    assert_eq!(r.pump_finished().0, b);
    assert_eq!(r.state(b), JobState::Done);
}

#[test]
fn no_software_retry_gives_none() {
    let mut r = Rig::new();
    let (a, ta) = r.push("a");
    ta.send(hardware_failure()).unwrap();
    r.pump_finished();
    assert!(!r.queue.views()[0].can_retry_software);
    assert_eq!(r.queue.retry_software(a), None);
    assert_eq!(r.queue.views().len(), 1);
}

#[test]
fn shutdown_returns_within_1s_of_a_cooperative_job() {
    let mut r = Rig::new();
    let (a, _ta) = r.push("a");
    let (b, _tb) = r.push("b");
    assert_eq!(r.next_started(), "a");
    let t = Instant::now();
    r.queue.shutdown();
    assert!(t.elapsed() < Duration::from_secs(1));
    assert!(!r.queue.busy());
    assert_eq!(r.state(a), JobState::Cancelled);
    assert_eq!(r.state(b), JobState::Cancelled);
    r.nothing_started();
}

#[test]
fn clear_finished_keeps_queued_and_running() {
    let mut r = Rig::new();
    let (_, ta) = r.push("a");
    let (b, _tb) = r.push("b");
    let (c, _tc) = r.push("c");
    let (d, _td) = r.push("d");
    ta.send(done()).unwrap();
    r.pump_finished();
    r.queue.cancel(d);
    r.queue.clear_finished();
    let left: Vec<JobId> = r.queue.views().iter().map(|v| v.id).collect();
    assert_eq!(left, [b, c]);
    r.queue.shutdown();
}

struct Overwriter(PathBuf, &'static str);

impl Work for Overwriter {
    fn run(self: Box<Self>, _: &JobCtx<TaskProgress>, protected: &Protected) -> TaskReport {
        let mut w = Writer::default();
        std::fs::write(w.part(&self.0).unwrap(), self.1).unwrap();
        let path = w.commit(&self.0, OnExists::Overwrite, protected).unwrap();
        TaskReport {
            outputs: vec![path],
            ..TaskReport::default()
        }
    }
}

#[test]
fn overwrite_never_replaces_what_an_earlier_queued_job_wrote() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("a.mp4");
    std::fs::write(&out, "old").unwrap();
    let mut r = Rig::new();
    let (gate, open) = r.fake("gate");
    r.push_work("gate", &[], gate);
    for text in ["one", "two", "three"] {
        r.push_work(text, &[], Box::new(Overwriter(out.clone(), text)));
    }
    open.send(done()).unwrap();
    for _ in 0..4 {
        r.pump_finished();
    }
    let read = |name: &str| std::fs::read_to_string(dir.path().join(name)).unwrap();
    assert_eq!(read("a.mp4"), "one");
    assert_eq!(read("a (1).mp4"), "two");
    assert_eq!(read("a (2).mp4"), "three");

    // Queued after they finished: the user saw the file.
    r.push_work("four", &[], Box::new(Overwriter(out.clone(), "four")));
    r.pump_finished();
    assert_eq!(read("a.mp4"), "four");
}

#[test]
fn a_paused_job_stands_still_until_resumed() {
    let mut r = Rig::new();
    let (a, ta) = r.push("a");
    let (b, _tb) = r.push("b");
    assert_eq!(r.next_started(), "a");
    r.queue.pause(a);
    assert_eq!(r.state(a), JobState::Paused);
    // The job may already be waiting for a command: it takes this one, then stands still.
    let (answer, _answers) = channel();
    ta.send(Cmd::Protects(PathBuf::new(), answer)).unwrap();
    ta.send(done()).unwrap();
    assert!(r.msgs.recv_timeout(Duration::from_millis(200)).is_err());
    assert_eq!(r.state(b), JobState::Queued);
    r.nothing_started();
    assert!(r.queue.busy());
    r.queue.resume(a);
    assert_eq!(r.state(a), JobState::Running);
    assert_eq!(r.pump_finished().0, a);
    assert_eq!(r.next_started(), "b");
    r.queue.shutdown();
}

#[test]
fn a_paused_queued_job_is_passed_over() {
    let mut r = Rig::new();
    let (_, ta) = r.push("a");
    let (b, tb) = r.push("b");
    let (_, tc) = r.push("c");
    r.queue.pause(b);
    assert_eq!(r.next_started(), "a");
    ta.send(done()).unwrap();
    r.pump_finished();
    assert_eq!(r.next_started(), "c");
    tc.send(done()).unwrap();
    r.pump_finished();
    r.nothing_started();
    assert_eq!(r.state(b), JobState::Paused);
    r.queue.resume(b);
    assert_eq!(r.next_started(), "b");
    tb.send(done()).unwrap();
    r.pump_finished();
}

#[test]
fn a_paused_queue_holds_old_and_new_jobs() {
    let mut r = Rig::new();
    let (a, ta) = r.push("a");
    let (b, _tb) = r.push("b");
    assert_eq!(r.next_started(), "a");
    r.queue.pause_all();
    let (c, _tc) = r.push("c");
    for id in [a, b, c] {
        assert_eq!(r.state(id), JobState::Paused);
    }
    // Aborting the running one must not start a held one.
    r.queue.cancel(a);
    r.pump_finished();
    r.nothing_started();
    drop(ta);
    r.queue.resume_all();
    assert_eq!(r.next_started(), "b");
    assert_eq!(r.state(c), JobState::Queued);
    r.queue.shutdown();
}

#[test]
fn abort_works_while_paused() {
    let mut r = Rig::new();
    let (a, _ta) = r.push("a");
    let (b, _tb) = r.push("b");
    assert_eq!(r.next_started(), "a");
    r.queue.pause(b);
    r.queue.cancel(b);
    assert_eq!(r.state(b), JobState::Cancelled);
    r.queue.pause(a);
    r.queue.cancel(a);
    let (id, report) = r.pump_finished();
    assert!(id == a && report.cancelled);
    assert_eq!(r.state(a), JobState::Cancelled);
    assert!(!r.queue.busy());
}

#[test]
fn abort_all_releases_the_held_queue() {
    let mut r = Rig::new();
    let (_, _ta) = r.push("a");
    assert_eq!(r.next_started(), "a");
    r.queue.pause_all();
    r.queue.cancel_all();
    r.pump_finished();
    let (b, _tb) = r.push("b");
    assert_eq!(r.next_started(), "b");
    assert_eq!(r.state(b), JobState::Running);
    r.queue.shutdown();
}

#[test]
fn shutdown_ends_a_paused_job() {
    let mut r = Rig::new();
    let (a, _ta) = r.push("a");
    assert_eq!(r.next_started(), "a");
    r.queue.pause_all();
    let t = Instant::now();
    r.queue.shutdown();
    assert!(t.elapsed() < Duration::from_secs(1));
    assert_eq!(r.state(a), JobState::Cancelled);
}

#[test]
fn an_overtaken_job_does_not_overwrite_the_one_that_passed_it() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out.txt");
    let mut r = Rig::new();
    let (_, ta) = r.push("a");
    let first = r.push_work("first", &[], Box::new(Overwriter(out.clone(), "first")));
    r.queue.pause(first);
    r.push_work("second", &[], Box::new(Overwriter(out.clone(), "second")));
    ta.send(done()).unwrap();
    r.pump_finished();
    r.pump_finished();
    r.queue.resume(first);
    r.pump_finished();
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "second");
}

#[test]
fn a_queue_with_nothing_left_paused_takes_new_jobs_again() {
    let mut r = Rig::new();
    let (a, ta) = r.push("a");
    assert_eq!(r.next_started(), "a");
    r.queue.pause_all();
    r.queue.resume(a);
    let (b, tb) = r.push("b");
    assert_eq!(r.state(b), JobState::Queued);
    ta.send(done()).unwrap();
    r.pump_finished();
    r.queue.pause_all();
    r.queue.cancel(b);
    r.pump_finished();
    let (c, _tc) = r.push("c");
    assert_eq!(r.state(c), JobState::Running);
    drop(tb);
    r.queue.shutdown();
}

impl Rig {
    fn spec(&self, name: &'static str, sources: &[&str]) -> (JobSpec, Sender<Cmd>) {
        let (work, tx) = self.fake(name);
        let sources: Vec<PathBuf> = sources.iter().map(PathBuf::from).collect();
        let spec = JobSpec {
            kind: JobKind::Remux,
            title: name.to_string(),
            inputs: sources.clone(),
            work,
            after: After::new(AfterMode::Delete, sources),
        };
        (spec, tx)
    }
}

fn wrote(path: &str) -> TaskReport {
    TaskReport {
        outputs: vec![PathBuf::from(path)],
        ..TaskReport::default()
    }
}

#[test]
fn a_run_ends_when_its_last_job_ended() {
    let mut rig = Rig::new();
    let (a, ta) = rig.spec("a", &["/in/a.mp4"]);
    let (b, tb) = rig.spec("b", &["/in/b.mp4"]);
    rig.queue.push_run(vec![a, b]);
    rig.next_started();
    ta.send(Cmd::Finish(wrote("/out/a.mp4"))).unwrap();
    rig.pump_finished();
    assert!(rig.queue.take_ended_runs().is_empty());
    rig.next_started();
    tb.send(Cmd::Finish(wrote("/out/b.mp4"))).unwrap();
    rig.pump_finished();
    let ended = rig.queue.take_ended_runs();
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].outcomes.len(), 2);
    assert!(ended[0].outcomes.iter().all(|o| o.ok));
    assert_eq!(ended[0].outputs().len(), 2);
    assert!(rig.queue.take_ended_runs().is_empty());
}

#[test]
fn a_failed_job_is_not_ok_and_its_neighbour_is() {
    let mut rig = Rig::new();
    let (a, ta) = rig.spec("a", &["/in/a.mp4"]);
    let (b, tb) = rig.spec("b", &["/in/b.mp4"]);
    rig.queue.push_run(vec![a, b]);
    rig.next_started();
    ta.send(Cmd::Finish(TaskReport {
        error: Some(MessageKey::JobFailed { name: "a".into() }),
        ..wrote("/out/a.mp4")
    }))
    .unwrap();
    rig.pump_finished();
    rig.next_started();
    tb.send(Cmd::Finish(wrote("/out/b.mp4"))).unwrap();
    rig.pump_finished();
    let ended = rig.queue.take_ended_runs().remove(0);
    assert!(!ended.outcomes[0].ok);
    assert!(ended.outcomes[1].ok);
}

#[test]
fn a_cancelled_queued_job_ends_the_run_unclean() {
    let mut rig = Rig::new();
    let (a, ta) = rig.spec("a", &["/in/a.mp4"]);
    let (b, _tb) = rig.spec("b", &["/in/b.mp4"]);
    let ids = rig.queue.push_run(vec![a, b]);
    rig.next_started();
    rig.queue.cancel(ids[1]);
    ta.send(Cmd::Finish(wrote("/out/a.mp4"))).unwrap();
    rig.pump_finished();
    let ended = rig.queue.take_ended_runs().remove(0);
    assert!(ended.outcomes[0].ok);
    assert!(!ended.outcomes[1].ok);
}

#[test]
fn a_run_survives_clearing_the_finished_jobs() {
    let mut rig = Rig::new();
    let (a, ta) = rig.spec("a", &["/in/a.mp4"]);
    rig.queue.push_run(vec![a]);
    rig.next_started();
    ta.send(Cmd::Finish(wrote("/out/a.mp4"))).unwrap();
    rig.pump_finished();
    rig.queue.clear_finished();
    let ended = rig.queue.take_ended_runs();
    assert_eq!(ended.len(), 1);
    assert!(ended[0].outcomes[0].ok);
}

#[test]
fn keep_mode_makes_no_run() {
    let mut rig = Rig::new();
    let (work, tx) = rig.fake("a");
    rig.push_work("a", &["/in/a.mp4"], work);
    rig.next_started();
    tx.send(Cmd::Finish(wrote("/out/a.mp4"))).unwrap();
    rig.pump_finished();
    assert!(rig.queue.take_ended_runs().is_empty());
}

#[test]
fn the_world_lists_open_files_pending_inputs_and_outputs() {
    let mut rig = Rig::new();
    rig.queue.set_open_sources(vec![PathBuf::from("/open.mp4")]);
    let (a, ta) = rig.spec("a", &["/in/a.mp4"]);
    let (b, _tb) = rig.spec("b", &["/in/b.mp4"]);
    rig.queue.push_run(vec![a]);
    rig.queue.push_run(vec![b]);
    rig.next_started();
    ta.send(Cmd::Finish(wrote("/out/a.mp4"))).unwrap();
    rig.pump_finished();
    let world = rig.queue.world();
    assert_eq!(world.open, vec![PathBuf::from("/open.mp4")]);
    assert_eq!(world.busy, vec![PathBuf::from("/in/b.mp4")]);
    assert_eq!(world.written, vec![PathBuf::from("/out/a.mp4")]);
}
