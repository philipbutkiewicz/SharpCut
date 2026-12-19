use std::io;
use std::path::Path;

use crate::fs_profile::{FsKind, FsProfile, HostOs, NormForm, ZfsCase};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod unix;
#[cfg_attr(not(windows), allow(dead_code))]
mod windows;

#[derive(Clone, Debug)]
pub struct VolumeInfo {
    pub profile: FsProfile,
    pub label: String,
    pub read_only: bool,
    pub free_bytes: u64,
    pub total_bytes: u64,
    /// Windows only: the classic 260 limit is lifted. Always false elsewhere.
    pub long_paths: bool,
}

pub trait VolumeProbe: Send + Sync {
    /// Probes the nearest existing ancestor of `dir`.
    fn probe(&self, dir: &Path) -> io::Result<VolumeInfo>;
}

/// Creates a uniquely named entry in `dir` and removes it again. A folder is
/// tried when `as_dir`, for destinations that still have to be created.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn can_create(dir: &Path, as_dir: bool) -> bool {
    for n in 0..100u32 {
        let path = dir.join(format!("sc-probe-{:x}-{n}.tmp", std::process::id()));
        let made = if as_dir {
            std::fs::create_dir(&path).and_then(|()| std::fs::remove_dir(&path))
        } else {
            create_temp_file(&path)
        };
        use io::ErrorKind as K;
        match made.map_err(|e| e.kind()) {
            Err(K::AlreadyExists) => {}
            Err(K::PermissionDenied | K::ReadOnlyFilesystem) => return false,
            // Anything else, a full disk for one, is not a permission problem.
            _ => return true,
        }
    }
    true
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn create_temp_file(path: &Path) -> io::Result<()> {
    std::fs::File::create_new(path)?;
    std::fs::remove_file(path)
}

#[cfg(windows)]
fn create_temp_file(path: &Path) -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
        .open(path)
        .map(drop)
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Caps {
    pub case_sensitive: Option<bool>,
    pub name_max: Option<usize>,
    pub remote: bool,
}

/// `name` is the OS file system type name; callers resolve FAT16 vs FAT32 first.
pub fn profile_from_fs(name: &str, caps: Caps, host: HostOs) -> FsProfile {
    // Unknown case rules fall back to insensitive, the safe side for duplicate checks.
    let insensitive = !caps.case_sensitive.unwrap_or(false);
    let profile = match name.to_ascii_lowercase().as_str() {
        "apfs" => FsProfile::apfs(insensitive),
        "hfs" | "hfsplus" | "hfs+" => FsProfile::hfs_plus(!insensitive),
        "exfat" => FsProfile::exfat(),
        "fat32" => FsProfile::fat32(),
        "ntfs" | "refs" => FsProfile {
            kind: FsKind::Ntfs,
            ..FsProfile::ntfs()
        },
        "zfs" => FsProfile::zfs(
            if insensitive {
                ZfsCase::Insensitive
            } else {
                ZfsCase::Sensitive
            },
            // Unknown for this dataset, so compare normalised: the safe side.
            Some(NormForm::Nfc),
            host,
        ),
        "ext4" | "ext3" | "ext2" | "btrfs" | "xfs" | "f2fs" => FsProfile::ext4(insensitive),
        "smbfs" | "smb" | "cifs" => FsProfile::smb(),
        "nfs" => FsProfile::nfs(caps.name_max, insensitive),
        _ => return FsProfile::strictest(),
    };
    profile.for_host(host)
}

/// The profile of `dir`'s volume, or the strictest one when it cannot be probed.
pub fn profile_or_strictest(probe: &dyn VolumeProbe, dir: &Path) -> FsProfile {
    probe
        .probe(dir)
        .map_or_else(|_| FsProfile::strictest(), |v| v.profile)
}

pub fn system_probe() -> Box<dyn VolumeProbe> {
    #[cfg(target_os = "macos")]
    {
        Box::new(mac::MacProbe)
    }
    #[cfg(windows)]
    {
        Box::new(windows::WinProbe)
    }
    #[cfg(target_os = "linux")]
    {
        Box::new(linux::LinuxProbe)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        Box::new(UnsupportedProbe)
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
struct UnsupportedProbe;

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
impl VolumeProbe for UnsupportedProbe {
    fn probe(&self, _dir: &Path) -> io::Result<VolumeInfo> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "volume detection is not available on this platform",
        ))
    }
}
