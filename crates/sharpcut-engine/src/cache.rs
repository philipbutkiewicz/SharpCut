use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::thread;

use sharpcut_media::remote;
use sharpcut_previews::PreviewCache;

use crate::fs_detect::system_probe;
use crate::previews;

const GB: u64 = 1 << 30;
const UNKNOWN_DISK_LIMIT: u64 = 5 * GB;

/// `None` is unknown.
#[derive(Clone, Copy, Debug, Default)]
pub struct CacheDisk {
    pub total: Option<u64>,
    pub free: Option<u64>,
    pub used: u64,
}

pub fn limit_bytes(percent: u32, disk: &CacheDisk) -> u64 {
    limit(percent, disk).0
}

/// (bytes, whether free space holds it down)
pub fn limit(percent: u32, disk: &CacheDisk) -> (u64, bool) {
    let wanted = disk.total.map_or(UNKNOWN_DISK_LIMIT, |total| {
        (u128::from(total) * u128::from(percent.clamp(1, 100)) / 100) as u64
    });
    // What the caches hold counts as room, or the limit would shrink as they fill.
    match disk.free.map(|free| free.saturating_add(disk.used)) {
        Some(room) if room < wanted => (room, true),
        _ => (wanted, false),
    }
}

struct Folder {
    chosen: Option<PathBuf>,
    /// `chosen` could be used.
    active: bool,
}

static FOLDER: Mutex<Folder> = Mutex::new(Folder {
    chosen: None,
    active: false,
});

fn folder() -> MutexGuard<'static, Folder> {
    FOLDER.lock().unwrap_or_else(|e| e.into_inner())
}

fn forced() -> Option<PathBuf> {
    std::env::var_os("SHARPCUT_CACHE_DIR").map(PathBuf::from)
}

fn root_in(chosen: Option<&Path>) -> PathBuf {
    forced().unwrap_or_else(|| {
        chosen
            .map(Path::to_path_buf)
            .or_else(dirs::cache_dir)
            .unwrap_or_else(std::env::temp_dir)
            .join("SharpCut")
    })
}

fn root() -> PathBuf {
    let f = folder();
    root_in(f.chosen.as_deref().filter(|_| f.active))
}

pub fn previews_dir() -> PathBuf {
    root().join("previews")
}

/// The chosen folder cannot be used, so the default one is.
pub fn folder_missing() -> bool {
    let f = folder();
    f.chosen.is_some() && !f.active
}

fn usable(chosen: &Path) -> bool {
    let previews = root_in(Some(chosen)).join("previews");
    let probe = previews.join("probe.part");
    // The chosen folder itself is never made: on macOS it could be an unplugged drive's.
    chosen.is_dir()
        && std::fs::create_dir_all(&previews).is_ok()
        && std::fs::write(&probe, b"sharpcut").is_ok()
        && std::fs::remove_file(&probe).is_ok()
}

static CLEARED: AtomicU64 = AtomicU64::new(0);

/// Previews still on their way to another folder go too.
pub fn cleared() {
    CLEARED.fetch_add(1, Ordering::SeqCst);
}

/// Returns whether the cache is somewhere else now. Previews move in the background, newest
/// first; what came from URLs is removed.
pub fn use_folder(chosen: Option<&Path>, percent: u32) -> bool {
    let gone = {
        let f = folder();
        f.active && !f.chosen.as_ref().is_some_and(|d| d.is_dir())
    };
    if forced().is_some() || (folder().chosen.as_deref() == chosen && !gone) {
        return false;
    }
    let active = chosen.is_some_and(usable);
    let old = root();
    *folder() = Folder {
        chosen: chosen.map(Path::to_path_buf),
        active,
    };
    let new = root();
    if new == old {
        return false;
    }
    previews::moved_to(new.join("previews"));
    let remote_dir = active.then(|| new.join("remote"));
    let same = old
        .canonicalize()
        .is_ok_and(|o| new.canonicalize().is_ok_and(|n| n == o));
    // A stand-in for a folder that cannot be used takes nothing over.
    if same || (chosen.is_some() && !active) {
        remote::set_cache_dir(remote_dir);
        return true;
    }
    remote::move_cache(remote_dir);
    let (old, new) = (old.join("previews"), new.join("previews"));
    let limit = limit_bytes(percent, &measure());
    thread::spawn(move || {
        static MOVING: Mutex<()> = Mutex::new(());
        let _moving = MOVING.lock().unwrap_or_else(|e| e.into_inner());
        let before = CLEARED.load(Ordering::SeqCst);
        let (old, new) = (PreviewCache::new(old), PreviewCache::new(new));
        // What is left goes at the next start, if it is in the default folder.
        let _ = old.move_to(&new, limit);
        if CLEARED.load(Ordering::SeqCst) != before {
            old.clear();
            new.clear();
        }
        let limit = limit_bytes(percent, &measure());
        previews::trim(new.root().to_path_buf(), limit);
    });
    true
}

pub fn measure() -> CacheDisk {
    let used = remote::cache_size() + PreviewCache::new(previews_dir()).size();
    on_volume(&remote::cache_dir(), used)
}

/// For a folder that may not be in use yet.
pub fn measure_for(chosen: Option<&Path>) -> CacheDisk {
    if folder().chosen.as_deref() == chosen {
        return measure();
    }
    let root = root_in(chosen);
    let used = PreviewCache::new(root.join("previews")).size();
    on_volume(&root, used)
}

fn on_volume(dir: &Path, used: u64) -> CacheDisk {
    let volume = system_probe().probe(dir).ok();
    CacheDisk {
        total: volume.as_ref().map(|v| v.total_bytes).filter(|&n| n > 0),
        free: volume.as_ref().map(|v| v.free_bytes),
        used,
    }
}
