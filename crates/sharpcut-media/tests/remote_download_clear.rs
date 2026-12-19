use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use sharpcut_media::remote::{self, RemoteError};
use sharpcut_testmedia::net::Server;
use sharpcut_testmedia::process_dir;

fn cache() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let d = process_dir("dl-cache");
        remote::set_cache(d.clone(), 1 << 30);
        d
    })
}

fn pattern(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

fn serve(server: &Server, name: &str, data: Vec<u8>) -> PathBuf {
    cache();
    server.put(name, data);
    PathBuf::from(server.url(name))
}

fn get(url: &Path) -> Result<PathBuf, RemoteError> {
    remote::download(url, None, &|_, _| {}, &|| false)
}

// Alone in its binary: clearing the cache would take the files of tests running beside it.
#[test]
fn clearing_the_cache_removes_downloads_not_in_use() {
    let server = Server::http();
    let a = serve(&server, "/clear-a.bin", pattern(1000, 17));
    let b = serve(&server, "/clear-b.bin", pattern(1000, 18));
    let (fa, fb) = (get(&a).unwrap(), get(&b).unwrap());
    remote::release(&b);
    assert!(remote::cache_size() >= 2000);
    remote::clear_cache();
    assert!(fa.exists(), "in use");
    assert!(!fb.exists());
    remote::release(&a);
    remote::clear_cache();
    assert!(!fa.exists());
}
