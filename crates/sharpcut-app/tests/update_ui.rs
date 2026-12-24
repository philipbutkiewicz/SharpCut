use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use i_slint_backend_testing::ElementHandle;
use sharpcut_app::bind::update::{
    bind_update, components, licences_dir, open_command, set_opener, show_result,
};
use sharpcut_app::{AppState, MainWindow};
use sharpcut_engine::update::{CheckFailed, Release};
use slint::platform::WindowEvent;
use slint::{ComponentHandle, Model, PhysicalSize, SharedString};

const PAGE: &str = "https://github.com/philipbutkiewicz/SharpCut/releases/tag/v2.1.0";

fn window() -> (MainWindow, Rc<RefCell<Vec<String>>>) {
    thread_local!(static INIT: std::sync::Once = const { std::sync::Once::new() });
    INIT.with(|o| o.call_once(i_slint_backend_testing::init_no_event_loop));
    let win = MainWindow::new().unwrap();
    win.window().set_size(PhysicalSize::new(1000, 700));
    win.show().unwrap();
    bind_update(&win);
    let opened: Rc<RefCell<Vec<String>>> = Rc::default();
    let log = opened.clone();
    set_opener(move |target| log.borrow_mut().push(target.to_string()));
    (win, opened)
}

fn release() -> Result<Option<Release>, CheckFailed> {
    Ok(Some(Release {
        version: "2.1.0".into(),
        notes: "First part\n\nSecond part".into(),
        page: PAGE.into(),
    }))
}

fn state(win: &MainWindow) -> AppState<'_> {
    win.global::<AppState>()
}

fn page(win: &MainWindow) -> String {
    let parts: Vec<SharedString> = state(win).get_text_page().iter().collect();
    parts.join("\n\n")
}

fn toasts(win: &MainWindow) -> Vec<(String, bool)> {
    state(win)
        .get_toasts()
        .iter()
        .map(|t| (t.text.to_string(), t.error))
        .collect()
}

fn click(win: &MainWindow, label: &str) {
    ElementHandle::find_by_accessible_label(win, label)
        .filter(|e| e.size().width > 0.0)
        .last()
        .unwrap_or_else(|| panic!("no element labelled {label:?}"))
        .invoke_accessible_default_action();
}

fn shown(win: &MainWindow, label: &str) -> bool {
    ElementHandle::find_by_accessible_label(win, label).any(|e| e.size().width > 0.0)
}

fn press(win: &MainWindow, text: &str) {
    let text = SharedString::from(text);
    win.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    win.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
}

#[test]
fn a_new_version_shows_its_notes_and_opens_the_download_page() {
    let (win, opened) = window();
    show_result(&win, false, release());
    assert_eq!(state(&win).get_info_dialog(), 3);
    assert_eq!(state(&win).get_update_version(), "2.1.0");
    assert_eq!(page(&win), "First part\n\nSecond part");
    assert!(opened.borrow().is_empty(), "nothing opens by itself");
    click(&win, "Download page");
    assert_eq!(*opened.borrow(), [PAGE]);
    press(&win, "\u{1b}");
    assert_eq!(state(&win).get_info_dialog(), 0);
}

#[test]
fn a_new_version_does_not_cover_another_dialog() {
    let (win, _) = window();
    state(&win).set_info_dialog(2);
    show_result(&win, false, release());
    assert_eq!(state(&win).get_info_dialog(), 2);
    assert_eq!(
        toasts(&win),
        [("SharpCut 2.1.0 is available".to_string(), false)]
    );
}

#[test]
fn only_a_manual_check_reports_nothing_new_or_failure() {
    let (win, _) = window();
    show_result(&win, false, Ok(None));
    show_result(&win, false, Err(CheckFailed));
    assert!(toasts(&win).is_empty());
    show_result(&win, true, Ok(None));
    show_result(&win, true, Err(CheckFailed));
    assert_eq!(
        toasts(&win),
        [
            ("SharpCut is up to date".to_string(), false),
            ("Could not check for updates".to_string(), true),
        ]
    );
    assert_eq!(state(&win).get_info_dialog(), 0);
}

const COPYRIGHT: &str = "Copyright © 2021-2026 Conflagrate";
const PROJECT: &str = "https://github.com/philipbutkiewicz/SharpCut";

#[test]
fn about_shows_the_copyright_only() {
    let (win, _) = window();
    state(&win).set_info_dialog(2);
    assert!(shown(&win, COPYRIGHT));
    assert!(!shown(&win, "GNU GPL v3"));
    assert!(!shown(&win, "Third-party notices"));
    assert!(!shown(&win, "Licenses"));
    assert!(!shown(&win, PROJECT));
}

#[test]
fn the_project_page_is_in_the_help_menu() {
    let (win, opened) = window();
    state(&win).invoke_open_project_page();
    assert_eq!(*opened.borrow(), [PROJECT]);
    let ui =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/ui/main.slint")).unwrap();
    let help = &ui[ui.find("@tr(\"Help\")").unwrap()..];
    let item = &help[help.find("@tr(\"GitHub Page\")").expect("menu item")..];
    assert!(item[..200].contains("AppState.open-project-page()"));
}

fn names(win: &MainWindow) -> Vec<String> {
    state(win)
        .get_license_names()
        .iter()
        .map(Into::into)
        .collect()
}

#[test]
fn the_licenses_window_opens_on_sharpcut() {
    let (win, _) = window();
    state(&win).invoke_show_licenses();
    assert_eq!(state(&win).get_info_dialog(), 4);
    assert_eq!(names(&win)[0], "SharpCut");
    assert_eq!(state(&win).get_license_index(), 0);
    assert!(page(&win).contains("GNU GENERAL PUBLIC LICENSE"));
    // A test binary has no packaged licences folder beside it.
    assert!(!shown(&win, "Open licenses folder"));
}

#[test]
fn choosing_a_component_shows_its_own_licence() {
    let (win, _) = window();
    // Rows that are scrolled away are not found.
    win.window().set_size(PhysicalSize::new(1000, 1000));
    state(&win).invoke_show_licenses();
    for (name, needle) in [
        ("ONNX Runtime", "Copyright (c) Microsoft Corporation"),
        ("FFmpeg", "Most files in FFmpeg"),
        ("Slint", "GPL-3.0-only"),
        ("Lucide icons", "Cole Bemis"),
    ] {
        click(&win, name);
        assert_eq!(names(&win)[state(&win).get_license_index() as usize], name);
        assert!(page(&win).contains(needle), "{name}");
    }
    assert!(!page(&win).contains("GNU GENERAL PUBLIC LICENSE"));
}

#[test]
fn every_component_has_a_real_text() {
    let parts = components(None);
    for wanted in ["SharpCut", "FFmpeg", "ONNX Runtime", "Slint"] {
        assert!(parts.iter().any(|(n, _)| *n == wanted), "{wanted}");
    }
    #[cfg(target_os = "macos")]
    for wanted in [
        "x264",
        "x265",
        "SVT-AV1",
        "libvpx",
        "dav1d",
        "zimg",
        "LAME",
        "Opus",
        "libvorbis",
        "libogg",
    ] {
        assert!(parts.iter().any(|(n, _)| *n == wanted), "{wanted}");
    }
    let ships_dawn = cfg!(all(target_os = "linux", target_arch = "x86_64"));
    for wanted in ["Dawn", "Abseil", "SPIRV-Headers", "Vulkan-Headers"] {
        let listed = parts.iter().any(|(n, _)| *n == wanted);
        assert_eq!(listed, ships_dawn, "{wanted}");
    }
    for (name, text) in &parts {
        assert!(text.len() > 300, "{name}");
        assert!(!text.contains('\r'), "{name}");
    }
}

#[test]
fn a_package_adds_the_rust_crates_and_the_source_offer() {
    assert!(components(None).iter().all(|(n, _)| *n != "Rust crates"));
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("RUST-CRATES.txt"), "serde 1\r\n\r\nMIT").unwrap();
    std::fs::write(dir.path().join("SOURCE.txt"), "Written offer").unwrap();
    let parts = components(Some(dir.path()));
    let text = |name| &parts.iter().find(|(n, _)| *n == name).unwrap().1;
    assert_eq!(text("Rust crates"), "serde 1\n\nMIT");
    assert!(text("SharpCut").contains("Written offer"));
}

#[test]
fn help_offers_the_licenses() {
    let ui =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/ui/main.slint")).unwrap();
    let help = &ui[ui.find("title: @tr(\"Help\");").unwrap()..];
    let item = &help[help.find("@tr(\"Licenses\")").expect("menu item")..];
    assert!(item[..200].contains("root.choose(DialogId.licenses)"));
}

#[test]
fn the_licences_folder_is_found_in_both_package_layouts() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mac = root.join("SharpCut.app/Contents/MacOS/SharpCut");
    let windows = root.join("win/SharpCut.exe");
    assert_eq!(licences_dir(&mac), None);
    for folder in ["SharpCut.app/Contents/Resources/licenses", "win/licenses"] {
        std::fs::create_dir_all(root.join(folder)).unwrap();
        std::fs::write(root.join(folder).join("LICENSE.txt"), "").unwrap();
    }
    std::fs::create_dir_all(mac.parent().unwrap()).unwrap();
    let found = licences_dir(&mac).unwrap();
    assert!(found.ends_with("Resources/licenses"), "{found:?}");
    assert_eq!(licences_dir(&windows), Some(root.join("win/licenses")));
}

#[test]
fn links_go_to_the_system_opener() {
    let command = open_command(PAGE);
    let program = command.get_program().to_str().unwrap();
    assert!(["open", "explorer", "xdg-open"].contains(&program));
    assert_eq!(command.get_args().collect::<Vec<_>>(), [PAGE]);
}

#[test]
fn both_packages_carry_the_licence_and_the_notices() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for script in ["scripts/package-macos.sh", "scripts/win-package.ps1"] {
        let text = std::fs::read_to_string(root.join(script)).unwrap();
        for needle in ["LICENSE.txt", "THIRD_PARTY.md", "RUST-CRATES.txt"] {
            assert!(text.contains(needle), "{script}: {needle}");
        }
    }
}

#[test]
fn help_offers_the_check() {
    let ui =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/ui/main.slint")).unwrap();
    let help = &ui[ui.find("title: @tr(\"Help\");").unwrap()..];
    let item = &help[help.find("@tr(\"Check for Updates\")").expect("menu item")..];
    assert!(
        item[..item.find("MenuItem").unwrap_or(item.len())]
            .contains("root.choose(DialogId.update)")
    );
}

#[test]
fn product_metadata_names_conflagrate() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let read = |file: &str| std::fs::read_to_string(root.join(file)).unwrap();
    assert_eq!(env!("CARGO_PKG_AUTHORS"), "Conflagrate");
    assert_eq!(env!("CARGO_PKG_REPOSITORY"), PROJECT);
    for file in [
        "crates/sharpcut-app/build.rs",
        "packaging/macos/Info.plist",
        "packaging/windows/SharpCut.iss",
        "packaging/SOURCE.txt",
        "README.md",
        "NOTICE",
    ] {
        assert!(read(file).contains(COPYRIGHT), "{file}");
    }
    assert!(read("crates/sharpcut-app/build.rs").contains(r#""CompanyName", "Conflagrate""#));
}
