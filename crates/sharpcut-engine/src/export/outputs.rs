use std::fs::OpenOptions;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Length of every part file name, in bytes and in UTF-16 units.
pub const PART_NAME_LEN: usize = 16;

/// Short, so it fits wherever a name of any length was planned.
pub(crate) fn part_name(n: u32) -> String {
    format!("sc-{n:08x}.part")
}

#[derive(Default)]
pub struct OutputSet {
    parts: Vec<(PathBuf, PathBuf)>,
    committed: Vec<PathBuf>,
}

impl OutputSet {
    pub fn new() -> OutputSet {
        OutputSet::default()
    }

    /// Creates an empty, previously unused file next to `final_path`, and its folder when that is missing.
    pub fn part_path(&mut self, final_path: &Path) -> io::Result<PathBuf> {
        if let Some((_, part)) = self.parts.iter().find(|(f, _)| f == final_path) {
            return Ok(part.clone());
        }
        if let Some(dir) = final_path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let seed = nanos ^ std::process::id().rotate_left(16);
        for i in 0..1000 {
            let part = final_path.with_file_name(part_name(seed.wrapping_add(i)));
            match OpenOptions::new().write(true).create_new(true).open(&part) {
                Ok(_) => {
                    self.parts.push((final_path.to_path_buf(), part.clone()));
                    return Ok(part);
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::from(io::ErrorKind::AlreadyExists))
    }

    pub(crate) fn part_of(&self, final_path: &Path) -> Option<&Path> {
        let part = self.parts.iter().find(|(f, _)| f == final_path)?;
        Some(&part.1)
    }

    pub fn commit(&mut self, final_path: &Path, replace: bool) -> io::Result<()> {
        self.commit_to(final_path, final_path, replace)
    }

    /// Commits the part made for `planned` under another name in the same folder.
    pub fn commit_to(&mut self, planned: &Path, to: &Path, replace: bool) -> io::Result<()> {
        let pos = self
            .parts
            .iter()
            .position(|(f, _)| f == planned)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no part registered"))?;
        if replace {
            std::fs::rename(&self.parts[pos].1, to)?;
        } else {
            rename_new(&self.parts[pos].1, to)?;
        }
        self.parts.remove(pos);
        self.committed.push(to.to_path_buf());
        Ok(())
    }

    pub fn discard_all(&mut self) {
        for (_, part) in self.parts.drain(..) {
            let _ = std::fs::remove_file(part);
        }
    }

    pub fn committed(&self) -> &[PathBuf] {
        &self.committed
    }
}

impl Drop for OutputSet {
    fn drop(&mut self) {
        self.discard_all();
    }
}

#[cfg(not(windows))]
fn check_then_rename(from: &Path, to: &Path) -> io::Result<()> {
    if to.symlink_metadata().is_ok() {
        return Err(io::Error::from(io::ErrorKind::AlreadyExists));
    }
    std::fs::rename(from, to)
}

#[cfg(target_os = "macos")]
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c = |p: &Path| {
        CString::new(p.as_os_str().as_bytes())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
    };
    let (f, t) = (c(from)?, c(to)?);
    if unsafe { libc::renamex_np(f.as_ptr(), t.as_ptr(), libc::RENAME_EXCL) } == 0 {
        return Ok(());
    }
    let e = io::Error::last_os_error();
    // Some file systems (exFAT, network shares) lack exclusive rename.
    match e.raw_os_error() {
        Some(libc::ENOTSUP | libc::EINVAL) => check_then_rename(from, to),
        _ => Err(e),
    }
}

#[cfg(windows)]
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
    // Canonical paths are verbatim, which keeps long paths working.
    let wide = |p: &Path| -> io::Result<Vec<u16>> {
        let dir = p.parent().filter(|d| !d.as_os_str().is_empty());
        let full = std::fs::canonicalize(dir.unwrap_or(Path::new(".")))?
            .join(p.file_name().unwrap_or_default());
        Ok(full.as_os_str().encode_wide().chain(Some(0)).collect())
    };
    let (f, t) = (wide(from)?, wide(to)?);
    if unsafe { MoveFileExW(f.as_ptr(), t.as_ptr(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c = |p: &Path| {
        CString::new(p.as_os_str().as_bytes())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
    };
    let (f, t) = (c(from)?, c(to)?);
    // The syscall, not the libc wrapper, which older glibc lacks. A seccomp filter (some sandboxes)
    // can answer EPERM instead of ENOSYS: that is returned as an error, not retried.
    // SAFETY: both pointers are NUL-terminated strings that outlive the call; the flag is a plain integer.
    let done = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            f.as_ptr(),
            libc::AT_FDCWD,
            t.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if done == 0 {
        return Ok(());
    }
    let e = io::Error::last_os_error();
    if noreplace_unsupported(e.raw_os_error()) {
        return check_then_rename(from, to);
    }
    Err(e)
}

/// Some file systems (NFS, FAT) and old kernels lack the flag.
#[cfg(target_os = "linux")]
fn noreplace_unsupported(errno: Option<i32>) -> bool {
    matches!(errno, Some(libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP))
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    check_then_rename(from, to)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn renaming_never_replaces_a_file_or_a_dangling_link() {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join("a"), dir.path().join("b"));
        std::fs::write(&from, "new").unwrap();
        std::fs::write(&to, "old").unwrap();
        let e = rename_new(&from, &to).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(&to).unwrap(), "old");
        assert!(from.exists());

        std::fs::remove_file(&to).unwrap();
        std::os::unix::fs::symlink(dir.path().join("missing"), &to).unwrap();
        let e = rename_new(&from, &to).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        assert!(from.exists());

        std::fs::remove_file(&to).unwrap();
        rename_new(&from, &to).unwrap();
        assert_eq!(std::fs::read_to_string(&to).unwrap(), "new");
        assert!(!from.exists());
    }

    #[test]
    fn a_missing_source_is_an_error_not_a_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let e = rename_new(&dir.path().join("none"), &dir.path().join("b")).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn only_unsupported_errors_fall_back() {
        assert!(noreplace_unsupported(Some(libc::EINVAL)));
        assert!(noreplace_unsupported(Some(libc::ENOSYS)));
        assert!(!noreplace_unsupported(Some(libc::EEXIST)));
        assert!(!noreplace_unsupported(Some(libc::ENOENT)));
        assert!(!noreplace_unsupported(None));
    }
}
