use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Unique, so two writers of one file cannot truncate or rename each other's.
fn temp_path(path: &Path) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{:x}-{n:x}.tmp", std::process::id()));
    path.with_file_name(name)
}

/// Numbered from 2.
pub(crate) fn free_name(path: &Path, suffix: &str) -> PathBuf {
    (1..)
        .map(|n| {
            let mut name = path.as_os_str().to_os_string();
            name.push(suffix);
            if n > 1 {
                name.push(n.to_string());
            }
            PathBuf::from(name)
        })
        .find(|p| !p.exists())
        .expect("an unused name")
}

pub fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    atomic_write_with_hook(path, bytes, || Ok(()))
}

/// A failing `before_rename` leaves the temp file, as a crash would, and the target untouched.
pub fn atomic_write_with_hook(
    path: &Path,
    bytes: &[u8],
    before_rename: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    atomic_write_checked(path, bytes, before_rename, || Ok(()))
}

/// `check` runs directly before the rename; a failing one leaves nothing behind.
pub(crate) fn atomic_write_checked(
    path: &Path,
    bytes: &[u8],
    before_rename: impl FnOnce() -> io::Result<()>,
    check: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let tmp = temp_path(path);
    let written = (|| {
        let mut f = File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()
    })();
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    before_rename()?;
    if let Err(e) = check().and_then(|()| fs::rename(&tmp, path)) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    // Windows has no directory fsync; the rename is already atomic there.
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        let dir = if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        };
        if let Ok(d) = File::open(dir) {
            let _ = d.sync_all();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_writers_do_not_share_a_temp_file() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a");
        atomic_write_with_hook(&p, b"first", || {
            atomic_write(&p, b"second")?;
            assert_eq!(fs::read(&p)?, b"second");
            Ok(())
        })
        .unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"first");
        assert_eq!(fs::read_dir(d.path()).unwrap().count(), 1);
    }

    #[test]
    fn replaces_content() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a");
        atomic_write(&p, b"one").unwrap();
        atomic_write(&p, b"two").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"two");
        assert_eq!(fs::read_dir(d.path()).unwrap().count(), 1);
    }

    #[test]
    fn hook_failure_keeps_old_content() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a");
        atomic_write(&p, b"one").unwrap();
        assert!(atomic_write_with_hook(&p, b"two", || Err(io::Error::other("x"))).is_err());
        assert_eq!(fs::read(&p).unwrap(), b"one");
    }
}
