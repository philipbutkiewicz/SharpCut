use std::io;
use std::path::{Path, PathBuf};

use super::assess::{Candidate, Keep, World, check_world, plain_file};

/// The operating system's trash, or a stand-in.
pub trait Trasher: Send + Sync {
    /// Whether the volume of `path` has a trash; `None` if that cannot be told.
    fn available(&self, path: &Path) -> Option<bool>;
    fn trash(&self, path: &Path) -> io::Result<()>;
    fn delete(&self, path: &Path) -> io::Result<()>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Removal {
    Trashed,
    /// For good: the volume has no trash, or the trash refused the file.
    Deleted,
    Kept(Keep),
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct RemovalResult {
    pub path: PathBuf,
    pub result: Removal,
}

/// Each file on its own: one failure never stops or touches the others. A file is deleted for
/// good if its volume has no trash or the trash refuses it. `permanent` are the files the
/// question said have no trash.
pub fn remove(
    candidates: &[Candidate],
    permanent: &[PathBuf],
    world: &World,
    trash: &dyn Trasher,
) -> Vec<RemovalResult> {
    candidates
        .iter()
        .map(|c| RemovalResult {
            path: c.path.clone(),
            result: remove_one(c, permanent.contains(&c.path), world, trash),
        })
        .collect()
}

fn remove_one(c: &Candidate, permanent: bool, world: &World, trash: &dyn Trasher) -> Removal {
    if let Err(keep) = check_world(&c.path, world) {
        return Removal::Kept(keep);
    }
    if let Err(keep) = unchanged(c) {
        return Removal::Kept(keep);
    }
    let available = trash.available(&c.path);
    // The Linux crate would copy the file to the home trash.
    let skip = permanent && available == Some(false);
    if !skip {
        match trash.trash(&c.path) {
            // As the question said.
            Ok(()) if permanent && available.is_none() => return Removal::Deleted,
            Ok(()) => return Removal::Trashed,
            // The refused call may have taken long, or moved the file.
            Err(_) => {
                if let Err(keep) = unchanged(c) {
                    return Removal::Kept(keep);
                }
            }
        }
    }
    match trash.delete(&c.path) {
        Ok(()) => Removal::Deleted,
        Err(e) => Removal::Failed(e.to_string()),
    }
}

fn unchanged(c: &Candidate) -> Result<(), Keep> {
    if plain_file(&c.path)? == *c {
        Ok(())
    } else {
        Err(Keep::Changed)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SystemTrash;

impl Trasher for SystemTrash {
    fn available(&self, path: &Path) -> Option<bool> {
        trash_available(path)
    }

    fn trash(&self, path: &Path) -> io::Result<()> {
        system_trash(path)
    }

    fn delete(&self, path: &Path) -> io::Result<()> {
        std::fs::remove_file(path)
    }
}

fn system_trash(path: &Path) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    let context = {
        use trash::macos::{DeleteMethod, TrashContextExtMacos};
        let mut context = trash::TrashContext::default();
        // Finder would ask for permission to be controlled.
        context.set_delete_method(DeleteMethod::NsFileManager);
        context
    };
    #[cfg(not(target_os = "macos"))]
    let context = trash::TrashContext::default();
    context.delete(path).map_err(io::Error::other)
}

#[cfg(target_os = "linux")]
fn trash_available(path: &Path) -> Option<bool> {
    super::linux::available(path).ok()
}

/// Never certain that there is none: the system may make one.
#[cfg(all(unix, not(target_os = "linux")))]
fn trash_available(path: &Path) -> Option<bool> {
    use std::os::unix::fs::MetadataExt;
    let dev = |p: &Path| std::fs::metadata(p).map(|m| m.dev()).ok();
    let file = dev(path)?;
    if dirs::home_dir().and_then(|h| dev(&h)) == Some(file) {
        return Some(true);
    }
    // Another volume: its own trash folder must already exist at the volume's root.
    let mut root = path.parent();
    while let Some(dir) = root {
        match dir.parent() {
            Some(up) if dev(up) == Some(file) => root = Some(up),
            _ => break,
        }
    }
    let root = root?;
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    [
        ".Trashes".to_string(),
        ".Trash".into(),
        format!(".Trash-{uid}"),
    ]
    .iter()
    .any(|n| root.join(n).is_dir())
    .then_some(true)
}

#[cfg(windows)]
fn trash_available(path: &Path) -> Option<bool> {
    let path = path.to_string_lossy();
    (!path.starts_with(r"\\") || path.starts_with(r"\\?\")).then_some(true)
}
