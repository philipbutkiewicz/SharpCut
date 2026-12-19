//! The working folder: the project's own, else the global default, else none.

use std::path::{Path, PathBuf};

use crate::fs_detect::system_probe;
use crate::messages::MessageKey;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkingFolderSource {
    Project,
    Setting,
    None,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkingFolder {
    pub path: Option<PathBuf>,
    pub source: WorkingFolderSource,
}

fn set(p: Option<&Path>) -> Option<&Path> {
    p.filter(|p| !p.as_os_str().is_empty())
}

pub fn resolve(project: Option<&Path>, global: Option<&Path>) -> WorkingFolder {
    match (set(project), set(global)) {
        (Some(p), _) => WorkingFolder {
            path: Some(p.to_path_buf()),
            source: WorkingFolderSource::Project,
        },
        (None, Some(g)) => WorkingFolder {
            path: Some(g.to_path_buf()),
            source: WorkingFolderSource::Setting,
        },
        (None, None) => WorkingFolder {
            path: None,
            source: WorkingFolderSource::None,
        },
    }
}

/// The folder exists, or can be made below one that does, and can be written to.
pub fn validate(path: &Path) -> Result<(), MessageKey> {
    let mut at = path;
    let existing = loop {
        match std::fs::metadata(at) {
            Ok(m) => break m,
            Err(_) => match at.parent() {
                Some(p) if !p.as_os_str().is_empty() => at = p,
                _ => return Err(MessageKey::WorkingFolderCreateFailed),
            },
        }
    };
    if !existing.is_dir() {
        return Err(MessageKey::WorkingFolderCreateFailed);
    }
    match system_probe().probe(at) {
        Ok(v) if !v.read_only => Ok(()),
        _ => Err(MessageKey::WorkingFolderReadOnly),
    }
}
