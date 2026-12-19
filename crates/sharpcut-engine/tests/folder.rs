//! Which files count as videos, and what the open dialog offers.

use std::fs;

use sharpcut_engine::folder::{MediaFilter, VIDEO_EXTENSIONS, list_videos, media_filters};

#[test]
fn a_folder_lists_every_container_the_app_reads_and_skips_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let names = [
        "a.vob", "b.RM", "c.dav", "d.rmvb", "e.MPG", "f.m2ts", "g.mp4", "h.ogv", "i.asf",
    ];
    for n in names {
        fs::write(dir.path().join(n), b"x").unwrap();
    }
    for n in ["notes.txt", "song.dts", "clip.mp3", "x.sharpcut"] {
        fs::write(dir.path().join(n), b"x").unwrap();
    }
    let found = list_videos(dir.path()).unwrap();
    let mut got: Vec<String> = found
        .videos
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    got.sort();
    let mut want: Vec<String> = names.iter().map(|n| n.to_string()).collect();
    want.sort();
    assert_eq!(got, want);
    assert_eq!(found.skipped, 3, "the project file is not counted");
}

#[test]
fn extensions_are_lower_case_and_unique() {
    let mut seen = std::collections::BTreeSet::new();
    for e in VIDEO_EXTENSIONS {
        assert_eq!(*e, e.to_ascii_lowercase());
        assert!(!e.contains('.') && !e.contains('*'));
        assert!(seen.insert(*e), "{e} twice");
    }
    for e in [
        "vob", "rm", "dav", "mpg", "m2ts", "avi", "wmv", "flv", "ogv",
    ] {
        assert!(seen.contains(e), "{e}");
    }
}

#[test]
fn macos_offers_no_filter_so_any_file_can_be_picked() {
    assert!(media_filters(true).is_empty());
}

#[test]
fn other_systems_offer_videos_then_all_files() {
    let filters = media_filters(false);
    assert_eq!(filters.len(), 2);
    assert_eq!(filters[0], MediaFilter::Video(VIDEO_EXTENSIONS));
    assert_eq!(filters[1], MediaFilter::All);
}
