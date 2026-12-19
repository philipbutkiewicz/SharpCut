//! Open Folder: the first video opens at once, the others follow from the scan worker.

use super::*;

/// Small enough that clips keep arriving and the player is not held up appending them.
const CHUNK: usize = 8;

pub(super) enum Job {
    /// Already probed, from `AddMedia`.
    Add(Vec<Checked>),
    Folder {
        paths: Vec<PathBuf>,
        /// Added to an open project (an edit) as opposed to still opening the folder.
        add: bool,
        /// Skips known before the scan, counted once.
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

    /// An earlier project made of this folder's videos, and the videos it lacks.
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

    /// The sidecar with the most clips, then the newest, whose clips are all in the folder. Indices are in its clip order.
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

    /// Where the media folder is not writable: the longest implicit project over the first videos.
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
