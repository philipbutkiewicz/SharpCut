use std::io;
use std::path::{Path, PathBuf};

use super::{Caps, VolumeInfo, VolumeProbe, profile_from_fs};
use crate::fs_profile::{FsKind, FsProfile, HostOs, LengthUnit};

pub struct WinProbe;

impl VolumeProbe for WinProbe {
    fn probe(&self, dir: &Path) -> io::Result<VolumeInfo> {
        sys::probe(dir)
    }
}

pub fn long_paths_enabled() -> bool {
    sys::long_paths_enabled()
}

/// Client for NFS reports "NFS" for a mounted export; any other network volume is treated as SMB.
fn is_nfs(fs_name: &str, remote: bool) -> bool {
    remote && fs_name.eq_ignore_ascii_case("nfs")
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn label_for(fs_name: &str, remote: bool) -> String {
    match (remote, is_nfs(fs_name, remote)) {
        (_, true) => "NFS".into(),
        (true, false) => "SMB".into(),
        _ => fs_name.into(),
    }
}

pub fn profile_for(fs_name: &str, remote: bool, name_max: Option<usize>) -> FsProfile {
    let nfs = is_nfs(fs_name, remote);
    let name = match (remote, nfs) {
        (_, true) => "nfs",
        (true, false) => "smb",
        _ => fs_name,
    };
    let caps = Caps {
        case_sensitive: None,
        // Unknown names fall back to the strictest rules.
        name_max: if nfs {
            name_max.filter(|&n| n > 0)
        } else {
            None
        },
        remote,
    };
    let mut p = profile_from_fs(name, caps, HostOs::Windows);
    if let Some(n) = name_max.filter(|&n| n > 0 && n < 255) {
        if p.kind != FsKind::Unknown {
            p.limits = vec![(LengthUnit::Utf16Units, n)];
        } else {
            p.limits.push((LengthUnit::Utf16Units, n));
        }
    }
    p
}

pub fn is_unc(path: &Path) -> bool {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        return rest
            .get(..4)
            .is_some_and(|p| p.eq_ignore_ascii_case("UNC\\"));
    }
    s.starts_with(r"\\")
}

fn nearest_existing(dir: &Path) -> io::Result<PathBuf> {
    let mut cur = std::path::absolute(dir)?;
    loop {
        if cur.exists() {
            if !cur.is_dir() {
                return Err(io::Error::from(io::ErrorKind::NotADirectory));
            }
            return Ok(cur);
        }
        if !cur.pop() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no existing ancestor",
            ));
        }
    }
}

#[cfg(windows)]
mod sys {
    use std::ffi::OsString;
    use std::io;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::Path;

    use windows_sys::Win32::Foundation::MAX_PATH;
    use windows_sys::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetDriveTypeW, GetVolumeInformationW, GetVolumePathNameW,
    };
    use windows_sys::Win32::System::Registry::{
        HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW,
    };

    use super::super::can_create;
    use super::{VolumeInfo, is_unc, label_for, nearest_existing, profile_for};

    const DRIVE_REMOTE: u32 = 4;
    const FILE_READ_ONLY_VOLUME: u32 = 0x0008_0000;

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(Some(0)).collect()
    }

    fn wstr(buf: &[u16]) -> String {
        let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        OsString::from_wide(&buf[..n])
            .to_string_lossy()
            .into_owned()
    }

    pub fn probe(dir: &Path) -> io::Result<VolumeInfo> {
        let existing = nearest_existing(dir)?;
        let path = wide(existing.as_os_str());

        let mut root = vec![0u16; 32768];
        if unsafe { GetVolumePathNameW(path.as_ptr(), root.as_mut_ptr(), root.len() as u32) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut name = [0u16; MAX_PATH as usize + 1];
        let mut flags = 0u32;
        let mut component_max = 0u32;
        if unsafe {
            GetVolumeInformationW(
                root.as_ptr(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                &mut component_max,
                &mut flags,
                name.as_mut_ptr(),
                name.len() as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let remote = is_unc(&existing) || unsafe { GetDriveTypeW(root.as_ptr()) } == DRIVE_REMOTE;
        let fs_name = wstr(&name);

        let mut free = 0u64;
        let mut total = 0u64;
        if unsafe {
            GetDiskFreeSpaceExW(path.as_ptr(), &mut free, &mut total, std::ptr::null_mut())
        } == 0
        {
            return Err(io::Error::last_os_error());
        }

        Ok(VolumeInfo {
            profile: profile_for(&fs_name, remote, Some(component_max as usize)),
            label: label_for(&fs_name, remote),
            read_only: flags & FILE_READ_ONLY_VOLUME != 0
                || !can_create(&existing, existing != std::path::absolute(dir)?),
            free_bytes: free,
            total_bytes: total,
            long_paths: super::long_paths_enabled(),
        })
    }

    pub fn long_paths_enabled() -> bool {
        let key = wide("SYSTEM\\CurrentControlSet\\Control\\FileSystem".as_ref());
        let val = wide("LongPathsEnabled".as_ref());
        let mut data = 0u32;
        let mut size = 4u32;
        let rc = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                key.as_ptr(),
                val.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&mut data as *mut u32).cast(),
                &mut size,
            )
        };
        rc == 0 && data == 1
    }
}

#[cfg(not(windows))]
mod sys {
    use std::io;
    use std::path::Path;

    use super::VolumeInfo;

    pub fn probe(_dir: &Path) -> io::Result<VolumeInfo> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "windows only"))
    }

    pub fn long_paths_enabled() -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_profile::{FsKind, LengthUnit};

    #[test]
    fn fs_names_map_to_profiles() {
        let k = |n: &str| profile_for(n, false, Some(255)).kind;
        assert_eq!(k("NTFS"), FsKind::Ntfs);
        assert_eq!(k("ReFS"), FsKind::Ntfs);
        assert_eq!(k("exFAT"), FsKind::ExFat);
        assert_eq!(k("FAT32"), FsKind::Fat32);
        assert_eq!(k("FAT"), FsKind::Unknown);
        assert_eq!(k("CDFS"), FsKind::Unknown);
    }

    #[test]
    fn fat32_profile_caps_file_size() {
        assert_eq!(
            profile_for("FAT32", false, Some(255)).max_file_size,
            Some(4 * 1024 * 1024 * 1024 - 1)
        );
    }

    #[test]
    fn remote_volume_is_smb_whatever_the_fs_name() {
        assert_eq!(profile_for("NTFS", true, Some(255)).kind, FsKind::Smb);
    }

    #[test]
    fn short_component_limit_tightens_name_limit() {
        let p = profile_for("NTFS", false, Some(100));
        assert!(p.limits.contains(&(LengthUnit::Utf16Units, 100)));
        assert!(!p.fits_name(&"a".repeat(101)));
    }

    #[test]
    fn remote_nfs_volume_is_nfs_with_the_reported_name_limit() {
        let p = profile_for("NFS", true, Some(255));
        assert_eq!(p.kind, FsKind::Nfs);
        assert!(p.fits_name(&"a".repeat(255)));
        assert!(!p.fits_name(&"a".repeat(256)));
        assert!(p.reserved_device_names);
        assert!(!p.forbidden.is_empty());
        assert_eq!(label_for("NFS", true), "NFS");
        // A short limit from the server is kept.
        assert!(!profile_for("NFS", true, Some(100)).fits_name(&"a".repeat(101)));
        // No limit reported: the strictest rules, still an NFS volume.
        let none = profile_for("NFS", true, None);
        assert_eq!(none.kind, FsKind::Nfs);
        assert!(!none.fits_name(&"a".repeat(256)));
    }

    #[test]
    fn network_labels() {
        assert_eq!(label_for("NTFS", true), "SMB");
        assert_eq!(label_for("NTFS", false), "NTFS");
        assert_eq!(label_for("NFS", false), "NFS");
        // A local volume that claims NFS is not an NFS mount.
        assert_ne!(profile_for("NFS", false, Some(255)).kind, FsKind::Smb);
    }

    #[test]
    fn local_zfs_volume_keeps_zfs_rules_on_windows() {
        let p = profile_for("ZFS", false, Some(255));
        assert_eq!(p.kind, FsKind::Zfs);
        assert!(p.reserved_device_names);
        assert_eq!(p.max_path, Some((LengthUnit::Utf16Units, 260)));
    }

    #[test]
    fn unc_detection() {
        assert!(is_unc(Path::new(r"\\srv\share\dir")));
        assert!(is_unc(Path::new(r"\\?\UNC\srv\share")));
        assert!(!is_unc(Path::new(r"\\?\C:\x")));
        assert!(!is_unc(Path::new(r"C:\x")));
    }

    #[cfg(windows)]
    #[test]
    fn probe_of_temp_dir_reports_ntfs_and_free_space() {
        let dir = tempfile::tempdir().unwrap();
        let v = WinProbe.probe(dir.path()).unwrap();
        assert_eq!(v.profile.kind, FsKind::Ntfs);
        assert!(!v.read_only);
        assert!(v.free_bytes > 0);
        assert!(v.total_bytes >= v.free_bytes);
        assert_eq!(v.long_paths, long_paths_enabled());
    }

    #[cfg(windows)]
    #[test]
    fn unc_path_maps_to_smb_profile() {
        let v = WinProbe.probe(Path::new(r"\\localhost\C$\Windows"));
        if let Ok(v) = v {
            assert_eq!(v.profile.kind, FsKind::Smb);
        }
    }

    #[cfg(windows)]
    #[test]
    fn probe_walks_up_from_missing_subdir() {
        let dir = tempfile::tempdir().unwrap();
        let missing: std::path::PathBuf = dir.path().join("a").join("b");
        let v = WinProbe.probe(&missing).unwrap();
        assert_eq!(v.profile.kind, FsKind::Ntfs);
    }

    #[cfg(windows)]
    #[test]
    fn long_paths_flag_reads_registry() {
        let out = std::process::Command::new("reg")
            .args([
                "query",
                r"HKLM\SYSTEM\CurrentControlSet\Control\FileSystem",
                "/v",
                "LongPathsEnabled",
            ])
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        let expect = text.contains("0x1");
        assert_eq!(long_paths_enabled(), expect);
    }
}
