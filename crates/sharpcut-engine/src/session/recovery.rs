//! The recovery copy of the open project, and the offer of those left behind.

use super::*;

use std::panic::{self, AssertUnwindSafe};

use crate::recovery::{self, Claim, Recovery, file_stamp};

/// What `Recovery` asks about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoveryOffer {
    /// The project file's name without its extension.
    pub name: String,
    pub saved_unix_ms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryAnswer {
    /// Opens the copy as its project, with unsaved changes.
    Restore,
    Discard,
    /// Leaves it for the next start.
    Keep,
}

#[derive(Default)]
pub(super) struct Offers {
    /// Set by `CheckRecovery`: only then are copies written and offered.
    on: bool,
    queue: VecDeque<(Claim, Recovery)>,
}

impl Offers {
    pub(super) fn next(&self) -> Option<&Recovery> {
        self.queue.front().map(|(_, c)| c)
    }
}

/// What a project holds that counts as a change; view and audio track do not.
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
            name: c
                .original
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default(),
            saved_unix_ms: c.saved_unix_ms,
        });
        self.emit(SessionEvent::Recovery(offer));
    }

    pub(super) fn recover(&mut self, answer: RecoveryAnswer) {
        let Some((claim, copy)) = self.offers.queue.pop_front() else {
            return;
        };
        match answer {
            RecoveryAnswer::Restore => {
                // The others wait for the next start.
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
        let _ = self.store.touch_recent(&original);
        self.emit(SessionEvent::Recents(self.store.recents()));
        // Only the file the changes are based on is the app's to replace; any other is backed up.
        if base.is_some() && file_stamp(&original) == base {
            self.owned.insert(original.clone());
        } else {
            self.owned.remove(&original);
        }
        let saved = Project::read(&original).ok().map(|p| content(&p));
        self.start(project, Some(original), false);
        if let Some(l) = self.loaded.as_mut() {
            l.edited = true;
            l.touched = true;
            l.restored = true;
            l.saved = saved;
            l.base = base;
            l.copy = Some(claim);
        }
    }

    /// With auto-save off: the copy takes the unsaved changes, or goes when there are none.
    pub(super) fn keep_copy(&mut self) {
        if !self.offers.on {
            return;
        }
        let Some(l) = self.loaded.as_mut() else {
            return;
        };
        let Some(original) = l.explicit.clone() else {
            return;
        };
        if !l.edited || l.discarded {
            return;
        }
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
            Ok(()) => self.copy_failed = false,
            Err(_) => {
                self.retry_later();
                if !std::mem::replace(&mut self.copy_failed, true) {
                    self.reject(MessageKey::SessionRecoveryFailed);
                }
            }
        }
    }

    /// `project` is what the project's own file now holds.
    pub(super) fn saved_as(&mut self, project: &Project) {
        if let Some(l) = self.loaded.as_mut() {
            l.saved = Some(content(project));
            l.base = l.explicit.as_deref().and_then(file_stamp);
        }
        self.remove_copy();
    }

    fn remove_copy(&mut self) {
        if let Some(claim) = self.loaded.as_mut().and_then(|l| l.copy.take()) {
            claim.remove();
        }
    }

    /// Discard was answered for `cmd`: the copy goes if `cmd` drops the project, and stays with
    /// all it holds if it does not. Edits made after the answer are not covered by it.
    pub(super) fn discard_then(&mut self, cmd: UiCommand, edits: Option<u64>) {
        if edits == Some(self.edits)
            && let Some(l) = self.loaded.as_mut()
        {
            l.discarded = true;
        }
        // A panic must not leave the flag set: quitting would take the copy.
        let ran = panic::catch_unwind(AssertUnwindSafe(|| self.run_command(cmd)));
        if self
            .loaded
            .as_mut()
            .is_some_and(|l| std::mem::take(&mut l.discarded))
        {
            self.keep_copy();
        }
        if let Err(cause) = ran {
            panic::resume_unwind(cause);
        }
    }

    /// Before the open project goes away.
    pub(super) fn drop_discarded(&mut self) {
        if self.loaded.as_ref().is_some_and(|l| l.discarded) {
            self.remove_copy();
        }
    }
}
