use std::io;
use std::path::{Path, PathBuf};

use super::assess::{Candidate, Keep, World, check_world, plain_file};

/// The operating system's trash, or a stand-in.
pub trait Trasher: Send + Sync {
    /// Whether the volume of `path` has a trash; false means removal is permanent.
    fn available(&self, path: &Path) -> bool;
    fn trash(&self, path: &Path) -> io::Result<()>;
    fn delete(&self, path: &Path) -> io::Result<()>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Removal {
    Trashed,
    /// The volume has no trash.
    Deleted,
    Kept(Keep),
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct RemovalResult {
    pub path: PathBuf,
    pub result: Removal,
}

/// Each file on its own: one failure never stops or touches the others. A file
/// is deleted for good only where its volume has no trash.
pub fn remove(candidates: &[Candidate], world: &World, trash: &dyn Trasher) -> Vec<RemovalResult> {
    candidates
        .iter()
        .map(|c| RemovalResult {
            path: c.path.clone(),
            result: remove_one(c, world, trash),
        })
        .collect()
}

fn remove_one(c: &Candidate, world: &World, trash: &dyn Trasher) -> Removal {
    if let Err(keep) = check_world(&c.path, world) {
        return Removal::Kept(keep);
    }
    match plain_file(&c.path) {
        Ok(now) if now == *c => {}
        Ok(_) => return Removal::Kept(Keep::Changed),
        Err(keep) => return Removal::Kept(keep),
    }
    if !trash.available(&c.path) {
        return match trash.trash(&c.path).or_else(|_| trash.delete(&c.path)) {
            Ok(()) => Removal::Deleted,
            Err(e) => Removal::Failed(e.to_string()),
        };
    }
    match trash.trash(&c.path) {
        Ok(()) => Removal::Trashed,
        Err(e) => Removal::Failed(e.to_string()),
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SystemTrash;

impl Trasher for SystemTrash {
    fn available(&self, path: &Path) -> bool {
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

#[cfg(unix)]
fn trash_available(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let dev = |p: &Path| std::fs::metadata(p).map(|m| m.dev()).ok();
    let Some(file) = dev(path) else {
        return false;
    };
    if dirs::home_dir().and_then(|h| dev(&h)) == Some(file) {
        return true;
    }
    // Another volume: its own trash folder must already exist at the volume's root.
    let mut root = path.parent();
    while let Some(dir) = root {
        match dir.parent() {
            Some(up) if dev(up) == Some(file) => root = Some(up),
            _ => break,
        }
    }
    let Some(root) = root else {
        return false;
    };
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    [
        ".Trashes".to_string(),
        ".Trash".into(),
        format!(".Trash-{uid}"),
    ]
    .iter()
    .any(|n| root.join(n).is_dir())
}

#[cfg(windows)]
fn trash_available(path: &Path) -> bool {
    !path.to_string_lossy().starts_with(r"\\") || path.to_string_lossy().starts_with(r"\\?\")
}
