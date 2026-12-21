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
use slint::{ComponentHandle, LogicalSize};

const DEFAULT_SIZE: (f32, f32) = (1440.0, 900.0);
const MIN_SIZE: (f32, f32) = (960.0, 600.0);

/// The last thing before the process ends: window size, autosave and view.
fn finish(window: &MainWindow, app: &AppHandle, stored: Option<(u32, u32)>) {
    let scale = window.window().scale_factor();
    let size = window.window().size();
    let (w, h) = (
        (size.width as f32 / scale).round() as u32,
        (size.height as f32 / scale).round() as u32,
    );
    if size.width > 0 && !window.window().is_fullscreen() && Some((w, h)) != stored {
        let mut next = Settings::load(&settings_path(&config_dir()));
        next.window = Some((w, h));
        app.send(UiCommand::UpdateSettings(next));
    }
    bind::tools::shutdown();
    bind::previews::stop();
    bind::training::shutdown();
    app.shutdown();
}

/// Stored size if any, else the default, shrunk to fit the monitor but never below the window minimum.
fn initial_size(stored: Option<(u32, u32)>, monitor: Option<(f32, f32)>) -> (f32, f32) {
    let (w, h) = stored.map_or(DEFAULT_SIZE, |(w, h)| (w as f32, h as f32));
    let (mw, mh) = monitor.map_or((f32::MAX, f32::MAX), |(mw, mh)| (mw, mh - 80.0));
    (w.min(mw).max(MIN_SIZE.0), h.min(mh).max(MIN_SIZE.1))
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
    let monitor = window.window().with_winit_window(|w| {
        w.current_monitor().map(|m| {
            let size = m.size().to_logical::<f32>(m.scale_factor());
            (size.width, size.height)
        })
    });
    let (w, h) = initial_size(stored.window, monitor.flatten());
    window.window().set_size(LogicalSize::new(w, h));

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
    window.run()?;
    let started = std::time::Instant::now();
    finish(&window, &app, stored.window);
    eprintln!("{:?}, shutdown took {:?}", stats.stats(), started.elapsed());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::initial_size;

    #[test]
    fn size_defaults_restores_and_clamps() {
        assert_eq!(initial_size(None, None), (1440.0, 900.0));
        assert_eq!(initial_size(Some((1000, 700)), None), (1000.0, 700.0));
        assert_eq!(initial_size(None, Some((1280.0, 800.0))), (1280.0, 720.0));
        assert_eq!(initial_size(None, Some((800.0, 500.0))), (960.0, 600.0));
    }
}
