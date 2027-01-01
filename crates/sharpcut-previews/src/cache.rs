use std::fs::{self, File, FileTimes};
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub struct PreviewCache {
    root: PathBuf,
}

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

    pub fn evict(&self, limit: u64, keep: &[String]) {
        self.evict_with(limit, keep, Vec::new(), &|_| false);
    }

    /// `others` (last used, key, bytes) count towards the same limit; `remove` says whether one went.
    pub fn evict_with(
        &self,
        limit: u64,
        keep: &[String],
        others: Vec<(SystemTime, String, u64)>,
        remove: &dyn Fn(&str) -> bool,
    ) {
        let mine = self.files().into_iter().map(|(t, p, n)| (t, Ok(p), n));
        let others = others.into_iter().map(|(t, k, n)| (t, Err(k), n));
        let mut files: Vec<(SystemTime, Result<PathBuf, String>, u64)> =
            mine.chain(others).collect();
        files.sort();
        let mut total: u64 = files.iter().map(|f| f.2).sum();
        for (_, file, len) in files {
            if total <= limit {
                break;
            }
            let path = match file {
                Ok(path) => path,
                Err(key) => {
                    if remove(&key) {
                        total -= len;
                    }
                    continue;
                }
            };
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

    /// `limit` is for copies to another disk. Longest unused last; stops at the first file that cannot be copied.
    pub fn move_to(&self, to: &PreviewCache, limit: u64) -> io::Result<()> {
        let mut files = self.files();
        files.sort();
        fs::create_dir_all(&to.root)?;
        let mut moved = 0;
        for (used, path, len) in files.into_iter().rev() {
            let Some(name) = path.file_name() else {
                continue;
            };
            let target = to.root.join(name);
            let leftover = path.extension().is_some_and(|e| e == "part");
            if leftover || target.exists() || fs::rename(&path, &target).is_ok() {
                let _ = fs::remove_file(&path);
                continue;
            }
            moved += len;
            if moved <= limit {
                let part = to
                    .root
                    .join(format!("{}.moving.part", name.to_string_lossy()));
                let copied = fs::copy(&path, &part).and_then(|_| {
                    let file = File::options().write(true).open(&part)?;
                    file.set_times(FileTimes::new().set_modified(used))?;
                    fs::rename(&part, &target)
                });
                if let Err(e) = copied {
                    let _ = fs::remove_file(&part);
                    return Err(e);
                }
            }
            let _ = fs::remove_file(&path);
        }
        Ok(())
    }

    pub fn clear(&self) {
        self.evict(0, &[]);
    }
}
