use std::fs::{self, File, FileTimes};
use std::time::{Duration, SystemTime};

use sharpcut_previews::{PreviewCache, cache_key};

fn put(cache: &PreviewCache, name: &str, len: usize, age_s: u64) {
    let p = cache.root().join(name);
    fs::write(&p, vec![0; len]).unwrap();
    let when = SystemTime::now() - Duration::from_secs(age_s);
    File::options()
        .write(true)
        .open(&p)
        .unwrap()
        .set_times(FileTimes::new().set_modified(when))
        .unwrap();
}

fn names(cache: &PreviewCache) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(cache.root())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    v.sort();
    v
}

#[test]
fn the_longest_unused_files_go_first_and_open_ones_stay() {
    let dir = tempfile::tempdir().unwrap();
    let c = PreviewCache::new(dir.path().to_path_buf());
    put(&c, "old.scpreview", 100, 300);
    put(&c, "old-a0.scwave", 100, 290);
    put(&c, "open.scpreview", 100, 400);
    put(&c, "new.scpreview", 100, 10);
    put(&c, "foreign.txt", 100, 900);
    c.evict(250, &["open".into()]);
    assert_eq!(
        names(&c),
        ["foreign.txt", "new.scpreview", "open.scpreview"]
    );
}

#[test]
fn using_a_file_protects_it() {
    let dir = tempfile::tempdir().unwrap();
    let c = PreviewCache::new(dir.path().to_path_buf());
    put(&c, "a.scpreview", 100, 300);
    put(&c, "b.scpreview", 100, 200);
    c.touch(&c.root().join("a.scpreview"));
    c.evict(150, &[]);
    assert_eq!(names(&c), ["a.scpreview"]);
}

#[test]
fn clear_removes_only_cache_files_and_leftovers() {
    let dir = tempfile::tempdir().unwrap();
    let c = PreviewCache::new(dir.path().to_path_buf());
    put(&c, "a.scpreview", 10, 1);
    put(&c, "a-a1.scwave", 10, 1);
    put(&c, "a.scpreview.1.tmp.part", 10, 1);
    put(&c, "keep.txt", 10, 1);
    assert_eq!(c.size(), 30);
    c.clear();
    assert_eq!(names(&c), ["keep.txt"]);
}

#[test]
fn a_changed_file_gets_a_new_key() {
    let p = std::path::Path::new("/m/a.mp4");
    let k = cache_key(p, 10, 1000);
    assert_eq!(k, cache_key(p, 10, 1000));
    assert_ne!(k, cache_key(p, 11, 1000));
    assert_ne!(k, cache_key(p, 10, 1001));
    assert_ne!(k, cache_key(std::path::Path::new("/m/b.mp4"), 10, 1000));
}

#[test]
fn a_file_without_a_key_yet_does_not_protect_everything() {
    let dir = tempfile::tempdir().unwrap();
    let c = PreviewCache::new(dir.path().to_path_buf());
    put(&c, "a.scpreview", 100, 300);
    c.evict(0, &[String::new()]);
    assert!(names(&c).is_empty());
}
