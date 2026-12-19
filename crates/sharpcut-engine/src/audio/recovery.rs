//! A note of each format changed, so that a run that dies can be undone by the next one.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Physical {
    pub rate: f64,
    pub format_id: u32,
    pub flags: u32,
    pub bytes_per_packet: u32,
    pub frames_per_packet: u32,
    pub bytes_per_frame: u32,
    pub channels: u32,
    pub bits: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Change {
    pub previous: Physical,
    pub set: Physical,
}

impl Change {
    /// Only if nobody has changed the format or taken the device since.
    pub(crate) fn should_restore(&self, current: &Physical, held: bool) -> bool {
        !held && *current == self.set
    }
}

/// Keyed by device UID. Failures are ignored: playing matters more than the note.
#[derive(Clone, Debug)]
pub(crate) struct Journal(pub PathBuf);

impl Journal {
    pub(crate) fn load(&self) -> BTreeMap<String, Change> {
        std::fs::read(&self.0)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub(crate) fn get(&self, device: &str) -> Option<Change> {
        self.load().remove(device)
    }

    pub(crate) fn put(&self, device: &str, change: Change) {
        let mut all = self.load();
        all.insert(device.to_string(), change);
        self.store(&all);
    }

    pub(crate) fn remove(&self, device: &str) {
        let mut all = self.load();
        if all.remove(device).is_some() {
            self.store(&all);
        }
    }

    fn store(&self, all: &BTreeMap<String, Change>) {
        if all.is_empty() {
            let _ = std::fs::remove_file(&self.0);
            return;
        }
        if let Some(dir) = self.0.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let Ok(bytes) = serde_json::to_vec(all) else {
            return;
        };
        let temp = self.0.with_extension("tmp");
        if std::fs::write(&temp, bytes).is_ok() {
            let _ = std::fs::rename(&temp, &self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn physical(rate: f64, bits: u32) -> Physical {
        Physical {
            rate,
            bits,
            ..Physical::default()
        }
    }

    #[test]
    fn entries_survive_a_reload_and_an_empty_journal_leaves_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal(dir.path().join("sub/restore.json"));
        let change = Change {
            previous: physical(48_000.0, 24),
            set: physical(96_000.0, 16),
        };
        assert_eq!(journal.get("a"), None);
        journal.put("a", change);
        journal.put("b", change);
        assert_eq!(Journal(journal.0.clone()).get("a"), Some(change));
        journal.remove("a");
        assert_eq!(journal.load().len(), 1);
        journal.remove("b");
        assert!(!journal.0.exists());
    }

    #[test]
    fn restores_only_an_untouched_free_device() {
        let change = Change {
            previous: physical(48_000.0, 24),
            set: physical(96_000.0, 16),
        };
        assert!(change.should_restore(&change.set, false));
        assert!(!change.should_restore(&change.set, true));
        assert!(!change.should_restore(&physical(44_100.0, 16), false));
    }
}
