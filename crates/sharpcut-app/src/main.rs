#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(target_os = "macos")]
mod mac_open;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use sharpcut_app::app::{AppDirs, AppHandle, run_export, run_smoke};
use sharpcut_app::appearance;
use sharpcut_app::bind;
use sharpcut_app::cli;
use sharpcut_app::events::forwarder;
use sharpcut_app::gpu::{self, FramePresenter};
use sharpcut_app::sink::SlintSink;
use sharpcut_app::{AppState, MainWindow};
use sharpcut_engine::audio::{AudioBackend, CpalBackend, NullBackend};
use sharpcut_engine::session::UiCommand;
use sharpcut_engine::settings::{Appearance, Settings, config_dir, settings_path};
use slint::winit_030::WinitWindowAccessor;
use slint::winit_030::winit::window::Window as WinitWindow;
use slint::{ComponentHandle, LogicalSize};

const DEFAULT_SIZE: (f32, f32) = (1440.0, 900.0);
const MIN_SIZE: (f32, f32) = (960.0, 460.0);

/// The last thing before the process ends: window size, autosave and view.
fn finish(window: &MainWindow, app: &AppHandle, stored: Option<(u32, u32)>) {
    let scale = window.window().scale_factor();
    let size = window.window().size();
    let (w, h) = (
        (size.width as f32 / scale).round() as u32,
        (size.height as f32 / scale).round() as u32,
    );
    if size.width > 0 && !window.window().is_fullscreen() && Some((w, h)) != stored {
        app.send(UiCommand::SetWindowSize(w, h));
    }
    bind::tools::shutdown();
    bind::previews::stop();
    bind::training::shutdown();
    app.shutdown();
}

/// The loop ends in an error when the compositor or the GPU goes away; the last edits are saved then too.
fn run_then_finish<E>(run: impl FnOnce() -> Result<(), E>, finish: impl FnOnce()) -> Result<(), E> {
    let ended = run();
    finish();
    ended
}

/// The window's minimum height on a screen: `full`, or what a lower screen has.
fn floor_height(screen: f32, full: f32) -> f32 {
    full.min(screen - 80.0).max(MIN_SIZE.1)
}

/// Stored size if any, else the default, shrunk to fit the monitor but never below the window minimum.
fn initial_size(stored: Option<(u32, u32)>, monitor: Option<(f32, f32)>, full: f32) -> (f32, f32) {
    let (w, h) = stored.map_or(DEFAULT_SIZE, |(w, h)| (w as f32, h as f32));
    let (mw, mh) = monitor.map_or((f32::MAX, f32::MAX), |(mw, mh)| (mw, mh - 80.0));
    let floor = monitor.map_or(MIN_SIZE.1, |(_, mh)| floor_height(mh, full));
    (w.min(mw).max(MIN_SIZE.0), h.min(mh).max(floor))
}

/// The size on one of these monitors, when it is not known which: a stored size is cut only if it
/// fits none of them, the default so that it fits them all.
fn size_on_any(stored: Option<(u32, u32)>, monitors: &[(f32, f32)], full: f32) -> (f32, f32) {
    let sizes = monitors
        .iter()
        .map(|m| initial_size(stored, Some(*m), full));
    let by_area = |a: &(f32, f32), b: &(f32, f32)| (a.0 * a.1).total_cmp(&(b.0 * b.1));
    let size = match stored {
        Some(_) => sizes.max_by(by_area),
        None => sizes.min_by(by_area),
    };
    size.unwrap_or_else(|| initial_size(stored, None, full))
}

/// Wayland rounds a monitor's fractional scale up. The window knows the real one of its own
/// monitor; for the others this assumes the lowest, so that no stored size is cut by mistake.
fn monitor_size((w, h): (u32, u32), scale: f64, window_scale: f64) -> (f32, f32) {
    let scale = if scale == window_scale || scale == window_scale.ceil() {
        window_scale
    } else if scale.fract() == 0.0 {
        (scale - 1.0).max(1.0)
    } else {
        scale
    };
    ((f64::from(w) / scale) as f32, (f64::from(h) / scale) as f32)
}

/// The screen the window is on, and whether the window has confirmed its scale. Until then the
/// reported, rounded up one counts: a minimum height too large for the screen does not fit.
fn window_screen((w, h): (u32, u32), scale: f64, window_scale: f64) -> ((f32, f32), bool) {
    let confirmed = scale == window_scale || scale == window_scale.ceil();
    let scale = if confirmed { window_scale } else { scale };
    let size = ((f64::from(w) / scale) as f32, (f64::from(h) / scale) as f32);
    (size, confirmed)
}

/// Sets the minimum height and the start size. True once the screen is known and its scale
/// confirmed; a `late` call before that leaves the size alone.
fn fit(window: &MainWindow, created: &WinitWindow, stored: Option<(u32, u32)>, late: bool) -> bool {
    let scale = created.scale_factor();
    let full = window.get_full_height();
    let here = created
        .current_monitor()
        .map(|m| window_screen(m.size().into(), m.scale_factor(), scale));
    let screen = here.and_then(|(size, confirmed)| confirmed.then_some(size));
    let floor = match here {
        Some((size, _)) => floor_height(size.1, full),
        // Wayland: the lowest screen it may be on.
        None => created
            .available_monitors()
            .map(|m| {
                let size = window_screen(m.size().into(), m.scale_factor(), 0.0).0;
                floor_height(size.1, full)
            })
            .reduce(f32::min)
            .unwrap_or(MIN_SIZE.1),
    };
    window.set_floor_height(floor);
    if late && screen.is_none() {
        return false;
    }
    if !created.is_maximized() && created.fullscreen().is_none() {
        let (w, h) = match screen {
            Some(screen) => initial_size(stored, Some(screen), full),
            // Generous, so that no stored size is cut before the screen is certain.
            None => {
                let monitors: Vec<_> = created
                    .available_monitors()
                    .map(|m| monitor_size(m.size().into(), m.scale_factor(), scale))
                    .collect();
                size_on_any(stored, &monitors, full)
            }
        };
        window.window().set_size(LogicalSize::new(w, h));
    }
    screen.is_some()
}

/// Slint creates the window once the event loop runs, so there is no monitor to ask before. On
/// Wayland the new window is on none yet either, and its scale may still change. Followed only
/// until both are known: the window is never resized after that.
fn follow_screen(window: &MainWindow, stored: Option<(u32, u32)>) {
    let weak = window.as_weak();
    let _ = slint::spawn_local(async move {
        let Some(window) = weak.upgrade() else { return };
        let Ok(created) = window.window().winit_window().await else {
            return;
        };
        #[cfg(target_os = "linux")]
        sharpcut_app::linux::window_is_up();
        appearance::sync(&window);
        if !fit(&window, &created, stored, false) {
            bind::add_window_hook(move |w| {
                let settled = w.with_winit_window(|created| {
                    weak.upgrade()
                        .is_none_or(|window| fit(&window, created, stored, true))
                });
                settled != Some(true)
            });
        }
    });
}

struct Args {
    media: Option<PathBuf>,
    no_audio: bool,
    quit_after: Option<Duration>,
    export_smoke: Option<PathBuf>,
    export: Option<PathBuf>,
    options: cli::Options,
}

fn parse_args() -> Args {
    let mut args = Args {
        media: None,
        no_audio: false,
        quit_after: None,
        export_smoke: None,
        export: None,
        options: cli::Options::default(),
    };
    let mut it = std::env::args_os().skip(1);
    while let Some(a) = it.next() {
        match a.to_str() {
            Some("--version") => {
                println!("SharpCut {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            Some("--no-audio") => args.no_audio = true,
            Some("--export") => {
                let Some(project) = it.next() else {
                    eprintln!("--export needs a project file");
                    std::process::exit(2);
                };
                args.export = Some(PathBuf::from(project));
            }
            Some("--export-smoke") => {
                let Some(dir) = it.next() else {
                    eprintln!("--export-smoke needs a folder");
                    std::process::exit(2);
                };
                args.export_smoke = Some(PathBuf::from(dir));
            }
            Some("--quit-after") => {
                args.quit_after = it
                    .next()
                    .and_then(|v| v.to_str().and_then(|s| s.parse::<f64>().ok()))
                    .map(Duration::from_secs_f64);
            }
            Some("--help") => {
                print!("{}", cli::USAGE);
                std::process::exit(0);
            }
            Some("--list-presets") => {
                for name in cli::preset_names(&AppDirs::from_environment().config) {
                    println!("{name}");
                }
                std::process::exit(0);
            }
            Some(flag) if flag.starts_with("--") => {
                let mut next = || it.next().map(|v| v.to_string_lossy().into_owned());
                match args.options.take(flag, &mut next) {
                    Ok(true) => {}
                    Ok(false) => usage_error(&format!("unknown option {flag}")),
                    Err(error) => usage_error(&error),
                }
            }
            _ => args.media = Some(PathBuf::from(a)),
        }
    }
    args
}

fn export_smoke(media: Option<PathBuf>, folder: PathBuf) -> ! {
    let result = media
        .ok_or_else(|| "--export-smoke needs a media file".to_string())
        .and_then(|media| run_smoke(AppDirs::from_environment(), &media, &folder));
    let code = match result {
        Ok(r) => {
            if let Some(error) = &r.error {
                eprintln!("{error}");
            }
            println!("EXPORT_RESULT ok={} failed={}", r.ok, r.failed);
            i32::from(!r.success())
        }
        Err(error) => {
            eprintln!("{error}");
            println!("EXPORT_RESULT ok=0 failed=0");
            1
        }
    };
    std::process::exit(code);
}

fn usage_error(error: &str) -> ! {
    eprintln!("{error}\n\n{}", cli::USAGE);
    std::process::exit(2);
}

/// The plain argument is the output folder.
fn export(project: PathBuf, folder: Option<PathBuf>, mut options: cli::Options) -> ! {
    if let Some(folder) = folder {
        options.place = cli::Place::Folder(folder);
    }
    if let Err(error) = options.check() {
        usage_error(&error);
    }
    let code = match run_export(AppDirs::from_environment(), &project, &options) {
        Ok(e) => {
            for warning in e.losses.iter().chain(&e.damaged) {
                eprintln!("{warning}");
            }
            if e.result.success() {
                for path in &e.outputs {
                    println!("{}", path.display());
                }
            }
            if let Some(error) = &e.result.error {
                eprintln!("{error}");
            }
            if let Some(after) = &e.after {
                println!("{after}");
            }
            println!(
                "EXPORT_RESULT ok={} failed={}",
                e.result.ok, e.result.failed
            );
            i32::from(!e.result.success())
        }
        Err(error) => {
            eprintln!("{error}");
            println!("EXPORT_RESULT ok=0 failed=0");
            1
        }
    };
    std::process::exit(code);
}

/// A windowed program has no console of its own: print into the one it was started from.
/// Output that is redirected stays where it was sent.
#[cfg(windows)]
fn use_parent_console() {
    use windows::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_OUTPUT_HANDLE,
    };
    const CLI: [&str; 4] = ["--export", "--help", "--list-presets", "--version"];
    // SAFETY: only reads which handle the process was given.
    let redirected =
        unsafe { GetStdHandle(STD_OUTPUT_HANDLE) }.is_ok_and(|h| !h.is_invalid() && !h.0.is_null());
    if !redirected && std::env::args_os().any(|a| CLI.iter().any(|flag| a == *flag)) {
        // SAFETY: takes no pointers; failing only means there is no console to print to.
        let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(windows)]
    use_parent_console();
    let args = parse_args();
    if let Some(project) = args.export {
        export(project, args.media, args.options);
    }
    if let Some(folder) = args.export_smoke {
        export_smoke(args.media, folder);
    }
    // The shared D3D11 device is registered here, before any media can be opened.
    let stored = sharpcut_engine::settings::Settings::load(
        &sharpcut_engine::settings::settings_path(&AppDirs::from_environment().config),
    );
    let importer = gpu::select_backend(stored.renderer)?;
    // Needs the backend, and has no effect once a window exists.
    #[cfg(target_os = "linux")]
    slint::set_xdg_app_id(sharpcut_app::LINUX_APP_ID)?;
    let window = MainWindow::new()?;
    sharpcut_app::message_text::select_ui_language();

    let presenter = FramePresenter::new(window.as_weak(), importer);
    let stats = presenter.clone();
    let audio: Box<dyn AudioBackend> = if args.no_audio {
        Box::new(NullBackend::new())
    } else {
        sharpcut_engine::audio::recover_devices(&config_dir().join("audio-restore.json"));
        Box::new(CpalBackend::new())
    };

    let weak = window.as_weak();
    let on_event = forwarder(
        |job| {
            let _ = slint::invoke_from_event_loop(job);
        },
        move |event| {
            if let Some(win) = weak.upgrade() {
                bind::on_event(&win, &event);
            }
        },
    );
    let app = AppHandle::start(
        AppDirs::from_environment(),
        Arc::new(SlintSink::new(presenter)),
        audio,
        on_event,
    );
    bind::bind_all(&window, &app);
    bind::previews::start(&window, sharpcut_engine::cache::previews_dir());
    let weak = window.as_weak();
    window.global::<AppState>().on_quit(move || {
        if weak.upgrade().is_none_or(|w| bind::tools::may_quit(&w)) {
            slint::quit_event_loop().unwrap_or(());
        }
    });
    let weak = window.as_weak();
    window.window().on_close_requested(move || {
        if weak.upgrade().is_none_or(|w| bind::tools::may_quit(&w)) {
            slint::CloseRequestResponse::HideWindow
        } else {
            slint::CloseRequestResponse::KeepWindowShown
        }
    });

    // Timed runs are automated: no recovery copies.
    if args.quit_after.is_none() {
        app.send(UiCommand::CheckRecovery);
        std::thread::spawn(sharpcut_engine::leftovers::remove);
    }
    if let Some(path) = args.media {
        // Like a dropped file, so projects and folders open too.
        bind::drop_files(vec![path]);
    }
    let _quit_timer = args.quit_after.map(|after| {
        let timer = slint::Timer::default();
        timer.start(slint::TimerMode::SingleShot, after, || {
            let _ = slint::quit_event_loop();
        });
        timer
    });

    let stored = Settings::load(&settings_path(&config_dir()));
    let forced = match stored.appearance {
        Appearance::System => 0,
        Appearance::Light => 1,
        Appearance::Dark => 2,
    };
    appearance::start(&window, forced);
    window.show()?;
    appearance::sync(&window);
    let (w, h) = initial_size(stored.window, None, MIN_SIZE.1);
    window.window().set_size(LogicalSize::new(w, h));
    follow_screen(&window, stored.window);

    // Timed runs are automated; they stay offline.
    if args.quit_after.is_none() {
        bind::update::on_start(&window, &stored, &config_dir());
    }

    #[cfg(target_os = "macos")]
    {
        let (asked, closing, app) = (window.as_weak(), window.as_weak(), app.clone());
        mac_open::install(
            move || asked.upgrade().is_none_or(|w| bind::tools::may_quit(&w)),
            move || {
                if let Some(window) = closing.upgrade() {
                    finish(&window, &app, stored.window);
                }
            },
        );
    }
    // No question: who asks this way does not wait for an answer.
    #[cfg(target_os = "linux")]
    if let Err(e) = sharpcut_app::signals::on_quit_signal(|| {
        // From inside the loop: Slint drops a quit asked before it runs.
        let _ = slint::invoke_from_event_loop(|| {
            let _ = slint::quit_event_loop();
        });
    }) {
        eprintln!("signals: {e}");
    }
    run_then_finish(
        || window.run(),
        || {
            let started = std::time::Instant::now();
            finish(&window, &app, stored.window);
            eprintln!("{:?}, shutdown took {:?}", stats.stats(), started.elapsed());
        },
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::time::Instant;

    use sharpcut_engine::player::{PresentedFrame, VideoSink};
    use sharpcut_engine::project::Project;
    use sharpcut_engine::session::SessionEvent;
    use sharpcut_testmedia::ffmpeg_bin;

    struct NoVideo;

    impl VideoSink for NoVideo {
        fn present(&self, _: PresentedFrame) {}
    }

    /// Quits with an unsaved segment after another copy of the app has turned autosave on: the
    /// segments in the project file, and the settings file.
    fn quit_beside_another(discard: bool) -> (usize, Settings) {
        let window = MainWindow::new().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let config = tmp.path().join("cfg");
        std::fs::create_dir_all(&config).unwrap();
        let file = settings_path(&config);
        let own = Settings {
            autosave_project: false,
            ..Settings::default()
        };
        own.save(&file).unwrap();
        let media = tmp.path().join("a.mp4");
        let made = std::process::Command::new(ffmpeg_bin())
            .args(["-v", "error", "-f", "lavfi", "-i"])
            .args(["testsrc2=size=160x90:rate=25:duration=2", "-c:v", "libx264"])
            .args(["-pix_fmt", "yuv420p"])
            .arg(&media)
            .status();
        assert!(made.unwrap().success());

        let log: Arc<Mutex<Vec<SessionEvent>>> = Arc::default();
        let seen = log.clone();
        let app = AppHandle::start(
            AppDirs {
                config,
                data: tmp.path().join("data"),
            },
            Arc::new(NoVideo),
            Box::new(NullBackend::new()),
            Box::new(move |e| seen.lock().unwrap().push(e)),
        );
        let wait = |what: &dyn Fn(&SessionEvent) -> bool| {
            let end = Instant::now() + Duration::from_secs(20);
            while !log.lock().unwrap().iter().any(what) {
                assert!(Instant::now() < end, "an event never came");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let project = tmp.path().join("p.sharpcut");
        app.send(UiCommand::OpenMedia(vec![media]));
        wait(&|e| matches!(e, SessionEvent::SegmentsChanged(..)));
        app.send(UiCommand::SaveAs(project.clone()));
        app.send(UiCommand::InsertCut);
        wait(&|e| matches!(e, SessionEvent::Unsaved(true)));

        let other = Settings {
            autosave_project: true,
            wheel_reverse: true,
            ..own
        };
        other.save(&file).unwrap();
        if discard {
            app.send(UiCommand::DiscardChanges);
        }
        finish(&window, &app, None);
        let segments = Project::read(&project).unwrap().segments.len();
        (segments, Settings::load(&file))
    }

    #[test]
    fn quitting_keeps_the_autosave_this_window_has() {
        i_slint_backend_testing::init_no_event_loop();
        for discard in [true, false] {
            let (segments, stored) = quit_beside_another(discard);
            assert_eq!(segments, 0, "discard: {discard}");
            assert!(stored.window.is_some());
            assert!(stored.autosave_project && stored.wheel_reverse);
        }
    }

    #[test]
    fn an_event_loop_error_still_finishes_and_is_returned() {
        let steps = std::cell::RefCell::new(Vec::new());
        let ended = run_then_finish(
            || {
                steps.borrow_mut().push("run");
                Err("connection lost")
            },
            || steps.borrow_mut().push("finish"),
        );
        assert_eq!(ended, Err("connection lost"));
        assert_eq!(*steps.borrow(), ["run", "finish"]);
    }

    #[test]
    fn size_defaults_restores_and_clamps() {
        let size = |stored, monitor| initial_size(stored, monitor, 562.0);
        assert_eq!(size(None, None), (1440.0, 900.0));
        assert_eq!(size(Some((1000, 700)), None), (1000.0, 700.0));
        assert_eq!(size(None, Some((1280.0, 800.0))), (1280.0, 720.0));
        assert_eq!(size(None, Some((800.0, 500.0))), (960.0, 460.0));
        // 1080p at 200 percent: the top bar and the title bar fit too.
        let small = Some((960.0, 540.0));
        assert_eq!(size(None, small), (960.0, 460.0));
        assert_eq!(size(Some((1440, 900)), small), (960.0, 460.0));
        assert_eq!(
            size(Some((1000, 500)), Some((1280.0, 800.0))),
            (1000.0, 562.0)
        );
    }

    #[test]
    fn the_minimum_height_goes_down_only_on_a_low_screen() {
        assert_eq!(floor_height(1080.0, 562.0), 562.0);
        assert_eq!(floor_height(642.0, 562.0), 562.0);
        assert_eq!(floor_height(600.0, 562.0), 520.0);
        assert_eq!(floor_height(540.0, 562.0), 460.0);
        assert_eq!(floor_height(480.0, 562.0), 460.0);
    }

    #[test]
    fn a_stored_size_is_cut_only_if_no_monitor_has_room() {
        let (panel, big) = ((1920.0, 1080.0), (3840.0, 2160.0));
        let stored = Some((2400, 1300));
        let size = |stored, monitors: &[(f32, f32)]| size_on_any(stored, monitors, 562.0);
        assert_eq!(size(stored, &[panel, big]), (2400.0, 1300.0));
        assert_eq!(size(stored, &[big, panel]), (2400.0, 1300.0));
        assert_eq!(size(stored, &[panel]), (1920.0, 1000.0));
        assert_eq!(size(stored, &[]), (2400.0, 1300.0));
        assert_eq!(size(None, &[big, (1280.0, 800.0)]), (1280.0, 720.0));
        assert_eq!(size(None, &[]), (1440.0, 900.0));
    }

    #[test]
    fn a_minimum_never_counts_on_an_unconfirmed_scale() {
        let panel = (1920, 1080);
        // 200 percent before the window knows it.
        assert_eq!(window_screen(panel, 2.0, 1.0), ((960.0, 540.0), false));
        assert_eq!(window_screen(panel, 2.0, 2.0), ((960.0, 540.0), true));
        // 150 percent: Wayland reports 2 for the monitor.
        assert_eq!(window_screen(panel, 2.0, 1.5), ((1280.0, 720.0), true));
        assert_eq!(window_screen(panel, 1.5, 1.5), ((1280.0, 720.0), true));
        assert_eq!(window_screen(panel, 1.0, 1.0), ((1920.0, 1080.0), true));
    }

    #[test]
    fn a_monitor_has_its_own_scale() {
        let (panel, big) = ((1920, 1080), (3840, 2160));
        assert_eq!(monitor_size(big, 1.0, 1.0), (3840.0, 2160.0));
        // The window's monitor: 150 percent, reported as 2.
        assert_eq!(monitor_size(panel, 2.0, 1.5), (1280.0, 720.0));
        assert_eq!(monitor_size(panel, 2.0, 2.0), (960.0, 540.0));
        assert_eq!(monitor_size(panel, 1.0, 1.5), (1920.0, 1080.0));
        // Another one, anywhere above 1.
        assert_eq!(monitor_size(big, 2.0, 1.0), (3840.0, 2160.0));
        // X11 reports it as it is.
        assert_eq!(monitor_size(panel, 1.5, 1.5), (1280.0, 720.0));
        assert_eq!(monitor_size(panel, 1.25, 1.5), (1536.0, 864.0));
    }
}
