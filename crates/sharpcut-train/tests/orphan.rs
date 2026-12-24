//! Setup tools end with the app and with a cancel, children included.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant};

use sharpcut_train::setup::{Env, Platform, SetupError, Step, Torch};

const ROOT: &str = "SHARPCUT_ORPHAN_ROOT";

fn install(root: &Path, cancel: &AtomicBool) -> Result<(), SetupError> {
    Env::new(root.into()).install(
        Platform::LinuxX64,
        Torch::Cpu,
        false,
        cancel,
        &mut |_, _| {},
        &mut |_| {},
    )
}

fn fake_uv(root: &Path, script: &str) {
    Env::new(root.into()).mark(Step::Uv).unwrap();
    let uv = root.join("uv/uv");
    std::fs::create_dir_all(uv.parent().unwrap()).unwrap();
    std::fs::write(&uv, format!("#!/bin/sh\n{script}\n")).unwrap();
    std::fs::set_permissions(&uv, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Plays the app; does nothing when run by hand.
#[test]
#[ignore = "started by another test"]
fn app() {
    if let Some(root) = std::env::var_os(ROOT) {
        let _ = install(Path::new(&root), &AtomicBool::new(false));
    }
}

struct Ticking {
    dir: tempfile::TempDir,
    ticks: PathBuf,
}

/// A tool whose child writes for ten seconds.
fn ticking() -> Ticking {
    let dir = tempfile::tempdir().unwrap();
    let ticks = dir.path().join("ticks");
    let script = format!(
        "(for i in $(seq 200); do echo x >> '{}'; sleep 0.05; done) & wait",
        ticks.display()
    );
    fake_uv(dir.path(), &script);
    Ticking { dir, ticks }
}

impl Ticking {
    fn count(&self) -> usize {
        std::fs::read_to_string(&self.ticks).map_or(0, |t| t.lines().count())
    }

    fn wait_for_start(&self) {
        let end = Instant::now() + Duration::from_secs(20);
        while self.count() < 3 {
            assert!(Instant::now() < end, "the tool never started");
            sleep(Duration::from_millis(20));
        }
    }

    fn assert_ended(&self) {
        sleep(Duration::from_millis(500));
        let held = self.count();
        sleep(Duration::from_millis(1000));
        assert_eq!(self.count(), held, "the tool still runs");
    }
}

#[test]
fn a_setup_tool_and_its_children_end_with_the_app() {
    let tool = ticking();
    let mut app = Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "app"])
        .env(ROOT, tool.dir.path())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    tool.wait_for_start();
    app.kill().unwrap();
    app.wait().unwrap();
    tool.assert_ended();
}

#[test]
fn a_setup_tool_and_its_children_end_with_a_cancel() {
    let tool = ticking();
    let cancel = AtomicBool::new(false);
    std::thread::scope(|s| {
        let install = s.spawn(|| install(tool.dir.path(), &cancel));
        tool.wait_for_start();
        cancel.store(true, Ordering::SeqCst);
        assert!(matches!(
            install.join().unwrap(),
            Err(SetupError::Cancelled)
        ));
    });
    tool.assert_ended();
}

#[test]
fn a_failing_tool_still_gives_its_last_line() {
    let dir = tempfile::tempdir().unwrap();
    fake_uv(
        dir.path(),
        "echo first; sleep 0.2; echo 'no space' >&2; exit 2",
    );
    let start = Instant::now();
    match install(dir.path(), &AtomicBool::new(false)) {
        Err(SetupError::Tool(line)) => assert_eq!(line, "no space"),
        other => panic!("{other:?}"),
    }
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[test]
fn paths_with_spaces_and_quotes_reach_the_tool_whole() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir
        .path()
        .join(r#"Application Support/it's "$HOME" `x` \ *"#);
    fake_uv(&root, r#"printf '%s\n' "$@" > "$0.args"; exit 1"#);
    let result = install(&root, &AtomicBool::new(false));
    assert!(matches!(result, Err(SetupError::Tool(_))), "{result:?}");
    let args = std::fs::read_to_string(root.join("uv/uv.args")).unwrap();
    let venv = root.join("venv");
    let expected = [
        "venv",
        "--clear",
        "--managed-python",
        "--python",
        "3.12",
        venv.to_str().unwrap(),
    ];
    assert_eq!(args.lines().collect::<Vec<_>>(), expected);
}
