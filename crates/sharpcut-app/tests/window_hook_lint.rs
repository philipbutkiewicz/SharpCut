//! Slint keeps one winit event callback per window: a second registration silently drops the first.

use std::path::Path;

fn calls(dir: &Path, found: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            calls(&path, found);
        } else if path.extension().is_some_and(|e| e == "rs") {
            let source = std::fs::read_to_string(&path).unwrap();
            let count = source.matches("on_winit_window_event(").count();
            found.extend(std::iter::repeat_n(path.display().to_string(), count));
        }
    }
}

#[test]
fn one_registration_of_the_winit_event_callback() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut found = Vec::new();
    for entry in std::fs::read_dir(crates).unwrap() {
        let src = entry.unwrap().path().join("src");
        if src.is_dir() {
            calls(&src, &mut found);
        }
    }
    assert_eq!(found.len(), 1, "{found:#?}");
}
