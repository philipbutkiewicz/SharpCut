use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

use sharpcut_engine::settings::Settings;
use sharpcut_engine::update::{CheckFailed, RELEASES_API, Release, check, claim_daily};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use super::state;
use super::status::toast;
use crate::MainWindow;

const GPL: &str = include_str!("../../../../LICENSE");
const NOTICE: &str = include_str!("../../../../NOTICE");
const PROJECT_PAGE: &str = "https://github.com/philipbutkiewicz/SharpCut";

macro_rules! bundled {
    ($file:literal) => {
        include_str!(concat!("../../assets/licenses/", $file))
    };
}

// Linked into the FFmpeg libraries by scripts/build-ffmpeg-macos.sh.
#[cfg(not(windows))]
const FFMPEG_LIBRARIES: &[(&str, &str)] = &[
    ("x264", bundled!("x264.txt")),
    ("x265", bundled!("x265.txt")),
    ("SVT-AV1", bundled!("svt-av1.txt")),
    ("libvpx", bundled!("libvpx.txt")),
    ("dav1d", bundled!("dav1d.txt")),
    ("zimg", bundled!("zimg.txt")),
    ("LAME", bundled!("lame.txt")),
    ("Opus", bundled!("opus.txt")),
    ("libvorbis", bundled!("libvorbis.txt")),
    ("libogg", bundled!("libogg.txt")),
];
#[cfg(windows)]
const FFMPEG_LIBRARIES: &[(&str, &str)] = &[(
    "FFmpeg libraries",
    include_str!("../../../../packaging/windows/FFMPEG-STATIC-LICENSES.txt"),
)];

// Beside the program for detection on the GPU, see packaging/linux/dawn.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const GPU_DETECTION: &[(&str, &str)] = &[
    (
        "Dawn",
        include_str!("../../../../packaging/linux/dawn/licenses/dawn.txt"),
    ),
    (
        "Abseil",
        include_str!("../../../../packaging/linux/dawn/licenses/abseil-cpp.txt"),
    ),
    (
        "SPIRV-Headers",
        include_str!("../../../../packaging/linux/dawn/licenses/spirv-headers.txt"),
    ),
    (
        "Vulkan-Headers",
        include_str!("../../../../packaging/linux/dawn/licenses/vulkan-headers.txt"),
    ),
];
#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
const GPU_DETECTION: &[(&str, &str)] = &[];

type Opener = Box<dyn Fn(&str)>;

thread_local! {
    static SOURCE: RefCell<String> = RefCell::new(RELEASES_API.to_string());
    static OPENER: RefCell<Opener> = RefCell::new(Box::new(open));
    static DOWNLOAD_PAGE: RefCell<String> = RefCell::default();
    static COMPONENTS: RefCell<Vec<(&'static str, String)>> = RefCell::default();
}

/// Tests point this at a local server.
pub fn set_source(url: &str) {
    SOURCE.set(url.to_string());
}

pub fn set_opener(opener: impl Fn(&str) + 'static) {
    OPENER.set(Box::new(opener));
}

pub fn open_command(target: &str) -> Command {
    #[cfg(target_os = "macos")]
    let program = "open";
    #[cfg(windows)]
    let program = "explorer";
    #[cfg(not(any(target_os = "macos", windows)))]
    let program = "xdg-open";
    let mut command = Command::new(program);
    command.arg(target);
    command
}

fn open(target: &str) {
    if let Ok(mut child) = open_command(target).spawn() {
        std::thread::spawn(move || child.wait());
    }
}

/// The licences folder of a packaged app, if `exe` is in one.
pub fn licences_dir(exe: &Path) -> Option<PathBuf> {
    let folder = exe.parent()?;
    let mac = folder.parent().map(|p| p.join("Resources/licenses"));
    [Some(folder.join("licenses")), mac]
        .into_iter()
        .flatten()
        .find(|d| d.join("LICENSE.txt").is_file())
}

fn own_licences_dir() -> Option<PathBuf> {
    licences_dir(&std::env::current_exe().ok()?)
}

/// Name and licence text of everything shipped. `folder` is the package's licences folder,
/// which holds what only the build knows.
pub fn components(folder: Option<&Path>) -> Vec<(&'static str, String)> {
    let packaged = |file: &str| std::fs::read_to_string(folder?.join(file)).ok();
    let with = |mut text: String, file: &str| {
        if let Some(more) = packaged(file) {
            text = format!("{text}\n\n{more}");
        }
        text
    };
    let mut parts = vec![
        ("SharpCut", with(format!("{NOTICE}\n\n{GPL}"), "SOURCE.txt")),
        (
            "FFmpeg",
            with(bundled!("ffmpeg.txt").into(), "LIBRARY-SOURCES.txt"),
        ),
    ];
    parts.extend(FFMPEG_LIBRARIES.iter().map(|(n, t)| (*n, t.to_string())));
    parts.push(("ONNX Runtime", bundled!("onnxruntime.txt").into()));
    parts.extend(GPU_DETECTION.iter().map(|(n, t)| (*n, t.to_string())));
    parts.push((
        "Slint",
        format!("Slint is used under GPL-3.0-only.\n\n{GPL}"),
    ));
    if let Some(crates) = packaged("RUST-CRATES.txt") {
        parts.push(("Rust crates", crates));
    }
    parts.push(("Lucide icons", bundled!("lucide.txt").into()));
    for (_, text) in &mut parts {
        *text = text.replace('\r', "");
    }
    parts
}

fn select_license(win: &MainWindow, index: i32) {
    let text =
        COMPONENTS.with_borrow(|c| c.get(usize::try_from(index).ok()?).map(|(_, t)| t.clone()));
    if let Some(text) = text {
        state(win).set_license_index(index);
        set_page(win, &text);
    }
}

fn set_page(win: &MainWindow, text: &str) {
    let paragraphs: Vec<SharedString> = text
        .split("\n\n")
        .map(|p| p.trim_matches('\n'))
        .filter(|p| !p.is_empty())
        .map(SharedString::from)
        .collect();
    state(win).set_text_page(ModelRc::new(VecModel::from(paragraphs)));
}

/// Only a check asked for by hand reports that there is nothing to show.
pub fn show_result(win: &MainWindow, manual: bool, result: Result<Option<Release>, CheckFailed>) {
    let s = state(win);
    match result {
        Ok(Some(release)) => {
            s.set_update_version(release.version.into());
            DOWNLOAD_PAGE.set(release.page);
            // Never over a dialog the user is working in.
            if s.get_modal_open() && s.get_info_dialog() != 3 {
                toast(win, |win| state(win).get_update_available_text(), false);
            } else {
                set_page(win, &release.notes);
                s.set_info_dialog(3);
            }
        }
        Ok(None) if manual => toast(win, |win| state(win).get_update_current_text(), false),
        Err(CheckFailed) if manual => toast(win, |win| state(win).get_update_failed_text(), true),
        _ => {}
    }
}

fn start_check(win: &MainWindow, manual: bool) {
    let url = SOURCE.with_borrow(String::clone);
    let weak = win.as_weak();
    std::thread::spawn(move || {
        let result = check(&url, env!("CARGO_PKG_VERSION"));
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(win) = weak.upgrade() {
                show_result(&win, manual, result);
            }
        });
    });
}

/// The check at start: unless turned off, and at most daily.
pub fn on_start(win: &MainWindow, settings: &Settings, config: &Path) {
    if settings.check_for_updates && claim_daily(&config.join("update-check"), SystemTime::now()) {
        start_check(win, false);
    }
}

pub fn bind_update(win: &MainWindow) {
    let s = state(win);
    s.set_has_licenses_folder(own_licences_dir().is_some());
    let weak = win.as_weak();
    s.on_check_for_updates(move || {
        if let Some(win) = weak.upgrade() {
            start_check(&win, true);
        }
    });
    s.on_open_download_page(|| {
        let page = DOWNLOAD_PAGE.with_borrow(String::clone);
        if !page.is_empty() {
            OPENER.with_borrow(|open| open(&page));
        }
    });
    let weak = win.as_weak();
    s.on_show_licenses(move || {
        if let Some(win) = weak.upgrade() {
            let parts = components(own_licences_dir().as_deref());
            let names: Vec<SharedString> = parts.iter().map(|(n, _)| (*n).into()).collect();
            COMPONENTS.set(parts);
            state(&win).set_license_names(ModelRc::new(VecModel::from(names)));
            select_license(&win, 0);
            state(&win).set_info_dialog(4);
        }
    });
    let weak = win.as_weak();
    s.on_select_license(move |index| {
        if let Some(win) = weak.upgrade() {
            select_license(&win, index);
        }
    });
    s.on_open_project_page(|| OPENER.with_borrow(|open| open(PROJECT_PAGE)));
    s.on_open_licenses_folder(|| {
        if let Some(dir) = own_licences_dir() {
            OPENER.with_borrow(|open| open(&dir.to_string_lossy()));
        }
    });
}
