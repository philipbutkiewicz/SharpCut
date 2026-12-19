//! The Shortcuts tab of the settings dialog. Edits a copy of the keymap; the dialog's apply
//! path asks `edited_overrides` for what to store. The shell calls `open` when the dialog
//! opens and `close` when it closes.

use std::cell::RefCell;
use std::collections::BTreeMap;

use slint::{ComponentHandle, ModelRc, VecModel};

use super::menu;
use crate::shortcuts::{ACTIONS, Combo, Keymap};
use crate::{KeyRow, MainWindow, ShortcutsState};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    None,
    Reserved,
    Conflict(usize),
}

pub struct Editor {
    pub keymap: Keymap,
    pub capturing: Option<usize>,
    pub notice: Notice,
    pending: Option<(usize, Combo)>,
}

impl Editor {
    pub fn new(keymap: Keymap) -> Editor {
        Editor {
            keymap,
            capturing: None,
            notice: Notice::None,
            pending: None,
        }
    }

    pub fn change(&mut self, index: usize) {
        if ACTIONS[index].remappable {
            self.capturing = Some(index);
            self.notice = Notice::None;
            self.pending = None;
        }
    }

    pub fn cancel(&mut self) {
        self.capturing = None;
        self.notice = Notice::None;
        self.pending = None;
    }

    pub fn captured(&mut self, text: &str, shift: bool, alt: bool, control: bool, meta: bool) {
        let Some(index) = self.capturing else { return };
        let plain = !(shift || alt || control || meta);
        if plain && text == "\u{1b}" {
            return self.cancel();
        }
        if plain && text == "\u{8}" {
            self.keymap.assign(index, None);
            return self.cancel();
        }
        let Some(combo) = Combo::from_event(text, shift, alt, control, meta) else {
            return;
        };
        if combo.reserved() {
            self.notice = Notice::Reserved;
        } else if let Some(other) = self.keymap.conflict(index, &combo) {
            self.capturing = None;
            self.notice = Notice::Conflict(other);
            self.pending = Some((index, combo));
        } else {
            self.keymap.assign(index, Some(combo));
            self.cancel();
        }
    }

    pub fn replace(&mut self) {
        if let Some((index, combo)) = self.pending.take() {
            self.keymap.assign(index, Some(combo));
        }
        self.cancel();
    }

    pub fn reset(&mut self, index: usize) {
        self.keymap.reset(index);
        self.cancel();
    }

    pub fn reset_all(&mut self) {
        self.keymap = Keymap::defaults();
        self.cancel();
    }

    fn rows(&self) -> Vec<KeyRow> {
        let mac = cfg!(target_os = "macos");
        ACTIONS
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let combo = self.keymap.combo(i);
                KeyRow {
                    action: a.id.into(),
                    area: a.area.id().into(),
                    keys: combo.map(|c| c.display(mac)).unwrap_or_default().into(),
                    assigned: combo.is_some(),
                    custom: !self.keymap.is_default(i),
                    fixed: !a.remappable,
                    first_in_area: i == 0 || ACTIONS[i - 1].area != a.area,
                }
            })
            .collect()
    }
}

thread_local! {
    static EDIT: RefCell<Option<Editor>> = const { RefCell::new(None) };
}

fn with_editor(win: &MainWindow, f: impl FnOnce(&mut Editor)) {
    EDIT.with(|e| {
        if let Some(ed) = e.borrow_mut().as_mut() {
            f(ed);
        }
    });
    refresh(win);
}

fn refresh(win: &MainWindow) {
    let s = win.global::<ShortcutsState>();
    EDIT.with(|e| {
        let e = e.borrow();
        let Some(ed) = e.as_ref() else {
            s.set_rows(ModelRc::default());
            s.set_capturing(-1);
            s.set_notice(0);
            return;
        };
        s.set_rows(ModelRc::new(VecModel::from(ed.rows())));
        s.set_capturing(ed.capturing.map_or(-1, |i| i as i32));
        let (notice, other) = match ed.notice {
            Notice::None => (0, ""),
            Notice::Reserved => (1, ""),
            Notice::Conflict(i) => (2, ACTIONS[i].id),
        };
        s.set_notice(notice);
        s.set_conflict_action(other.into());
        s.set_custom_any(ed.keymap != Keymap::defaults());
    });
}

pub fn bind(win: &MainWindow) {
    let s = win.global::<ShortcutsState>();
    let w = win.as_weak();
    let edit = move |f: Box<dyn FnOnce(&mut Editor)>| {
        if let Some(win) = w.upgrade() {
            with_editor(&win, f);
        }
    };
    let e = edit.clone();
    s.on_change(move |i| {
        e(Box::new(move |ed| ed.change(i as usize)));
    });
    let e = edit.clone();
    s.on_reset(move |i| {
        e(Box::new(move |ed| ed.reset(i as usize)));
    });
    let e = edit.clone();
    s.on_reset_all(move || e(Box::new(Editor::reset_all)));
    let e = edit.clone();
    s.on_cancel_capture(move || e(Box::new(Editor::cancel)));
    let e = edit.clone();
    s.on_replace(move || e(Box::new(Editor::replace)));
    s.on_captured(move |text, shift, alt, control, meta| {
        edit(Box::new(move |ed| {
            ed.captured(&text, shift, alt, control, meta)
        }));
    });
}

/// Starts editing a copy of the active keymap.
pub fn open(win: &MainWindow) {
    EDIT.with(|e| *e.borrow_mut() = Some(Editor::new(menu::keymap())));
    refresh(win);
}

pub fn close(win: &MainWindow) {
    EDIT.with(|e| *e.borrow_mut() = None);
    refresh(win);
}

/// The overrides to store when they differ from the active keymap, else `None`.
pub fn edited_overrides() -> Option<BTreeMap<String, String>> {
    EDIT.with(|e| {
        let e = e.borrow();
        let ed = e.as_ref()?;
        (ed.keymap != menu::keymap()).then(|| ed.keymap.overrides())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shortcuts::action_index;

    fn ed() -> Editor {
        Editor::new(Keymap::defaults())
    }

    fn at(ed: &Editor, id: &str) -> Option<String> {
        ed.keymap
            .combo(action_index(id).unwrap())
            .map(Combo::to_string)
    }

    fn press(ed: &mut Editor, text: &str, shift: bool) {
        ed.captured(text, shift, false, false, false);
    }

    #[test]
    fn a_free_key_is_assigned_and_ends_capture() {
        let mut e = ed();
        e.change(action_index("insert-cut").unwrap());
        press(&mut e, "k", false);
        assert_eq!(at(&e, "insert-cut").as_deref(), Some("K"));
        assert_eq!(e.capturing, None);
    }

    #[test]
    fn escape_cancels_and_backspace_clears() {
        let mut e = ed();
        let i = action_index("insert-cut").unwrap();
        e.change(i);
        press(&mut e, "\u{1b}", false);
        assert_eq!(at(&e, "insert-cut").as_deref(), Some("I"));
        assert_eq!(e.capturing, None);
        e.change(i);
        press(&mut e, "\u{8}", false);
        assert_eq!(at(&e, "insert-cut"), None);
        assert_eq!(e.keymap.overrides()["insert-cut"], "");
    }

    #[test]
    fn modifier_only_presses_are_ignored() {
        let mut e = ed();
        e.change(0);
        press(&mut e, "\u{10}", true);
        assert_eq!(e.capturing, Some(0));
    }

    #[test]
    fn reserved_keys_are_refused_and_capture_continues() {
        let mut e = ed();
        let i = action_index("insert-cut").unwrap();
        e.change(i);
        e.captured("q", false, false, true, false);
        assert_eq!(e.notice, Notice::Reserved);
        assert_eq!(e.capturing, Some(i));
        assert_eq!(at(&e, "insert-cut").as_deref(), Some("I"));
    }

    #[test]
    fn a_taken_key_asks_and_replace_moves_it() {
        let mut e = ed();
        let ins = action_index("insert-cut").unwrap();
        let rm = action_index("remove-cut").unwrap();
        e.change(ins);
        press(&mut e, "o", false);
        assert_eq!(e.notice, Notice::Conflict(rm));
        assert_eq!(at(&e, "insert-cut").as_deref(), Some("I"));
        e.replace();
        assert_eq!(at(&e, "insert-cut").as_deref(), Some("O"));
        assert_eq!(at(&e, "remove-cut"), None);
        assert_eq!(e.notice, Notice::None);
    }

    #[test]
    fn cancelling_a_conflict_changes_nothing() {
        let mut e = ed();
        e.change(action_index("insert-cut").unwrap());
        press(&mut e, "o", false);
        e.cancel();
        assert_eq!(e.keymap, Keymap::defaults());
    }

    #[test]
    fn fixed_actions_cannot_be_changed_and_reset_all_restores() {
        let mut e = ed();
        e.change(action_index("show-settings").unwrap());
        assert_eq!(e.capturing, None);
        e.change(0);
        press(&mut e, "k", false);
        assert_ne!(e.keymap, Keymap::defaults());
        e.reset_all();
        assert_eq!(e.keymap, Keymap::defaults());
    }

    #[test]
    fn rows_group_by_area() {
        let rows = ed().rows();
        assert_eq!(rows.len(), ACTIONS.len());
        assert!(rows[0].first_in_area);
        assert_eq!(rows.iter().filter(|r| r.first_in_area).count(), 6);
        assert!(
            rows.iter()
                .find(|r| r.action == "show-settings")
                .unwrap()
                .fixed
        );
    }
}
