//! `<key>.data` is sparse, `<key>.map` says which blocks of it are there.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::source::BLOCK;

const MAGIC: &[u8; 4] = b"SCM1";

pub struct CacheDir {
    root: PathBuf,
}

pub(crate) struct Saved {
    pub size: u64,
    pub validator: String,
    pub blocks: Vec<bool>,
}

impl CacheDir {
    pub fn new(root: PathBuf) -> CacheDir {
        CacheDir { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn data(&self, key: &str) -> PathBuf {
        self.root.join(format!("{key}.data"))
    }

    fn map(&self, key: &str) -> PathBuf {
        self.root.join(format!("{key}.map"))
    }

    pub fn save(&self, key: &str, size: u64, validator: &str, blocks: &[bool]) -> io::Result<()> {
        let mut out = MAGIC.to_vec();
        out.extend(size.to_le_bytes());
        out.extend((validator.len() as u32).to_le_bytes());
        out.extend(validator.as_bytes());
        out.extend(blocks.iter().map(|&b| u8::from(b)));
        let part = self.root.join(format!("{key}.map.part"));
        fs::write(&part, out)?;
        fs::rename(part, self.map(key))
    }

    pub(crate) fn load(&self, key: &str) -> Option<Saved> {
        let data = fs::read(self.map(key)).ok()?;
        let rest = data.strip_prefix(MAGIC)?;
        let size = u64::from_le_bytes(rest.get(..8)?.try_into().ok()?);
        let n = u32::from_le_bytes(rest.get(8..12)?.try_into().ok()?) as usize;
        let validator = String::from_utf8(rest.get(12..12 + n)?.to_vec()).ok()?;
        // A data file cut short must not pass for complete.
        let len = fs::metadata(self.data(key)).map_or(0, |m| m.len());
        let blocks = rest
            .get(12 + n..)?
            .iter()
            .enumerate()
            .map(|(i, &b)| b != 0 && ((i as u64 + 1).saturating_mul(BLOCK)).min(size) <= len)
            .collect();
        Some(Saved {
            size,
            validator,
            blocks,
        })
    }

    pub fn remove(&self, key: &str) {
        let _ = fs::remove_file(self.map(key));
        let _ = fs::remove_file(self.data(key));
    }

    pub fn size(&self) -> u64 {
        self.entries(None).iter().map(|f| f.2).sum()
    }

    /// Last use, key and size. With `keep`, data files without a map are removed unless kept.
    fn entries(&self, keep: Option<&[String]>) -> Vec<(SystemTime, String, u64)> {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return Vec::new();
        };
        let mut found = Vec::new();
        for path in entries.filter_map(|e| Some(e.ok()?.path())) {
            let Some(key) = path
                .file_stem()
                .and_then(|s| s.to_str())
                // Only files named like ours are ever removed.
                .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .map(str::to_string)
            else {
                continue;
            };
            match path.extension().and_then(|e| e.to_str()) {
                Some("map") => {
                    let used = fs::metadata(&path)
                        .and_then(|m| m.modified())
                        .unwrap_or(SystemTime::UNIX_EPOCH);
                    let blocks = self.load(&key).map_or(0, |s| {
                        (s.blocks.iter().filter(|&&b| b).count() as u64 * BLOCK).min(s.size)
                    });
                    found.push((used, key, blocks));
                }
                // Left by a run that ended before its first map was written.
                Some("data")
                    if !self.map(&key).exists() && keep.is_some_and(|k| !k.contains(&key)) =>
                {
                    let _ = fs::remove_file(&path);
                }
                _ => {}
            }
        }
        found
    }

    /// Removes the longest unused files until the rest fit in `limit` bytes.
    /// `keep` are open: they count but stay.
    pub fn evict(&self, limit: u64, keep: &[String]) {
        let mut found = self.entries(Some(keep));
        found.sort();
        let mut total: u64 = found.iter().map(|f| f.2).sum();
        for (_, key, size) in found {
            if total <= limit {
                break;
            }
            if !keep.contains(&key) {
                self.remove(&key);
                total -= size;
            }
        }
    }
}
