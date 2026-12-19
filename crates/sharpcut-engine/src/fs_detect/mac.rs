use std::ffi::{CStr, CString};
use std::io;
use std::mem::MaybeUninit;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use super::unix::{may_write, name_max, nearest_existing};
use super::{Caps, VolumeInfo, VolumeProbe, can_create, profile_from_fs};
use crate::fs_profile::HostOs;

const FAT32_MIN_CLUSTERS: u64 = 65525;

pub struct MacProbe;

impl VolumeProbe for MacProbe {
    fn probe(&self, dir: &Path) -> io::Result<VolumeInfo> {
        let existing = nearest_existing(dir)?;
        let c = CString::new(existing.as_os_str().as_bytes())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let st = statfs(&c)?;
        let raw_name = unsafe { CStr::from_ptr(st.f_fstypename.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        let name = resolve_name(&raw_name, &st);
        let caps = Caps {
            case_sensitive: case_sensitive(&c),
            name_max: (name == "nfs").then(|| name_max(&c)).flatten(),
            remote: matches!(name.as_str(), "smbfs" | "nfs"),
        };
        let profile = profile_from_fs(&name, caps, HostOs::MacOs);
        Ok(VolumeInfo {
            profile,
            label: name,
            read_only: st.f_flags & libc::MNT_RDONLY as u32 != 0
                || !may_write(&c)
                // Servers can refuse what access() allows.
                || (caps.remote && !can_create(&existing, existing != dir)),
            free_bytes: st.f_bavail.saturating_mul(u64::from(st.f_bsize)),
            total_bytes: st.f_blocks.saturating_mul(u64::from(st.f_bsize)),
            long_paths: false,
        })
    }
}

fn statfs(path: &CStr) -> io::Result<libc::statfs> {
    let mut st = MaybeUninit::<libc::statfs>::zeroed();
    if unsafe { libc::statfs(path.as_ptr(), st.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { st.assume_init() })
}

/// FAT16 and FAT32 share the msdos type name; the cluster count tells them apart.
fn resolve_name(raw: &str, st: &libc::statfs) -> String {
    if raw == "msdos" {
        return if st.f_blocks >= FAT32_MIN_CLUSTERS {
            "fat32".into()
        } else {
            "fat16".into()
        };
    }
    raw.to_string()
}

#[repr(C)]
struct VolCapsReply {
    length: u32,
    caps: libc::vol_capabilities_attr_t,
}

fn case_sensitive(path: &CStr) -> Option<bool> {
    let mut list: libc::attrlist = unsafe { std::mem::zeroed() };
    list.bitmapcount = libc::ATTR_BIT_MAP_COUNT;
    list.volattr = libc::ATTR_VOL_INFO | libc::ATTR_VOL_CAPABILITIES;
    let mut reply = MaybeUninit::<VolCapsReply>::zeroed();
    let rc = unsafe {
        libc::getattrlist(
            path.as_ptr(),
            (&mut list as *mut libc::attrlist).cast(),
            reply.as_mut_ptr().cast(),
            std::mem::size_of::<VolCapsReply>(),
            0,
        )
    };
    if rc != 0 {
        return None;
    }
    let reply = unsafe { reply.assume_init() };
    let fmt = libc::VOL_CAPABILITIES_FORMAT;
    let bit = libc::VOL_CAP_FMT_CASE_SENSITIVE;
    if reply.caps.valid[fmt] & bit == 0 {
        return None;
    }
    Some(reply.caps.capabilities[fmt] & bit != 0)
}
