//! Temporary folders of two-pass encodes that a crash, or another program holding their files
//! open, left behind.

use std::path::Path;

use sharpcut_media::transcode::STATS_PREFIX;

pub fn remove() {
    remove_in(&std::env::temp_dir());
}

fn remove_in(temp: &Path) {
    let Ok(entries) = std::fs::read_dir(temp) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        // `file_type` does not follow links.
        if entry.file_type().is_ok_and(|t| t.is_dir())
            && maker(&entry.file_name().to_string_lossy()).is_some_and(|pid| !runs(pid))
        {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// The process in a folder name.
fn maker(name: &str) -> Option<u32> {
    let (pid, number) = name.strip_prefix(STATS_PREFIX)?.split_once('-')?;
    number.parse::<u64>().ok()?;
    pid.parse().ok().filter(|p| *p > 0)
}

/// Also true where it cannot be told.
#[cfg(unix)]
fn runs(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else {
        return true;
    };
    // SAFETY: signal 0 only asks.
    let there = unsafe { libc::kill(pid, 0) } == 0;
    there || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

/// Also true where it cannot be told.
#[cfg(windows)]
fn runs(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_INVALID_PARAMETER, GetLastError, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    // SAFETY: the handle is closed below and not used after.
    unsafe {
        let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if process.is_null() {
            return GetLastError() != ERROR_INVALID_PARAMETER;
        }
        let ended = WaitForSingleObject(process, 0) == WAIT_OBJECT_0;
        CloseHandle(process);
        !ended
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_folders_of_copies_that_are_gone_are_removed() {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--list")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let gone = child.id();
        child.wait().unwrap();
        // Windows keeps a process while a handle to it is open.
        drop(child);

        let temp = tempfile::tempdir().unwrap();
        let folder = |name: String| {
            let dir = temp.path().join(name);
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("stats.mbtree"), "x").unwrap();
            dir
        };
        let left = folder(format!("{STATS_PREFIX}{gone}-0"));
        let kept = [
            folder(format!("{STATS_PREFIX}{}-0", std::process::id())),
            folder(format!("{STATS_PREFIX}{gone}")),
            folder(format!("{STATS_PREFIX}{gone}-old")),
            folder(format!("{STATS_PREFIX}0-0")),
            folder(format!("other-{gone}-0")),
        ];
        let file = temp.path().join(format!("{STATS_PREFIX}{gone}-1"));
        std::fs::write(&file, "x").unwrap();

        #[cfg(unix)]
        let link = {
            let link = temp.path().join(format!("{STATS_PREFIX}{gone}-2"));
            std::os::unix::fs::symlink(&kept[0], &link).unwrap();
            std::os::unix::fs::symlink(&kept[0], left.join("inside")).unwrap();
            link
        };

        remove_in(temp.path());
        assert!(!left.exists());
        #[cfg(unix)]
        assert!(link.is_symlink());
        for dir in kept {
            assert!(dir.join("stats.mbtree").exists(), "{}", dir.display());
        }
        assert!(file.exists());
    }
}
