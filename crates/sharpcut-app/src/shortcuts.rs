//! Actions that have keys, their defaults, key sequence parsing and the effective keymap.
//!
//! Syntax: modifiers `Mod` (Cmd on macOS, Ctrl on Windows; `Cmd` and `Ctrl` parse as `Mod`),
//! `Meta` (Control on macOS), `Alt` and `Shift`, then one key, joined with `+`: `Mod+Shift+Z`, `Alt+Left`, `[`.
//! Keys: a letter, digit or punctuation character, or a name from `NAMED`.
//!
//! Combinations with `Mod` are delivered by the native menu (`ui/main.slint` binds each menu
//! item's shortcut to `AppState.menu-keys`); all others by the window's key handler through
//! `Keymap::action_for`. Native plain-key accelerators would steal typing from text fields.

use std::collections::BTreeMap;
use std::fmt;

use slint::Keys;

use crate::AppState;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Area {
    Playback,
    Navigation,
    Segments,
    File,
    Edit,
    View,
}

impl Area {
    pub fn id(self) -> &'static str {
        match self {
            Area::Playback => "playback",
            Area::Navigation => "navigation",
            Area::Segments => "segments",
            Area::File => "file",
            Area::Edit => "edit",
            Area::View => "view",
        }
    }
}

pub struct Action {
    pub id: &'static str,
    pub keys: &'static str,
    pub area: Area,
    /// Slint statement the menu item runs; `main_slint_binds_every_action` ties it to `ui/main.slint`.
    pub call: &'static str,
    pub repeat: bool,
    pub remappable: bool,
}

const fn action(
    id: &'static str,
    keys: &'static str,
    area: Area,
    call: &'static str,
    repeat: bool,
) -> Action {
    Action {
        id,
        keys,
        area,
        call,
        repeat,
        remappable: true,
    }
}

const FULLSCREEN_KEYS: &str = if cfg!(target_os = "macos") {
    FULLSCREEN_MAC
} else {
    FULLSCREEN_OTHER
};
const FULLSCREEN_MAC: &str = "Meta+Mod+F";
const FULLSCREEN_OTHER: &str = "F11";

pub const ACTIONS: &[Action] = &[
    action(
        "play-pause",
        "Space",
        Area::Playback,
        "AppState.play-pause()",
        false,
    ),
    action(
        "step-back",
        "Left",
        Area::Navigation,
        "AppState.step(false)",
        true,
    ),
    action(
        "step-forward",
        "Right",
        Area::Navigation,
        "AppState.step(true)",
        true,
    ),
    action(
        "prev-cut",
        "Shift+Left",
        Area::Navigation,
        "AppState.prev-cut()",
        true,
    ),
    action(
        "next-cut",
        "Shift+Right",
        Area::Navigation,
        "AppState.next-cut()",
        true,
    ),
    action(
        "go-to-start",
        "Home",
        Area::Navigation,
        "AppState.go-to-start()",
        true,
    ),
    action(
        "go-to-end",
        "End",
        Area::Navigation,
        "AppState.go-to-end()",
        true,
    ),
    action(
        "go-to-segment-start",
        "Alt+Left",
        Area::Navigation,
        "AppState.go-to-segment-start()",
        false,
    ),
    action(
        "go-to-segment-end",
        "Alt+Right",
        Area::Navigation,
        "AppState.go-to-segment-end()",
        false,
    ),
    action(
        "insert-cut",
        "I",
        Area::Segments,
        "AppState.insert-cut()",
        false,
    ),
    action(
        "split-cut",
        "B",
        Area::Segments,
        "AppState.split-cut()",
        false,
    ),
    action(
        "remove-cut",
        "O",
        Area::Segments,
        "AppState.remove-cut()",
        false,
    ),
    action(
        "set-start",
        "[",
        Area::Segments,
        "AppState.set-start()",
        false,
    ),
    action("set-end", "]", Area::Segments, "AppState.set-end()", false),
    action(
        "open-media",
        "Mod+O",
        Area::File,
        "AppState.open-media()",
        false,
    ),
    action(
        "add-media",
        "Mod+Shift+O",
        Area::File,
        "AppState.add-media()",
        false,
    ),
    action(
        "open-folder",
        "Mod+Shift+F",
        Area::File,
        "AppState.open-folder()",
        false,
    ),
    action(
        "open-url",
        "Mod+U",
        Area::File,
        "AppState.open-url()",
        false,
    ),
    action(
        "save",
        "Mod+S",
        Area::File,
        "AppState.save-project()",
        false,
    ),
    action(
        "save-as",
        "Mod+Shift+S",
        Area::File,
        "AppState.save-as()",
        false,
    ),
    action("export", "Mod+E", Area::File, "AppState.export()", false),
    action(
        "capture-frame",
        "Mod+Shift+G",
        Area::File,
        "AppState.capture-frame()",
        false,
    ),
    Action {
        remappable: false,
        ..action(
            "show-settings",
            "Mod+,",
            Area::File,
            "AppState.show-settings()",
            false,
        )
    },
    action(
        "close-file",
        "Mod+W",
        Area::File,
        "AppState.close-file()",
        false,
    ),
    action(
        "working-folder",
        "Mod+Shift+W",
        Area::File,
        "AppState.working-folder()",
        false,
    ),
    action("undo", "Mod+Z", Area::Edit, "AppState.undo()", false),
    action("redo", "Mod+Shift+Z", Area::Edit, "AppState.redo()", false),
    // Last, so the menu key indices above stay put.
    action(
        "toggle-fullscreen",
        FULLSCREEN_KEYS,
        Area::View,
        "AppState.toggle-fullscreen()",
        false,
    ),
    action(
        "zoom-in",
        "Mod+=",
        Area::View,
        "AppState.timeline-zoom-in()",
        false,
    ),
    action(
        "zoom-out",
        "Mod+-",
        Area::View,
        "AppState.timeline-zoom-out()",
        false,
    ),
    action(
        "zoom-fit",
        "Mod+0",
        Area::View,
        "AppState.timeline-zoom-fit()",
        false,
    ),
    action(
        "toggle-segments",
        "Mod+1",
        Area::View,
        "AppState.toggle-segments()",
        false,
    ),
    action(
        "toggle-timeline",
        "Mod+2",
        Area::View,
        "AppState.toggle-timeline()",
        false,
    ),
    action(
        "toggle-jobs",
        "Mod+3",
        Area::View,
        "AppState.toggle-jobs()",
        false,
    ),
    action(
        "toggle-markers",
        "Mod+4",
        Area::View,
        "AppState.toggle-markers()",
        false,
    ),
];

pub fn action_index(id: &str) -> Option<usize> {
    ACTIONS.iter().position(|a| a.id == id)
}

const NAMED: &[(&str, &str)] = &[
    ("Space", " "),
    ("Left", "\u{f702}"),
    ("Right", "\u{f703}"),
    ("Up", "\u{f700}"),
    ("Down", "\u{f701}"),
    ("Home", "\u{f729}"),
    ("End", "\u{f72b}"),
    ("PageUp", "\u{f72c}"),
    ("PageDown", "\u{f72d}"),
    ("Backspace", "\u{8}"),
    ("Delete", "\u{7f}"),
    ("Escape", "\u{1b}"),
    ("Enter", "\n"),
    ("Tab", "\t"),
    ("F1", "\u{f704}"),
    ("F2", "\u{f705}"),
    ("F3", "\u{f706}"),
    ("F4", "\u{f707}"),
    ("F5", "\u{f708}"),
    ("F6", "\u{f709}"),
    ("F7", "\u{f70a}"),
    ("F8", "\u{f70b}"),
    ("F9", "\u{f70c}"),
    ("F10", "\u{f70d}"),
    ("F11", "\u{f70e}"),
    ("F12", "\u{f70f}"),
];

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Combo {
    pub meta: bool,
    pub modifier: bool,
    pub alt: bool,
    pub shift: bool,
    pub key: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParseError {
    Empty,
    NoKey,
    TwoKeys,
    UnknownKey(String),
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParseError::Empty => write!(f, "empty"),
            ParseError::NoKey => write!(f, "only modifiers"),
            ParseError::TwoKeys => write!(f, "more than one key"),
            ParseError::UnknownKey(k) => write!(f, "unknown key {k:?}"),
        }
    }
}

fn canonical_key(token: &str) -> Option<String> {
    if let Some((name, _)) = NAMED.iter().find(|(n, _)| n.eq_ignore_ascii_case(token)) {
        return Some((*name).to_string());
    }
    let mut chars = token.chars();
    let c = chars.next()?;
    if chars.next().is_some() || c.is_control() || c.is_whitespace() {
        return None;
    }
    Some(c.to_uppercase().collect())
}

impl Combo {
    pub fn parse(text: &str) -> Result<Combo, ParseError> {
        let text = text.trim();
        if text.is_empty() {
            return Err(ParseError::Empty);
        }
        let mut combo = Combo {
            meta: false,
            modifier: false,
            alt: false,
            shift: false,
            key: String::new(),
        };
        // A trailing "+" is the plus key: "Mod++".
        let (head, plus_key) = match text.strip_suffix('+') {
            Some(h) if h.is_empty() || h.ends_with('+') => (h.trim_end_matches('+'), true),
            _ => (text, false),
        };
        let mut keys = usize::from(plus_key);
        if plus_key {
            combo.key = "+".into();
        }
        for token in head.split('+').filter(|t| !t.is_empty()) {
            match token.to_ascii_lowercase().as_str() {
                "mod" | "cmd" | "ctrl" | "command" | "control" => combo.modifier = true,
                "meta" => combo.meta = true,
                "alt" | "opt" | "option" => combo.alt = true,
                "shift" => combo.shift = true,
                _ => {
                    keys += 1;
                    if keys > 1 {
                        return Err(ParseError::TwoKeys);
                    }
                    combo.key =
                        canonical_key(token).ok_or_else(|| ParseError::UnknownKey(token.into()))?;
                }
            }
        }
        if keys == 0 {
            return Err(ParseError::NoKey);
        }
        Ok(combo)
    }

    /// `None` for modifier-only presses and combinations with the Windows or physical Control key on macOS.
    /// Shift is dropped for characters it changes (`{` for `[`): the character already says it.
    pub fn from_event(
        text: &str,
        shift: bool,
        alt: bool,
        control: bool,
        meta: bool,
    ) -> Option<Combo> {
        if meta {
            return None;
        }
        let key = if let Some((name, _)) = NAMED.iter().find(|(_, t)| *t == text) {
            (*name).to_string()
        } else {
            let mut chars = text.chars();
            let c = chars.next()?;
            if chars.next().is_some() || c.is_control() || ('\u{f700}'..='\u{f8ff}').contains(&c) {
                return None;
            }
            c.to_uppercase().collect()
        };
        let plain_char = key.chars().count() == 1 && !key.chars().all(char::is_alphabetic);
        Some(Combo {
            meta: false,
            modifier: control,
            alt,
            shift: shift && !plain_char,
            key,
        })
    }

    pub fn is_named(&self) -> bool {
        NAMED.iter().any(|(n, _)| *n == self.key)
    }

    /// Text shown to the user: glyphs on macOS (Apple order), words joined with `+` elsewhere.
    pub fn display(&self, mac: bool) -> String {
        if mac {
            let key = match self.key.as_str() {
                "Left" => "←",
                "Right" => "→",
                "Up" => "↑",
                "Down" => "↓",
                "Backspace" => "⌫",
                "Delete" => "⌦",
                "Escape" => "⎋",
                "Enter" => "↩",
                "Tab" => "⇥",
                k => k,
            };
            format!(
                "{}{}{}{}{}",
                if self.meta { "⌃" } else { "" },
                if self.alt { "⌥" } else { "" },
                if self.shift { "⇧" } else { "" },
                if self.modifier { "⌘" } else { "" },
                key
            )
        } else {
            self.to_string().replace("Mod", "Ctrl")
        }
    }

    /// For the native menu; default (unbound) when Slint rejects it.
    pub fn to_keys(&self) -> Keys {
        let key = match self.key.as_str() {
            "Left" => "LeftArrow",
            "Right" => "RightArrow",
            "Up" => "UpArrow",
            "Down" => "DownArrow",
            "Enter" => "Return",
            k => k,
        };
        let mut parts = Vec::new();
        if self.meta {
            parts.push("Meta");
        }
        if self.modifier {
            parts.push("Control");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push("Shift");
        }
        let lower = key.to_lowercase();
        parts.push(
            if key.chars().count() == 1 && !key.chars().all(|c| c.is_ascii_alphabetic()) {
                &lower
            } else {
                key
            },
        );
        Keys::from_parts(parts).unwrap_or_default()
    }

    /// Never assignable: they would break text editing, quitting or leaving dialogs.
    pub fn reserved(&self) -> bool {
        if matches!(self.key.as_str(), "Escape" | "Enter" | "Tab" | "Backspace") {
            return true;
        }
        self.modifier
            && (matches!(
                self.key.as_str(),
                "Q" | "C"
                    | "V"
                    | "X"
                    | "A"
                    | "H"
                    | "M"
                    | "Left"
                    | "Right"
                    | "Home"
                    | "End"
                    | "Delete"
            ))
    }
}

impl fmt::Display for Combo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.meta {
            write!(f, "Meta+")?;
        }
        if self.modifier {
            write!(f, "Mod+")?;
        }
        if self.alt {
            write!(f, "Alt+")?;
        }
        if self.shift {
            write!(f, "Shift+")?;
        }
        write!(f, "{}", self.key)
    }
}

/// The effective bindings: defaults with the user's overrides applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keymap {
    bound: Vec<Option<Combo>>,
}

impl Default for Keymap {
    fn default() -> Self {
        Keymap::defaults()
    }
}

impl Keymap {
    pub fn defaults() -> Keymap {
        Keymap {
            bound: ACTIONS
                .iter()
                .map(|a| Some(Combo::parse(a.keys).expect("default keys parse")))
                .collect(),
        }
    }

    /// Unknown ids, unparsable or reserved keys and overrides of fixed actions are ignored; an empty value unassigns.
    /// A combination claimed twice stays with an override over a default, else the earlier action.
    pub fn from_overrides(overrides: &BTreeMap<String, String>) -> Keymap {
        let mut map = Keymap::defaults();
        for (id, text) in overrides {
            let Some(i) = action_index(id).filter(|&i| ACTIONS[i].remappable) else {
                continue;
            };
            if text.trim().is_empty() {
                map.bound[i] = None;
            } else if let Ok(c) = Combo::parse(text)
                && !c.reserved()
            {
                map.bound[i] = Some(c);
            }
        }
        // Overrides claim their keys first, then the untouched defaults; a loser is unassigned.
        let mut seen = std::collections::BTreeSet::new();
        for pass in [true, false] {
            for i in 0..map.bound.len() {
                if map.is_default(i) == pass {
                    continue;
                }
                if let Some(c) = &map.bound[i]
                    && !seen.insert(c.clone())
                {
                    map.bound[i] = None;
                }
            }
        }
        map
    }

    pub fn combo(&self, index: usize) -> Option<&Combo> {
        self.bound.get(index)?.as_ref()
    }

    pub fn index_for(&self, combo: &Combo) -> Option<usize> {
        self.bound.iter().position(|b| b.as_ref() == Some(combo))
    }

    /// Plain (no `Mod`) combinations only: the rest belong to the native menu.
    pub fn action_for(&self, combo: &Combo) -> Option<&'static Action> {
        if combo.modifier || combo.meta {
            return None;
        }
        self.index_for(combo).map(|i| &ACTIONS[i])
    }

    pub fn conflict(&self, index: usize, combo: &Combo) -> Option<usize> {
        self.index_for(combo).filter(|&i| i != index)
    }

    pub fn assign(&mut self, index: usize, combo: Option<Combo>) {
        if let Some(c) = &combo
            && let Some(other) = self.conflict(index, c)
        {
            self.bound[other] = None;
        }
        self.bound[index] = combo;
    }

    pub fn reset(&mut self, index: usize) {
        let default = Combo::parse(ACTIONS[index].keys).ok();
        self.assign(index, default);
    }

    pub fn is_default(&self, index: usize) -> bool {
        self.bound[index] == Combo::parse(ACTIONS[index].keys).ok()
    }

    pub fn overrides(&self) -> BTreeMap<String, String> {
        ACTIONS
            .iter()
            .enumerate()
            .filter(|(i, _)| !self.is_default(*i))
            .map(|(i, a)| {
                (
                    a.id.to_string(),
                    self.bound[i]
                        .as_ref()
                        .map(Combo::to_string)
                        .unwrap_or_default(),
                )
            })
            .collect()
    }

    /// Native menu shortcuts in table order: only `Mod` combinations.
    pub fn menu_keys(&self) -> Vec<Keys> {
        self.bound
            .iter()
            .map(|b| match b {
                Some(c) if c.modifier => c.to_keys(),
                _ => Keys::default(),
            })
            .collect()
    }
}

/// Runs the action's AppState callback.
pub fn dispatch(state: &AppState<'_>, id: &str) {
    match id {
        "play-pause" => state.invoke_play_pause(),
        "step-back" => state.invoke_step(false),
        "step-forward" => state.invoke_step(true),
        "prev-cut" => state.invoke_prev_cut(),
        "next-cut" => state.invoke_next_cut(),
        "go-to-start" => state.invoke_go_to_start(),
        "go-to-end" => state.invoke_go_to_end(),
        "go-to-segment-start" => state.invoke_go_to_segment_start(),
        "go-to-segment-end" => state.invoke_go_to_segment_end(),
        "insert-cut" => state.invoke_insert_cut(),
        "split-cut" => state.invoke_split_cut(),
        "remove-cut" => state.invoke_remove_cut(),
        "set-start" => state.invoke_set_start(),
        "set-end" => state.invoke_set_end(),
        "open-media" => state.invoke_open_media(),
        "add-media" => state.invoke_add_media(),
        "open-folder" => state.invoke_open_folder(),
        "open-url" => state.invoke_open_url(),
        "save" => state.invoke_save_project(),
        "save-as" => state.invoke_save_as(),
        "show-settings" => state.invoke_show_settings(),
        "undo" => state.invoke_undo(),
        "redo" => state.invoke_redo(),
        "export" => state.invoke_export(),
        "capture-frame" => state.invoke_capture_frame(),
        "toggle-fullscreen" => state.invoke_toggle_fullscreen(),
        "zoom-in" => state.invoke_timeline_zoom_in(),
        "zoom-out" => state.invoke_timeline_zoom_out(),
        "zoom-fit" => state.invoke_timeline_zoom_fit(),
        "toggle-segments" => state.invoke_toggle_segments(),
        "toggle-timeline" => state.invoke_toggle_timeline(),
        "toggle-jobs" => state.invoke_toggle_jobs(),
        "toggle-markers" => state.invoke_toggle_markers(),
        "close-file" => state.invoke_close_file(),
        "working-folder" => state.invoke_working_folder(),
        other => debug_assert!(false, "no dispatch for {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn ov(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    fn c(s: &str) -> Combo {
        Combo::parse(s).unwrap()
    }

    fn documented() -> BTreeSet<(String, String)> {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/SHORTCUTS.md");
        let text = std::fs::read_to_string(path).expect("docs/SHORTCUTS.md");
        text.lines()
            .filter_map(|l| {
                let cells: Vec<&str> = l.split('|').map(str::trim).collect();
                let action = cells.get(1)?.strip_prefix('`')?.strip_suffix('`')?;
                let cell = cells.get(3)?.strip_prefix('`')?.strip_suffix('`')?;
                let keys = match cell.split_once("`, macOS `") {
                    Some((_, mac)) if cfg!(target_os = "macos") => mac,
                    Some((other, _)) => other,
                    None => cell,
                };
                Some((keys.to_string(), action.to_string()))
            })
            .collect()
    }

    #[test]
    fn defaults_parse_and_do_not_collide() {
        let km = Keymap::defaults();
        let all: BTreeSet<_> = ACTIONS.iter().map(|a| a.keys).collect();
        assert_eq!(all.len(), ACTIONS.len());
        let ids: BTreeSet<_> = ACTIONS.iter().map(|a| a.id).collect();
        assert_eq!(ids.len(), ACTIONS.len());
        for (i, a) in ACTIONS.iter().enumerate() {
            assert_eq!(km.combo(i).unwrap().to_string(), a.keys);
            assert!(!km.combo(i).unwrap().reserved(), "{}", a.id);
        }
        assert!(km.overrides().is_empty());
    }

    #[test]
    fn parse_accepts_aliases_and_any_order() {
        assert_eq!(c("shift+cmd+z"), c("Mod+Shift+Z"));
        assert_eq!(c("Ctrl+Alt+Left").to_string(), "Mod+Alt+Left");
        assert_eq!(c("Option+shift+[").to_string(), "Alt+Shift+[");
        assert_eq!(c("Mod++").to_string(), "Mod++");
        assert_eq!(c("+").to_string(), "+");
        assert_eq!(c("space").key, "Space");
        assert_eq!(c("f5").key, "F5");
    }

    #[test]
    fn parse_rejects_bad_input() {
        assert_eq!(Combo::parse(""), Err(ParseError::Empty));
        assert_eq!(Combo::parse("Mod+Shift"), Err(ParseError::NoKey));
        assert_eq!(Combo::parse("A+B"), Err(ParseError::TwoKeys));
        assert!(matches!(
            Combo::parse("Mod+Nope"),
            Err(ParseError::UnknownKey(_))
        ));
    }

    #[test]
    fn print_parse_round_trips() {
        for a in ACTIONS {
            assert_eq!(c(a.keys).to_string(), a.keys);
        }
        for k in [
            "Alt+Shift+PageDown",
            "Mod+Alt+Shift+F12",
            "Shift+Delete",
            "Mod+.",
        ] {
            assert_eq!(c(k).to_string(), k);
        }
    }

    #[test]
    fn display_uses_glyphs_on_mac_and_words_elsewhere() {
        assert_eq!(c("Mod+Shift+Z").display(true), "⇧⌘Z");
        assert_eq!(c("Mod+Alt+Shift+K").display(true), "⌥⇧⌘K");
        assert_eq!(c("Alt+Left").display(true), "⌥←");
        assert_eq!(c("Mod+,").display(true), "⌘,");
        assert_eq!(c("Mod+Shift+Z").display(false), "Ctrl+Shift+Z");
        assert_eq!(c("Shift+Left").display(false), "Shift+Left");
    }

    #[test]
    fn events_map_to_combos() {
        let ev = |t: &str, s, a, ctl, m| Combo::from_event(t, s, a, ctl, m);
        assert_eq!(ev("i", false, false, false, false), Some(c("I")));
        assert_eq!(ev("I", true, false, false, false), Some(c("Shift+I")));
        assert_eq!(ev(" ", false, false, false, false), Some(c("Space")));
        assert_eq!(
            ev("\u{f702}", true, false, false, false),
            Some(c("Shift+Left"))
        );
        assert_eq!(
            ev("\u{f702}", false, true, false, false),
            Some(c("Alt+Left"))
        );
        assert_eq!(ev("{", true, false, false, false), Some(c("{")));
        assert_eq!(ev("z", false, false, true, false), Some(c("Mod+Z")));
        assert_eq!(ev("\u{10}", true, false, false, false), None);
        assert_eq!(ev("a", false, false, false, true), None);
    }

    #[test]
    fn overrides_apply_and_unknown_or_bad_ones_are_dropped() {
        let km = Keymap::from_overrides(&ov(&[
            ("insert-cut", "K"),
            ("remove-cut", ""),
            ("nonsense", "X"),
            ("set-start", "Mod+Nope"),
            ("undo", "Mod+Q"),
            ("show-settings", "F1"),
        ]));
        let at = |id: &str| km.combo(action_index(id).unwrap()).map(Combo::to_string);
        assert_eq!(at("insert-cut").as_deref(), Some("K"));
        assert_eq!(at("remove-cut"), None);
        assert_eq!(at("set-start").as_deref(), Some("["));
        assert_eq!(at("undo").as_deref(), Some("Mod+Z"));
        assert_eq!(at("show-settings").as_deref(), Some("Mod+,"));
        assert_eq!(
            km.overrides(),
            ov(&[("insert-cut", "K"), ("remove-cut", "")])
        );
    }

    #[test]
    fn a_stored_override_of_a_removed_action_is_ignored() {
        let km = Keymap::from_overrides(&ov(&[("toggle-video", "I")]));
        assert_eq!(km, Keymap::defaults());
    }

    #[test]
    fn a_doubly_claimed_combination_goes_to_the_override() {
        let km = Keymap::from_overrides(&ov(&[("step-forward", "I")]));
        let at = |id: &str| km.combo(action_index(id).unwrap()).map(Combo::to_string);
        assert_eq!(at("step-forward").as_deref(), Some("I"));
        assert_eq!(at("insert-cut"), None);
    }

    #[test]
    fn assign_replaces_the_conflicting_action_and_reset_restores() {
        let mut km = Keymap::defaults();
        let ins = action_index("insert-cut").unwrap();
        let rm = action_index("remove-cut").unwrap();
        assert_eq!(km.conflict(ins, &c("O")), Some(rm));
        assert_eq!(km.conflict(ins, &c("I")), None);
        km.assign(ins, Some(c("O")));
        assert_eq!(km.combo(rm), None);
        assert_eq!(
            km.overrides(),
            ov(&[("insert-cut", "O"), ("remove-cut", "")])
        );
        km.reset(rm);
        assert_eq!(km.combo(rm), Some(&c("O")));
        assert_eq!(km.combo(ins), None);
        km.reset(ins);
        assert_eq!(km, Keymap::defaults());
    }

    #[test]
    fn plain_lookup_skips_mod_combinations() {
        let km = Keymap::defaults();
        assert_eq!(km.action_for(&c("I")).unwrap().id, "insert-cut");
        assert_eq!(km.action_for(&c("Shift+Left")).unwrap().id, "prev-cut");
        assert!(km.action_for(&c("Mod+O")).is_none());
        assert!(km.action_for(&c("Z")).is_none());
    }

    #[test]
    fn menu_keys_hold_only_mod_combinations() {
        let km = Keymap::defaults();
        let keys = km.menu_keys();
        assert_eq!(keys.len(), ACTIONS.len());
        for (i, k) in keys.iter().enumerate() {
            assert_eq!(
                *k != Keys::default(),
                c(ACTIONS[i].keys).modifier,
                "{}",
                ACTIONS[i].id
            );
        }
    }

    #[test]
    fn reserved_combinations_are_flagged() {
        for k in ["Mod+Q", "Mod+C", "Escape", "Enter", "Backspace", "Mod+Left"] {
            assert!(c(k).reserved(), "{k}");
        }
        for k in ["Q", "Delete", "Alt+Left", "Mod+K"] {
            assert!(!c(k).reserved(), "{k}");
        }
    }

    #[test]
    fn docs_list_every_action_with_its_default() {
        let doc = documented();
        let table: BTreeSet<_> = ACTIONS
            .iter()
            .map(|a| (a.keys.to_string(), a.id.to_string()))
            .collect();
        assert_eq!(doc, table);
    }

    #[test]
    fn docs_are_the_generated_table() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/SHORTCUTS.md");
        let text = std::fs::read_to_string(path).unwrap();
        assert_eq!(text, docs_text(), "docs/SHORTCUTS.md is out of date");
    }

    #[test]
    fn every_action_has_a_label_in_the_ui() {
        let ui = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/ui/action_labels.slint"
        ))
        .unwrap();
        for a in ACTIONS {
            assert!(ui.contains(&format!("\"{}\"", a.id)), "{}", a.id);
        }
    }

    #[test]
    fn main_slint_binds_every_action_to_its_menu_item() {
        let ui =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/ui/main.slint")).unwrap();
        for (i, a) in ACTIONS.iter().enumerate() {
            let marker = format!("shortcut: AppState.menu-keys[{i}];");
            let at = ui
                .find(&marker)
                .unwrap_or_else(|| panic!("{} lacks {marker}", a.id));
            let item = &ui[at..];
            let end = item.find("MenuItem {").unwrap_or(item.len());
            let item = &item[..end];
            // Items that open a dialog go through `choose`, which makes the call.
            let chosen = item.split_once("root.choose(DialogId.").map(|(_, rest)| {
                let id = rest.split(')').next().unwrap();
                let branch = ui
                    .split_once(&format!("(id == DialogId.{id}) {{"))
                    .unwrap()
                    .1;
                branch.split('}').next().unwrap().contains(a.call)
            });
            assert!(
                chosen.unwrap_or_else(|| item.contains(a.call)),
                "{} lacks {}",
                a.id,
                a.call
            );
        }
    }

    fn docs_text() -> String {
        let mut out = String::from(
            "# Keyboard shortcuts\n\n`Mod` is Cmd on macOS and Ctrl on Windows. `Meta` is the macOS Control key. Keys can be changed in Settings; the table is checked against `crates/sharpcut-app/src/shortcuts.rs` by a test.\n\n| Action | Area | Keys |\n| --- | --- | --- |\n",
        );
        for a in ACTIONS {
            let keys = if a.id == "toggle-fullscreen" {
                format!("`{FULLSCREEN_OTHER}`, macOS `{FULLSCREEN_MAC}`")
            } else {
                format!("`{}`", a.keys)
            };
            out.push_str(&format!("| `{}` | {} | {keys} |\n", a.id, a.area.id()));
        }
        out
    }
}
