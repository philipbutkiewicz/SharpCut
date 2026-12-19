//! The preview cache folder: one `<key>.scpreview` per file and one
//! `<key>-a<track>.scwave` per audio track, evicted longest unused first.

use std::fs::{self, File, FileTimes};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub struct PreviewCache {
    root: PathBuf,
}

/// FNV-1a over path, size and modification time; stable across runs.
pub fn cache_key(path: &Path, size: u64, mtime_ms: i64) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let parts = [
        path.as_os_str().as_encoded_bytes(),
        &size.to_le_bytes(),
        &mtime_ms.to_le_bytes(),
    ];
    for part in parts {
        for &b in part.iter().chain([&0u8]) {
            h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    format!("{h:016x}")
}

impl PreviewCache {
    pub fn new(root: PathBuf) -> PreviewCache {
        PreviewCache { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Cache files with their size and last use.
    fn files(&self) -> Vec<(SystemTime, PathBuf, u64)> {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return Vec::new();
        };
        entries
            .filter_map(|e| {
                let path = e.ok()?.path();
                let ext = path.extension()?.to_str()?;
                if !matches!(ext, "scpreview" | "scwave" | "part") {
                    return None;
                }
                let meta = fs::metadata(&path).ok()?;
                Some((meta.modified().ok()?, path, meta.len()))
            })
            .collect()
    }

    pub fn size(&self) -> u64 {
        self.files().iter().map(|f| f.2).sum()
    }

    pub fn touch(&self, path: &Path) {
        if let Ok(f) = File::options().write(true).open(path) {
            let _ = f.set_times(FileTimes::new().set_modified(SystemTime::now()));
        }
    }

    /// Removes the longest unused files until the rest fit in `limit` bytes.
    /// Files of the keys in `keep` are open: they count but stay.
    pub fn evict(&self, limit: u64, keep: &[String]) {
        let mut files = self.files();
        files.sort();
        let mut total: u64 = files.iter().map(|f| f.2).sum();
        for (_, path, len) in files {
            if total <= limit {
                break;
            }
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if keep
                .iter()
                .any(|k| !k.is_empty() && name.starts_with(k.as_str()))
            {
                continue;
            }
            if fs::remove_file(&path).is_ok() {
                total -= len;
            }
        }
    }

    pub fn clear(&self) {
        self.evict(0, &[]);
    }
}
