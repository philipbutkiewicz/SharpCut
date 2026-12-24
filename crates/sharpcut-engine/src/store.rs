use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sharpcut_media::remote;

use crate::fsutil::{atomic_write, free_name};
use crate::project::Project;
use crate::segments::ClipId;

const RECENTS_CAP: usize = 12;

/// FNV-1a, 64 bit. Hand-rolled because the key must never change across runs, platforms or Rust versions.
pub(crate) fn fnv1a(parts: &[&[u8]]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for &b in *part {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    format!("{h:016x}")
}

fn unix_ms(t: SystemTime) -> i64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_millis() as i64,
        Err(e) => -(e.duration().as_millis() as i64),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaIdentity {
    pub path: PathBuf,
    pub size: u64,
    pub mtime_unix_ms: i64,
}

impl MediaIdentity {
    /// For a URL: size and `Last-Modified` (or a hash of the `ETag`) of the open file.
    pub fn of(path: &Path) -> io::Result<MediaIdentity> {
        if remote::is_remote(path) {
            if let Some((size, stamp)) = remote::local_identity(path) {
                return Ok(MediaIdentity {
                    path: path.to_path_buf(),
                    size,
                    mtime_unix_ms: stamp,
                });
            }
            let source = remote::source(path).ok_or(io::ErrorKind::NotFound)?;
            return Ok(MediaIdentity {
                path: path.to_path_buf(),
                size: source.opened_size(),
                mtime_unix_ms: source.stamp(),
            });
        }
        let meta = fs::metadata(path)?;
        let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        Ok(MediaIdentity {
            path,
            size: meta.len(),
            mtime_unix_ms: unix_ms(meta.modified()?),
        })
    }

    /// FNV-1a over the lossy UTF-8 path, a NUL, the size and the mtime (both little endian), as 16 hex digits.
    pub fn key(&self) -> String {
        fnv1a(&[
            self.path.to_string_lossy().as_bytes(),
            &[0],
            &self.size.to_le_bytes(),
            &self.mtime_unix_ms.to_le_bytes(),
        ])
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentEntry {
    pub path: PathBuf,
    pub title: String,
    pub opened_unix_ms: i64,
}

pub struct ProjectStore {
    root: PathBuf,
}

impl ProjectStore {
    pub fn new(root: PathBuf) -> ProjectStore {
        ProjectStore { root }
    }

    pub fn implicit_path(&self, ids: &[MediaIdentity]) -> PathBuf {
        let keys: Vec<String> = ids.iter().map(MediaIdentity::key).collect();
        let parts: Vec<&[u8]> = keys.iter().map(|k| k.as_bytes()).collect();
        self.root
            .join("implicit")
            .join(format!("{}.sharpcut", fnv1a(&parts)))
    }

    pub fn load_implicit(&self, ids: &[MediaIdentity]) -> Option<Project> {
        Project::read(&self.implicit_path(ids)).ok()
    }

    fn recents_path(&self) -> PathBuf {
        self.root.join("recents.ron")
    }

    /// An error means the list is there but could not be read, so it must not be replaced.
    fn read_recents(&self) -> io::Result<Vec<RecentEntry>> {
        let path = self.recents_path();
        let corrupt = || {
            let _ = fs::rename(&path, free_name(&path, ".bad"));
            Ok(Vec::new())
        };
        match fs::read_to_string(&path) {
            Ok(text) => ron::from_str(&text).or_else(|_| corrupt()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) if e.kind() == io::ErrorKind::InvalidData => corrupt(),
            Err(e) => Err(e),
        }
    }

    pub fn recents(&self) -> Vec<RecentEntry> {
        existing(self.read_recents().unwrap_or_default())
    }

    pub fn touch_recent(&self, path: &Path) -> io::Result<()> {
        self.add_recent(path, None)
    }

    /// `path` takes the place of `old` in the list.
    pub fn replace_recent(&self, old: &Path, path: &Path) -> io::Result<()> {
        self.add_recent(path, Some(old))
    }

    fn add_recent(&self, path: &Path, old: Option<&Path>) -> io::Result<()> {
        let old = old.map(|p| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()));
        let canon = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let title = canon
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        fs::create_dir_all(&self.root)?;
        // Held until the list is written, so another instance cannot drop this entry.
        let lock = fs::File::create(self.root.join("recents.lock"))?;
        // A file system without locks still gets its list.
        let _ = lock.lock();
        let mut list = existing(self.read_recents()?);
        list.retain(|e| e.path != canon && Some(&e.path) != old.as_ref());
        list.insert(
            0,
            RecentEntry {
                path: canon,
                title,
                opened_unix_ms: unix_ms(SystemTime::now()),
            },
        );
        list.truncate(RECENTS_CAP);
        let text = ron::ser::to_string_pretty(&list, ron::ser::PrettyConfig::default())
            .map_err(io::Error::other)?;
        atomic_write(&self.recents_path(), text.as_bytes())
    }
}

fn existing(entries: Vec<RecentEntry>) -> Vec<RecentEntry> {
    let mut out: Vec<RecentEntry> = Vec::new();
    for e in entries {
        let Ok(canon) = fs::canonicalize(&e.path) else {
            continue;
        };
        if out.iter().all(|o| o.path != canon) {
            out.push(RecentEntry { path: canon, ..e });
        }
    }
    out.truncate(RECENTS_CAP);
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Staleness {
    Fresh,
    MediaChanged,
    MediaMissing,
    /// Something is there, or might be, but it cannot be looked at.
    MediaUnreadable,
}

impl Staleness {
    /// The project cannot play until this clip is relinked.
    pub fn blocks_playback(self) -> bool {
        matches!(self, Staleness::MediaMissing | Staleness::MediaUnreadable)
    }
}

pub fn check(project: &Project) -> Vec<(ClipId, Staleness)> {
    project
        .clips
        .iter()
        .filter_map(|c| {
            let state = match MediaIdentity::of(&c.path) {
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) =>
                {
                    Staleness::MediaMissing
                }
                Err(_) => Staleness::MediaUnreadable,
                Ok(id) => {
                    if (id.size, id.mtime_unix_ms) != (c.size, c.mtime_unix_ms) {
                        Staleness::MediaChanged
                    } else {
                        Staleness::Fresh
                    }
                }
            };
            (state != Staleness::Fresh).then_some((c.id, state))
        })
        .collect()
}
