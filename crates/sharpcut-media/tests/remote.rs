mod support;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use sharpcut_media::remote::{self, Credentials, Reference, RemoteError};
use sharpcut_media::{Demuxer, StreamKind, probe};
use sharpcut_testmedia::net::Server;
use sharpcut_testmedia::process_dir;
use support::{Sample, generate};

fn cache() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let d = process_dir("cache");
        remote::set_cache(d.clone(), 1 << 30);
        d
    })
}

/// Bytes that differ per position, so misplaced blocks show.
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

const MB: usize = 1024 * 1024;

fn serve(server: &Server, name: &str, data: Vec<u8>) -> PathBuf {
    cache();
    server.put(name, data);
    PathBuf::from(server.url(name))
}

fn read_all(path: &Path, from: usize, len: usize) -> Vec<u8> {
    let source = remote::source(path).expect("opened");
    let mut out = vec![0; len];
    let mut n = 0;
    while n < len {
        let got = source.read_at((from + n) as u64, &mut out[n..]).unwrap();
        if got == 0 {
            break;
        }
        n += got;
    }
    out.truncate(n);
    out
}

#[test]
fn references_allow_only_local_paths_and_http_https_ftp() {
    for ok in ["http://h/a.mp4", "HTTPS://h/a.mp4", "ftp://h/a.mp4"] {
        assert_eq!(
            remote::classify(Path::new(ok)),
            Ok(Reference::Remote),
            "{ok}"
        );
    }
    for ok in [
        "/a/b:c.mp4",
        "a.mp4",
        "dir/b:c.mp4",
        r"C:\v\a.mp4",
        r"\\?\C:\a.mp4",
    ] {
        assert_eq!(
            remote::classify(Path::new(ok)),
            Ok(Reference::Local),
            "{ok}"
        );
    }
    for bad in [
        "file:///etc/passwd",
        "file:/etc/passwd",
        "concat:/a|/b",
        "subfile,,start,0,end,0,,:/etc/passwd",
        "data:text/plain,x",
        "pipe:0",
        "rtsp://h/a",
        "ftps://h/a",
        "sftp://h/a",
        "crypto:http://h/a",
    ] {
        assert!(remote::classify(Path::new(bad)).is_err(), "{bad}");
        assert!(probe(Path::new(bad)).is_err(), "{bad}");
    }
}

#[test]
fn parsing_strips_credentials_and_keeps_them_out_of_debug_output() {
    let (path, creds) =
        remote::parse_url(" https://bob:s%40cret@h.example/v/a%20b.mp4?k=1 ").unwrap();
    let text = path.to_string_lossy().into_owned();
    assert!(
        text.starts_with("https://h.example/v/a%20b.mp4#q") && !text.contains("k=1"),
        "{text}"
    );
    let creds = creds.unwrap();
    assert_eq!(
        (creds.user.as_str(), creds.password.as_str()),
        ("bob", "s@cret")
    );
    assert!(!format!("{creds:?}").contains("s@cret"));
    assert_eq!(remote::name(&path), PathBuf::from("a b.mp4"));
    assert_eq!(remote::display_url(&path), "https://h.example/v/a%20b.mp4");
    assert_eq!(
        remote::name(Path::new("http://h/x%2F..%2Fy.mp4")),
        PathBuf::from("x_.._y.mp4")
    );
    assert_eq!(remote::name(Path::new("http://h")), PathBuf::from("h"));
    assert_eq!(
        remote::name(Path::new("/a/b.mp4")),
        PathBuf::from("/a/b.mp4")
    );
    assert!(remote::parse_url("file:///etc/passwd").is_err());
    assert!(remote::parse_url("not a url").is_err());
    assert!(remote::parse_url("ftp://h/a%0D%0ADELE%20x").is_err());
}

fn open(path: &Path) {
    remote::open(path, None).unwrap();
}

#[test]
fn ranged_http_reads_only_what_is_asked_for() {
    let server = Server::http();
    let data = pattern(32 * MB, 1);
    let path = serve(&server, "/a.bin", data.clone());
    open(&path);
    assert_eq!(
        read_all(&path, 20 * MB + 5, 1000),
        data[20 * MB + 5..][..1000]
    );
    assert_eq!(read_all(&path, 32 * MB - 10, 100), data[32 * MB - 10..]);
    std::thread::sleep(Duration::from_millis(100));
    assert!(server.sent.load(Ordering::SeqCst) < 8 * MB as u64);
    let sent = server.requests().len();
    assert_eq!(
        read_all(&path, 20 * MB + 5, 1000),
        data[20 * MB + 5..][..1000]
    );
    assert_eq!(server.requests().len(), sent, "cached");
}

#[test]
fn http_without_ranges_streams_from_the_start() {
    let server = Server::http();
    server.no_ranges.store(true, Ordering::SeqCst);
    server.throttle_ms.store(2, Ordering::SeqCst);
    let data = pattern(8 * MB, 2);
    let path = serve(&server, "/a.bin", data.clone());
    open(&path);
    assert_eq!(read_all(&path, 0, 1000), data[..1000]);
    assert!(
        server.sent.load(Ordering::SeqCst) < 4 * MB as u64,
        "start is served before the rest arrives"
    );
    assert_eq!(read_all(&path, 7 * MB, 1000), data[7 * MB..][..1000]);
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn ftp_reads_from_an_offset_with_rest() {
    let server = Server::ftp();
    let data = pattern(16 * MB, 3);
    let path = serve(&server, "/dir/a.bin", data.clone());
    open(&path);
    assert_eq!(
        read_all(&path, 12 * MB + 7, 1000),
        data[12 * MB + 7..][..1000]
    );
    assert!(server.requests().iter().any(|r| r.starts_with("REST ")));
    std::thread::sleep(Duration::from_millis(100));
    assert!(server.sent.load(Ordering::SeqCst) < 12 * MB as u64);
}

#[test]
fn ftp_without_rest_downloads_in_order() {
    let server = Server::ftp();
    server.no_ranges.store(true, Ordering::SeqCst);
    let data = pattern(3 * MB, 4);
    let path = serve(&server, "/a.bin", data.clone());
    open(&path);
    assert_eq!(read_all(&path, 2 * MB, 1000), data[2 * MB..][..1000]);
}

#[test]
fn login_is_required_and_sent() {
    for server in [Server::http(), Server::ftp()] {
        server.require_login("bob", "pw");
        let path = serve(&server, "/a.bin", pattern(MB, 5));
        assert_eq!(remote::open(&path, None).err(), Some(RemoteError::Auth));
        let wrong = Credentials::new("bob".into(), "no".into());
        assert_eq!(
            remote::open(&path, Some(wrong)).err(),
            Some(RemoteError::Auth)
        );
        let right = Credentials::new("bob".into(), "pw".into());
        remote::open(&path, Some(right)).unwrap();
        remote::release(&path);
        remote::open(&path, None).expect("credentials are remembered for this run");
    }
}

#[test]
fn missing_files_and_dead_servers_are_errors() {
    let server = Server::http();
    cache();
    let missing = PathBuf::from(server.url("/nope.mp4"));
    assert_eq!(
        remote::open(&missing, None).err(),
        Some(RemoteError::NotFound)
    );
    let dead = PathBuf::from("http://127.0.0.1:1/a.mp4");
    assert_eq!(
        remote::open(&dead, None).err(),
        Some(RemoteError::Unreachable)
    );
}

#[test]
fn a_blocked_read_can_be_cancelled_and_released() {
    let server = Server::http();
    let path = serve(&server, "/a.bin", pattern(8 * MB, 6));
    open(&path);
    server.stall.store(true, Ordering::SeqCst);
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let started = Instant::now();
    let reader = std::thread::spawn({
        let path = path.clone();
        move || {
            let source = remote::source(&path).unwrap();
            remote::with_cancel(Arc::new(move || flag.load(Ordering::SeqCst)), || {
                source.read_at(6 * MB as u64, &mut [0; 16])
            })
        }
    });
    while remote::buffering().is_none() {
        assert!(started.elapsed() < Duration::from_secs(4), "not buffering");
        std::thread::sleep(Duration::from_millis(10));
    }
    cancel.store(true, Ordering::SeqCst);
    assert!(reader.join().unwrap().is_err());
    let source = remote::source(&path).unwrap();
    let reader = std::thread::spawn(move || source.read_at(4 * MB as u64, &mut [0; 16]));
    std::thread::sleep(Duration::from_millis(100));
    remote::release(&path);
    assert!(reader.join().unwrap().is_err());
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn a_stalled_server_times_out() {
    remote::set_stall_timeout(Duration::from_secs(3));
    let server = Server::http();
    let path = serve(&server, "/a.bin", pattern(8 * MB, 7));
    open(&path);
    server.stall.store(true, Ordering::SeqCst);
    let source = remote::source(&path).unwrap();
    let started = Instant::now();
    assert!(source.read_at(6 * MB as u64, &mut [0; 16]).is_err());
    assert!(started.elapsed() < Duration::from_secs(15));
    server.stall.store(false, Ordering::SeqCst);
}

#[test]
fn non_blocking_reads_miss_at_once_and_hit_later() {
    let server = Server::http();
    let data = pattern(16 * MB, 8);
    let path = serve(&server, "/a.bin", data.clone());
    open(&path);
    let source = remote::source(&path).unwrap();
    let found = std::thread::spawn(move || {
        remote::set_nonblocking(true);
        let mut buf = [0; 8];
        assert!(source.read_at(10 * MB as u64, &mut buf).is_err());
        assert!(remote::take_miss());
        let until = Instant::now() + Duration::from_secs(5);
        while source.read_at(10 * MB as u64, &mut buf).is_err() {
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(10));
        }
        buf
    })
    .join()
    .unwrap();
    assert_eq!(found, data[10 * MB..][..8]);
}

#[test]
fn the_cache_survives_reopening_until_the_file_changes() {
    let server = Server::http();
    let data = pattern(2 * MB, 9);
    let path = serve(&server, "/a.bin", data.clone());
    open(&path);
    assert_eq!(read_all(&path, 0, 2 * MB), data);
    remote::release(&path);
    let sent = server.sent.load(Ordering::SeqCst);
    open(&path);
    assert_eq!(read_all(&path, 0, 2 * MB), data);
    assert!(
        server.sent.load(Ordering::SeqCst) - sent <= MB as u64,
        "only the probe"
    );
    remote::release(&path);
    let other = pattern(2 * MB, 10);
    server.put("/a.bin", other.clone());
    open(&path);
    assert_eq!(read_all(&path, 0, 2 * MB), other);
}

#[test]
fn media_reads_the_same_over_http_and_ftp_as_from_disk() {
    let sample = generate(Sample::AvH264);
    let bytes = std::fs::read(&sample.path).unwrap();
    let local = probe(&sample.path).unwrap();
    let packets = |path: &Path| {
        let mut d = Demuxer::open(path, None).unwrap();
        let mut n = 0;
        while let Some(p) = d.read().unwrap() {
            n += usize::from(p.kind == StreamKind::Video);
        }
        n
    };
    for server in [Server::http(), Server::ftp()] {
        let path = serve(&server, "/v.mp4", bytes.clone());
        assert!(probe(&path).is_err(), "not opened yet: no implicit network");
        open(&path);
        let info = probe(&path).unwrap();
        assert_eq!(info.duration, local.duration);
        assert_eq!(packets(&path), packets(&sample.path));
    }
}

#[test]
fn a_remote_playlist_cannot_make_ffmpeg_open_local_files() {
    let dir = tempfile::tempdir().unwrap();
    let sample = generate(Sample::MpegTs);
    let secret = dir.path().join("secret.ts");
    std::fs::copy(&sample.path, &secret).unwrap();
    let list = format!(
        "#EXTM3U\n#EXT-X-TARGETDURATION:10\n#EXTINF:10,\nfile://{}\n#EXT-X-ENDLIST\n",
        secret.display()
    );
    let server = Server::http();
    let path = serve(&server, "/a.m3u8", list.into_bytes());
    open(&path);
    let found = probe(&path);
    assert!(found.is_err() || found.unwrap().video.is_none());
}

#[test]
fn the_cache_keeps_to_its_limit_and_can_be_cleared() {
    let dir = tempfile::tempdir().unwrap();
    let store = remote::CacheDir::new(dir.path().to_path_buf());
    let [old, mid, new] = ["a", "b", "c"].map(|c| c.repeat(64));
    let foreign = dir.path().join("notes.data");
    std::fs::write(&foreign, "mine").unwrap();
    for (i, name) in [&old, &mid, &new].into_iter().enumerate() {
        std::fs::write(store.data(name), vec![0; 3 * MB]).unwrap();
        store.save(name, 3 * MB as u64, "v", &[true; 12]).unwrap();
        std::thread::sleep(Duration::from_millis(20 + i as u64));
    }
    let all = |_: &str, remove: &dyn Fn()| {
        remove();
        true
    };
    store.evict(7 * MB as u64, &all);
    assert!(!store.data(&old).exists() && store.data(&mid).exists() && store.data(&new).exists());
    store.evict(0, &|key, remove| key != new && all(key, remove));
    assert!(!store.data(&mid).exists() && store.data(&new).exists());
    store.evict(0, &all);
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        1,
        "foreign files stay"
    );
}

#[test]
fn many_readers_of_one_slow_file_all_get_their_data() {
    let server = Server::http();
    let data = pattern(32 * MB, 11);
    let path = serve(&server, "/a.bin", data.clone());
    open(&path);
    server.throttle_ms.store(10, Ordering::SeqCst);
    let readers: Vec<_> = (1..9)
        .map(|i| {
            let source = remote::source(&path).unwrap();
            std::thread::spawn(move || {
                let mut buf = [0; 8];
                source.read_at((i * 3 * MB) as u64, &mut buf).map(|_| buf)
            })
        })
        .collect();
    for (i, r) in readers.into_iter().enumerate() {
        assert_eq!(r.join().unwrap().unwrap(), data[(i + 1) * 3 * MB..][..8]);
    }
}

/// Answers every connection with `reply` and records what it was sent.
fn canned(reply: String) -> (String, Arc<std::sync::Mutex<usize>>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(std::sync::Mutex::new(0));
    let count = hits.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            *count.lock().unwrap() += 1;
            let _ = stream.read(&mut [0; 4096]);
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    (format!("http://127.0.0.1:{port}/a.mp4"), hits)
}

#[test]
fn an_absurd_size_is_refused() {
    cache();
    for size in [u64::MAX, 1 << 50] {
        let (url, _) = canned(format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-0/{size}\r\nContent-Length: 1\r\n\r\nx"
        ));
        assert_eq!(
            remote::open(Path::new(&url), None).err(),
            Some(RemoteError::Server)
        );
    }
}

#[test]
fn a_redirect_cannot_leave_http() {
    cache();
    for to in ["file:///etc/passwd", "ftp://127.0.0.1:1/a"] {
        let (url, _) = canned(format!(
            "HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\n\r\n"
        ));
        assert!(remote::open(Path::new(&url), None).is_err(), "{to}");
    }
}

#[test]
fn an_address_from_a_file_does_not_reach_this_computer_until_entered() {
    cache();
    let (url, hits) = canned("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".into());
    for url in [
        url.clone(),
        url.replace("127.0.0.1", "localhost"),
        url.replace("http", "ftp"),
    ] {
        let path = remote::file_url(&url).unwrap();
        assert_eq!(remote::open(&path, None).err(), Some(RemoteError::Confirm));
    }
    assert_eq!(*hits.lock().unwrap(), 0);
    let path = remote::file_url(&url).unwrap();
    remote::approve(&path);
    assert_eq!(remote::open(&path, None).err(), Some(RemoteError::NotFound));
}

#[test]
fn a_query_is_kept_in_memory_and_tells_addresses_apart() {
    let server = Server::http();
    server.put("/a.bin", pattern(MB, 11));
    cache();
    let parse = |q: &str| {
        remote::parse_url(&server.url(&format!("/a.bin?token={q}")))
            .unwrap()
            .0
    };
    let (one, two) = (parse("sEcReT1"), parse("sEcReT2"));
    assert_ne!(one, two);
    for p in [&one, &two] {
        assert!(!p.to_string_lossy().contains("sEcReT"));
    }
    open(&one);
    assert!(server.requests()[0].contains("?token=sEcReT1"));
    for entry in std::fs::read_dir(cache()).unwrap() {
        let name = entry.unwrap().file_name();
        assert!(!name.to_string_lossy().contains("sEcReT"));
    }
    let lost = remote::file_url(&server.url("/a.bin#q0f0f")).unwrap();
    assert_eq!(remote::open(&lost, None).err(), Some(RemoteError::Confirm));
}

#[test]
fn typed_ftp_credentials_cannot_add_commands() {
    let server = Server::ftp();
    let path = serve(&server, "/a.bin", pattern(MB, 12));
    for (user, password) in [("a\r\nDELE a.bin", "x"), ("a", "x\r\nDELE a.bin")] {
        let c = Credentials::new(user.into(), password.into());
        assert_eq!(remote::open(&path, Some(c)).err(), Some(RemoteError::Auth));
    }
    assert!(server.requests().is_empty());
    assert!(remote::parse_url("ftp://h/a%0d%0aDELE%20b").is_err());
}

#[test]
fn a_file_changed_or_lost_midway_is_an_error_not_an_end() {
    for sample in [Sample::Hd1080, Sample::MpegTs] {
        let bytes = std::fs::read(generate(sample).path).unwrap();
        // Well past what opening reads, whatever the sample's size.
        let bytes = bytes.repeat((6 * MB).div_ceil(bytes.len()));
        let server = Server::http();
        server.throttle_ms.store(5, Ordering::SeqCst);
        let path = serve(&server, "/v.bin", bytes.clone());
        open(&path);
        let mut d = Demuxer::open(&path, None).unwrap();
        server.put("/v.bin", bytes);
        let end = loop {
            match d.read() {
                Ok(Some(_)) => {}
                other => break other.map(|_| ()),
            }
        };
        assert!(end.is_err(), "{sample:?}");
    }
}

#[test]
fn a_cache_file_cut_short_is_fetched_again() {
    let server = Server::http();
    let data = pattern(2 * MB, 13);
    let path = serve(&server, "/cut.bin", data.clone());
    open(&path);
    assert_eq!(read_all(&path, 0, 2 * MB), data);
    remote::release(&path);
    let file = std::fs::read_dir(cache())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "data"))
        .find(|p| std::fs::read(p).unwrap_or_default() == data)
        .unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(file)
        .unwrap()
        .set_len(MB as u64)
        .unwrap();
    open(&path);
    assert_eq!(read_all(&path, 0, 2 * MB), data);
}

#[test]
fn release_while_held_keeps_reading() {
    let server = Server::http();
    let data = pattern(8 * MB, 20);
    let path = serve(&server, "/held.bin", data.clone());
    open(&path);
    let _hold = remote::retain(&path);
    remote::release(&path);
    assert_eq!(read_all(&path, 6 * MB, 1000), data[6 * MB..][..1000]);
}

#[test]
fn last_hold_closes() {
    let server = Server::http();
    let path = serve(&server, "/last.bin", pattern(8 * MB, 21));
    open(&path);
    let source = remote::source(&path).unwrap();
    let (one, two) = (remote::retain(&path), remote::retain(&path));
    remote::release(&path);
    drop(one);
    assert!(remote::source(&path).is_some());
    drop(two);
    assert!(remote::source(&path).is_none());
    assert!(source.read_at(6 * MB as u64, &mut [0; 16]).is_err());

    // Without a release, dropping the holds closes nothing.
    open(&path);
    drop(remote::retain(&path));
    assert!(remote::source(&path).is_some());

    // Opening again takes the release back.
    let hold = remote::retain(&path);
    remote::release(&path);
    open(&path);
    drop(hold);
    assert!(remote::source(&path).is_some());
    remote::release(&path);
}

#[test]
fn stamp_describes_an_open_source() {
    let server = Server::http();
    let path = serve(&server, "/stamp.bin", pattern(MB, 22));
    assert_eq!(remote::stamp(&path), None);
    open(&path);
    let stamp = remote::stamp(&path).unwrap();
    assert_eq!(stamp.size, MB as u64);
    assert_eq!(stamp.validator, "\"v1\"");
    assert_eq!(stamp.mtime_ms, 1_445_412_480_000);
    assert_eq!(remote::revalidate(&path, &stamp), Ok(()));
}

#[test]
fn revalidate_detects_new_etag() {
    for server in [Server::http(), Server::ftp()] {
        let data = pattern(MB, 23);
        let path = serve(&server, "/etag.bin", data.clone());
        open(&path);
        let stamp = remote::stamp(&path).unwrap();
        assert_eq!(remote::revalidate(&path, &stamp), Ok(()));
        let other = remote::Stamp {
            validator: "other".into(),
            ..stamp.clone()
        };
        assert_eq!(remote::revalidate(&path, &other), Err(RemoteError::Changed));
        let later = remote::Stamp {
            mtime_ms: stamp.mtime_ms + 1000,
            ..stamp.clone()
        };
        assert_eq!(remote::revalidate(&path, &later), Err(RemoteError::Changed));
    }
    let server = Server::http();
    let data = pattern(MB, 23);
    let path = serve(&server, "/etag2.bin", data.clone());
    open(&path);
    let stamp = remote::stamp(&path).unwrap();
    server.put("/etag2.bin", data);
    assert_eq!(remote::revalidate(&path, &stamp), Err(RemoteError::Changed));
}

#[test]
fn revalidate_detects_new_size() {
    for server in [Server::http(), Server::ftp()] {
        let path = serve(&server, "/size.bin", pattern(MB, 24));
        open(&path);
        let stamp = remote::stamp(&path).unwrap();
        server.put("/size.bin", pattern(MB + 1, 24));
        assert_eq!(remote::revalidate(&path, &stamp), Err(RemoteError::Changed));
    }
}

#[test]
fn revalidate_reports_why_the_server_cannot_be_asked() {
    let server = Server::http();
    let path = serve(&server, "/gone.bin", pattern(MB, 25));
    open(&path);
    let stamp = remote::stamp(&path).unwrap();
    server.require_login("bob", "pw");
    assert_eq!(remote::revalidate(&path, &stamp), Err(RemoteError::Auth));
    drop(server);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        remote::revalidate(&path, &stamp),
        Err(RemoteError::Unreachable)
    );
}

fn fetch(path: &Path) -> Vec<(u64, u64)> {
    let seen = std::sync::Mutex::new(Vec::new());
    remote::fetch_all(
        path,
        &|done, total| seen.lock().unwrap().push((done, total)),
        &|| false,
    )
    .unwrap();
    seen.into_inner().unwrap()
}

#[test]
fn fetch_all_fills_cache_and_reports_total() {
    let len = 20 * MB + 123;
    for (n, (server, ranges)) in [
        (Server::http(), true),
        (Server::http(), false),
        (Server::ftp(), true),
    ]
    .into_iter()
    .enumerate()
    {
        server.no_ranges.store(!ranges, Ordering::SeqCst);
        let data = pattern(len, 26 + n as u64);
        let path = serve(&server, &format!("/all{n}.bin"), data.clone());
        open(&path);
        let seen = fetch(&path);
        assert_eq!(seen.last(), Some(&(len as u64, len as u64)));
        assert!(seen.windows(2).all(|w| w[0].0 <= w[1].0));
        let requests = server.requests().len();
        server.stall.store(true, Ordering::SeqCst);
        assert_eq!(read_all(&path, 0, len), data);
        assert_eq!(server.requests().len(), requests, "all cached");
        remote::release(&path);
    }
}

#[test]
fn fetch_all_opens_what_is_not_open_and_the_hold_closes_it() {
    let server = Server::http();
    let data = pattern(2 * MB, 30);
    let path = serve(&server, "/unopened.bin", data.clone());
    let hold = remote::retain(&path);
    fetch(&path);
    assert_eq!(read_all(&path, 0, 2 * MB), data);
    drop(hold);
    assert!(remote::source(&path).is_none());
    let missing = PathBuf::from(server.url("/nope.bin"));
    assert_eq!(
        remote::fetch_all(&missing, &|_, _| {}, &|| false),
        Err(RemoteError::NotFound)
    );
}

#[test]
fn fetch_all_cancels_on_stalled_server_under_1s() {
    for (n, opened) in [true, false].into_iter().enumerate() {
        let server = Server::http();
        let path = serve(&server, &format!("/stall{n}.bin"), pattern(8 * MB, 31));
        if opened {
            open(&path);
        }
        server.stall.store(true, Ordering::SeqCst);
        let cancel = AtomicBool::new(false);
        let (result, since) = std::thread::scope(|s| {
            let canceller = s.spawn(|| {
                std::thread::sleep(Duration::from_millis(300));
                cancel.store(true, Ordering::SeqCst);
                Instant::now()
            });
            let result = remote::fetch_all(&path, &|_, _| {}, &|| cancel.load(Ordering::SeqCst));
            (result, canceller.join().unwrap().elapsed())
        });
        assert_eq!(result, Err(RemoteError::Cancelled));
        assert!(since < Duration::from_secs(1), "{since:?}");
        server.stall.store(false, Ordering::SeqCst);
        remote::release(&path);
    }
}

#[test]
fn held_source_survives_eviction_with_limit_smaller_than_file() {
    // The limit is global, so this runs in a process of its own.
    const ALONE: &str = "SHARPCUT_TEST_ALONE";
    if std::env::var_os(ALONE).is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "held_source_survives_eviction_with_limit_smaller_than_file",
            ])
            .env(ALONE, "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let server = Server::http();
    let data = pattern(4 * MB, 32);
    let path = serve(&server, "/big.bin", data.clone());
    remote::set_cache_limit(MB as u64);
    open(&path);
    let hold = remote::retain(&path);
    fetch(&path);
    remote::release(&path);
    remote::set_cache_limit(MB as u64);
    remote::clear_cache();
    let requests = server.requests().len();
    assert_eq!(read_all(&path, 0, 4 * MB), data);
    assert_eq!(server.requests().len(), requests);
    assert!(remote::cache_size() >= 4 * MB as u64);
    drop(hold);
    assert!(remote::cache_size() <= MB as u64);
}

#[test]
fn a_blocked_cancel_check_does_not_stop_other_readers() {
    let server = Server::http();
    server.throttle_ms.store(5, Ordering::SeqCst);
    let data = pattern(8 * MB, 77);
    let path = serve(&server, "/paused.bin", data.clone());
    remote::open(&path, None).unwrap();
    let (held_tx, held) = std::sync::mpsc::channel();
    let (go, gate) = std::sync::mpsc::channel::<()>();
    let gate = std::sync::Mutex::new(gate);
    let calls = std::sync::atomic::AtomicU32::new(0);
    let theirs = path.clone();
    let job = std::thread::spawn(move || {
        remote::fetch_all(&theirs, &|_, _| {}, &|| {
            // The second call comes from inside the reader: stand still there.
            if calls.fetch_add(1, Ordering::SeqCst) == 1 {
                held_tx.send(()).unwrap();
                gate.lock().unwrap().recv().unwrap();
            }
            false
        })
    });
    held.recv_timeout(Duration::from_secs(10)).unwrap();
    let (done_tx, done) = std::sync::mpsc::channel();
    let theirs = path.clone();
    std::thread::spawn(move || {
        done_tx.send(read_all(&theirs, 0, 1000)).unwrap();
    });
    assert_eq!(
        done.recv_timeout(Duration::from_secs(10)).unwrap(),
        data[..1000]
    );
    go.send(()).unwrap();
    job.join().unwrap().unwrap();
}
