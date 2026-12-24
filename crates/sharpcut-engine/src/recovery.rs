//! Unsaved changes of a saved project, kept in `<data>/recovery` for an app that ends without
//! asking about them. `<id>.ron` is the copy, `<id>.lock` is held while somebody owns it.

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sharpcut_media::remote;

use crate::fsutil::atomic_write;
use crate::project::Project;
use crate::store::fnv1a;

#[derive(Serialize, Deserialize)]
struct Stored {
    original: PathBuf,
    base: Option<String>,
    saved_unix_ms: i64,
    project: String,
}

#[derive(Clone, Debug)]
pub struct Recovery {
    /// The project file the changes belong to.
    pub original: PathBuf,
    /// `file_stamp` of the project file the changes are based on.
    pub base: Option<String>,
    pub saved_unix_ms: i64,
    pub project: Project,
}

/// One copy, owned by this process until dropped.
pub struct Claim {
    file: PathBuf,
    _lock: File,
}

fn lock_file(copy: &Path) -> PathBuf {
    copy.with_extension("lock")
}

fn open_lock(copy: &Path) -> io::Result<File> {
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_file(copy))
}

/// SMB mounts on Linux answer a held lock with `PermissionDenied`.
fn held(error: &TryLockError) -> bool {
    match error {
        TryLockError::WouldBlock => true,
        TryLockError::Error(e) => {
            cfg!(target_os = "linux") && e.kind() == io::ErrorKind::PermissionDenied
        }
    }
}

/// Tells whether a project file still holds what it held; times differ between machines.
pub(crate) fn file_stamp(path: &Path) -> Option<String> {
    fs::read(path).ok().map(|bytes| fnv1a(&[&bytes]))
}

fn unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// A copy lies in another folder than the project: nothing in it may be relative.
fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

impl Claim {
    /// A new copy; nothing is written yet.
    pub fn new(dir: &Path) -> io::Result<Claim> {
        fs::create_dir_all(dir)?;
        let mut taken = io::Error::other("no free name for a recovery copy");
        for _ in 0..8 {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let file = dir.join(format!("{:x}-{nanos:x}.ron", std::process::id()));
            match open_lock(&file) {
                // Another app's cleaning can get between creating the lock file and locking it.
                Ok(lock) => match lock.try_lock() {
                    // Given up for another name; left behind they would pile up.
                    Err(e) if held(&e) => {
                        let _ = fs::remove_file(lock_file(&file));
                    }
                    // Without file locks the copy is written but never offered.
                    _ if lock_file(&file).exists() => return Ok(Claim { file, _lock: lock }),
                    _ => {}
                },
                Err(e) => taken = e,
            }
        }
        Err(taken)
    }

    pub fn write(&self, original: &Path, base: Option<&str>, project: &Project) -> io::Result<()> {
        let mut project = project.clone();
        for clip in &mut project.clips {
            if !remote::is_remote(&clip.path) {
                clip.path = absolute(&clip.path);
            }
        }
        project.working_folder = project.working_folder.as_deref().map(absolute);
        let stored = Stored {
            original: absolute(original),
            base: base.map(str::to_owned),
            saved_unix_ms: unix_ms(),
            project: project
                .to_ron()
                .map_err(|e| io::Error::other(format!("{e:?}")))?,
        };
        let text = ron::to_string(&stored).map_err(io::Error::other)?;
        atomic_write(&self.file, text.as_bytes())
    }

    fn read(&self) -> Option<Recovery> {
        let stored: Stored = ron::from_str(&fs::read_to_string(&self.file).ok()?).ok()?;
        Some(Recovery {
            original: stored.original,
            base: stored.base,
            saved_unix_ms: stored.saved_unix_ms,
            project: Project::from_ron(&stored.project)
                .ok()
                .filter(|p| !p.clips.is_empty())?,
        })
    }

    pub fn remove(self) {
        let _ = fs::remove_file(&self.file);
        // While still locked, so that nobody takes it over in between.
        let _ = fs::remove_file(lock_file(&self.file));
    }
}

/// The id of a file of ours: `<id>.ron`, `<id>.lock` or a temporary of an unfinished write.
fn id_of(name: &str) -> Option<&str> {
    name.strip_suffix(".ron")
        .or_else(|| name.strip_suffix(".lock"))
        .or_else(|| {
            let (id, rest) = name.split_once(".ron.")?;
            rest.ends_with(".tmp").then_some(id)
        })
}

/// The copies no running process owns, newest first. What else nobody owns is removed, except
/// copies that cannot be read.
pub fn orphans(dir: &Path) -> Vec<(Claim, Recovery)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let names: Vec<String> = entries
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .collect();
    let ids: BTreeSet<&str> = names.iter().filter_map(|n| id_of(n)).collect();
    let mut found: Vec<(Claim, Recovery)> = ids
        .into_iter()
        .filter_map(|id| {
            let file = dir.join(format!("{id}.ron"));
            let lock = open_lock(&file).ok()?;
            lock.try_lock().ok()?;
            let temporary = format!("{id}.ron.");
            for name in names.iter().filter(|n| n.starts_with(&temporary)) {
                let _ = fs::remove_file(dir.join(name));
            }
            let claim = Claim { file, _lock: lock };
            // Looked at once it is ours: its owner may have just removed it.
            if !claim.file.exists() {
                claim.remove();
                return None;
            }
            let copy = claim.read()?;
            Some((claim, copy))
        })
        .collect();
    found.sort_by_key(|(_, c)| std::cmp::Reverse(c.saved_unix_ms));
    found
}
