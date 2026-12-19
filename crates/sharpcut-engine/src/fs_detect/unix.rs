use std::ffi::CStr;
use std::io;
use std::path::{Path, PathBuf};

pub fn nearest_existing(dir: &Path) -> io::Result<PathBuf> {
    let mut cur = dir.to_path_buf();
    loop {
        if cur.exists() {
            if !cur.is_dir() {
                return Err(io::Error::from(io::ErrorKind::NotADirectory));
            }
            return Ok(cur);
        }
        if !cur.pop() || cur.as_os_str().is_empty() {
            return Err(io::Error::from(io::ErrorKind::NotFound));
        }
    }
}

pub fn may_write(path: &CStr) -> bool {
    unsafe { libc::access(path.as_ptr(), libc::W_OK | libc::X_OK) == 0 }
}

pub fn name_max(path: &CStr) -> Option<usize> {
    let n = unsafe { libc::pathconf(path.as_ptr(), libc::_PC_NAME_MAX) };
    usize::try_from(n).ok().filter(|&n| n > 0)
}
