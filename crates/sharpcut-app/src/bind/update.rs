use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

use sharpcut_engine::settings::Settings;
use sharpcut_engine::update::{CheckFailed, RELEASES_API, Release, check, claim_daily};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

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

// Beside the program, for detection on the GPU; see packaging/linux/dawn.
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
    static LICENCES: RefCell<Option<PathBuf>> = RefCell::new(own_licences_dir());
}

pub fn set_source(url: &str) {
    SOURCE.set(url.to_string());
}

pub fn set_opener(opener: impl Fn(&str) + 'static) {
    OPENER.set(Box::new(opener));
}

pub fn set_licences_dir(folder: &Path) {
    LICENCES.set(Some(folder.to_path_buf()));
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

pub fn licences_dir(exe: &Path) -> Option<PathBuf> {
    let folder = exe.parent()?;
    let mac = folder.parent().map(|p| p.join("Resources/licenses"));
    [Some(folder.join("licenses")), mac]
        .into_iter()
        .flatten()
        .find(|d| d.join("LIBRARY-SOURCES.txt").is_file())
}

fn own_licences_dir() -> Option<PathBuf> {
    licences_dir(&std::env::current_exe().ok()?)
}

pub fn components(folder: Option<&Path>) -> Vec<String> {
    let mut packaged: Vec<String> = folder
        .and_then(|f| std::fs::read_dir(f).ok())
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name != "ffmpeg")
        .collect();
    packaged.sort_by_key(|name| name.to_lowercase());
    let (dawn, libraries): (Vec<_>, Vec<_>) = packaged.into_iter().partition(|n| n == "dawn");
    let mut names = vec!["SharpCut".to_string(), "FFmpeg".into()];
    names.extend(libraries);
    names.push("ONNX Runtime".into());
    names.extend(dawn);
    if folder.is_none() {
        names.extend(GPU_DETECTION.iter().map(|(name, _)| name.to_string()));
    }
    names.push("Slint".into());
    if folder.is_some_and(|f| f.join("RUST-CRATES.txt").is_file()) {
        names.push("Rust crates".into());
    }
    names.push("Lucide icons".into());
    names
}

pub fn licence(folder: Option<&Path>, name: &str) -> String {
    let packaged = |entry: &str| {
        folder
            .map(|f| folder_text(&f.join(entry)))
            .filter(|text| !text.is_empty())
    };
    let file = |file: &str| folder.and_then(|f| read(&f.join(file)));
    let parts = match name {
        "SharpCut" => vec![Some(format!("{NOTICE}\n\n{GPL}")), file("SOURCE.txt")],
        "FFmpeg" => vec![
            packaged("ffmpeg").or_else(|| Some(bundled!("ffmpeg.txt").into())),
            file("LIBRARY-SOURCES.txt"),
        ],
        "ONNX Runtime" => vec![Some(bundled!("onnxruntime.txt").into())],
        "Slint" => vec![Some(format!("Slint is used under GPL-3.0-only.\n\n{GPL}"))],
        "Rust crates" => vec![file("RUST-CRATES.txt")],
        "Lucide icons" => vec![Some(bundled!("lucide.txt").into())],
        _ => {
            let built_in = GPU_DETECTION.iter().find(|(n, _)| *n == name);
            vec![packaged(name).or_else(|| built_in.map(|(_, text)| text.to_string()))]
        }
    };
    let parts: Vec<String> = parts.into_iter().flatten().collect();
    parts.join("\n\n").replace('\r', "")
}

fn folder_text(folder: &Path) -> String {
    let mut files = Vec::new();
    let mut folders = vec![folder.to_path_buf()];
    while let Some(next) = folders.pop() {
        for entry in std::fs::read_dir(next).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                folders.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files.sort_by_key(|file| (file.components().count(), file.clone()));
    let mut texts: Vec<(String, Vec<String>)> = Vec::new();
    for file in files {
        let Some(text) = read(&file) else { continue };
        let name = file.strip_prefix(folder).unwrap_or(&file);
        let name = name.to_string_lossy().replace('\\', "/");
        match texts.iter_mut().find(|(t, _)| *t == text) {
            Some((_, names)) => names.push(name),
            None => texts.push((text, vec![name])),
        }
    }
    if let [(text, _)] = &texts[..] {
        return text.clone();
    }
    let titled = texts
        .iter()
        .map(|(text, names)| format!("{}:\n\n{text}", names.join(", ")));
    titled.collect::<Vec<_>>().join("\n\n")
}

fn read(file: &Path) -> Option<String> {
    let bytes = std::fs::read(file).ok()?;
    let text = String::from_utf8(bytes).unwrap_or_else(|e| from_windows_1252(e.as_bytes()));
    Some(match file.extension().and_then(|e| e.to_str()) {
        Some("html") => without_markup(&text),
        // Some libraries state their licence only at the top of a header.
        Some("h") => {
            let notice = text.lines().take_while(|line| !line.starts_with('#'));
            notice.collect::<Vec<_>>().join("\n")
        }
        _ => text,
    })
}

/// The quotes and dashes of Windows-1252; the rest as Latin-1.
fn from_windows_1252(bytes: &[u8]) -> String {
    let character = |byte: &u8| match byte {
        0x91 => '\u{2018}',
        0x92 => '\u{2019}',
        0x93 => '\u{201c}',
        0x94 => '\u{201d}',
        0x96 => '\u{2013}',
        0x97 => '\u{2014}',
        _ => char::from(*byte),
    };
    bytes.iter().map(character).collect()
}

fn without_markup(html: &str) -> String {
    let mut text = String::new();
    for part in html.split('<') {
        text.push_str(part.split_once('>').map_or(part, |(_, rest)| rest));
    }
    for (entity, character) in [
        ("&#34;", "\""),
        ("&#39;", "'"),
        ("&#60;", "<"),
        ("&#62;", ">"),
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&amp;", "&"),
    ] {
        text = text.replace(entity, character);
    }
    let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    lines.join("\n")
}

fn select_license(win: &MainWindow, index: i32) {
    let names = state(win).get_license_names();
    let name = usize::try_from(index).ok().and_then(|i| names.row_data(i));
    if let Some(name) = name {
        state(win).set_license_index(index);
        set_page(
            win,
            &LICENCES.with_borrow(|folder| licence(folder.as_deref(), &name)),
        );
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

/// At most daily, unless turned off.
pub fn on_start(win: &MainWindow, settings: &Settings, config: &Path) {
    if settings.check_for_updates && claim_daily(&config.join("update-check"), SystemTime::now()) {
        start_check(win, false);
    }
}

pub fn bind_update(win: &MainWindow) {
    let s = state(win);
    s.set_has_licenses_folder(LICENCES.with_borrow(Option::is_some));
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
            let names = LICENCES.with_borrow(|folder| components(folder.as_deref()));
            let names: Vec<SharedString> = names.iter().map(Into::into).collect();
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
        if let Some(dir) = LICENCES.with_borrow(Option::clone) {
            OPENER.with_borrow(|open| open(&dir.to_string_lossy()));
        }
    });
}
