//! Menu titles in `ui/main.slint`: Title Case, no key hints, `…` only where more input follows.

const SMALL_WORDS: &[&str] = &[
    "a", "an", "and", "as", "at", "by", "for", "from", "in", "of", "on", "or", "the", "to", "with",
];

const ELLIPSIS: &[&str] = &[
    "Pre-cache Media Previews",
    "Open Media",
    "Open Folder",
    "Open URL",
    "Add Media",
    "Open Project",
    "Working Folder",
    "Save As",
    "Export",
    "Relink Media",
    "Settings",
    "Set Start from Typed Time",
    "Set End from Typed Time",
    "Go to Typed Time",
    "Detect",
    "Merge Files",
    "Remux",
    "Transcode",
    "Rotate",
    "Crop",
    "Resize",
    "Batch Export",
    "Detect Objects",
    "Models",
    "Train Model",
    "YouTube",
    "CSV",
];

fn menu_titles() -> Vec<String> {
    let ui =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/ui/main.slint")).unwrap();
    let start = ui.find("MenuBar {").unwrap();
    let end = ui.find("main-scope :=").unwrap();
    ui[start..end]
        .lines()
        .filter_map(|l| l.trim().strip_prefix("title: @tr(\""))
        .map(|l| l.split('"').next().unwrap().to_string())
        .collect()
}

#[test]
fn menu_titles_are_title_case() {
    let titles = menu_titles();
    assert!(titles.len() > 20);
    for t in &titles {
        let text = t.trim_end_matches('…');
        for (i, w) in text.split(' ').enumerate() {
            let small = SMALL_WORDS.contains(&w);
            let first = w.chars().next().unwrap();
            if i > 0 && small {
                continue;
            }
            assert!(first.is_uppercase(), "{t:?}: {w:?} should be capitalised");
        }
        assert!(!t.contains("..."), "{t:?} uses three dots");
        assert!(
            !t.contains('(') && !t.contains(')'),
            "{t:?} carries a key hint"
        );
    }
}

#[test]
fn ellipsis_only_where_more_input_follows() {
    for t in menu_titles() {
        let base = t.trim_end_matches('…');
        assert_eq!(t.ends_with('…'), ELLIPSIS.contains(&base), "{t:?}");
    }
}

#[test]
fn translated_titles_keep_the_ellipsis_and_carry_no_hints() {
    let titles = menu_titles();
    for lang in ["pl", "ja"] {
        let po = std::fs::read_to_string(format!(
            "{}/../../i18n/{lang}.po",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap();
        for t in &titles {
            let needle = format!("msgid \"{t}\"\nmsgstr \"");
            let Some(at) = po.find(&needle) else {
                panic!("{lang}: no entry for {t:?}");
            };
            let rest = &po[at + needle.len()..];
            let tr = rest.split('"').next().unwrap();
            assert!(!tr.is_empty(), "{lang}: {t:?} untranslated");
            assert_eq!(
                t.ends_with('…'),
                tr.ends_with('…'),
                "{lang}: {t:?} -> {tr:?}"
            );
            assert!(!tr.contains("..."), "{lang}: {tr:?}");
            assert!(!tr.contains('('), "{lang}: {tr:?} has a hint");
        }
    }
}

fn main_slint() -> String {
    std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/ui/main.slint")).unwrap()
}

fn file_menu() -> String {
    let ui = main_slint();
    let start = ui.find("title: @tr(\"File\");").unwrap();
    let end = ui.find("title: @tr(\"Edit\");").unwrap();
    ui[start..end].to_string()
}

#[test]
fn file_menu_has_export_after_save_as() {
    let file = file_menu();
    let save = file.find("@tr(\"Save As…\")").unwrap();
    let export = file.find("@tr(\"Export…\")").expect("Export item");
    assert!(export > save);
    // Export is a section of its own.
    assert_eq!(file[save..export].matches("MenuSeparator").count(), 1);
}

#[test]
fn export_menu_item_disabled_without_media() {
    let file = file_menu();
    let at = file.find("@tr(\"Export…\")").unwrap();
    let item = &file[at..];
    let item = &item[..item.find("activated").unwrap()];
    assert!(item.contains("enabled: AppState.media-open;"), "{item}");
    let rest = &file[at..];
    assert!(
        rest[..rest.find("MenuSeparator").unwrap_or(rest.len())]
            .contains("root.choose(DialogId.export)")
    );
}

#[test]
fn tools_menu_order() {
    let titles = menu_titles();
    let at = titles
        .iter()
        .position(|t| t == "Tools")
        .expect("Tools menu");
    assert_eq!(
        titles[at + 1..at + 20],
        [
            "Merge Files…",
            "Remux…",
            "Transcode…",
            "Transformation",
            "Rotate…",
            "Crop…",
            "Resize…",
            "Batch Export…",
            "Export Chapters",
            "YouTube…",
            "CSV…",
            "Detect…",
            "Machine Learning",
            "Detect Objects…",
            "Models…",
            "Train Model…",
            "Other",
            "Pre-cache Media Previews…",
            "Jobs"
        ]
    );
}

#[test]
fn tools_menu_sections_are_separated() {
    let ui = main_slint();
    let start = ui.find("title: @tr(\"Tools\");").unwrap();
    let end = ui.find("title: @tr(\"Help\");").unwrap();
    let sections: Vec<Vec<&str>> = ui[start..end]
        .split("MenuSeparator")
        .map(|s| {
            s.lines()
                .filter_map(|l| l.trim().strip_prefix("title: @tr(\""))
                .filter_map(|l| l.split('"').next())
                .filter(|t| *t != "Tools" && *t != "YouTube…" && *t != "CSV…")
                .collect()
        })
        .collect();
    assert_eq!(
        sections,
        [
            vec![
                "Merge Files…",
                "Remux…",
                "Transcode…",
                "Transformation",
                "Rotate…",
                "Crop…",
                "Resize…",
                "Batch Export…"
            ],
            vec!["Export Chapters", "Detect…"],
            vec![
                "Machine Learning",
                "Detect Objects…",
                "Models…",
                "Train Model…",
                "Other",
                "Pre-cache Media Previews…"
            ],
            vec!["Jobs"],
        ]
    );
}
