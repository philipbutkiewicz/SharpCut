use std::ffi::{CStr, CString};
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use super::unix::{may_write, name_max, nearest_existing};
use super::{Caps, VolumeInfo, VolumeProbe, can_create, profile_from_fs};
use crate::fs_profile::HostOs;

const FAT32_MIN_CLUSTERS: u64 = 65525;
const FS_CASEFOLD_FL: libc::c_int = 0x4000_0000;

pub struct LinuxProbe;

impl VolumeProbe for LinuxProbe {
    fn probe(&self, dir: &Path) -> io::Result<VolumeInfo> {
        let existing = nearest_existing(dir)?;
        let c = CString::new(existing.as_os_str().as_bytes())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let fs = statfs(&c)?;
        let vfs = statvfs(&c)?;
        let name = type_name(fs.f_type as u32, vfs.f_blocks as u64);
        let caps = Caps {
            case_sensitive: matches!(
                name,
                "ext4" | "btrfs" | "xfs" | "f2fs" | "tmpfs" | "overlay"
            )
            .then(|| !casefolds(&existing)),
            name_max: (name == "nfs").then(|| name_max(&c)).flatten(),
            remote: matches!(name, "smb" | "nfs"),
        };
        // Memory and layered file systems follow ext4's naming rules.
        let rules = match name {
            "tmpfs" | "overlay" => "ext4",
            other => other,
        };
        let unit = vfs.f_frsize as u64;
        Ok(VolumeInfo {
            profile: profile_from_fs(rules, caps, HostOs::Linux),
            label: name.to_string(),
            read_only: vfs.f_flag & libc::ST_RDONLY != 0
                || !may_write(&c)
                // Servers can refuse what access() allows.
                || (caps.remote && !can_create(&existing, existing != dir)),
            free_bytes: (vfs.f_bavail as u64).saturating_mul(unit),
            total_bytes: (vfs.f_blocks as u64).saturating_mul(unit),
            long_paths: false,
        })
    }
}

/// FUSE mounts (ntfs-3g, sshfs) hide what is behind them, so they stay unknown.
fn type_name(magic: u32, blocks: u64) -> &'static str {
    match magic {
        0xef53 => "ext4",
        0x9123_683e => "btrfs",
        0x5846_5342 => "xfs",
        0xf2f5_2010 => "f2fs",
        0x0102_1994 => "tmpfs",
        0x794c_7630 => "overlay",
        0x2011_bab0 => "exfat",
        0x4d44 if blocks >= FAT32_MIN_CLUSTERS => "fat32",
        0x4d44 => "fat16",
        0x7366_746e => "ntfs",
        0x2fc1_2fc1 => "zfs",
        0x517b | 0xfe53_4d42 | 0xff53_4d42 => "smb",
        0x6969 => "nfs",
        _ => "unknown",
    }
}

/// ext4 and f2fs can ignore case per folder.
fn casefolds(dir: &Path) -> bool {
    let Ok(file) = std::fs::File::open(dir) else {
        return false;
    };
    let mut flags: libc::c_int = 0;
    // SAFETY: the descriptor is open and the call writes one int.
    let rc = unsafe { libc::ioctl(file.as_raw_fd(), libc::FS_IOC_GETFLAGS, &mut flags) };
    rc == 0 && flags & FS_CASEFOLD_FL != 0
}

fn statfs(path: &CStr) -> io::Result<libc::statfs> {
    let mut st = MaybeUninit::<libc::statfs>::zeroed();
    // SAFETY: a valid C string and a buffer of the right size.
    if unsafe { libc::statfs(path.as_ptr(), st.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: filled in by the successful call.
    Ok(unsafe { st.assume_init() })
}

fn statvfs(path: &CStr) -> io::Result<libc::statvfs> {
    let mut st = MaybeUninit::<libc::statvfs>::zeroed();
    // SAFETY: a valid C string and a buffer of the right size.
    if unsafe { libc::statvfs(path.as_ptr(), st.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: filled in by the successful call.
    Ok(unsafe { st.assume_init() })
}
