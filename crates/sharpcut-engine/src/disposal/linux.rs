//! FreeDesktop trash specification: whether a file's volume has a trash the `trash` crate can use.
//! The crate does the moving; this decides between trashing and permanent removal.

use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

/// What the volume's top directory offers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct TopDir {
    /// `$topdir/.Trash` is a directory, not a symbolic link, with the sticky bit, and holds `$uid`.
    pub shared_trash: bool,
    /// `$topdir/.Trash-$uid` exists as a directory.
    pub own_trash: bool,
    pub writable: bool,
}

/// A shared trash is used if it has a folder for the user (the crate makes none), else the user's
/// own, which may be created in a writable top directory.
pub(super) fn usable(top: TopDir) -> bool {
    top.shared_trash || top.own_trash || top.writable
}

/// The mount point holding `path`: the longest one that is a parent of it. `mountinfo` is
/// `/proc/self/mountinfo`, `path` is absolute and resolved.
pub(super) fn mount_point(mountinfo: &str, path: &Path) -> Option<PathBuf> {
    mountinfo
        .lines()
        .filter_map(|line| line.split(' ').nth(4))
        .map(|field| PathBuf::from(unescape(field)))
        .filter(|point| path.starts_with(point))
        .max_by_key(|point| point.components().count())
}

/// Spaces, tabs, newlines and backslashes are written as three octal digits.
fn unescape(field: &str) -> String {
    let b = field.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let octal = b.get(i + 1..i + 4).and_then(|d| {
            let ok = d.iter().all(|c| (b'0'..=b'7').contains(c));
            ok.then(|| d.iter().fold(0u32, |n, c| n * 8 + u32::from(c - b'0')))
        });
        match (b[i], octal) {
            (b'\\', Some(n)) if n < 256 => {
                out.push(n as u8);
                i += 4;
            }
            (c, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// An error means it cannot be told.
pub(super) fn available(path: &Path) -> io::Result<bool> {
    available_by(path, Path::new("/proc/self/mountinfo"), &home_trash()?)
}

/// Where the crate looks, not `dirs`, which skips a relative XDG_DATA_HOME.
fn home_trash() -> io::Result<PathBuf> {
    let dir = |name| {
        std::env::var_os(name)
            .filter(|d| !d.is_empty())
            .map(PathBuf::from)
    };
    let data = dir("XDG_DATA_HOME").or_else(|| Some(dir("HOME")?.join(".local/share")));
    Ok(data.ok_or(ErrorKind::NotFound)?.join("Trash"))
}

fn available_by(path: &Path, mountinfo: &Path, home_trash: &Path) -> io::Result<bool> {
    use std::os::unix::fs::PermissionsExt;
    let path = std::fs::canonicalize(path)?;
    let mountinfo = std::fs::read_to_string(mountinfo)?;
    let root = mount_point(&mountinfo, &path).ok_or(ErrorKind::NotFound)?;
    // By mount point like the crate, not by device: the subvolumes of a btrfs disk differ in that.
    let home_trash = resolved(home_trash)?;
    if mount_point(&mountinfo, &home_trash).as_ref() == Some(&root) {
        return Ok(true);
    }
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    let shared = root.join(".Trash");
    let sticky = found(std::fs::symlink_metadata(&shared))?
        .is_some_and(|m| m.is_dir() && m.permissions().mode() & 0o1000 != 0);
    let is_dir =
        |p: PathBuf| Ok::<_, io::Error>(found(std::fs::metadata(p))?.is_some_and(|m| m.is_dir()));
    Ok(usable(TopDir {
        shared_trash: sticky && is_dir(shared.join(uid.to_string()))?,
        own_trash: is_dir(root.join(format!(".Trash-{uid}")))?,
        writable: writable(&root)?,
    }))
}

/// The path without links, or its nearest parent that exists.
fn resolved(path: &Path) -> io::Result<PathBuf> {
    for dir in path.ancestors() {
        if let Some(dir) = found(std::fs::canonicalize(dir))? {
            return Ok(dir);
        }
    }
    Err(ErrorKind::NotFound.into())
}

fn found<T>(r: io::Result<T>) -> io::Result<Option<T>> {
    match r {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn writable(dir: &Path) -> io::Result<bool> {
    let c = std::ffi::CString::new(std::os::unix::ffi::OsStrExt::as_bytes(dir.as_os_str()))?;
    // SAFETY: the pointer is a valid C string for the call.
    if unsafe { libc::access(c.as_ptr(), libc::W_OK) } == 0 {
        return Ok(true);
    }
    let e = io::Error::last_os_error();
    match e.kind() {
        ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => Ok(false),
        _ => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INFO: &str = "\
24 1 259:2 / / rw,relatime shared:1 - ext4 /dev/nvme0n1p2 rw
31 24 259:3 / /boot/efi rw - vfat /dev/nvme0n1p1 rw
40 24 8:1 / /media/me/My\\040Disk rw - exfat /dev/sda1 rw
41 24 8:17 / /media rw - tmpfs tmpfs rw
";

    #[test]
    fn the_longest_mount_point_wins() {
        let at = |p: &str| mount_point(INFO, Path::new(p));
        assert_eq!(at("/home/me/a.mp4"), Some("/".into()));
        assert_eq!(at("/boot/efi/a.mp4"), Some("/boot/efi".into()));
        assert_eq!(at("/media/other/a.mp4"), Some("/media".into()));
    }

    #[test]
    fn escaped_mount_points_are_decoded() {
        assert_eq!(
            mount_point(INFO, Path::new("/media/me/My Disk/clips/a.mp4")),
            Some("/media/me/My Disk".into())
        );
    }

    #[test]
    fn a_name_that_only_starts_alike_is_another_volume() {
        let info = "1 0 8:1 / /mnt/data rw - ext4 /dev/sda1 rw\n";
        assert_eq!(mount_point(info, Path::new("/mnt/database/a")), None);
        assert_eq!(mount_point("", Path::new("/a")), None);
    }

    #[test]
    fn unescaping_leaves_other_text_alone() {
        assert_eq!(unescape("a\\040b\\134c"), "a b\\c");
        assert_eq!(unescape("a\\9b\\04"), "a\\9b\\04");
    }

    #[test]
    fn a_volume_needs_a_trash_or_room_to_make_one() {
        assert!(!usable(TopDir::default()));
        assert!(usable(TopDir {
            shared_trash: true,
            ..TopDir::default()
        }));
        assert!(usable(TopDir {
            own_trash: true,
            ..TopDir::default()
        }));
        assert!(usable(TopDir {
            writable: true,
            ..TopDir::default()
        }));
    }

    #[test]
    fn a_file_in_the_home_folder_has_a_trash() {
        let dir = tempfile::tempdir_in(dirs::home_dir().unwrap()).unwrap();
        let file = dir.path().join("a");
        std::fs::write(&file, "x").unwrap();
        assert!(available(&file).unwrap());
    }

    /// Its own trash cannot be made there, so only the home trash can take the file.
    #[test]
    fn a_home_trash_on_the_files_volume_is_found() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let temp = tempfile::tempdir().unwrap();
        let dir = std::fs::canonicalize(temp.path()).unwrap();
        let (home, big) = (dir.join("home"), dir.join("big"));
        for d in [&home.join("linked"), &big.join("sub/data")] {
            std::fs::create_dir_all(d).unwrap();
        }
        let (file, info) = (big.join("sub/a"), dir.join("mountinfo"));
        std::fs::write(&file, "x").unwrap();
        let mount = |p: &Path| format!("1 0 8:1 / {} rw - ext4 /dev/sda1 rw\n", p.display());
        std::fs::write(&info, mount(Path::new("/")) + &mount(&big)).unwrap();
        symlink(big.join("sub"), home.join("linked/Trash")).unwrap();
        std::fs::set_permissions(&big, std::fs::Permissions::from_mode(0o555)).unwrap();
        let by = |trash: PathBuf| available_by(&file, &info, &trash).unwrap();
        let found = [
            by(home.join("Trash")),
            by(home.join("linked/Trash")),
            by(big.join("sub/data/Trash")),
            by(big.join("sub/new/Trash")),
        ];
        std::fs::set_permissions(&big, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(found, [false, true, true, true]);
    }

    #[test]
    fn a_check_that_fails_is_not_a_no() {
        let dir = tempfile::tempdir().unwrap();
        let (file, info) = (dir.path().join("a"), dir.path().join("mountinfo"));
        assert!(available(&file).is_err());
        std::fs::write(&file, "x").unwrap();
        let trash = dir.path().join("Trash");
        assert!(available_by(&file, &info, &trash).is_err());
        std::fs::write(&info, "").unwrap();
        assert!(available_by(&file, &info, &trash).is_err());
        let loops = dir.path().join("loop");
        std::os::unix::fs::symlink(&loops, &loops).unwrap();
        assert!(found(std::fs::metadata(&loops)).is_err());
        assert!(
            found(std::fs::metadata(dir.path().join("none")))
                .unwrap()
                .is_none()
        );
        assert!(writable(&dir.path().join("none")).is_err());
    }
}
