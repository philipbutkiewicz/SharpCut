//! Fails when a user-visible string slips into the UI without `@tr`, or when a catalog is
//! incomplete. Pure text checks: no window, no gettext tools.

use std::path::{Path, PathBuf};

const TEXT_PROPS: &[&str] = &[
    "text",
    "label",
    "title",
    "placeholder",
    "placeholder-text",
    "tooltip",
    "tooltip-text",
    "hint",
    "error",
    "detail",
    "trailing",
    "caption",
    "secondary-text",
    "tertiary-text",
    "primary-text",
    "action-text",
    "accessible-label",
    "accessible-description",
    "current-text",
    "status-text",
    "field-name",
];

/// Files that are developer-only and never shipped to users.
const SKIPPED_FILES: &[(&str, &str)] = &[("gallery.slint", "developer gallery of the controls")];

/// (file, literal, reason). Anything else without `@tr` is a failure. Literals with no
/// letters (clocks, separators, numbers) and single characters are always fine.
const ALLOWED_LITERALS: &[(&str, &str, &str)] = &[
    (
        "dialogs_segments.slint",
        "Copyright © 2021-2026 Conflagrate",
        "copyright line, never translated",
    ),
    ("detect.slint", "dB", "unit symbol"),
    (
        "transport.slint",
        "0.25x",
        "speed preset, a number with a unit symbol",
    ),
    (
        "transport.slint",
        "0.5x",
        "speed preset, a number with a unit symbol",
    ),
    (
        "transport.slint",
        "1x",
        "speed preset, a number with a unit symbol",
    ),
    (
        "transport.slint",
        "1.5x",
        "speed preset, a number with a unit symbol",
    ),
    (
        "transport.slint",
        "2x",
        "speed preset, a number with a unit symbol",
    ),
    (
        "transport.slint",
        "4x",
        "speed preset, a number with a unit symbol",
    ),
];

fn ui_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("ui")
}

fn slint_files() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for dir in [
        ui_dir(),
        ui_dir().join("controls"),
        ui_dir().join("tools"),
        ui_dir().join("training"),
    ] {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.extension().is_some_and(|x| x == "slint") {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

fn strip_comments(src: &str) -> String {
    let mut out = String::new();
    let mut chars = src.chars().peekable();
    let mut in_str = false;
    while let Some(c) = chars.next() {
        if in_str {
            out.push(c);
            if c == '\\' {
                out.extend(chars.next());
            } else if c == '"' {
                in_str = false;
            }
        } else if c == '"' {
            in_str = true;
            out.push(c);
        } else if c == '/' && chars.peek() == Some(&'/') {
            while chars.peek().is_some_and(|n| *n != '\n') {
                chars.next();
            }
        } else if c == '/' && chars.peek() == Some(&'*') {
            chars.next();
            while let Some(n) = chars.next() {
                if n == '*' && chars.peek() == Some(&'/') {
                    chars.next();
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Replaces `@tr(...)` and `@image-url(...)` calls (balanced, string aware) with a blank.
fn blank_calls(expr: &str) -> String {
    let mut out = String::new();
    let b: Vec<char> = expr.chars().collect();
    let mut i = 0;
    while i < b.len() {
        let rest: String = b[i..].iter().take(12).collect();
        if rest.starts_with("@tr(") || rest.starts_with("@image-url(") {
            let mut depth = 0;
            let mut in_str = false;
            while i < b.len() {
                let c = b[i];
                if in_str {
                    if c == '\\' {
                        i += 1;
                    } else if c == '"' {
                        in_str = false;
                    }
                } else if c == '"' {
                    in_str = true;
                } else if c == '(' {
                    depth += 1;
                } else if c == ')' {
                    depth -= 1;
                    if depth == 0 {
                        i += 1;
                        break;
                    }
                }
                i += 1;
            }
            out.push(' ');
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

fn literals(expr: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur: Option<String> = None;
    let mut chars = expr.chars();
    while let Some(c) = chars.next() {
        match &mut cur {
            Some(s) => match c {
                '\\' => s.extend(chars.next()),
                '"' => out.push(cur.take().unwrap()),
                _ => s.push(c),
            },
            None if c == '"' => cur = Some(String::new()),
            None => {}
        }
    }
    out
}

fn is_symbolic(lit: &str) -> bool {
    lit.chars().count() <= 1 || !lit.chars().any(char::is_alphabetic)
}

/// `prop: expr;` statements for the given property names, plus string array literals.
fn visible_expressions(src: &str) -> Vec<(String, String)> {
    let src = strip_comments(src);
    let chars: Vec<char> = src.chars().collect();
    let mut found = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == ':' {
            let mut j = i;
            while j > 0 && chars[j - 1].is_whitespace() {
                j -= 1;
            }
            let end = j;
            while j > 0 && (chars[j - 1].is_alphanumeric() || chars[j - 1] == '-') {
                j -= 1;
            }
            let name: String = chars[j..end].iter().collect();
            let before = if j > 0 { chars[j - 1] } else { ' ' };
            if TEXT_PROPS.contains(&name.as_str()) && !before.is_alphanumeric() && before != '.' {
                let mut k = i + 1;
                let mut in_str = false;
                while k < chars.len() {
                    if in_str {
                        if chars[k] == '\\' {
                            k += 1;
                        } else if chars[k] == '"' {
                            in_str = false;
                        }
                    } else if chars[k] == '"' {
                        in_str = true;
                    } else if chars[k] == ';' {
                        break;
                    }
                    k += 1;
                }
                let expr: String = chars[i + 1..k.min(chars.len())].iter().collect();
                found.push((name, expr));
                i = k;
            }
        }
        i += 1;
    }
    for line in src.lines() {
        if line.contains("<[string]>") {
            found.push(("string array".into(), line.to_string()));
        }
    }
    found
}

fn violations(file: &str, src: &str) -> Vec<String> {
    let mut bad = Vec::new();
    for (prop, expr) in visible_expressions(src) {
        for lit in literals(&blank_calls(&expr)) {
            let allowed = is_symbolic(&lit)
                || ALLOWED_LITERALS
                    .iter()
                    .any(|(f, l, _)| *f == file && *l == lit);
            if !allowed {
                bad.push(format!("{file}: {prop}: \"{lit}\""));
            }
        }
    }
    bad
}

#[test]
fn every_visible_slint_string_goes_through_tr() {
    let mut bad = Vec::new();
    for path in slint_files() {
        let file = path.file_name().unwrap().to_string_lossy().into_owned();
        if SKIPPED_FILES.iter().any(|(f, _)| *f == file) {
            continue;
        }
        bad.extend(violations(&file, &std::fs::read_to_string(&path).unwrap()));
    }
    assert!(bad.is_empty(), "strings without @tr:\n{}", bad.join("\n"));
}

#[test]
fn the_lint_catches_what_it_should() {
    let src = r#"
        Text { text: "Hello"; }
        Text { text: @tr("Hello"); }
        Text { text: cond ? @tr("a") : "Bye"; }
        Button { label: @tr("x", "y") + " items"; }
        Text { text: "12:30"; }
        Text { accessible-label: "Close"; }
        property <[string]> opts: ["One", @tr("Two")];
        Text { font-family: "Menlo"; }
    "#;
    let bad = violations("t.slint", src);
    assert_eq!(
        bad,
        [
            "t.slint: text: \"Hello\"",
            "t.slint: text: \"Bye\"",
            "t.slint: label: \" items\"",
            "t.slint: accessible-label: \"Close\"",
            "t.slint: string array: \"One\"",
        ]
    );
}

#[test]
fn every_allow_list_entry_is_still_used() {
    let all: Vec<(String, String)> = slint_files()
        .iter()
        .map(|p| {
            (
                p.file_name().unwrap().to_string_lossy().into_owned(),
                std::fs::read_to_string(p).unwrap(),
            )
        })
        .collect();
    for (file, lit, reason) in ALLOWED_LITERALS {
        assert!(!reason.is_empty());
        let src = &all.iter().find(|(f, _)| f == file).expect("file exists").1;
        assert!(
            src.contains(&format!("\"{lit}\"")),
            "stale allow-list entry {file}: {lit}"
        );
    }
}

#[test]
fn native_dialogs_do_not_carry_english_literals() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = vec![dir.join("bind/project.rs"), dir.join("bind/settings.rs")];
    files.extend([dir.join("bind/segments.rs"), dir.join("bind/menu.rs")]);
    for f in files {
        let src = std::fs::read_to_string(&f).unwrap();
        let production = src.split("#[cfg(test)]").next().unwrap();
        for needle in [".set_title(\"", ".add_filter(\"", ".set_description(\""] {
            assert!(
                !production.contains(needle),
                "{}: native dialog text must come from AppState (@tr), found {needle}",
                f.display()
            );
        }
    }
}

struct Entry {
    ctx: Option<String>,
    id: String,
    plural: bool,
    strs: Vec<String>,
    fuzzy: bool,
}

fn unquote(s: &str) -> String {
    let inner = s.trim().trim_start_matches('"').trim_end_matches('"');
    inner
        .replace("\\n", "\n")
        .replace("\\\"", "\"")
        .replace("\\\\", "\\")
}

fn entries(po: &str) -> Vec<Entry> {
    let mut out: Vec<Entry> = Vec::new();
    let mut cur: Option<Entry> = None;
    let mut target = 0; // 0 ctx, 1 id, 2 plural, 3+n str n
    let mut fuzzy = false;
    for line in po.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            out.extend(cur.take());
            fuzzy = false;
        } else if let Some(c) = line.strip_prefix("#,") {
            fuzzy |= c.contains("fuzzy");
        } else if line.starts_with('#') {
        } else if let Some(r) = line.strip_prefix("msgctxt ") {
            out.extend(cur.take());
            cur = Some(Entry {
                ctx: Some(unquote(r)),
                id: String::new(),
                plural: false,
                strs: vec![],
                fuzzy,
            });
            target = 0;
        } else if let Some(r) = line.strip_prefix("msgid_plural ") {
            let e = cur.as_mut().unwrap();
            e.plural = true;
            let _ = r;
            target = 2;
        } else if let Some(r) = line.strip_prefix("msgid ") {
            if cur
                .as_ref()
                .is_none_or(|e| !e.id.is_empty() || e.ctx.is_none())
            {
                out.extend(cur.take());
                cur = Some(Entry {
                    ctx: None,
                    id: String::new(),
                    plural: false,
                    strs: vec![],
                    fuzzy,
                });
            }
            cur.as_mut().unwrap().id = unquote(r);
            target = 1;
        } else if let Some(r) = line.strip_prefix("msgstr[") {
            let (n, v) = r.split_once("] ").unwrap();
            let n: usize = n.parse().unwrap();
            let e = cur.as_mut().unwrap();
            e.strs.resize(n + 1, String::new());
            e.strs[n] = unquote(v);
            target = 3 + n;
        } else if let Some(r) = line.strip_prefix("msgstr ") {
            cur.as_mut().unwrap().strs = vec![unquote(r)];
            target = 3;
        } else if line.starts_with('"') {
            let e = cur.as_mut().unwrap();
            let piece = unquote(line);
            match target {
                0 => e.ctx.as_mut().unwrap().push_str(&piece),
                1 => e.id.push_str(&piece),
                2 => {}
                t => e.strs[t - 3].push_str(&piece),
            }
        }
    }
    out.extend(cur.take());
    out.into_iter().filter(|e| !e.id.is_empty()).collect()
}

const LANGS: &[(&str, usize)] = &[
    ("de", 2),
    ("es", 2),
    ("fr", 2),
    ("it", 2),
    ("ja", 1),
    ("ko", 1),
    ("pl", 3),
    ("zh-Hans", 1),
];

fn placeholders(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(i) = rest.find('{') {
        let Some(j) = rest[i..].find('}') else { break };
        out.push(rest[i..i + j + 1].to_string());
        rest = &rest[i + j + 1..];
    }
    out.sort();
    out
}

fn nplurals(po: &str) -> usize {
    let line = po
        .lines()
        .find(|l| l.contains("Plural-Forms: nplurals="))
        .expect("Plural-Forms header");
    let n = line.split("nplurals=").nth(1).unwrap();
    n[..n.find(';').unwrap()].parse().unwrap()
}

#[test]
fn every_pot_msgid_is_translated_in_every_language_and_nothing_is_fuzzy() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../i18n");
    let pot = entries(&std::fs::read_to_string(root.join("sharpcut.pot")).unwrap());
    assert!(pot.len() > 100, "pot looks empty: {}", pot.len());
    for (lang, forms) in LANGS {
        let text = std::fs::read_to_string(root.join(format!("{lang}.po"))).unwrap();
        assert_eq!(nplurals(&text), *forms, "{lang}: Plural-Forms header");
        assert!(
            text.contains(&format!("\"Language: {lang}\\n\"")),
            "{lang}: Language header"
        );
        let po = entries(&text);
        for want in &pot {
            let got = po
                .iter()
                .find(|e| e.id == want.id && e.ctx == want.ctx)
                .unwrap_or_else(|| panic!("{lang}: missing msgid {:?}", want.id));
            assert!(!got.fuzzy, "{lang}: fuzzy {:?}", want.id);
            assert!(
                !got.strs.is_empty() && got.strs.iter().all(|s| !s.is_empty()),
                "{lang}: untranslated {:?}",
                want.id
            );
            if want.plural {
                assert_eq!(
                    got.strs.len(),
                    *forms,
                    "{lang}: plural forms of {:?}",
                    want.id
                );
            } else {
                assert_eq!(got.strs.len(), 1, "{lang}: {:?}", want.id);
            }
            for s in &got.strs {
                assert_eq!(
                    placeholders(s),
                    placeholders(&want.id),
                    "{lang}: placeholders of {:?}",
                    want.id
                );
                assert!(!s.contains('\u{2014}'), "{lang}: em dash in {:?}", want.id);
            }
        }
        assert_eq!(po.len(), pot.len(), "{lang}: stray entries");
    }
}

#[test]
fn every_language_has_a_catalog_file_and_nothing_else_is_in_the_folder() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../i18n");
    let mut found: Vec<String> = std::fs::read_dir(&root)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| !n.starts_with("._"))
        .collect();
    found.sort();
    let mut want: Vec<String> = LANGS.iter().map(|(l, _)| format!("{l}.po")).collect();
    want.extend(["en.po".into(), "sharpcut.pot".into()]);
    want.sort();
    assert_eq!(found, want);
}

fn catalog(lang: &str) -> Vec<Entry> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../i18n");
    entries(&std::fs::read_to_string(root.join(format!("{lang}.po"))).unwrap())
}

#[test]
fn polish_writes_decimals_with_a_comma() {
    let dotted: Vec<String> = catalog("pl")
        .iter()
        .flat_map(|e| &e.strs)
        // The dot before milliseconds in a time is not a decimal mark.
        .map(|s| s.replace("1:02.500", ""))
        .filter(|s| {
            s.as_bytes()
                .windows(3)
                .any(|w| w[0].is_ascii_digit() && w[1] == b'.' && w[2].is_ascii_digit())
        })
        .collect();
    assert_eq!(dotted, Vec::<String>::new());
}

/// 動画 is the file or clip, 映像 the picture stream next to 音声. ビデオ stays in product names.
#[test]
fn japanese_uses_one_word_for_each_sense_of_video() {
    let entries = catalog("ja");
    let loose: Vec<&String> = entries
        .iter()
        .flat_map(|e| &e.strs)
        .filter(|s| {
            s.replace("DVD ビデオ", "")
                .replace("空間ビデオ", "")
                .contains("ビデオ")
        })
        .collect();
    assert_eq!(loose, Vec::<&String>::new());
    for (id, word) in [
        ("Video", "映像"),
        ("Hardware video decoding failed", "映像"),
        ("The video could not be opened", "動画"),
        ("There is no video to edit", "動画"),
    ] {
        let entry = entries.iter().find(|e| e.id == id).unwrap();
        assert!(entry.strs[0].contains(word), "{id}: {}", entry.strs[0]);
    }
}

/// The owner wants licences behind Help > Licenses and nowhere else.
#[test]
fn only_the_licenses_window_mentions_licences() {
    const ALLOWED: &[&str] = &["Licenses", "Open licenses folder"];
    let words = ["licen", "gpl", "apache", "nothing is downloaded"];
    let mut found = Vec::new();
    for file in slint_files() {
        let src = strip_comments(&std::fs::read_to_string(&file).unwrap());
        let code: Vec<&str> = src.lines().filter(|l| !l.starts_with("import ")).collect();
        for lit in literals(&code.join("\n")) {
            let lower = lit.to_lowercase();
            if words.iter().any(|w| lower.contains(w)) && !ALLOWED.contains(&lit.as_str()) {
                found.push(format!("{}: {lit}", file.display()));
            }
        }
    }
    assert!(found.is_empty(), "{found:#?}");
}
