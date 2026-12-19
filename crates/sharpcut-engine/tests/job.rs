use std::fs;
use std::path::Path;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sharpcut_engine::export::outputs::OutputSet;
use sharpcut_engine::job::{Job, JobCtx, JobEvent, JobRunner};

#[derive(Debug, PartialEq)]
enum Out {
    Ok(u32),
    Failed,
}

type Events = Arc<Mutex<Vec<JobEvent<u32, Out>>>>;

type Sink = Arc<dyn Fn(JobEvent<u32, Out>) + Send + Sync>;

fn collecting_sink() -> (Events, Sink, Receiver<()>) {
    let events: Events = Arc::default();
    let (tx, rx) = channel();
    let e = events.clone();
    let tx = Mutex::new(tx);
    let sink = Arc::new(move |ev: JobEvent<u32, Out>| {
        let fin = matches!(ev, JobEvent::Finished(..));
        e.lock().unwrap().push(ev);
        if fin {
            let _ = tx.lock().unwrap().send(());
        }
    });
    (events, sink, rx)
}

struct Flood(u32);
impl Job for Flood {
    type Progress = u32;
    type Output = Out;
    fn run(self, ctx: &JobCtx<u32>) -> Out {
        for i in 1..=self.0 {
            ctx.progress(i);
        }
        Out::Ok(self.0)
    }
    fn failed() -> Out {
        Out::Failed
    }
}

struct SpinUntilCancel(std::sync::mpsc::Sender<()>);
impl Job for SpinUntilCancel {
    type Progress = u32;
    type Output = Out;
    fn run(self, ctx: &JobCtx<u32>) -> Out {
        self.0.send(()).unwrap();
        while !ctx.cancel_check() {
            std::hint::spin_loop();
        }
        Out::Ok(0)
    }
    fn failed() -> Out {
        Out::Failed
    }
}

struct Gate(Receiver<()>);
impl Job for Gate {
    type Progress = u32;
    type Output = Out;
    fn run(self, _: &JobCtx<u32>) -> Out {
        self.0.recv().unwrap();
        Out::Ok(1)
    }
    fn failed() -> Out {
        Out::Failed
    }
}

struct Boom;
impl Job for Boom {
    type Progress = u32;
    type Output = Out;
    fn run(self, ctx: &JobCtx<u32>) -> Out {
        ctx.progress(1);
        panic!("boom");
    }
    fn failed() -> Out {
        Out::Failed
    }
}

#[test]
fn progress_is_coalesced_but_last_is_delivered() {
    let (events, sink, _rx) = collecting_sink();
    let runner = JobRunner::new();
    runner.spawn(Flood(100_000), sink).unwrap().join();
    let ev = events.lock().unwrap();
    let progress: Vec<u32> = ev
        .iter()
        .filter_map(|e| match e {
            JobEvent::Progress(_, p) => Some(*p),
            _ => None,
        })
        .collect();
    assert!(progress.len() < 1000, "got {}", progress.len());
    assert_eq!(progress.last(), Some(&100_000));
    assert!(matches!(
        ev.last(),
        Some(JobEvent::Finished(_, Out::Ok(100_000)))
    ));
}

#[test]
fn cancel_is_seen_by_job_within_100ms() {
    let (_events, sink, rx) = collecting_sink();
    let (started_tx, started_rx) = channel();
    let runner = JobRunner::new();
    let h = runner.spawn(SpinUntilCancel(started_tx), sink).unwrap();
    started_rx.recv().unwrap();
    let t = Instant::now();
    h.cancel();
    rx.recv().unwrap();
    assert!(t.elapsed() < Duration::from_millis(100));
    h.join();
}

#[test]
fn second_spawn_while_running_is_busy() {
    let (_events, sink, rx) = collecting_sink();
    let (go, gate) = channel();
    let runner = JobRunner::new();
    let h = runner.spawn(Gate(gate), sink.clone()).unwrap();
    assert!(runner.spawn(Flood(1), sink.clone()).is_err());
    go.send(()).unwrap();
    rx.recv().unwrap();
    h.join();
    assert!(runner.spawn(Flood(1), sink).is_ok());
}

#[test]
fn panic_in_job_still_finishes_with_failed_output() {
    let (events, sink, _rx) = collecting_sink();
    let runner = JobRunner::new();
    runner.spawn(Boom, sink).unwrap().join();
    let ev = events.lock().unwrap();
    assert!(matches!(
        ev.last(),
        Some(JobEvent::Finished(_, Out::Failed))
    ));
}

#[test]
fn finished_event_arrives_exactly_once() {
    let (events, sink, _rx) = collecting_sink();
    let runner = JobRunner::new();
    runner.spawn(Flood(50), sink).unwrap().join();
    let n = events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| matches!(e, JobEvent::Finished(..)))
        .count();
    assert_eq!(n, 1);
}

fn touch(p: &Path) {
    fs::write(p, b"x").unwrap();
}

#[test]
fn uncommitted_parts_are_deleted_on_drop() {
    let dir = tempfile::tempdir().unwrap();
    let fin = dir.path().join("a.mp4");
    let part;
    {
        let mut set = OutputSet::new();
        part = set.part_path(&fin).unwrap();
        touch(&part);
        assert!(part.exists());
    }
    assert!(!part.exists());
}

#[test]
fn commit_replaces_only_when_asked() {
    let dir = tempfile::tempdir().unwrap();
    let fin = dir.path().join("a.mp4");
    fs::write(&fin, b"old").unwrap();
    let mut set = OutputSet::new();
    let part = set.part_path(&fin).unwrap();
    fs::write(&part, b"new").unwrap();
    assert!(set.commit(&fin, false).is_err());
    assert_eq!(fs::read(&fin).unwrap(), b"old");
    assert!(part.exists());
    set.commit(&fin, true).unwrap();
    assert_eq!(fs::read(&fin).unwrap(), b"new");
    assert!(!part.exists());
    assert_eq!(set.committed(), &[fin]);
}

#[test]
fn discard_all_removes_parts_but_keeps_committed() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("a.mp4"), dir.path().join("b.mp4"));
    let mut set = OutputSet::new();
    let (pa, pb) = (set.part_path(&a).unwrap(), set.part_path(&b).unwrap());
    touch(&pa);
    touch(&pb);
    set.commit(&a, false).unwrap();
    set.discard_all();
    assert!(a.exists());
    assert!(!pb.exists());
    drop(set);
    assert!(a.exists());
}

#[test]
fn part_names_are_unique_per_final_path_and_job() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("a.mp4"), dir.path().join("a.mkv"));
    let (mut one, mut two) = (OutputSet::new(), OutputSet::new());
    let pa = one.part_path(&a).unwrap();
    assert!(pa.exists());
    assert_eq!(one.part_path(&a).unwrap(), pa);
    assert_ne!(one.part_path(&b).unwrap(), pa);
    assert_ne!(two.part_path(&a).unwrap(), pa);
}

#[test]
fn existing_part_file_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let theirs = dir.path().join("a.mp4.part");
    fs::write(&theirs, b"theirs").unwrap();
    let mut set = OutputSet::new();
    let ours = set.part_path(&dir.path().join("a.mp4")).unwrap();
    assert_ne!(ours, theirs);
    set.discard_all();
    assert_eq!(fs::read(&theirs).unwrap(), b"theirs");
}

#[test]
fn longest_name_still_gets_a_part_file() {
    let dir = tempfile::tempdir().unwrap();
    let fin = dir.path().join(format!("{}.mp4", "a".repeat(251)));
    let mut set = OutputSet::new();
    let part = set.part_path(&fin).unwrap();
    fs::write(&part, b"v").unwrap();
    set.commit(&fin, false).unwrap();
    assert_eq!(fs::read(&fin).unwrap(), b"v");
}

#[cfg(unix)]
#[test]
fn commit_does_not_replace_a_dangling_link() {
    let dir = tempfile::tempdir().unwrap();
    let fin = dir.path().join("a.mp4");
    std::os::unix::fs::symlink(dir.path().join("gone"), &fin).unwrap();
    let mut set = OutputSet::new();
    set.part_path(&fin).unwrap();
    assert!(set.commit(&fin, false).is_err());
    assert!(fs::symlink_metadata(&fin).unwrap().is_symlink());
}

#[test]
fn panicking_sink_does_not_wedge_the_runner() {
    let runner = JobRunner::new();
    let seen = Mutex::new(0);
    let (tx, rx) = channel();
    let tx = Mutex::new(tx);
    let sink: Sink = Arc::new(move |ev| match ev {
        JobEvent::Progress(..) => {
            let mut n = seen.lock().unwrap();
            *n += 1;
            let second = *n == 2;
            drop(n);
            assert!(!second, "boom");
        }
        JobEvent::Finished(..) => tx.lock().unwrap().send(()).unwrap(),
    });
    runner.spawn(Flood(2), sink.clone()).unwrap().join();
    assert!(rx.try_recv().is_ok());
    assert!(runner.spawn(Flood(0), sink).is_ok());
}

struct PhaseThenWait(Receiver<()>);
impl Job for PhaseThenWait {
    type Progress = u32;
    type Output = Out;
    fn run(self, ctx: &JobCtx<u32>) -> Out {
        ctx.progress(1);
        ctx.progress_now(2);
        let _ = self.0.recv_timeout(Duration::from_secs(5));
        Out::Ok(0)
    }
    fn failed() -> Out {
        Out::Failed
    }
}

#[test]
fn forced_progress_is_not_held_back() {
    let (tx, rx) = channel();
    let tx = Mutex::new(tx);
    let sink: Sink = Arc::new(move |ev| {
        if let JobEvent::Progress(_, 2) = ev {
            let _ = tx.lock().unwrap().send(());
        }
    });
    let (go, gate) = channel();
    let h = JobRunner::new().spawn(PhaseThenWait(gate), sink).unwrap();
    let got = rx.recv_timeout(Duration::from_secs(1));
    go.send(()).unwrap();
    h.join();
    assert!(got.is_ok());
}
