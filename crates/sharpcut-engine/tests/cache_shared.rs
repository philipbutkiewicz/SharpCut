//! The shared limit is one per process, so this file holds one test.

use std::fs::{self, File, FileTimes};
use std::path::Path;
use std::time::{Duration, SystemTime};

use sharpcut_engine::previews::{share_limit, trim};
use sharpcut_media::remote;

fn age(path: &Path, seconds: u64) {
    let when = SystemTime::now() - Duration::from_secs(seconds);
    File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_times(FileTimes::new().set_modified(when))
        .unwrap();
}

#[test]
fn previews_and_url_data_keep_to_one_limit_longest_unused_first() {
    const KB: usize = 1024;
    let dir = tempfile::tempdir().unwrap();
    let (previews, urls) = (dir.path().join("previews"), dir.path().join("remote"));
    fs::create_dir_all(&previews).unwrap();
    fs::create_dir_all(&urls).unwrap();
    remote::set_cache(urls.clone(), 1 << 30);
    let store = remote::CacheDir::new(urls.clone());
    let preview = |name: &str, seconds| {
        let file = previews.join(name);
        fs::write(&file, vec![1; 256 * KB]).unwrap();
        age(&file, seconds);
        file
    };
    let url = |letter: &str, seconds| {
        let key = letter.repeat(64);
        fs::write(store.data(&key), vec![1; 256 * KB]).unwrap();
        store.save(&key, 256 * KB as u64, "v", &[true]).unwrap();
        age(&urls.join(format!("{key}.map")), seconds);
        store.data(&key)
    };
    let oldest = preview("a.scpreview", 400);
    let older = url("b", 300);
    let newer = preview("c.scpreview", 200);
    let newest = url("d", 100);
    let left = || [&oldest, &older, &newer, &newest].map(|f| f.exists());

    share_limit(previews.clone());
    trim(previews.clone(), 1100 * KB as u64);
    assert_eq!(left(), [true; 4], "all of the limit is for both");
    trim(previews.clone(), 600 * KB as u64);
    assert_eq!(
        left(),
        [false, false, true, true],
        "from the previews' side"
    );
    remote::set_cache_limit(300 * KB as u64);
    assert_eq!(left(), [false, false, false, true], "from the URLs' side");
}
