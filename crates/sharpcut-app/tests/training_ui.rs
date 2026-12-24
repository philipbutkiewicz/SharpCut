use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use i_slint_backend_testing::{ElementHandle, mock_elapsed_time};
#[cfg(unix)]
use sharpcut_app::bind::tools;
use sharpcut_app::bind::training;
use sharpcut_app::{AppState, MainWindow, TrainingState};
use sharpcut_testmedia::{Cont, Kind, generate};
use sharpcut_train::dataset::Dataset;
use sharpcut_train::setup::{Env, Platform, SetupError, Step, steps};
use slint::{ComponentHandle, Model, PhysicalSize};

struct Bound {
    win: MainWindow,
    dir: tempfile::TempDir,
}

impl Drop for Bound {
    fn drop(&mut self) {
        training::shutdown();
    }
}

impl Bound {
    fn state(&self) -> TrainingState<'_> {
        self.win.global::<TrainingState>()
    }

    fn data(&self) -> PathBuf {
        self.dir.path().join("data")
    }

    fn dataset(&self) -> Dataset {
        Dataset::open(&self.data().join("training/datasets/default")).unwrap()
    }

    /// Runs the window's timers until `done`.
    fn until(&self, what: &str, done: impl Fn(&TrainingState) -> bool) {
        let start = Instant::now();
        while !done(&self.state()) {
            assert!(start.elapsed() < Duration::from_secs(30), "{what}");
            std::thread::sleep(Duration::from_millis(10));
            mock_elapsed_time(Duration::from_millis(60));
        }
    }

    fn label(&self, label: &str) -> usize {
        ElementHandle::find_by_accessible_label(&self.win, label).count()
    }
}

fn bound() -> Bound {
    thread_local!(static INIT: std::sync::Once = const { std::sync::Once::new() });
    INIT.with(|o| o.call_once(i_slint_backend_testing::init_no_event_loop));
    let win = MainWindow::new().unwrap();
    win.window().set_size(PhysicalSize::new(1180, 760));
    win.show().unwrap();
    let dir = tempfile::tempdir().unwrap();
    training::bind(&win);
    training::set_data_dir(dir.path().join("data"));
    Bound { win, dir }
}

#[test]
fn opening_touches_nothing_and_offers_no_download_by_itself() {
    let b = bound();
    b.state().invoke_open();
    let s = b.state();
    assert!(s.get_shown());
    assert!(b.win.global::<AppState>().get_modal_open());
    assert!(!s.get_installed() && !s.get_setting_up() && !s.get_with_weights());
    assert!(s.get_parts().row_count() >= 5);
    assert!(s.get_parts().iter().all(|p| !p.name.contains("COCO")));
    assert_eq!(s.get_blocked(), 1);
    assert!(!b.data().join("training/env").exists());

    s.set_with_weights(true);
    s.invoke_weights_changed();
    assert!(s.get_parts().iter().any(|p| p.name.contains("COCO")));

    s.invoke_close();
    assert!(!b.win.global::<AppState>().get_modal_open());
}

/// Runs the button's action, as a click would.
fn press(b: &Bound, label: &str) {
    ElementHandle::find_by_accessible_label(&b.win, label)
        .find(|e| e.size().width > 0.0)
        .unwrap_or_else(|| panic!("no {label} button"))
        .invoke_accessible_default_action();
    mock_elapsed_time(Duration::from_millis(60));
}

#[test]
fn installed_tools_are_uninstalled_or_reinstalled_only_after_a_confirm() {
    let b = bound();
    let env = Env::new(b.data().join("training/env"));
    for step in steps(false) {
        env.mark(step).unwrap();
    }
    std::fs::write(env.root().join("mine.txt"), "keep").unwrap();
    b.state().invoke_open();
    b.state().set_tab(1);
    assert!(b.state().get_installed());
    // Off where training is not supported (Linux arm64), and Reinstall with it.
    b.state().set_supported(true);

    // Replaced, so that nothing is downloaded.
    let reinstalls = std::rc::Rc::new(std::cell::Cell::new(0));
    let count = reinstalls.clone();
    b.state().on_reinstall(move || count.set(count.get() + 1));
    press(&b, "Reinstall");
    assert_eq!(reinstalls.get(), 0);
    press(&b, "Reinstall");
    assert_eq!(reinstalls.get(), 1);

    press(&b, "Uninstall");
    press(&b, "Cancel");
    assert!(env.ready());
    press(&b, "Uninstall");
    press(&b, "Uninstall");
    assert!(!b.state().get_installed());
    assert!(!env.ready());
    assert!(env.root().join("mine.txt").exists());
}

#[test]
fn setup_in_another_window_blocks_install_reinstall_and_uninstall() {
    const BUSY: &str = "Setup is already running in another window.";
    let b = bound();
    let env = Env::new(b.data().join("training/env"));
    // Every step done, so that an install downloads nothing.
    for step in steps(false) {
        env.mark(step).unwrap();
    }
    let log = env.root().join("setup.log");
    std::fs::write(&log, "of the other window").unwrap();
    b.state().invoke_open();
    b.state().set_tab(1);
    b.state().set_supported(true);
    let other = env.lock().unwrap();
    let refused = |what: &str| {
        mock_elapsed_time(Duration::from_millis(60));
        let s = b.state();
        assert_eq!(s.get_setup_error(), 9, "{what}");
        let shown = ElementHandle::find_by_accessible_label(&b.win, &format!("{BUSY} "))
            .any(|e| e.size().width > 0.0);
        assert!(shown, "{what}: no message");
        assert!(!s.get_setting_up(), "{what}");
        assert!(env.ready(), "{what}");
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            "of the other window",
            "{what}"
        );
        s.set_setup_error(0);
    };
    b.state().invoke_install();
    refused("install");
    b.state().invoke_remove_env();
    refused("uninstall");
    b.state().invoke_reinstall();
    refused("reinstall");
    drop(other);

    b.state().invoke_install();
    assert_eq!(b.state().get_setup_error(), 0);
    b.until("installed", |s| !s.get_setting_up());
    drop(env.lock().expect("still held after the install"));
    b.state().invoke_remove_env();
    assert_eq!(b.state().get_setup_error(), 0);
    assert!(!env.ready());
    drop(env.lock().expect("still held after the uninstall"));
}

#[test]
fn reopening_the_dialog_forgets_that_another_window_was_busy() {
    let b = bound();
    let env = Env::new(b.data().join("training/env"));
    b.state().invoke_open();
    let other = env.lock().unwrap();
    b.state().invoke_install();
    assert_eq!(b.state().get_setup_error(), 9);
    drop(other);
    b.state().invoke_close();
    b.state().invoke_open();
    assert_eq!(b.state().get_setup_error(), 0);

    // Other failures stay, as before.
    b.state().set_setup_error(8);
    b.state().invoke_close();
    b.state().invoke_open();
    assert_eq!(b.state().get_setup_error(), 8);
}

#[test]
fn training_in_another_window_blocks_install_reinstall_and_uninstall() {
    const TRAINING: &str = "Training is running in another window.";
    let b = bound();
    let env = Env::new(b.data().join("training/env"));
    for step in steps(false) {
        env.mark(step).unwrap();
    }
    b.state().invoke_open();
    b.state().set_tab(1);
    b.state().set_supported(true);
    let other = env.lock_shared().unwrap();
    let refused = |what: &str| {
        mock_elapsed_time(Duration::from_millis(60));
        let s = b.state();
        assert_eq!(s.get_setup_error(), 10, "{what}");
        let shown = ElementHandle::find_by_accessible_label(&b.win, &format!("{TRAINING} "))
            .any(|e| e.size().width > 0.0);
        assert!(shown, "{what}: no message");
        assert!(!s.get_setting_up(), "{what}");
        assert!(env.ready(), "{what}");
        s.set_setup_error(0);
    };
    b.state().invoke_install();
    refused("install");
    b.state().invoke_remove_env();
    refused("uninstall");
    b.state().invoke_reinstall();
    refused("reinstall");

    b.state().invoke_install();
    drop(other);
    b.state().invoke_close();
    b.state().invoke_open();
    assert_eq!(b.state().get_setup_error(), 0, "forgotten on reopening");
}

#[test]
fn a_setup_that_gets_the_lock_forgets_that_a_start_was_refused() {
    let b = bound();
    let env = Env::new(b.data().join("training/env"));
    // Every step done, so that an install downloads nothing.
    for step in steps(false) {
        env.mark(step).unwrap();
    }
    b.state().invoke_open();
    let other = env.lock().unwrap();
    b.state().invoke_start();
    assert!(b.state().get_start_refused());
    b.state().invoke_install();
    assert!(b.state().get_start_refused(), "still the other window's");
    drop(other);
    b.state().invoke_install();
    assert!(!b.state().get_start_refused());
    b.until("installed", |s| !s.get_setting_up());
}

const PROXIED: &str = "SHARPCUT_TEST_PROXIED";

/// Runs `the_lock_is_held_through_install_and_reinstall` behind a proxy that
/// never answers: its downloads hang until cancelled, and nothing is fetched.
#[test]
fn install_and_reinstall_hold_the_lock_until_they_end() {
    // Nothing runs where training is not supported.
    if matches!(
        Platform::current(),
        Platform::OldMac | Platform::Unsupported
    ) {
        return;
    }
    let proxy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", proxy.local_addr().unwrap());
    let mut child = Command::new(std::env::current_exe().unwrap());
    child
        .args([
            "--ignored",
            "--exact",
            "the_lock_is_held_through_install_and_reinstall",
        ])
        .env(PROXIED, "1")
        .env_remove("NO_PROXY")
        .env_remove("no_proxy");
    for name in ["ALL_PROXY", "HTTPS_PROXY", "HTTP_PROXY"] {
        child.env(name, &url).env(name.to_ascii_lowercase(), &url);
    }
    let output = child.output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{text}");
    assert!(text.contains("1 passed"), "{text}");
}

#[test]
#[ignore = "started by another test"]
fn the_lock_is_held_through_install_and_reinstall() {
    // By hand there is no proxy, and it would download.
    if std::env::var_os(PROXIED).is_none() {
        return;
    }
    let b = bound();
    let env = Env::new(b.data().join("training/env"));
    let held = || matches!(env.lock(), Err(SetupError::Busy));
    let cancel = || {
        b.state().invoke_cancel_setup();
        b.until("cancelled", |s| !s.get_setting_up());
        assert_eq!(b.state().get_setup_error(), 0);
        drop(env.lock().expect("still held"));
    };
    b.state().invoke_open();

    b.state().invoke_install();
    assert!(b.state().get_setting_up());
    assert!(held(), "not held while installing");
    cancel();

    for step in steps(false) {
        env.mark(step).unwrap();
    }
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        // Takes the lock if it is let go once the removal has begun.
        let watch = scope.spawn(|| {
            let mut free = false;
            while !stop.load(Ordering::SeqCst) {
                if !env.done(Step::Uv) {
                    free |= env.lock().is_ok();
                }
                std::thread::yield_now();
            }
            free
        });
        b.state().invoke_reinstall();
        let after = (b.state().get_setting_up(), env.ready(), held());
        stop.store(true, Ordering::SeqCst);
        assert!(!watch.join().unwrap(), "let go between removal and install");
        assert_eq!(after, (true, false, true));
    });
    cancel();
}

#[test]
fn labelling_a_video_saves_frames_and_boxes() {
    let b = bound();
    let fixture = generate(Kind::ClosedGop, Cont::Mp4);
    b.state().invoke_open();
    training::use_video(&b.win, fixture.path.clone(), 0.0);
    b.until("preview", |s| s.get_previewing());
    assert!(b.state().get_picture_width() > 0);
    assert!(b.label("Add Frame") > 0);

    b.state().invoke_add_class("cat".into());
    b.state().invoke_add_class("cat".into());
    assert_eq!(b.state().get_error(), 2);
    assert_eq!(b.state().get_classes().row_count(), 1);

    b.state().invoke_add_frame();
    assert_eq!(b.state().get_frame_count(), 1);
    assert!(!b.state().get_previewing());

    // Dragged from bottom right to top left, partly outside.
    b.state().invoke_draw_box(0.5, 0.5, -0.2, 0.25);
    assert_eq!(b.state().get_boxes().row_count(), 1);
    let drawn = b.state().get_boxes().row_data(0).unwrap();
    assert_eq!((drawn.x, drawn.label.as_str()), (0.0, "cat"));
    assert!((drawn.w - 0.5).abs() < 0.01 && (drawn.h - 0.25).abs() < 0.01);
    b.state().invoke_draw_box(0.5, 0.5, 0.5, 0.5);
    assert_eq!(b.dataset().frames()[0].boxes.len(), 1);
    assert_eq!(b.label("Remove box cat"), 1);
    b.state().invoke_remove_box(0);
    assert!(b.dataset().frames()[0].boxes.is_empty());

    b.state().invoke_seek(0.5);
    b.until("seek", |s| s.get_previewing() && !s.get_reading());
    b.state().invoke_add_spread();
    b.until("spread", |s| !s.get_reading());
    assert_eq!(b.state().get_frame_count(), 21);
    b.state().invoke_show_frame(21);
    assert_eq!(b.state().get_frame_index(), 0);
    b.state().invoke_remove_frame();
    assert_eq!(b.dataset().frames().len(), 20);
}

#[test]
fn an_unreadable_video_says_so() {
    let b = bound();
    b.state().invoke_open();
    let path = b.dir.path().join("no.mp4");
    std::fs::write(&path, "text").unwrap();
    training::use_video(&b.win, path, 0.0);
    b.until("error", |s| s.get_error() == 3);
    assert!(!b.state().get_previewing());
}

#[cfg(unix)]
mod runs {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;

    use sharpcut_app::app::{AppDirs, AppHandle};
    use sharpcut_app::bind::{bind_all, on_event};
    use sharpcut_app::{JobsState, ViewsState};
    use sharpcut_engine::audio::NullBackend;
    use sharpcut_engine::player::{PresentedFrame, VideoSink};
    use sharpcut_engine::session::SessionEvent;

    use super::*;
    use sharpcut_train::dataset::BBox;

    struct NullSink;
    impl VideoSink for NullSink {
        fn present(&self, _frame: PresentedFrame) {}
    }

    // As in training.slint.
    const IMPORT_EXISTS: i32 = 1;
    const IMPORT_FAILED: i32 = 2;

    /// An environment whose Python is a shell script, and a labelled dataset.
    fn ready(script: &str) -> Bound {
        prepare(bound(), script)
    }

    fn prepare(b: Bound, script: &str) -> Bound {
        let env = Env::new(b.data().join("training/env"));
        for step in steps(false) {
            env.mark(step).unwrap();
        }
        let python = env.python();
        std::fs::create_dir_all(python.parent().unwrap()).unwrap();
        std::fs::write(
            &python,
            format!("#!/bin/sh\nfor a; do last=\"$a\"; done\n{script}"),
        )
        .unwrap();
        std::fs::set_permissions(&python, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut d = b.dataset();
        d.add_class("cat").unwrap();
        d.add_frame(&[0; 40 * 30 * 4], 40, 30).unwrap();
        d.add_box(
            0,
            BBox {
                class: 0,
                x: 0.0,
                y: 0.0,
                w: 9.0,
                h: 9.0,
            },
        )
        .unwrap();
        b.state().invoke_open();
        b
    }

    /// What the run of `script` was asked to do.
    fn asked(b: &Bound) -> String {
        b.state().invoke_start();
        b.until("done", |s| s.get_run_state() != 1);
        let runs = std::fs::read_dir(b.data().join("training/runs")).unwrap();
        let newest = runs.map(|e| e.unwrap().path()).max().unwrap();
        std::fs::read_to_string(newest.join("config.json")).unwrap()
    }

    #[test]
    fn the_simple_view_trains_by_quality_and_advanced_by_the_numbers() {
        let b = ready("exit 0");
        b.state().set_quality(2);
        b.state().set_epochs("7".into());
        let config = asked(&b);
        assert!(config.contains("\"epochs\":200"), "{config}");
        assert!(config.contains("\"input\":640"), "{config}");

        b.win.global::<ViewsState>().set_training(true);
        let config = asked(&b);
        assert!(config.contains("\"epochs\":7"), "{config}");
        assert!(config.contains("\"input\":416"), "{config}");
    }

    fn env(b: &Bound) -> Env {
        Env::new(b.data().join("training/env"))
    }

    #[test]
    fn a_run_holds_the_lock_until_it_ends_and_others_may_train() {
        let b = ready("sleep 30");
        let env = env(&b);
        b.state().invoke_start();
        assert_eq!(b.state().get_run_state(), 1);
        assert!(matches!(env.lock(), Err(SetupError::Training)));
        drop(env.lock_shared().expect("a second copy may train"));
        b.state().invoke_cancel_training();
        b.until("cancelled", |s| s.get_run_state() == 4);
        drop(env.lock().expect("still held after the cancel"));

        let python = env.python();
        std::fs::write(&python, "#!/bin/sh\nexit 0\n").unwrap();
        b.state().invoke_start();
        b.until("done", |s| s.get_run_state() != 1);
        drop(env.lock().expect("still held after the run"));
    }

    #[test]
    fn a_run_starts_beside_one_in_another_window() {
        let b = ready("exit 0");
        let _other = env(&b).lock_shared().unwrap();
        b.state().invoke_start();
        assert_eq!(b.state().get_run_state(), 1);
        assert!(!b.state().get_start_refused());
        b.until("done", |s| s.get_run_state() != 1);
    }

    #[test]
    fn no_run_starts_while_another_window_sets_up() {
        const BUSY: &str = "Setup is already running in another window.";
        let b = ready("exit 0");
        let env = env(&b);
        b.state().set_tab(2);
        let shown = || {
            mock_elapsed_time(Duration::from_millis(60));
            ElementHandle::find_by_accessible_label(&b.win, BUSY).any(|e| e.size().width > 0.0)
        };
        let other = env.lock().unwrap();
        b.state().invoke_start();
        assert_eq!(b.state().get_run_state(), 0);
        assert!(!b.data().join("training/runs").exists());
        assert!(shown());

        // Half removed by the other window: not "install first".
        std::fs::remove_dir_all(env.root().join("done")).unwrap();
        b.state().invoke_start();
        // Before `shown`: the answer about the GPU may come then and look at the environment again.
        assert_eq!(b.state().get_blocked(), 0);
        assert!(shown());
        for step in steps(false) {
            env.mark(step).unwrap();
        }

        b.state().invoke_close();
        b.state().invoke_open();
        b.state().set_tab(2);
        assert!(!shown(), "forgotten on reopening");
        b.state().invoke_start();
        assert!(shown());
        drop(other);
        b.state().invoke_start();
        assert_eq!(b.state().get_run_state(), 1);
        assert!(!shown());
        b.until("done", |s| s.get_run_state() != 1);
    }

    #[test]
    fn a_run_shows_its_result() {
        let b = ready(
            r#"out="$(dirname "$last")/out"; mkdir -p "$out"; echo m > "$out/model.onnx"
echo '@sc {"event":"device","name":"mps"}'
echo '@sc {"event":"ap50","value":0.5,"heldout":false}'"#,
        );
        assert_eq!(b.state().get_blocked(), 0);
        b.state().invoke_start();
        assert_eq!(b.state().get_run_state(), 1);
        b.until("done", |s| s.get_run_state() != 1);
        let s = b.state();
        assert_eq!(s.get_run_state(), 2);
        assert_eq!(
            (s.get_device().as_str(), s.get_ap50().as_str()),
            ("Metal", "0.50")
        );
        assert!(
            PathBuf::from(s.get_model_folder().as_str())
                .join("manifest.toml")
                .is_file()
        );
    }

    /// The import is refused for a model already there before the file is read,
    /// so a fake one shows that finishing a run imports it.
    #[test]
    fn a_finished_run_goes_to_the_model_manager() {
        let script = r#"out="$(dirname "$last")/out"; mkdir -p "$out"; echo m > "$out/model.onnx""#;
        let b = ready(script);
        b.state().invoke_start();
        b.until("done", |s| s.get_run_state() != 1);
        assert_eq!(b.state().get_import(), IMPORT_FAILED);

        std::fs::create_dir_all(b.data().join("models/my-model-1")).unwrap();
        b.state().invoke_start();
        b.until("done", |s| s.get_run_state() != 1);
        assert_eq!(b.state().get_import(), IMPORT_EXISTS);
    }

    #[test]
    fn neither_other_quit_question_skips_a_run() {
        let b = bound();
        let app = AppHandle::start(
            AppDirs {
                config: b.dir.path().join("config"),
                data: b.data(),
            },
            Arc::new(NullSink),
            Box::new(NullBackend::new()),
            Box::new(|_| {}),
        );
        bind_all(&b.win, &app);
        training::set_data_dir(b.data());
        let b = prepare(b, "sleep 30");
        b.state().invoke_start();

        let jobs = b.win.global::<JobsState>();
        jobs.set_active(1);
        assert!(!tools::may_quit(&b.win));
        jobs.invoke_quit_confirmed();
        assert!(b.state().get_quit_question(), "after the jobs question");
        b.state().invoke_quit_dismissed();
        jobs.set_active(0);

        on_event(&b.win, &SessionEvent::Unsaved(true));
        assert!(!tools::may_quit(&b.win));
        b.win.global::<AppState>().invoke_save_answer(2);
        assert!(b.state().get_quit_question(), "after the save question");
        app.shutdown();
    }

    #[test]
    fn a_run_is_paused_and_aborted_from_the_jobs_panel() {
        let b = ready("sleep 30");
        let jobs = b.win.global::<JobsState>();
        assert_eq!(jobs.get_training().row_count(), 0);
        b.state().invoke_start();
        let row = || jobs.get_training().row_data(0).unwrap();
        assert_eq!((row().state, row().title.as_str()), (1, "My model"));
        b.state().invoke_open();
        b.state().set_tab(2);
        let paused = || {
            ElementHandle::find_by_accessible_label(&b.win, "Paused").any(|e| e.size().width > 0.0)
        };
        assert!(!paused());
        jobs.invoke_pause_training(true);
        assert_eq!(row().state, 5);
        assert!(paused(), "the dialog says so too");
        jobs.invoke_pause_training(false);
        assert_eq!(row().state, 1);
        assert!(!paused());
        jobs.invoke_pause_training(true);
        jobs.invoke_abort_training();
        b.until("aborted", |s| s.get_run_state() == 4);
        assert_eq!(jobs.get_training().row_count(), 0);
    }

    #[test]
    fn quitting_during_a_run_asks_and_cancel_ends_it() {
        let b = ready("sleep 30");
        assert!(tools::may_quit(&b.win));
        b.state().invoke_start();
        b.state().invoke_close();
        assert!(!tools::may_quit(&b.win));
        assert!(b.state().get_quit_question());
        assert!(b.win.global::<AppState>().get_modal_open());
        b.state().invoke_quit_dismissed();
        assert!(!b.win.global::<AppState>().get_modal_open());
        b.state().invoke_cancel_training();
        b.until("cancelled", |s| s.get_run_state() == 4);
        assert!(tools::may_quit(&b.win));
    }
}
