use super::*;
use crate::project::newer_clips;

/// Small, so clips keep arriving and appending does not hold up the player.
const CHUNK: usize = 8;

pub(super) enum Job {
    Add(Vec<Checked>),
    Folder {
        paths: Vec<PathBuf>,
        add: bool,
        skipped: usize,
        last: bool,
    },
}

pub(super) enum Source {
    Checked(Box<Checked>),
    Path(PathBuf),
}

impl Controller {
    pub(super) fn open_folder(&mut self, files: Vec<PathBuf>, skipped: usize, add: bool) {
        if add && self.loaded.is_some() {
            if self.editor().is_none() {
                return self.reject(MessageKey::SessionBusyOpening);
            }
            if files.is_empty() {
                return self.reject(MessageKey::SessionFolderNoVideos);
            }
            return self.queue_folder(&files, true, skipped);
        }
        if let Some((saved, rest)) = self.saved_folder(&files) {
            self.open_media(saved);
            return self.queue_folder(&rest, false, skipped);
        }
        let first = files
            .iter()
            .enumerate()
            .find_map(|(i, p)| match check_media(p) {
                Ok(c) if c.info.duration.is_some() => Some((i, c)),
                _ => None,
            });
        let Some((i, first)) = first else {
            return self.reject(MessageKey::SessionFolderNoVideos);
        };
        // A folder with one video is that video, saved work included.
        if files.len() == 1 {
            self.open_media(files);
            return self.report_skipped(skipped);
        }
        self.invalidate_scans();
        self.flush();
        self.export.close();
        if self.newer_folder_project(&files) {
            self.tell_newer();
        }
        self.start(fresh_project(vec![first.id]), None, true);
        self.queue_folder(&files[i + 1..], false, skipped + i);
    }

    fn queue_folder(&mut self, files: &[PathBuf], add: bool, skipped: usize) {
        if files.is_empty() {
            return self.report_skipped(skipped);
        }
        // One clip first, so a second one shows up quickly.
        let (head, tail) = files.split_at(1);
        let chunks: Vec<&[PathBuf]> = std::iter::once(head).chain(tail.chunks(CHUNK)).collect();
        let n = chunks.len();
        for (i, paths) in chunks.into_iter().enumerate() {
            self.queued_scans.push_back(Job::Folder {
                paths: paths.to_vec(),
                add,
                skipped: if i == 0 { skipped } else { 0 },
                last: i + 1 == n,
            });
        }
        self.start_scan();
    }

    pub(super) fn report_skipped(&self, count: usize) {
        if count > 0 {
            self.reject(MessageKey::SessionFolderSkipped { count });
        }
    }

    fn saved_folder(&self, files: &[PathBuf]) -> Option<(Vec<PathBuf>, Vec<PathBuf>)> {
        if files.len() < 2 {
            return None;
        }
        let real: Vec<PathBuf> = files
            .iter()
            .map(|p| fs::canonicalize(p).unwrap_or_else(|_| p.clone()))
            .collect();
        let kept = self
            .saved_sidecar(&real)
            .or_else(|| self.saved_implicit(files))?;
        let rest = files
            .iter()
            .enumerate()
            .filter(|(i, _)| !kept.contains(i))
            .map(|(_, p)| p.clone())
            .collect();
        Some((kept.iter().map(|&i| files[i].clone()).collect(), rest))
    }

    /// Only one that would have been taken, and only where its clips can be counted.
    fn newer_folder_project(&self, files: &[PathBuf]) -> bool {
        let real: Vec<PathBuf> = files
            .iter()
            .map(|p| fs::canonicalize(p).unwrap_or_else(|_| p.clone()))
            .collect();
        let entries = real.first().and_then(|f| fs::read_dir(f.parent()?).ok());
        let beside = entries
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "sharpcut"))
            .filter(|p| newer_clips(p).is_some_and(|n| n > 1))
            .any(|p| {
                let mut names = real
                    .iter()
                    .flat_map(|f| sidecar_candidates(f).take(SIDECAR_SCAN));
                names.any(|n| n.file_name() == p.file_name())
            });
        let ids: Vec<MediaIdentity> = files
            .iter()
            .map_while(|p| MediaIdentity::of(p).ok())
            .collect();
        let implicit = |n| self.store.implicit_path(&ids[..n]);
        beside || (2..=ids.len()).any(|n| newer_clips(&implicit(n)) == Some(n))
    }

    /// The sidecar with the most clips, then the newest, all in the folder.
    fn saved_sidecar(&self, real: &[PathBuf]) -> Option<Vec<usize>> {
        let mut found = Vec::new();
        for entry in fs::read_dir(real[0].parent()?).ok()?.flatten() {
            let cand = entry.path();
            if cand.extension().is_none_or(|e| e != "sharpcut") {
                continue;
            }
            let Ok(project) = Project::read(&cand) else {
                continue;
            };
            let dir = real[0].parent()?;
            let kept: Option<Vec<usize>> = project
                .clips
                .iter()
                .map(|c| {
                    let stored = fs::canonicalize(&c.path).ok().filter(|p| real.contains(p));
                    let path = stored.or_else(|| beside(dir, c))?;
                    real.iter().position(|r| *r == path)
                })
                .collect();
            let Some(kept) = kept.filter(|k| k.len() > 1) else {
                continue;
            };
            // Only a name `open_media` looks for.
            let named = sidecar_candidates(&real[kept[0]])
                .take(SIDECAR_SCAN)
                .any(|p| p.file_name() == cand.file_name());
            if named {
                let changed = entry.metadata().and_then(|m| m.modified()).ok();
                found.push((kept.len(), changed, kept));
            }
        }
        found.sort();
        found
            .into_iter()
            .rev()
            .map(|(.., kept)| kept)
            .find(|kept| kept.iter().all(|&i| check_media(&real[i]).is_ok()))
    }

    /// Where the media folder is not writable.
    fn saved_implicit(&self, files: &[PathBuf]) -> Option<Vec<usize>> {
        let ids: Vec<MediaIdentity> = files
            .iter()
            .map_while(|p| MediaIdentity::of(p).ok())
            .collect();
        (2..=ids.len())
            .rev()
            .find(|&n| {
                Project::read(&self.store.implicit_path(&ids[..n]))
                    .is_ok_and(|p| p.clips.len() == n)
            })
            .map(|n| (0..n).collect())
    }
}
