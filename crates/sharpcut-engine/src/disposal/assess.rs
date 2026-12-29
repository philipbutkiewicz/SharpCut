use std::path::{Path, PathBuf};
use std::time::SystemTime;

use sharpcut_media::remote;

use crate::jobs::same_place;

#[derive(Clone, Debug, Default)]
pub struct Outcome {
    pub sources: Vec<PathBuf>,
    pub outputs: Vec<PathBuf>,
    pub ok: bool,
    pub damaged: bool,
}

#[derive(Clone, Debug, Default)]
pub struct World {
    pub open: Vec<PathBuf>,
    pub busy: Vec<PathBuf>,
    pub written: Vec<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Keep {
    Unfinished,
    Damaged,
    NoOutput,
    IsOutput,
    Open,
    InUse,
    Remote,
    Missing,
    NotAFile,
    Unlistable,
    Changed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub path: PathBuf,
    pub size: u64,
    pub mtime: Option<SystemTime>,
}

#[derive(Clone, Debug, Default)]
pub struct Assessment {
    pub candidates: Vec<Candidate>,
    pub kept: Vec<(PathBuf, Keep)>,
}

impl Assessment {
    pub fn total_size(&self) -> u64 {
        self.candidates.iter().map(|c| c.size).sum()
    }
}

pub fn assess(jobs: &[Outcome], world: &World) -> Assessment {
    let mut seen: Vec<&Path> = Vec::new();
    let mut out = Assessment::default();
    for source in jobs.iter().flat_map(|j| &j.sources) {
        if seen.iter().any(|s| same_place(s, source)) {
            continue;
        }
        seen.push(source);
        match judge(source, jobs, world) {
            Ok(c) => out.candidates.push(c),
            Err(why) => out.kept.push((source.clone(), why)),
        }
    }
    out
}

fn judge(source: &Path, jobs: &[Outcome], world: &World) -> Result<Candidate, Keep> {
    if remote::is_remote(source) {
        return Err(Keep::Remote);
    }
    let users = jobs
        .iter()
        .filter(|j| j.sources.iter().any(|s| same_place(s, source)));
    for job in users {
        if !job.ok || job.outputs.is_empty() {
            return Err(Keep::Unfinished);
        }
        if job.damaged {
            return Err(Keep::Damaged);
        }
        if job.outputs.iter().any(|o| !non_empty(o)) {
            return Err(Keep::NoOutput);
        }
    }
    let outputs = jobs.iter().flat_map(|j| &j.outputs).chain(&world.written);
    if outputs.into_iter().any(|o| same_place(o, source)) {
        return Err(Keep::IsOutput);
    }
    check_world(source, world)?;
    plain_file(source)
}

/// Rechecked right before removal: the dialog may have waited for hours.
pub(crate) fn check_world(source: &Path, world: &World) -> Result<(), Keep> {
    if world.open.iter().any(|o| same_place(o, source)) {
        return Err(Keep::Open);
    }
    if world.busy.iter().any(|b| same_place(b, source)) {
        return Err(Keep::InUse);
    }
    Ok(())
}

pub(crate) fn plain_file(path: &Path) -> Result<Candidate, Keep> {
    let meta = std::fs::symlink_metadata(path).map_err(|_| Keep::Missing)?;
    if !meta.is_file() {
        return Err(Keep::NotAFile);
    }
    match path.to_str() {
        Some(s) if !s.contains(['\n', '\r']) => {}
        _ => return Err(Keep::Unlistable),
    }
    Ok(Candidate {
        path: path.to_path_buf(),
        size: meta.len(),
        mtime: meta.modified().ok(),
    })
}

fn non_empty(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0)
}
