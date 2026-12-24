//! One setup at a time per environment folder, across processes.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use sharpcut_train::setup::{Env, SetupError, Step};

const ROOT: &str = "SHARPCUT_LOCK_ROOT";

/// Plays the other app: holds the lock and starts a child that outlives it.
/// Does nothing when run by hand.
#[test]
#[ignore = "started by another test"]
fn app() {
    let Some(root) = std::env::var_os(ROOT) else {
        return;
    };
    let _lock = Env::new(root.into()).lock().unwrap();
    let mut tool = helper("tool", Path::new(&std::env::var_os(ROOT).unwrap()));
    let _ = tool.wait();
}

#[test]
#[ignore = "started by another test"]
fn tool() {
    let Some(root) = std::env::var_os(ROOT) else {
        return;
    };
    let root = PathBuf::from(root);
    let dir = root.parent().unwrap();
    // Ends on its own if the test dies.
    let end = Instant::now() + Duration::from_secs(60);
    while !dir.join("stop").exists() && Instant::now() < end {
        fs::write(dir.join("tool-runs"), "").unwrap();
        sleep(Duration::from_millis(20));
    }
    fs::write(dir.join("tool-ended"), "").unwrap();
}

fn helper(test: &str, root: &Path) -> std::process::Child {
    Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", test])
        .env(ROOT, root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

fn wait_for(what: &Path) {
    let end = Instant::now() + Duration::from_secs(20);
    while !what.exists() {
        assert!(Instant::now() < end, "no {}", what.display());
        sleep(Duration::from_millis(20));
    }
}

fn busy(env: &Env) -> bool {
    matches!(env.lock(), Err(SetupError::Busy))
}

fn trains(env: &Env) -> bool {
    matches!(env.lock(), Err(SetupError::Training))
}

#[test]
fn training_runs_share_the_lock_and_keep_setup_out() {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::new(dir.path().join("env"));
    let first = env.lock_shared().unwrap();
    let second = env.lock_shared().unwrap();
    assert!(trains(&env));
    drop(first);
    assert!(trains(&env));
    drop(second);
    env.lock().unwrap();
}

#[test]
fn training_is_refused_while_another_sets_up() {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::new(dir.path().join("env"));
    let setup = env.lock().unwrap();
    assert!(matches!(env.lock_shared(), Err(SetupError::Busy)));
    assert!(busy(&env));
    drop(setup);
    env.lock_shared().unwrap();
}

#[test]
fn the_second_holder_is_refused_until_the_first_ends() {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::new(dir.path().join("training/env"));
    let first = env.lock().unwrap();
    assert!(busy(&env));
    assert!(!env.root().exists(), "locking installs nothing");
    drop(first);
    env.lock().unwrap();
}

#[test]
fn uninstalling_keeps_the_lock_held() {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::new(dir.path().join("env"));
    env.mark(Step::Uv).unwrap();
    let held = env.lock().unwrap();
    env.remove().unwrap();
    assert!(!env.root().exists());
    assert!(busy(&env));
    drop(held);
    env.lock().unwrap();
}

/// A folder where the file belongs stands for a full disk or a share without
/// locks.
#[test]
fn where_no_lock_can_be_had_setup_goes_on_without_one() {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::new(dir.path().join("env"));
    fs::create_dir(dir.path().join("env.lock")).unwrap();
    env.mark(Step::Uv).unwrap();
    let _lock = env.lock().unwrap();
    let _shared = env.lock_shared().unwrap();
    env.remove().unwrap();
    assert!(!env.root().exists());
}

#[test]
fn a_killed_holder_frees_the_lock_while_its_tools_still_run() {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::new(dir.path().join("env"));
    let mut app = helper("app", env.root());
    wait_for(&dir.path().join("tool-runs"));
    let held = busy(&env);
    app.kill().unwrap();
    app.wait().unwrap();
    let free = env.lock().map(drop);
    let tool_ended = dir.path().join("tool-ended").exists();
    fs::write(dir.path().join("stop"), "").unwrap();
    wait_for(&dir.path().join("tool-ended"));
    assert!(held, "the other process did not hold the lock");
    assert!(!tool_ended);
    free.unwrap();
}
