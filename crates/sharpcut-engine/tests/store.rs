use std::fs;
use std::path::{Path, PathBuf};

use sharpcut_engine::ClipId;
use sharpcut_engine::project::{MediaRef, Project, ViewState};
use sharpcut_engine::store::{MediaIdentity, ProjectStore, Staleness, check};

fn ident(path: &str, size: u64, mtime: i64) -> MediaIdentity {
    MediaIdentity {
        path: PathBuf::from(path),
        size,
        mtime_unix_ms: mtime,
    }
}

fn write_media(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let p = dir.join(name);
    fs::write(&p, bytes).unwrap();
    p
}

fn listing(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

fn media_ref(id: u64, ident: &MediaIdentity) -> MediaRef {
    MediaRef {
        id: ClipId(id),
        path: ident.path.clone(),
        size: ident.size,
        mtime_unix_ms: ident.mtime_unix_ms,
        duration: None,
    }
}

fn project(clips: Vec<MediaRef>) -> Project {
    Project {
        format_version: sharpcut_engine::project::FORMAT_VERSION,
        clips,
        segments: Vec::new(),
        audio_track: None,
        view: ViewState::default(),
        markers: Vec::new(),
        detections: Vec::new(),
        working_folder: None,
    }
}

#[test]
fn key_is_pinned() {
    let id = ident("/media/a.mp4", 1234, 1_700_000_000_000);
    assert_eq!(id.key(), "de0d5b1ac2139203");
    let store = ProjectStore::new(PathBuf::from("/r"));
    let path = store.implicit_path(&[id.clone(), id]);
    assert_eq!(path, PathBuf::from("/r/implicit/8bedf40396f873d9.sharpcut"));
}

#[test]
fn implicit_path_depends_on_ordered_identities() {
    let store = ProjectStore::new(PathBuf::from("/r"));
    let a = ident("/m/a.mp4", 10, 1);
    let b = ident("/m/b.mp4", 20, 2);
    let base = store.implicit_path(&[a.clone(), b.clone()]);
    assert_eq!(base, store.implicit_path(&[a.clone(), b.clone()]));
    assert_ne!(base, store.implicit_path(&[b.clone(), a.clone()]));
    assert_ne!(base, store.implicit_path(std::slice::from_ref(&a)));
    let c = ident("/m/c.mp4", 30, 3);
    assert_ne!(
        base,
        store.implicit_path(&[a.clone(), b.clone(), c.clone()])
    );
    assert_ne!(
        base,
        store.implicit_path(&[ident("/m/a.mp4", 10, 99), b.clone()])
    );
    assert_ne!(
        base,
        store.implicit_path(&[ident("/m/a.mp4", 11, 1), b.clone()])
    );
    assert!(base.starts_with("/r/implicit"));
    assert_eq!(base.extension().unwrap(), "sharpcut");
}

#[test]
fn identity_of_reads_size_and_mtime() {
    let d = tempfile::tempdir().unwrap();
    let p = write_media(d.path(), "a.mp4", b"12345");
    let id = MediaIdentity::of(&p).unwrap();
    assert_eq!(id.size, 5);
    assert!(id.mtime_unix_ms > 1_600_000_000_000);
    assert_eq!(id.path, fs::canonicalize(&p).unwrap());
    assert!(MediaIdentity::of(&d.path().join("missing")).is_err());
}

#[test]
fn load_implicit_round_trips_and_misses() {
    let root = tempfile::tempdir().unwrap();
    let store = ProjectStore::new(root.path().to_path_buf());
    let ids = [ident("/m/a.mp4", 10, 1)];
    assert!(store.load_implicit(&ids).is_none());
    let p = project(vec![media_ref(1, &ids[0])]);
    fs::create_dir_all(root.path().join("implicit")).unwrap();
    p.write(&store.implicit_path(&ids)).unwrap();
    assert_eq!(store.load_implicit(&ids), Some(p));
    fs::write(store.implicit_path(&ids), "garbage").unwrap();
    assert!(store.load_implicit(&ids).is_none());
}

#[test]
fn recents_order_dedupe_and_cap() {
    let root = tempfile::tempdir().unwrap();
    let media = tempfile::tempdir().unwrap();
    let store = ProjectStore::new(root.path().to_path_buf());
    let files: Vec<PathBuf> = (0..14)
        .map(|i| write_media(media.path(), &format!("p{i}.sharpcut"), b"x"))
        .collect();
    for f in &files {
        store.touch_recent(f).unwrap();
    }
    let r = store.recents();
    assert_eq!(r.len(), 12);
    assert_eq!(r[0].path, fs::canonicalize(&files[13]).unwrap());
    assert_eq!(r[0].title, "p13");
    assert_eq!(r[11].path, fs::canonicalize(&files[2]).unwrap());

    store.touch_recent(&files[5]).unwrap();
    let dotted = media.path().join(".").join("p6.sharpcut");
    store.touch_recent(&dotted).unwrap();
    let r = store.recents();
    assert_eq!(r.len(), 12);
    assert_eq!(r[0].path, fs::canonicalize(&files[6]).unwrap());
    assert_eq!(r[1].path, fs::canonicalize(&files[5]).unwrap());
    assert_eq!(r.iter().filter(|e| e.title == "p6").count(), 1);
    assert!(r[0].opened_unix_ms >= r[1].opened_unix_ms);
}

#[test]
fn recents_drop_missing_files_on_read() {
    let root = tempfile::tempdir().unwrap();
    let media = tempfile::tempdir().unwrap();
    let store = ProjectStore::new(root.path().to_path_buf());
    let a = write_media(media.path(), "a.sharpcut", b"x");
    let b = write_media(media.path(), "b.sharpcut", b"x");
    store.touch_recent(&a).unwrap();
    store.touch_recent(&b).unwrap();
    fs::remove_file(&b).unwrap();
    let r = store.recents();
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].title, "a");
}

#[test]
fn corrupt_recents_reads_empty_and_is_set_aside() {
    let root = tempfile::tempdir().unwrap();
    let store = ProjectStore::new(root.path().to_path_buf());
    fs::write(root.path().join("recents.ron"), "((( not ron").unwrap();
    assert!(store.recents().is_empty());
    assert!(!root.path().join("recents.ron").exists());
    assert_eq!(
        fs::read_to_string(root.path().join("recents.ron.bad")).unwrap(),
        "((( not ron"
    );
    let media = tempfile::tempdir().unwrap();
    let a = write_media(media.path(), "a.sharpcut", b"x");
    store.touch_recent(&a).unwrap();
    assert_eq!(store.recents().len(), 1);
}

#[test]
fn a_second_corrupt_recents_keeps_the_first_one_set_aside() {
    let root = tempfile::tempdir().unwrap();
    let store = ProjectStore::new(root.path().to_path_buf());
    fs::write(root.path().join("recents.ron.bad"), "first").unwrap();
    fs::write(root.path().join("recents.ron"), "((( second").unwrap();
    assert!(store.recents().is_empty());
    let read = |n: &str| fs::read_to_string(root.path().join(n)).unwrap();
    assert_eq!(read("recents.ron.bad"), "first");
    assert_eq!(read("recents.ron.bad2"), "((( second");
}

#[cfg(unix)]
#[test]
fn unreadable_recents_are_not_overwritten() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let store = ProjectStore::new(root.path().to_path_buf());
    let list = root.path().join("recents.ron");
    let media = tempfile::tempdir().unwrap();
    let a = write_media(media.path(), "a.sharpcut", b"x");
    store.touch_recent(&a).unwrap();
    let before = fs::read(&list).unwrap();
    let mode = |m| fs::set_permissions(&list, fs::Permissions::from_mode(m)).unwrap();
    mode(0o000);
    let touched = store.touch_recent(&write_media(media.path(), "b.sharpcut", b"x"));
    mode(0o644);
    assert!(touched.is_err());
    assert_eq!(fs::read(&list).unwrap(), before);
}

#[test]
fn a_touch_waits_for_another_process_holding_the_recents_lock() {
    let root = tempfile::tempdir().unwrap();
    let media = tempfile::tempdir().unwrap();
    let a = write_media(media.path(), "a.sharpcut", b"x");
    let lock = fs::File::create(root.path().join("recents.lock")).unwrap();
    lock.lock().unwrap();
    let store = ProjectStore::new(root.path().to_path_buf());
    let touch = std::thread::spawn(move || store.touch_recent(&a));
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert!(!touch.is_finished());
    drop(lock);
    touch.join().unwrap().unwrap();
    assert!(root.path().join("recents.ron").exists());
}

#[cfg(unix)]
#[test]
fn media_that_cannot_be_looked_at_is_not_called_missing() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let locked = dir.path().join("locked");
    fs::create_dir(&locked).unwrap();
    let a = write_media(&locked, "a.mp4", b"x");
    let p = project(vec![media_ref(1, &MediaIdentity::of(&a).unwrap())]);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let found = check(&p);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(found, vec![(ClipId(1), Staleness::MediaUnreadable)]);
}

#[test]
fn touch_recent_creates_missing_root() {
    let root = tempfile::tempdir().unwrap();
    let nested = root.path().join("a").join("b");
    let store = ProjectStore::new(nested.clone());
    let media = tempfile::tempdir().unwrap();
    let a = write_media(media.path(), "a.sharpcut", b"x");
    store.touch_recent(&a).unwrap();
    assert!(nested.join("recents.ron").exists());
}

#[test]
fn check_names_changed_and_missing_clips() {
    let media = tempfile::tempdir().unwrap();
    let a = write_media(media.path(), "a.mp4", b"aaaa");
    let b = write_media(media.path(), "b.mp4", b"bbbb");
    let ia = MediaIdentity::of(&a).unwrap();
    let ib = MediaIdentity::of(&b).unwrap();
    let p = project(vec![media_ref(1, &ia), media_ref(2, &ib)]);
    assert!(check(&p).is_empty());

    fs::write(&a, b"aaaaaa").unwrap();
    assert_eq!(check(&p), vec![(ClipId(1), Staleness::MediaChanged)]);

    fs::remove_file(&b).unwrap();
    assert_eq!(
        check(&p),
        vec![
            (ClipId(1), Staleness::MediaChanged),
            (ClipId(2), Staleness::MediaMissing)
        ]
    );
}

#[test]
fn check_detects_mtime_change() {
    let media = tempfile::tempdir().unwrap();
    let a = write_media(media.path(), "a.mp4", b"aaaa");
    let ia = MediaIdentity::of(&a).unwrap();
    let mut r = media_ref(1, &ia);
    r.mtime_unix_ms += 5000;
    assert_eq!(
        check(&project(vec![r])),
        vec![(ClipId(1), Staleness::MediaChanged)]
    );
}

#[test]
fn japanese_paths_work_and_media_dir_is_untouched() {
    let root = tempfile::tempdir().unwrap();
    let media = tempfile::tempdir().unwrap();
    let dir = media.path().join("動画");
    fs::create_dir(&dir).unwrap();
    let a = write_media(&dir, "テスト.mp4", b"abc");
    let proj = write_media(&dir, "プロジェクト.sharpcut", b"x");
    let before = (listing(media.path()), listing(&dir));

    let store = ProjectStore::new(root.path().to_path_buf());
    let id = MediaIdentity::of(&a).unwrap();
    let ids = [id.clone()];
    assert_eq!(id.key().len(), 16);
    let path = store.implicit_path(&ids);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let p = project(vec![media_ref(1, &id)]);
    p.write(&path).unwrap();
    assert_eq!(store.load_implicit(&ids), Some(p.clone()));
    store.touch_recent(&proj).unwrap();
    assert_eq!(store.recents()[0].title, "プロジェクト");
    assert!(check(&p).is_empty());

    assert_eq!((listing(media.path()), listing(&dir)), before);
}
