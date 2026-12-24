//! Directories that live as long as the test process.

use std::path::PathBuf;
use std::sync::OnceLock;

static ROOT: OnceLock<PathBuf> = OnceLock::new();

extern "C" fn remove() {
    if let Some(root) = ROOT.get() {
        let _ = std::fs::remove_dir_all(root);
    }
}

/// Use this, never a `static TempDir`: statics are not dropped, so that leaks.
pub fn process_dir(name: &str) -> PathBuf {
    let root = ROOT.get_or_init(|| {
        // SAFETY: `remove` only reads an initialized static and deletes files.
        unsafe { libc::atexit(remove) };
        crate::r#gen::make_dir().keep()
    });
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).expect("create test dir");
    dir
}

/// Disk images for tests. macOS says "Resource busy" now and then: asked again, it goes.
#[cfg(target_os = "macos")]
pub fn hdiutil(args: &[&str]) {
    for tries in 1.. {
        let out = std::process::Command::new("hdiutil")
            .args(args)
            .output()
            .unwrap();
        if out.status.success() {
            return;
        }
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(
            said.contains("Resource busy") && tries < 20,
            "hdiutil {args:?}: {said}"
        );
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    #[test]
    fn the_directory_is_gone_when_the_process_ends() {
        const CHILD: &str = "SHARPCUT_PROCESS_DIR_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let dir = super::process_dir("a");
            std::fs::write(dir.join("file"), b"x").unwrap();
            println!("dir={}", dir.display());
            return;
        }
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture"])
            .arg("scratch::tests::the_directory_is_gone_when_the_process_ends")
            .env(CHILD, "1")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        let dir = text.split("dir=").nth(1).and_then(|t| t.lines().next());
        let dir = std::path::Path::new(dir.expect("the child prints its directory"));
        assert!(!dir.exists(), "{} was left behind", dir.display());
    }
}
