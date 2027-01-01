use super::*;

use std::panic::{self, AssertUnwindSafe};

use crate::recovery::{self, Claim, Recovery, file_stamp};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoveryOffer {
    pub name: String,
    pub saved_unix_ms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryAnswer {
    Restore,
    Discard,
    Keep,
}

#[derive(Default)]
pub(super) struct Offers {
    on: bool,
    queue: VecDeque<(Claim, Recovery)>,
}

impl Offers {
    pub(super) fn next(&self) -> Option<&Recovery> {
        self.queue.front().map(|(_, c)| c)
    }
}

pub(super) fn content(project: &Project) -> Project {
    let mut p = project.clone();
    p.view = ViewState::default();
    p.audio_track = None;
    for c in &mut p.clips {
        c.duration = None;
    }
    p
}

impl Controller {
    pub(super) fn check_recovery(&mut self) {
        self.offers.on = true;
        self.offers.queue = recovery::orphans(&self.recovery_dir).into();
        self.emit_offer();
    }

    fn emit_offer(&self) {
        let offer = self.offers.next().map(|c| RecoveryOffer {
            name: self
                .named(c)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default(),
            saved_unix_ms: c.saved_unix_ms,
        });
        self.emit(SessionEvent::Recovery(offer));
    }

    /// An implicit project's file name is a hash.
    fn named(&self, copy: &Recovery) -> PathBuf {
        match copy.project.clips.first() {
            Some(clip) if self.store.is_implicit(&copy.original) => remote::name(&clip.path),
            _ => copy.original.clone(),
        }
    }

    pub(super) fn recover(&mut self, answer: RecoveryAnswer) {
        let Some((claim, copy)) = self.offers.queue.pop_front() else {
            return;
        };
        match answer {
            RecoveryAnswer::Restore => {
                self.offers.queue.clear();
                self.emit(SessionEvent::Recovery(None));
                self.restore(claim, copy);
            }
            RecoveryAnswer::Discard => {
                claim.remove();
                self.emit_offer();
            }
            RecoveryAnswer::Keep => {
                drop(claim);
                self.emit_offer();
            }
        }
    }

    fn restore(&mut self, claim: Claim, copy: Recovery) {
        let Recovery {
            original,
            base,
            mut project,
            ..
        } = copy;
        self.flush();
        let dir = original.parent().unwrap_or(Path::new(""));
        for c in &mut project.clips {
            if !remote::is_remote(&c.path)
                && !c.path.exists()
                && let Some(found) = beside(dir, c)
            {
                c.path = found;
            }
        }
        self.export.close();
        self.invalidate_scans();
        let implicit = self.store.is_implicit(&original);
        if !implicit {
            let _ = self.store.touch_recent(&original);
            self.emit(SessionEvent::Recents(self.store.recents()));
        }
        if base.is_some() && file_stamp(&original) == base {
            self.owned.insert(original.clone());
        } else {
            self.owned.remove(&original);
        }
        let saved = Project::read(&original).ok().map(|p| content(&p));
        self.start(project, (!implicit).then_some(original), false);
        if let Some(l) = self.loaded.as_mut() {
            l.edited = true;
            l.touched = true;
            l.restored = true;
            l.saved = saved;
            l.base = base;
            l.copy = Some(claim);
        }
    }

    pub(super) fn keep_copy(&mut self) {
        if !self.offers.on {
            return;
        }
        if !self.unsaved() {
            return;
        }
        let Some(original) = self.target_path() else {
            return;
        };
        let Some(l) = self.loaded.as_mut().filter(|l| !l.discarded) else {
            return;
        };
        let now = snapshot_of(l);
        if l.saved.as_ref() == Some(&content(&now)) {
            return self.remove_copy();
        }
        let claim = match l.copy.take() {
            Some(claim) => Ok(claim),
            None => Claim::new(&self.recovery_dir),
        };
        let written = claim.and_then(|claim| {
            let written = claim.write(&original, l.base.as_deref(), &now);
            l.copy = Some(claim);
            written
        });
        match written {
            Ok(()) => {
                l.copied = Some(self.edits);
                self.copy_failed = false;
            }
            Err(_) => {
                self.retry_later();
                if !std::mem::replace(&mut self.copy_failed, true) {
                    self.reject(MessageKey::SessionRecoveryFailed);
                }
            }
        }
    }

    pub(super) fn saved_as(&mut self, project: &Project) {
        if let Some(l) = self.loaded.as_mut() {
            l.saved = Some(content(project));
            l.base = l.explicit.as_deref().and_then(file_stamp);
        }
        self.remove_copy();
    }

    pub(super) fn remove_copy(&mut self) {
        if let Some(claim) = self.loaded.as_mut().and_then(|l| l.copy.take()) {
            claim.remove();
        }
    }

    pub(super) fn discard_then(&mut self, cmd: UiCommand, edits: Option<u64>) {
        if edits == Some(self.edits)
            && let Some(l) = self.loaded.as_mut()
        {
            l.discarded = true;
        }
        let ran = panic::catch_unwind(AssertUnwindSafe(|| self.run_command(cmd)));
        if self
            .loaded
            .as_mut()
            .is_some_and(|l| std::mem::take(&mut l.discarded))
        {
            // The flush before a replacement that failed gave them up.
            if self.may_autosave() && self.loaded.as_ref().is_some_and(|l| l.unwritten) {
                self.retry_later();
            }
            self.keep_copy();
        }
        if let Err(cause) = ran {
            panic::resume_unwind(cause);
        }
    }

    pub(super) fn drop_discarded(&mut self) {
        if self.loaded.as_ref().is_some_and(|l| l.discarded) {
            self.remove_copy();
        }
    }
}
