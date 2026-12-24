//! Output names, space, unchanged inputs and part files of the tools.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use sharpcut_media::remote;

use super::{Destination, InputInfo, ToolEnv, ToolIssue, ToolRequest, ToolSpec};
use crate::export::location::check_destination;
use crate::export::outputs::OutputSet;
use crate::export::types::{BlockerKind, OnExists};
use crate::fs_detect::profile_or_strictest;
use crate::fs_profile::FsProfile;
use crate::jobs::Protected;
use crate::messages::MessageKey;
use crate::naming::{ExportCounters, NameContext, render, sanitise, truncate_keep_ext};
use crate::store::MediaIdentity;

/// Canonical spelling, also for a path that does not exist yet.
fn canonical(path: &Path) -> PathBuf {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    if let Ok(c) = fs::canonicalize(&abs) {
        return c;
    }
    match (abs.parent(), abs.file_name()) {
        (Some(p), Some(n)) => canonical(p).join(n),
        _ => abs,
    }
}

fn path_key(path: &Path, fs: &FsProfile) -> String {
    fs.name_key(&canonical(path).to_string_lossy())
}

#[cfg(unix)]
fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (fs::metadata(a), fs::metadata(b)) {
        (Ok(a), Ok(b)) => (a.dev(), a.ino()) == (b.dev(), b.ino()),
        _ => false,
    }
}

#[cfg(not(unix))]
fn same_file(a: &Path, b: &Path) -> bool {
    matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}

fn numbered(name: &str, n: u32, ext: &str, fs: &FsProfile) -> String {
    let mut stem = name.strip_suffix(ext).unwrap_or(name).to_string();
    let ext = if stem.len() < name.len() { ext } else { "" };
    loop {
        let out = format!("{stem} ({n}){ext}");
        if fs.fits_name(&out) || stem.pop().is_none() {
            return out;
        }
    }
}

fn blocked(input: &InputInfo, message: MessageKey) -> ToolIssue {
    ToolIssue {
        input: Some(input.id),
        message,
        blocks: true,
    }
}

/// One name per input, or one for Merge. `ext` may be given with or without its dot.
/// `listed` is every input of the list, skipped ones too: none is written over.
pub fn plan_names(
    inputs: &[&InputInfo],
    listed: &[&InputInfo],
    req: &ToolRequest,
    ext: &str,
    env: &ToolEnv,
) -> Result<Vec<PathBuf>, ToolIssue> {
    let outputs = match req.spec {
        ToolSpec::Merge { .. } => inputs.len().min(1),
        _ => inputs.len(),
    };
    let named: Vec<_> = inputs[..outputs].iter().map(|&i| (i, ext)).collect();
    plan_names_with(&named, listed, req, env)
}

/// [`plan_names`] for inputs that each have their own extension.
pub fn plan_names_with(
    inputs: &[(&InputInfo, &str)],
    listed: &[&InputInfo],
    req: &ToolRequest,
    env: &ToolEnv,
) -> Result<Vec<PathBuf>, ToolIssue> {
    let mut out: Vec<PathBuf> = Vec::with_capacity(inputs.len());
    let mut taken = HashSet::new();
    for &(input, ext) in inputs {
        let ext = format!(".{}", ext.trim_start_matches('.'));
        let dir = match &req.dest {
            Destination::Folder(dir) => dir.clone(),
            Destination::NextToSource if remote::is_remote(&input.path) => {
                return Err(blocked(input, MessageKey::ToolNeedsFolder));
            }
            Destination::NextToSource => match input.path.parent() {
                Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
                _ => PathBuf::from("."),
            },
        };
        let fs = profile_or_strictest(env.probe, &dir);
        let filename = remote::name(&input.path)
            .file_stem()
            .ok_or_else(|| blocked(input, MessageKey::NamesSourceHasNoName))?
            .to_string_lossy()
            .into_owned();
        let ctx = NameContext {
            filename,
            ext: ext.clone(),
            seg: None,
            epoch_ms: env.now_ms,
            counters: ExportCounters::default(),
            fs: fs.clone(),
        };
        let raw = render(&req.template, &ctx).map_err(|e| blocked(input, e.into()))?;
        let name = truncate_keep_ext(&sanitise(&raw, &fs), &fs);

        let is_source = |path: &Path| {
            let key = path_key(path, &fs);
            listed
                .iter()
                .filter(|i| !remote::is_remote(&i.path))
                .any(|i| same_file(path, &i.path) || path_key(&i.path, &fs) == key)
        };
        let mut path = dir.join(&name);
        if is_source(&path) {
            return Err(blocked(input, MessageKey::ToolOutputIsSource { name }));
        }
        let mut n = 0;
        while taken.contains(&path_key(&path, &fs))
            || is_source(&path)
            || (req.on_exists == OnExists::AutoNumber && path.symlink_metadata().is_ok())
        {
            n += 1;
            path = dir.join(numbered(&name, n, &ext, &fs));
        }
        taken.insert(path_key(&path, &fs));
        out.push(path);
    }
    Ok(out)
}

/// A rough estimate only warns about space and file size.
pub fn check_space(env: &ToolEnv, outputs: &[(PathBuf, u64)], rough: bool) -> Vec<ToolIssue> {
    let dir_of = |p: &Path| p.parent().map(Path::to_path_buf).unwrap_or_default();
    let volume = |dir: &Path| {
        env.probe
            .probe(dir)
            .ok()
            .map(|v| (v.label, v.total_bytes, v.free_bytes))
    };
    let volumes: Vec<_> = outputs.iter().map(|(p, _)| volume(&dir_of(p))).collect();
    let mut issues: Vec<ToolIssue> = Vec::new();
    let mut checked = HashSet::new();
    for (i, (path, _)) in outputs.iter().enumerate() {
        let dir = dir_of(path);
        if !checked.insert(dir.clone()) {
            continue;
        }
        let sizes: Vec<u64> = outputs
            .iter()
            .zip(&volumes)
            .filter(|(_, v)| **v == volumes[i])
            .map(|((_, size), _)| *size)
            .collect();
        let names: Vec<String> = outputs
            .iter()
            .filter(|(p, _)| dir_of(p) == dir)
            .filter_map(|(p, _)| Some(p.file_name()?.to_string_lossy().into_owned()))
            .collect();
        for b in check_destination(env.probe, &dir, &sizes, &names).1 {
            let estimate = matches!(
                b.kind,
                BlockerKind::NotEnoughSpace | BlockerKind::FileTooLarge
            );
            let issue = ToolIssue {
                input: None,
                message: if rough && estimate {
                    MessageKey::ToolEstimateTooLarge
                } else {
                    b.message
                },
                blocks: !(rough && estimate),
            };
            if !issues.contains(&issue) {
                issues.push(issue);
            }
        }
    }
    issues
}

/// Start must not run without an input still being read.
pub fn check_listed(req: &ToolRequest, found: &[&InputInfo]) -> Option<ToolIssue> {
    (found.len() < req.inputs.len()).then_some(ToolIssue {
        input: None,
        message: MessageKey::ToolInputNotReady,
        blocks: true,
    })
}

/// Names what an Overwrite request is about to replace.
pub fn replaced(req: &ToolRequest, outputs: &[PathBuf]) -> Vec<ToolIssue> {
    if req.on_exists != OnExists::Overwrite {
        return Vec::new();
    }
    outputs
        .iter()
        .filter(|p| p.symlink_metadata().is_ok())
        .map(|p| ToolIssue {
            input: None,
            message: MessageKey::ToolReplaces {
                name: p.file_name().unwrap_or_default().to_string_lossy().into(),
            },
            blocks: false,
        })
        .collect()
}

/// Network for a URL.
pub fn check_unchanged(input: &InputInfo) -> Result<(), MessageKey> {
    let name = || input.name.clone();
    if remote::is_remote(&input.path) {
        let Some(stamp) = &input.stamp else {
            return Ok(());
        };
        return remote::revalidate(&input.path, stamp).map_err(|e| match e {
            remote::RemoteError::Changed => MessageKey::ToolInputChanged { name: name() },
            e => e.into(),
        });
    }
    let now = MediaIdentity::of(&input.path)
        .map_err(|_| MessageKey::ToolInputUnreadable { name: name() })?;
    if (now.size, now.mtime_unix_ms) != (input.size, input.mtime_ms) {
        return Err(MessageKey::ToolInputChanged { name: name() });
    }
    Ok(())
}

/// Part files are removed on drop unless committed.
#[derive(Default)]
pub struct Writer {
    set: OutputSet,
}

impl Writer {
    pub fn part(&mut self, planned: &Path) -> io::Result<PathBuf> {
        self.set.part_path(planned)
    }

    pub fn commit(
        &mut self,
        planned: &Path,
        on_exists: OnExists,
        protected: &Protected,
    ) -> Result<PathBuf, MessageKey> {
        let failed = |e: io::Error| match e.kind() {
            io::ErrorKind::StorageFull => MessageKey::ExportDiskFull,
            _ => MessageKey::ExportMuxFailed,
        };
        let name = planned.file_name().unwrap_or_default().to_string_lossy();
        // An earlier job's output is kept and this one is numbered beside it.
        if on_exists == OnExists::Overwrite && !protected.written(planned) {
            if protected.contains(planned) {
                return Err(MessageKey::ToolOutputIsSource { name: name.into() });
            }
            // The old file goes away: the new one must be on disk first.
            let part = self
                .set
                .part_of(planned)
                .ok_or(MessageKey::ExportMuxFailed)?;
            fs::OpenOptions::new()
                .write(true)
                .open(part)
                .and_then(|f| f.sync_all())
                .map_err(failed)?;
            self.set.commit(planned, true).map_err(failed)?;
            return Ok(planned.to_path_buf());
        }
        let ext = planned
            .extension()
            .map_or_else(String::new, |e| format!(".{}", e.to_string_lossy()));
        let mut stem = name.strip_suffix(&ext).unwrap_or(&name).to_string();
        let mut path = planned.to_path_buf();
        let mut n = 0;
        while n < 1000 {
            if !protected.contains(&path) {
                match self.set.commit_to(planned, &path, false) {
                    Ok(()) => return Ok(path),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    // The number made the name too long.
                    Err(e)
                        if e.kind() == io::ErrorKind::InvalidFilename
                            && n > 0
                            && stem.pop().is_some() =>
                    {
                        n -= 1;
                    }
                    Err(e) => return Err(failed(e)),
                }
            }
            n += 1;
            path = planned.with_file_name(format!("{stem} ({n}){ext}"));
        }
        Err(MessageKey::ExportMuxFailed)
    }
}
