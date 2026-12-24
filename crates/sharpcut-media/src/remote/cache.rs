//! `<key>.data` is sparse, `<key>.map` says which blocks of it are there.

use std::collections::BTreeSet;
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

/// Runs what it is given unless the file of that key is open, and says whether it did.
pub type Remover<'a> = &'a dyn Fn(&str, &dyn Fn()) -> bool;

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
        let part = self.map_part(key);
        fs::write(&part, out)?;
        fs::rename(part, self.map(key))
    }

    /// `len` is the length of the data file: one cut short must not pass for complete.
    pub(crate) fn load(&self, key: &str, len: u64) -> Option<Saved> {
        let data = fs::read(self.map(key)).ok()?;
        let rest = data.strip_prefix(MAGIC)?;
        let size = u64::from_le_bytes(rest.get(..8)?.try_into().ok()?);
        let n = u32::from_le_bytes(rest.get(8..12)?.try_into().ok()?) as usize;
        let validator = String::from_utf8(rest.get(12..12 + n)?.to_vec()).ok()?;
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

    fn map_part(&self, key: &str) -> PathBuf {
        self.root.join(format!("{key}.map.part"))
    }

    pub fn remove(&self, key: &str) {
        for file in [self.map(key), self.data(key), self.map_part(key)] {
            let _ = fs::remove_file(file);
        }
    }

    /// Bytes on disk.
    pub fn size(&self) -> u64 {
        self.keys().iter().map(|k| self.size_of(k)).sum()
    }

    /// Not by the map alone: until a transfer in order has ended, it says that nothing is there.
    fn size_of(&self, key: &str) -> u64 {
        let Ok(data) = fs::metadata(self.data(key)) else {
            return 0;
        };
        let listed = self.load(key, data.len()).map_or(0, |s| {
            (s.blocks.iter().filter(|&&b| b).count() as u64 * BLOCK).min(s.size)
        });
        listed.max(on_disk(&data))
    }

    /// Only files named like ours are ever looked at or removed.
    fn keys(&self) -> BTreeSet<String> {
        let entries = fs::read_dir(&self.root).into_iter().flatten().flatten();
        let ours = entries.filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let key = [".data", ".map", ".map.part"]
                .iter()
                .find_map(|x| name.strip_suffix(x))?;
            (key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit())).then(|| key.to_string())
        });
        let keys = ours.collect();
        #[cfg(test)]
        super::tests::reached("evicting");
        keys
    }

    /// Removes the longest unused files until the rest fit in `limit` bytes.
    /// Open ones count but stay.
    pub fn evict(&self, limit: u64, remove: Remover) {
        let mut found = Vec::new();
        for key in self.keys() {
            // Left by a run that ended before its first map was written.
            let gone = std::cell::Cell::new(false);
            remove(&key, &|| {
                if !self.map(&key).exists() {
                    self.remove(&key);
                    gone.set(true);
                }
            });
            if !gone.get() {
                let used = fs::metadata(self.map(&key))
                    .and_then(|m| m.modified())
                    .unwrap_or(SystemTime::UNIX_EPOCH);
                let size = self.size_of(&key);
                found.push((used, key, size));
            }
        }
        found.sort();
        let mut total: u64 = found.iter().map(|f| f.2).sum();
        for (_, key, size) in found {
            if total <= limit {
                break;
            }
            if remove(&key, &|| self.remove(&key)) {
                total -= size;
            }
        }
    }

    /// Removes every file that is not open.
    pub fn clear(&self, remove: Remover) {
        for key in self.keys() {
            remove(&key, &|| self.remove(&key));
        }
    }
}

/// The files are sparse, so their length says little.
#[cfg(unix)]
fn on_disk(data: &fs::Metadata) -> u64 {
    std::os::unix::fs::MetadataExt::blocks(data) * 512
}

/// Not marked as sparse here, so all of the length is allocated.
#[cfg(not(unix))]
fn on_disk(data: &fs::Metadata) -> u64 {
    data.len()
}
