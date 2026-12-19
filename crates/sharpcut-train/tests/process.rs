#![cfg(unix)]

use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use sharpcut_train::process::{ProcessError, run, run_pausable};

fn sh(script: &str) -> Command {
    let mut c = Command::new("/bin/sh");
    c.args(["-c", script]);
    c
}

#[test]
fn lines_of_both_streams_arrive() {
    let mut lines = Vec::new();
    let ok = run(
        sh("echo one; echo two >&2"),
        &AtomicBool::new(false),
        &mut |l| lines.push(l.to_owned()),
    )
    .unwrap();
    lines.sort();
    assert!(ok);
    assert_eq!(lines, ["one", "two"]);
}

#[test]
fn failure_is_reported() {
    assert!(!run(sh("exit 3"), &AtomicBool::new(false), &mut |_| {}).unwrap());
}

#[test]
fn cancel_kills_grandchildren_too() {
    let dir = tempfile::tempdir().unwrap();
    let mark = dir.path().join("late");
    let script = format!("(sleep 1; touch '{}') & echo up; wait", mark.display());
    let cancel = AtomicBool::new(false);
    let start = Instant::now();
    let r = run(sh(&script), &cancel, &mut |_| {
        cancel.store(true, Ordering::SeqCst)
    });
    assert!(matches!(r, Err(ProcessError::Cancelled)));
    assert!(start.elapsed() < Duration::from_secs(5));
    std::thread::sleep(Duration::from_millis(1500));
    assert!(!mark.exists());
}

#[test]
fn a_paused_tree_stands_still_and_goes_on() {
    let dir = tempfile::tempdir().unwrap();
    let mark = dir.path().join("ticks");
    // The writer is a grandchild.
    let script = format!(
        "(for i in $(seq 40); do echo . >> '{}'; sleep 0.05; done) & echo up; wait",
        mark.display()
    );
    let pause = std::sync::Arc::new(AtomicBool::new(false));
    let theirs = pause.clone();
    let child = std::thread::spawn(move || {
        run_pausable(sh(&script), &AtomicBool::new(false), &theirs, &mut |_| {})
    });
    let ticks = || std::fs::read_to_string(&mark).map_or(0, |s| s.lines().count());
    std::thread::sleep(Duration::from_millis(400));
    pause.store(true, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(500));
    let held = ticks();
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(ticks(), held);
    assert!((1..40).contains(&held), "{held}");
    pause.store(false, Ordering::SeqCst);
    assert!(child.join().unwrap().unwrap());
    assert_eq!(ticks(), 40);
}

#[test]
fn cancel_works_while_paused() {
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let theirs = cancel.clone();
    let start = Instant::now();
    let child = std::thread::spawn(move || {
        run_pausable(sh("sleep 30"), &theirs, &AtomicBool::new(true), &mut |_| {})
    });
    std::thread::sleep(Duration::from_millis(400));
    cancel.store(true, Ordering::SeqCst);
    assert!(matches!(
        child.join().unwrap(),
        Err(ProcessError::Cancelled)
    ));
    assert!(start.elapsed() < Duration::from_secs(5));
}
