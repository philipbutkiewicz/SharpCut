use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use i_slint_backend_testing::ElementHandle;
use sharpcut_app::bind::update::{
    bind_update, components, licence, licences_dir, open_command, set_licences_dir, set_opener,
    show_result,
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
    assert!(!shown(&win, "Open licenses folder"));
}

#[test]
fn choosing_a_component_shows_its_own_licence() {
    let (win, _) = window();
    win.window().set_size(PhysicalSize::new(1000, 1600));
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
fn a_build_without_a_package_lists_what_is_part_of_it() {
    let names = components(None);
    let mut expected = vec!["SharpCut", "FFmpeg", "ONNX Runtime"];
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        expected.extend(["Dawn", "Abseil", "SPIRV-Headers", "Vulkan-Headers"]);
    }
    expected.extend(["Slint", "Lucide icons"]);
    assert_eq!(names, expected);
    for name in &names {
        let text = licence(None, name);
        assert!(text.len() > 300, "{name}");
        assert!(!text.contains('\r'), "{name}");
    }
}

fn package(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let common = [
        ("THIRD_PARTY.md", "Third party"),
        ("LIBRARY-SOURCES.txt", "x264 r1\n  source: here"),
        ("RUST-CRATES.txt", "serde 1\r\n\r\nMIT"),
        ("SOURCE.txt", "Written offer"),
        ("ffmpeg/LICENSE.md", "FFmpeg of the package"),
        ("x264/COPYING", "x264 text"),
    ];
    for (name, text) in common.iter().chain(files) {
        let file = dir.path().join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }
    dir
}

#[test]
fn the_window_lists_what_each_package_has() {
    let macos = package(&[
        ("libomp/LICENSE.TXT", "libomp text"),
        ("moltenvk/LICENSE", "MoltenVK text"),
    ]);
    let windows_x64 = package(&[
        ("libvpl/LICENSE", "libvpl text"),
        ("gcc-runtime/copyright", "GCC text"),
    ]);
    let windows_arm64 = package(&[
        ("llvm-runtime/openmp/LICENSE.TXT", "openmp text"),
        ("llvm-runtime/libcxx/LICENSE.TXT", "libcxx text"),
    ]);
    let linux_x64 = package(&[
        ("copyright", "All texts again"),
        ("libgomp1/copyright", "libgomp text"),
        ("libvpl/LICENSE", "libvpl text"),
        ("dawn/dawn.txt", "Dawn text"),
    ]);
    let linux_arm64 = package(&[("libgomp1/copyright", "libgomp text")]);
    for (package, libraries) in [
        (macos, vec!["libomp", "moltenvk", "x264"]),
        (windows_x64, vec!["gcc-runtime", "libvpl", "x264"]),
        (windows_arm64, vec!["llvm-runtime", "x264"]),
        (linux_x64, vec!["libgomp1", "libvpl", "x264", "dawn"]),
        (linux_arm64, vec!["libgomp1", "x264"]),
    ] {
        let (win, opened) = window();
        win.window().set_size(PhysicalSize::new(1000, 1600));
        set_licences_dir(package.path());
        bind_update(&win);
        state(&win).invoke_show_licenses();
        let (dawn, ffmpeg): (Vec<_>, Vec<_>) = libraries.iter().partition(|l| **l == "dawn");
        let expected = [
            vec!["SharpCut", "FFmpeg"],
            ffmpeg,
            vec!["ONNX Runtime"],
            dawn,
            vec!["Slint", "Rust crates", "Lucide icons"],
        ];
        assert_eq!(names(&win), expected.concat());
        for library in libraries {
            click(&win, library);
            let index = state(&win).get_license_index() as usize;
            assert_eq!(names(&win)[index], library);
            assert!(page(&win).contains("text"), "{library}: {}", page(&win));
        }
        click(&win, "Open licenses folder");
        assert_eq!(*opened.borrow(), [package.path().to_str().unwrap()]);
    }
}

#[test]
fn a_package_adds_its_sources_and_the_rust_crates() {
    let dir = package(&[]);
    let text = |name| licence(Some(dir.path()), name);
    assert!(text("SharpCut").contains("GNU GENERAL PUBLIC LICENSE"));
    assert!(text("SharpCut").ends_with("Written offer"));
    assert_eq!(
        text("FFmpeg"),
        "FFmpeg of the package\n\nx264 r1\n  source: here"
    );
    assert_eq!(text("Rust crates"), "serde 1\n\nMIT");
}

#[test]
fn a_component_shows_all_its_texts_once() {
    let dir = package(&[
        ("rsvg/crates/a-1/LICENSE", "MIT"),
        ("rsvg/crates/b-2/LICENSE", "MIT"),
        ("rsvg/COPYING", "LGPL"),
        ("one/COPYING", ""),
    ]);
    std::fs::write(dir.path().join("one/COPYING"), b"\xa9 \x93Alone\x94").unwrap();
    assert_eq!(
        licence(Some(dir.path()), "one"),
        "\u{a9} \u{201c}Alone\u{201d}"
    );
    assert_eq!(
        licence(Some(dir.path()), "rsvg"),
        "COPYING:\n\nLGPL\n\ncrates/a-1/LICENSE, crates/b-2/LICENSE:\n\nMIT"
    );
}

#[test]
fn headers_and_web_pages_show_as_plain_text() {
    let dir = package(&[
        ("nv/api.h", "/* MIT */\n\n#ifndef API\nint x;"),
        (
            "rust/page.html",
            "<h1 id=\"a\">Rust</h1>\n<pre>&#60;me@x&#62; &amp;lt;</pre>",
        ),
    ]);
    assert_eq!(licence(Some(dir.path()), "nv"), "/* MIT */\n");
    assert_eq!(licence(Some(dir.path()), "rust"), "Rust\n<me@x> &lt;");
}

#[test]
fn help_offers_the_licenses() {
    let ui =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/ui/main.slint")).unwrap();
    let help = &ui[ui.find("title: @tr(\"Help\");").unwrap()..];
    let item = &help[help.find("@tr(\"Licenses\")").expect("menu item")..];
    assert!(item[..200].contains("root.choose(DialogId.licenses)"));
}

fn script(name: &str) -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts");
    std::fs::read_to_string(root.join(name)).unwrap()
}

fn installed(root: &Path, program: &str, licences: &str, files: &[&str]) -> std::path::PathBuf {
    let program = root.join(program);
    std::fs::create_dir_all(program.parent().unwrap()).unwrap();
    std::fs::create_dir_all(root.join(licences)).unwrap();
    for file in files {
        std::fs::write(root.join(licences).join(file), "").unwrap();
    }
    program
}

#[test]
fn the_licences_folder_of_the_windows_package_is_found() {
    let text = script("win-package.ps1");
    assert!(text.contains(r#"Test-Path "$ffmpeg\licenses\LIBRARY-SOURCES.txt""#));
    assert!(text.contains(r#"Copy-Item $app "$stage\SharpCut.exe""#));
    let mut files = Vec::new();
    for line in text.lines().filter(|l| l.ends_with(r#""$stage\licenses""#)) {
        let sources = line.split('"').filter(|part| part.contains('\\'));
        let names = sources.map(|path| path.rsplit('\\').next().unwrap());
        files.extend(names.filter(|name| name.contains('.')));
        if line.contains(r"$ffmpeg\licenses\*") {
            files.push("LIBRARY-SOURCES.txt");
        }
    }
    assert!(files.contains(&"RUST-CRATES.txt"), "{files:?}");
    let dir = tempfile::tempdir().unwrap();
    let program = installed(dir.path(), "SharpCut.exe", "licenses", &files);
    assert_eq!(licences_dir(&program), Some(dir.path().join("licenses")));
}

#[test]
fn the_licences_folder_of_the_macos_package_is_found() {
    let text = script("package-macos.sh");
    assert!(text.contains("RES=$APP/Contents/Resources\n"));
    assert!(text.contains(r#"bundle-dylibs.py" "$APP" "$RES/licenses""#));
    let bundle = script("bundle-dylibs.py");
    assert!(bundle.contains(r#"copytree(prefix / "licenses", licences"#));
    assert!(bundle.contains(r#"(licences / "LIBRARY-SOURCES.txt").write_text"#));
    let dir = tempfile::tempdir().unwrap();
    let program = installed(
        dir.path(),
        "Contents/MacOS/SharpCut",
        "Contents/Resources/licenses",
        &["LIBRARY-SOURCES.txt"],
    );
    let found = licences_dir(&program).unwrap();
    assert!(found.ends_with("Resources/licenses"), "{found:?}");
}

#[cfg(unix)]
#[test]
fn the_licences_folder_of_the_linux_packages_is_found() {
    let text = script("package-linux.sh");
    let link = "../../share/doc/sharpcut";
    assert!(text.contains("APP=$TREE/usr/lib/sharpcut\n"));
    assert!(text.contains("DOC=$TREE/usr/share/doc/sharpcut\n"));
    assert!(text.contains(&format!(r#"ln -s {link} "$APP/licenses""#)));
    let bundle = script("bundle-libs-linux.py");
    assert!(bundle.contains(r#"copytree(prefix / "licenses", licences"#));
    assert!(bundle.contains(r#"open(licences / "LIBRARY-SOURCES.txt", "a")"#));
    let dir = tempfile::tempdir().unwrap();
    let program = installed(
        dir.path(),
        "usr/lib/sharpcut/sharpcut",
        "usr/share/doc/sharpcut",
        &["LIBRARY-SOURCES.txt"],
    );
    let folder = dir.path().join("usr/lib/sharpcut/licenses");
    std::os::unix::fs::symlink(link, &folder).unwrap();
    assert_eq!(licences_dir(&program), Some(folder));
}

#[test]
fn a_program_outside_a_package_has_no_licences_folder() {
    let dir = tempfile::tempdir().unwrap();
    let program = installed(dir.path(), "SharpCut", "licenses", &[]);
    assert_eq!(licences_dir(&program), None);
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
