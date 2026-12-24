use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use sharpcut_media::remote::{self, RemoteError};
use sharpcut_testmedia::net::Server;
use sharpcut_testmedia::process_dir;

const MB: usize = 1024 * 1024;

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

fn leftovers() -> Vec<String> {
    let dir = cache().join("downloads");
    let mut names: Vec<String> = fs::read_dir(dir)
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

#[test]
fn a_file_is_downloaded_whole_under_a_name_from_the_address() {
    let server = Server::http();
    let data = pattern(3 * MB + 17, 1);
    let url = serve(&server, "/clips/My%20Film%20%C3%A9.mp4", data.clone());
    let seen = Mutex::new(Vec::new());
    let file = remote::download(
        &url,
        None,
        &|d, t| seen.lock().unwrap().push((d, t)),
        &|| false,
    )
    .unwrap();
    assert_eq!(fs::read(&file).unwrap(), data);
    let name = file.file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        name.starts_with("My Film \u{e9}-") && name.ends_with(".mp4"),
        "{name}"
    );
    assert!(file.starts_with(cache().join("downloads")));
    let seen = seen.into_inner().unwrap();
    let total = Some(data.len() as u64);
    assert_eq!(seen.last(), Some(&(data.len() as u64, total)));
    assert!(seen.windows(2).all(|w| w[0].0 <= w[1].0));
    assert_eq!(remote::local_copy(&url), Some(file.clone()));
    assert!(!file.with_extension("mp4.part").exists());
    remote::release(&url);
    assert_eq!(remote::local_copy(&url), None);
}

#[test]
fn a_fresh_copy_is_not_fetched_again_and_a_changed_one_is() {
    let server = Server::http();
    let url = serve(&server, "/again.bin", pattern(MB, 2));
    let file = get(&url).unwrap();
    remote::release(&url);
    let before = server.requests().len();
    assert_eq!(get(&url).unwrap(), file);
    assert_eq!(
        server.requests()[before..],
        ["GET /again.bin bytes=0-0"],
        "only a check"
    );
    remote::release(&url);

    let new = pattern(MB + 5, 3);
    server.put("/again.bin", new.clone());
    assert_eq!(remote::attach(&url, None), Ok(false));
    assert!(!file.exists(), "the stale copy goes");
    get(&url).unwrap();
    assert_eq!(fs::read(&file).unwrap(), new);
    remote::release(&url);
}

#[test]
fn attach_uses_a_copy_and_survives_a_server_that_cannot_be_asked() {
    let server = Server::http();
    let url = serve(&server, "/att.bin", pattern(MB, 4));
    let file = get(&url).unwrap();
    remote::release(&url);
    assert_eq!(remote::attach(&url, None), Ok(true));
    assert_eq!(remote::local_copy(&url), Some(file));
    assert_eq!(remote::local_identity(&url).unwrap().0, MB as u64);
    remote::release(&url);
    server.hang_up.store(true, Ordering::SeqCst);
    let asked = server.requests().len();
    assert_eq!(remote::attach(&url, None), Ok(true));
    assert_eq!(server.requests().len(), asked, "nothing was answered");
    remote::release(&url);
}

#[test]
fn a_server_without_ranges_or_a_length_still_downloads() {
    let server = Server::http();
    let data = pattern(2 * MB + 3, 5);
    let url = serve(&server, "/plain.bin", data.clone());
    server.no_ranges.store(true, Ordering::SeqCst);
    assert_eq!(fs::read(get(&url).unwrap()).unwrap(), data);
    remote::release(&url);

    let url = serve(&server, "/nolen.bin", data.clone());
    server.no_length.store(true, Ordering::SeqCst);
    assert_eq!(fs::read(get(&url).unwrap()).unwrap(), data);
    remote::release(&url);
}

#[test]
fn redirects_are_followed() {
    let server = Server::http();
    let data = pattern(MB, 6);
    serve(&server, "/real/file.mkv", data.clone());
    server.redirect("/hop", "/real/file.mkv");
    let url = PathBuf::from(server.url("/hop"));
    let file = get(&url).unwrap();
    assert_eq!(fs::read(&file).unwrap(), data);
    remote::release(&url);
}

#[test]
fn a_query_does_not_end_up_in_the_file_name() {
    let server = Server::http();
    let data = pattern(MB, 7);
    serve(&server, "/q.mp4", data.clone());
    let (url, _) = remote::parse_url(&server.url("/q.mp4?token=secret&x=1")).unwrap();
    let file = get(&url).unwrap();
    assert!(!file.to_string_lossy().contains("secret"));
    assert_eq!(fs::read(&file).unwrap(), data);
    assert!(
        !fs::read_dir(cache().join("downloads"))
            .unwrap()
            .flatten()
            .any(|e| { fs::read_to_string(e.path()).is_ok_and(|t| t.contains("secret")) })
    );
    remote::release(&url);
}

#[test]
fn a_cut_connection_leaves_a_part_that_resumes_from_where_it_stopped() {
    let server = Server::http();
    let data = pattern(4 * MB + 9, 8);
    let url = serve(&server, "/resume.bin", data.clone());
    server.cut_after.store(MB as u64 + 5, Ordering::SeqCst);
    assert_eq!(get(&url).err(), Some(RemoteError::Unreachable));
    let names = leftovers();
    assert!(
        names
            .iter()
            .any(|n| n.starts_with("resume-") && n.ends_with(".part")),
        "{names:?}"
    );

    server.cut_after.store(0, Ordering::SeqCst);
    let before = server.requests().len();
    let sent = server.sent.load(Ordering::SeqCst);
    let file = get(&url).unwrap();
    assert_eq!(fs::read(&file).unwrap(), data);
    let asked = server.requests()[before..].to_vec();
    assert!(
        asked[0].contains("bytes=") && !asked[0].contains("bytes=0-"),
        "{asked:?}"
    );
    assert!(
        server.sent.load(Ordering::SeqCst) - sent < 4 * MB as u64,
        "not from the start"
    );
    remote::release(&url);
}

/// After a power loss a file can have its length but not the last of its bytes.
#[test]
fn a_part_longer_than_what_was_synced_is_resumed_from_there() {
    let server = Server::http();
    let data = pattern(3 * MB, 31);
    let url = serve(&server, "/power.mp4", data.clone());
    server.cut_after.store(MB as u64, Ordering::SeqCst);
    assert_eq!(get(&url), Err(RemoteError::Unreachable));
    server.cut_after.store(0, Ordering::SeqCst);
    let part = fs::read_dir(cache().join("downloads"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.to_string_lossy().contains("power") && p.extension().unwrap() == "part")
        .unwrap();
    let have = fs::metadata(&part).unwrap().len();
    assert!(have > 0);
    let file = fs::OpenOptions::new().write(true).open(&part).unwrap();
    file.set_len(have + MB as u64).unwrap();
    let sent = server.sent.load(Ordering::SeqCst);
    let file = get(&url).unwrap();
    assert!(fs::read(file).unwrap() == data, "zeros in the file");
    let sent = server.sent.load(Ordering::SeqCst) - sent;
    assert_eq!(sent, data.len() as u64 - have, "resumed");
}

#[test]
fn a_server_that_refuses_ranges_restarts_a_part() {
    let server = Server::http();
    let data = pattern(2 * MB, 9);
    let url = serve(&server, "/norange.bin", data.clone());
    server.cut_after.store(MB as u64, Ordering::SeqCst);
    assert!(get(&url).is_err());
    server.cut_after.store(0, Ordering::SeqCst);
    server.no_ranges.store(true, Ordering::SeqCst);
    assert_eq!(fs::read(get(&url).unwrap()).unwrap(), data);
    remote::release(&url);
}

#[test]
fn a_file_changed_between_attempts_is_not_resumed_into_the_old_part() {
    let server = Server::http();
    let url = serve(&server, "/swap.bin", pattern(3 * MB, 10));
    server.cut_after.store(MB as u64, Ordering::SeqCst);
    assert!(get(&url).is_err());
    server.cut_after.store(0, Ordering::SeqCst);
    let new = pattern(3 * MB, 11);
    server.put("/swap.bin", new.clone());
    assert_eq!(fs::read(get(&url).unwrap()).unwrap(), new);
    remote::release(&url);
}

#[test]
fn a_body_shorter_than_announced_is_an_error_and_never_a_file() {
    let server = Server::http();
    let url = serve(&server, "/short.bin", pattern(2 * MB, 12));
    server.no_ranges.store(true, Ordering::SeqCst);
    server.length_skew.store(1000, Ordering::SeqCst);
    assert!(get(&url).is_err());
    let names = leftovers();
    assert!(!names.iter().any(|n| n == "short-"), "{names:?}");
    assert!(
        !names
            .iter()
            .any(|n| n.starts_with("short-") && !n.ends_with(".part") && !n.contains(".meta")),
        "{names:?}"
    );
    assert_eq!(remote::local_copy(&url), None);
}

#[test]
fn a_body_longer_than_announced_stops_at_the_announced_size() {
    let server = Server::http();
    let data = pattern(2 * MB, 13);
    let url = serve(&server, "/long.bin", data.clone());
    server.no_ranges.store(true, Ordering::SeqCst);
    server.length_skew.store(-1000, Ordering::SeqCst);
    let out = get(&url);
    // Either a refusal or exactly the announced bytes, never a file of another length.
    if let Ok(file) = out {
        assert_eq!(fs::read(&file).unwrap().len(), data.len() - 1000);
    }
    remote::release(&url);
}

#[test]
fn a_stalled_server_times_out_and_cancel_is_quick() {
    let server = Server::http();
    let url = serve(&server, "/stall.bin", pattern(4 * MB, 14));
    server.throttle_ms.store(2000, Ordering::SeqCst);
    remote::set_stall_timeout(Duration::from_millis(300));
    let since = Instant::now();
    assert_eq!(get(&url).err(), Some(RemoteError::Timeout));
    assert!(since.elapsed() < Duration::from_secs(5));
    remote::set_stall_timeout(Duration::from_secs(20));

    server.throttle_ms.store(0, Ordering::SeqCst);
    server.stall.store(true, Ordering::SeqCst);
    let cancel = AtomicBool::new(false);
    let (result, since) = std::thread::scope(|s| {
        let c = s.spawn(|| {
            std::thread::sleep(Duration::from_millis(300));
            cancel.store(true, Ordering::SeqCst);
            Instant::now()
        });
        let r = remote::download(&url, None, &|_, _| {}, &|| cancel.load(Ordering::SeqCst));
        (r, c.join().unwrap().elapsed())
    });
    assert_eq!(result.err(), Some(RemoteError::Cancelled));
    assert!(since < Duration::from_secs(1), "{since:?}");
    server.stall.store(false, Ordering::SeqCst);
}

#[test]
fn missing_files_wrong_logins_and_other_schemes_are_refused() {
    let server = Server::http();
    cache();
    let gone = PathBuf::from(server.url("/nope.bin"));
    assert_eq!(get(&gone).err(), Some(RemoteError::NotFound));
    server.require_login("u", "p");
    let url = serve(&server, "/locked.bin", pattern(1000, 15));
    assert_eq!(get(&url).err(), Some(RemoteError::Auth));
    let login = remote::Credentials::new("u".into(), "p".into());
    assert!(remote::download(&url, Some(login), &|_, _| {}, &|| false).is_ok());
    remote::release(&url);
    let ftp = Server::ftp();
    let url = serve(&ftp, "/f.bin", pattern(1000, 16));
    assert_eq!(get(&url).err(), Some(RemoteError::Server));
}
