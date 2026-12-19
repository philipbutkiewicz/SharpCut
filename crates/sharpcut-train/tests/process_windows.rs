#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant};

use sharpcut_train::process::{ProcessError, run_pausable};

/// `cmd` starts PowerShell, so the worker is a grandchild of the test.
fn ticking(ticks: &Path) -> Command {
    let mut c = Command::new("cmd");
    c.args(["/c", "powershell", "-NoProfile", "-Command"])
        .arg(
            "foreach ($i in 1..40) { Add-Content -LiteralPath $env:TICKS x; \
             Start-Sleep -Milliseconds 100 }",
        )
        .env("TICKS", ticks);
    c
}

fn count(ticks: &PathBuf) -> usize {
    std::fs::read_to_string(ticks).map_or(0, |t| t.lines().count())
}

fn wait_for_ticks(ticks: &PathBuf, n: usize) {
    let end = Instant::now() + Duration::from_secs(60);
    while count(ticks) < n {
        assert!(Instant::now() < end, "the child never ticked");
        sleep(Duration::from_millis(20));
    }
}

fn assert_still(ticks: &PathBuf) {
    sleep(Duration::from_millis(500));
    let held = count(ticks);
    sleep(Duration::from_millis(1500));
    assert_eq!(count(ticks), held, "still ticking while paused");
}

#[test]
fn a_paused_tree_stands_still_and_goes_on() {
    let dir = tempfile::tempdir().unwrap();
    let ticks = dir.path().join("ticks");
    let (cancel, pause) = (AtomicBool::new(false), AtomicBool::new(false));
    std::thread::scope(|s| {
        let run = s.spawn(|| run_pausable(ticking(&ticks), &cancel, &pause, &mut |_| {}));
        wait_for_ticks(&ticks, 3);
        pause.store(true, Ordering::SeqCst);
        assert_still(&ticks);
        assert!(count(&ticks) < 40);
        pause.store(false, Ordering::SeqCst);
        assert!(run.join().unwrap().unwrap());
    });
    assert_eq!(count(&ticks), 40);
}

#[test]
fn cancel_works_while_paused() {
    let dir = tempfile::tempdir().unwrap();
    let ticks = dir.path().join("ticks");
    let (cancel, pause) = (AtomicBool::new(false), AtomicBool::new(false));
    std::thread::scope(|s| {
        let run = s.spawn(|| run_pausable(ticking(&ticks), &cancel, &pause, &mut |_| {}));
        wait_for_ticks(&ticks, 3);
        pause.store(true, Ordering::SeqCst);
        sleep(Duration::from_millis(300));
        cancel.store(true, Ordering::SeqCst);
        assert!(matches!(run.join().unwrap(), Err(ProcessError::Cancelled)));
    });
    assert_still(&ticks);
}
