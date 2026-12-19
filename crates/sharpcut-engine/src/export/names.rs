use std::collections::HashSet;
use std::path::{Path, PathBuf};

use super::types::{ExportMode, OnExists};
use crate::fs_profile::FsProfile;
use crate::naming::{ExportCounters, NamesError, SegNameInfo, generate_cut_names};

#[derive(Clone, Debug)]
pub struct NamedOutput {
    pub file_name: String,
    pub path: PathBuf,
    pub collides: bool,
}

#[derive(Clone, Debug)]
pub struct NameItem {
    pub clip_path: PathBuf,
    pub info: SegNameInfo,
    pub dir: PathBuf,
}

pub struct NameInputs<'a> {
    pub mode: ExportMode,
    pub template: &'a str,
    pub ext: &'a str,
    pub items: &'a [NameItem],
    pub epoch_ms: u64,
    pub counter: ExportCounters,
    /// Files no output may name: every project clip (exported or not) and the project file.
    /// The clips of `items` are always included.
    pub protected: &'a [PathBuf],
}

/// Canonical spelling, also for a path whose tail does not exist yet.
fn canonical(path: &Path) -> PathBuf {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    if let Ok(c) = std::fs::canonicalize(&abs) {
        return c;
    }
    match (abs.parent(), abs.file_name()) {
        (Some(p), Some(n)) => canonical(p).join(n),
        _ => abs,
    }
}

/// Like `canonical`, but a final symlink is not followed.
fn entry(path: &Path) -> PathBuf {
    match (path.parent(), path.file_name()) {
        (Some(p), Some(n)) => canonical(p).join(n),
        _ => canonical(path),
    }
}

fn path_key(path: &Path, fs: &FsProfile) -> String {
    fs.name_key(&path.to_string_lossy())
}

#[cfg(unix)]
fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

#[cfg(not(unix))]
fn same_file(a: &Path, b: &Path) -> bool {
    matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}

pub(crate) fn is_protected<'a>(
    out: &Path,
    protected: impl IntoIterator<Item = &'a PathBuf>,
    fs: &FsProfile,
) -> bool {
    let keys = |p: &Path| [path_key(&entry(p), fs), path_key(&canonical(p), fs)];
    let out_keys = keys(out);
    protected
        .into_iter()
        .any(|p| same_file(out, p) || keys(p).iter().any(|k| out_keys.contains(k)))
}

fn named(dir: &Path, name: String) -> NamedOutput {
    let path = dir.join(&name);
    NamedOutput {
        collides: path.symlink_metadata().is_ok(),
        file_name: name,
        path,
    }
}

pub fn name_outputs(
    inp: &NameInputs,
    fs_for: &dyn Fn(&Path) -> FsProfile,
) -> Result<Vec<NamedOutput>, NamesError> {
    let Some(first) = inp.items.first() else {
        return Ok(Vec::new());
    };
    let protected: Vec<&PathBuf> = inp
        .protected
        .iter()
        .chain(inp.items.iter().map(|i| &i.clip_path))
        .collect();
    let check = |out: &Path, fs: &FsProfile| {
        if is_protected(out, protected.iter().copied(), fs) {
            Err(NamesError::SameAsSource)
        } else {
            Ok(())
        }
    };
    match inp.mode {
        ExportMode::Merge => {
            let last = inp.items.last().unwrap_or(first);
            let label = inp
                .items
                .iter()
                .map(|i| i.info.label.as_str())
                .filter(|l| !l.is_empty())
                .collect::<Vec<_>>()
                .join(", ");
            let info = SegNameInfo {
                from: first.info.from,
                to: last.info.to,
                number: 1,
                total: 1,
                selected_number: 1,
                label,
            };
            let fs = fs_for(&first.dir);
            let r = generate_cut_names(
                inp.template,
                &first.clip_path,
                inp.ext,
                &[info],
                inp.epoch_ms,
                inp.counter,
                &fs,
            )?;
            for n in &r.names {
                check(&first.dir.join(n), &fs)?;
            }
            Ok(r.names.into_iter().map(|n| named(&first.dir, n)).collect())
        }
        ExportMode::Separate => {
            let mut outs = Vec::with_capacity(inp.items.len());
            let mut seen = HashSet::new();
            let mut dups = Vec::new();
            for item in inp.items {
                let fs = fs_for(&item.dir);
                let r = generate_cut_names(
                    inp.template,
                    &item.clip_path,
                    inp.ext,
                    std::slice::from_ref(&item.info),
                    inp.epoch_ms,
                    inp.counter,
                    &fs,
                )?;
                for n in r.names {
                    let path = item.dir.join(&n);
                    check(&path, &fs)?;
                    if !seen.insert(path_key(&entry(&path), &fs)) {
                        dups.push(n.clone());
                    }
                    outs.push(named(&item.dir, n));
                }
            }
            if !dups.is_empty() {
                return Err(NamesError::DuplicateNames { names: dups });
            }
            Ok(outs)
        }
    }
}

fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name, ""),
    }
}

/// `protected` as in `NameInputs`.
pub fn resolve_collisions(
    outs: &mut [NamedOutput],
    on_exists: OnExists,
    fs: &FsProfile,
    protected: &[PathBuf],
) {
    if on_exists == OnExists::Overwrite {
        return;
    }
    for i in 0..outs.len() {
        if !outs[i].collides {
            continue;
        }
        let dir = outs[i]
            .path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        let taken: HashSet<String> = outs
            .iter()
            .enumerate()
            .filter(|&(j, _)| j != i)
            .map(|(_, o)| path_key(&entry(&o.path), fs))
            .collect();
        let (stem, ext) = {
            let (s, e) = split_ext(&outs[i].file_name);
            (s.to_string(), e.to_string())
        };
        let mut n = 1u32;
        loop {
            let suffix = format!(" ({n})");
            let mut s = stem.clone();
            let mut cand = format!("{s}{suffix}{ext}");
            while !fs.fits_name(&cand) && s.pop().is_some() {
                cand = format!("{s}{suffix}{ext}");
            }
            let path = dir.join(&cand);
            if path.symlink_metadata().is_err()
                && !taken.contains(&path_key(&entry(&path), fs))
                && !is_protected(&path, protected, fs)
            {
                outs[i].file_name = cand;
                outs[i].path = path;
                outs[i].collides = false;
                break;
            }
            n += 1;
        }
    }
}
