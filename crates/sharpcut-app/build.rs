use std::path::{Path, PathBuf};
use std::time::SystemTime;

use slint_build::{CompilerConfiguration, DefaultTranslationContext};

// Slint looks for `<dir>/<lang>/LC_MESSAGES/<crate>.po`; the catalogs live flat in i18n/.
// slint-build watches the copies and their folders: with the time of this run on them, they
// would build the app again at the next one. So they keep the time of the catalog.
fn bundle_dir() -> PathBuf {
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("i18n");
    let src = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("../../i18n");
    let mut newest = None;
    for lang in ["en", "de", "es", "fr", "it", "ja", "ko", "pl", "zh-Hans"] {
        let dir = out.join(lang).join("LC_MESSAGES");
        std::fs::create_dir_all(&dir).unwrap();
        let po = src.join(format!("{lang}.po"));
        println!("cargo:rerun-if-changed={}", po.display());
        let copy = dir.join("sharpcut-app.po");
        std::fs::write(&copy, std::fs::read(&po).unwrap()).unwrap();
        let time = std::fs::metadata(&po).unwrap().modified().unwrap();
        // Where a time cannot be set the build only takes longer.
        if let Ok(copy) = std::fs::File::options().write(true).open(&copy) {
            let _ = copy.set_modified(time);
        }
        for dir in [&dir, &out.join(lang)] {
            keep_time(dir, time);
        }
        newest = newest.max(Some(time));
    }
    if let Some(time) = newest {
        keep_time(&out, time);
    }
    out
}

/// Windows does not open a folder like this, and leaves it at that.
fn keep_time(dir: &Path, time: SystemTime) {
    if let Ok(dir) = std::fs::File::open(dir) {
        let _ = dir.set_modified(time);
    }
}

// Icon and version of the .exe, compiled with the Windows SDK's rc.exe.
fn windows_resource() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let icon =
        PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("assets/icon.ico");
    let version = std::env::var("CARGO_PKG_VERSION").unwrap();
    let numbers = version.replace('.', ",");
    let rc = out.join("app.rc");
    let res = out.join("app.res");
    let script = format!(
        r#"#pragma code_page(65001)
1 ICON "{icon}"
1 VERSIONINFO
FILEVERSION {numbers},0
PRODUCTVERSION {numbers},0
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904b0"
    BEGIN
      VALUE "CompanyName", "Conflagrate"
      VALUE "FileDescription", "SharpCut"
      VALUE "ProductName", "SharpCut"
      VALUE "FileVersion", "{version}"
      VALUE "ProductVersion", "{version}"
      VALUE "LegalCopyright", "Copyright © 2021-2026 Conflagrate"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#,
        icon = icon.display().to_string().replace('\\', "/"),
    );
    std::fs::write(&rc, script).unwrap();
    println!("cargo:rerun-if-changed={}", icon.display());
    match std::process::Command::new("rc.exe")
        .arg("/nologo")
        .arg("/fo")
        .args([&res, &rc])
        .status()
    {
        Ok(status) if status.success() => {
            println!("cargo:rustc-link-arg-bins={}", res.display());
        }
        _ => println!("cargo:warning=rc.exe unavailable: the .exe has no icon"),
    }
}

fn main() {
    windows_resource();
    // Debug info lets the UI tests find elements by accessible label.
    let config = CompilerConfiguration::new()
        .with_debug_info(true)
        .with_bundled_translations(bundle_dir())
        .with_default_translation_context(DefaultTranslationContext::None);
    slint_build::compile_with_config("ui/main.slint", config).unwrap();
}
