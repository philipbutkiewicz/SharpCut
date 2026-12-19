//! Size of the URL and preview caches together.

use std::path::PathBuf;

use sharpcut_media::remote;
use sharpcut_previews::PreviewCache;

use crate::fs_detect::system_probe;

const GB: u64 = 1 << 30;
const UNKNOWN_DISK_LIMIT: u64 = 5 * GB;

/// The disk that holds the cache. `None` is unknown.
#[derive(Clone, Copy, Debug, Default)]
pub struct CacheDisk {
    pub total: Option<u64>,
    pub free: Option<u64>,
    /// Bytes the caches take now.
    pub used: u64,
}

pub fn limit_bytes(percent: u32, disk: &CacheDisk) -> u64 {
    let wanted = disk.total.map_or(UNKNOWN_DISK_LIMIT, |total| {
        (u128::from(total) * u128::from(percent.clamp(1, 100)) / 100) as u64
    });
    // What the caches hold counts as room, or the limit would shrink as they fill.
    disk.free
        .map_or(wanted, |free| wanted.min(free.saturating_add(disk.used)))
}

/// (URL bytes, preview bytes).
pub fn split(limit: u64) -> (u64, u64) {
    let previews = limit / 10;
    (limit - previews, previews)
}

/// The OS cache directory, or `SHARPCUT_CACHE_DIR`.
pub fn previews_dir() -> PathBuf {
    std::env::var_os("SHARPCUT_CACHE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            dirs::cache_dir()
                .unwrap_or_else(std::env::temp_dir)
                .join("SharpCut")
        })
        .join("previews")
}

/// Reads the disk and both cache folders.
pub fn measure() -> CacheDisk {
    let volume = system_probe().probe(&remote::cache_dir()).ok();
    CacheDisk {
        total: volume.as_ref().map(|v| v.total_bytes).filter(|&n| n > 0),
        free: volume.as_ref().map(|v| v.free_bytes),
        used: remote::cache_size() + PreviewCache::new(previews_dir()).size(),
    }
}
