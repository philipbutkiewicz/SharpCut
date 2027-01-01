//! Runs itself with a home of its own: the default cache folder must not be the user's.
#![cfg(not(windows))]

use std::fs::{self, File, FileTimes};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant, SystemTime};

use sharpcut_engine::cache;
use sharpcut_media::remote;

const HOME: &str = "SHARPCUT_TEST_CACHE_HOME";

fn put(dir: &Path, name: &str, seconds: u64) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join(name), name).unwrap();
    let when = SystemTime::now() - Duration::from_secs(seconds);
    let file = File::options().write(true).open(dir.join(name)).unwrap();
    file.set_times(FileTimes::new().set_modified(when)).unwrap();
}

fn until(what: &str, done: impl Fn() -> bool) {
    let began = Instant::now();
    while !done() {
        assert!(began.elapsed() < Duration::from_secs(20), "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn the_cache_moves_to_the_chosen_folder_and_back() {
    let Some(home) = std::env::var_os(HOME) else {
        let home = tempfile::tempdir().unwrap();
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["the_cache_moves_to_the_chosen_folder_and_back", "--exact"])
            .env(HOME, home.path())
            .env("HOME", home.path())
            .env("XDG_CACHE_HOME", home.path().join("cache"))
            .env_remove("SHARPCUT_CACHE_DIR")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(out.status.success(), "{text}");
        return;
    };
    let home = Path::new(&home);
    let default = cache::previews_dir();
    assert!(default.starts_with(home), "{default:?}");
    let drive = home.join("drive");
    let there = drive.join("SharpCut").join("previews");
    put(&default, "a.scpreview", 500);
    put(&default, "a-a1.scwave", 400);
    put(&default, "mine.txt", 300);
    let url = remote::cache_dir();
    let key = "c".repeat(64);
    put(&url, &format!("{key}.map"), 100);
    put(&url, &format!("{key}.data"), 100);

    assert!(!cache::use_folder(Some(&drive), 30), "not connected");
    assert!(cache::folder_missing() && !drive.exists());
    assert_eq!(cache::previews_dir(), default);
    assert!(default.join("a.scpreview").exists());

    // As at the next start, with the drive there.
    cache::use_folder(None, 30);
    fs::create_dir(&drive).unwrap();
    assert!(cache::use_folder(Some(&drive), 30));
    assert!(!cache::folder_missing());
    assert_eq!(cache::previews_dir(), there);
    assert_eq!(remote::cache_dir(), drive.join("SharpCut").join("remote"));
    assert!(!url.join(format!("{key}.data")).exists());
    until("moved", || {
        !default.join("a.scpreview").exists() && !default.join("a-a1.scwave").exists()
    });
    assert!(there.join("a.scpreview").exists() && there.join("a-a1.scwave").exists());
    let age = fs::metadata(there.join("a.scpreview")).unwrap();
    let age = age.modified().unwrap().elapsed().unwrap();
    assert!(age > Duration::from_secs(490), "{age:?}");
    assert!(default.join("mine.txt").exists());

    let link = home.join("link");
    std::os::unix::fs::symlink(&drive, &link).unwrap();
    assert!(cache::use_folder(Some(&link), 30), "the same folder");
    std::thread::sleep(Duration::from_millis(300));
    assert!(there.join("a.scpreview").exists() && there.join("a-a1.scwave").exists());
    assert!(cache::use_folder(Some(&drive), 30));

    let away = home.join("away");
    fs::rename(&drive, &away).unwrap();
    assert!(cache::use_folder(Some(&drive), 30), "unplugged");
    assert!(cache::folder_missing() && !drive.exists());
    assert_eq!(cache::previews_dir(), default);
    fs::rename(&away, &drive).unwrap();
    assert!(!cache::use_folder(None, 30));
    assert!(there.join("a.scpreview").exists(), "nothing taken over");
    assert!(cache::use_folder(Some(&drive), 30));

    assert!(cache::use_folder(None, 30));
    assert_eq!(cache::previews_dir(), default);
    until("back", || !there.join("a.scpreview").exists());
    until("back", || default.join("a.scpreview").exists());
}
