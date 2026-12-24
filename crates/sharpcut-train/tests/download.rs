use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use sharpcut_testmedia::net::Server;
use sharpcut_train::download::{Limits, download_with, sha256_file};
use sharpcut_train::setup::SetupError;

fn data() -> Vec<u8> {
    (0..200_000u32).map(|i| (i * 7 % 251) as u8).collect()
}

fn sha(data: &[u8]) -> String {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("x");
    fs::write(&f, data).unwrap();
    sha256_file(&f).unwrap()
}

fn quick(retries: u32) -> Limits {
    Limits {
        stall: Duration::from_millis(800),
        poll: Duration::from_millis(50),
        retries,
    }
}

fn setup() -> (Server, Vec<u8>, tempfile::TempDir) {
    let server = Server::http();
    let body = data();
    server.put("/f", body.clone());
    (server, body, tempfile::tempdir().unwrap())
}

fn run(
    limits: &Limits,
    url: &str,
    dir: &tempfile::TempDir,
    body: &[u8],
    cancel: &AtomicBool,
) -> Result<(), SetupError> {
    download_with(
        limits,
        url,
        &dir.path().join("f"),
        &sha(body),
        cancel,
        &mut |_| {},
    )
}

#[test]
fn a_normal_download_reports_progress_and_gets_its_name() {
    let (server, body, dir) = setup();
    let mut last = 0;
    download_with(
        &quick(0),
        &server.url("/f"),
        &dir.path().join("f"),
        &sha(&body),
        &AtomicBool::new(false),
        &mut |n| last = n,
    )
    .unwrap();
    assert_eq!(fs::read(dir.path().join("f")).unwrap(), body);
    assert_eq!(last, body.len() as u64);
    assert!(!dir.path().join("f.part").exists());
}

#[test]
fn a_server_that_stops_mid_body_times_out_in_seconds() {
    let (server, body, dir) = setup();
    server.stall_body_after.store(40_000, Ordering::SeqCst);
    let t = Instant::now();
    let r = run(
        &quick(0),
        &server.url("/f"),
        &dir,
        &body,
        &AtomicBool::new(false),
    );
    assert!(matches!(r, Err(SetupError::Timeout)), "{r:?}");
    assert!(t.elapsed() < Duration::from_secs(5));
    assert!(!dir.path().join("f").exists());
}

#[test]
fn a_stall_is_resumed_from_where_it_stopped() {
    let (server, body, dir) = setup();
    server.stall_body_after.store(40_000, Ordering::SeqCst);
    run(
        &quick(1),
        &server.url("/f"),
        &dir,
        &body,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(fs::read(dir.path().join("f")).unwrap(), body);
    assert!(server.requests().iter().any(|r| r.contains("bytes=")));
}

#[test]
fn a_server_that_never_answers_times_out() {
    let (server, body, dir) = setup();
    server.stall.store(true, Ordering::SeqCst);
    let t = Instant::now();
    let r = run(
        &quick(0),
        &server.url("/f"),
        &dir,
        &body,
        &AtomicBool::new(false),
    );
    assert!(matches!(r, Err(SetupError::Timeout)), "{r:?}");
    assert!(t.elapsed() < Duration::from_secs(5));
}

#[test]
fn cancel_during_a_stall_returns_within_a_second() {
    let (server, body, dir) = setup();
    server.stall.store(true, Ordering::SeqCst);
    let cancel = AtomicBool::new(false);
    let limits = Limits {
        stall: Duration::from_secs(60),
        ..quick(0)
    };
    let t = Instant::now();
    let r = std::thread::scope(|s| {
        s.spawn(|| {
            std::thread::sleep(Duration::from_millis(300));
            cancel.store(true, Ordering::SeqCst);
        });
        run(&limits, &server.url("/f"), &dir, &body, &cancel)
    });
    assert!(matches!(r, Err(SetupError::Cancelled)), "{r:?}");
    assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
}

#[test]
fn cancel_mid_body_keeps_the_part_and_the_next_call_resumes() {
    let (server, body, dir) = setup();
    server.stall_body_after.store(40_000, Ordering::SeqCst);
    let cancel = AtomicBool::new(false);
    let limits = Limits {
        stall: Duration::from_secs(60),
        ..quick(0)
    };
    let r = std::thread::scope(|s| {
        s.spawn(|| {
            std::thread::sleep(Duration::from_millis(500));
            cancel.store(true, Ordering::SeqCst);
        });
        run(&limits, &server.url("/f"), &dir, &body, &cancel)
    });
    assert!(matches!(r, Err(SetupError::Cancelled)));
    assert!(dir.path().join("f.part").exists());
    run(
        &quick(0),
        &server.url("/f"),
        &dir,
        &body,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(fs::read(dir.path().join("f")).unwrap(), body);
}

#[test]
fn a_redirect_is_followed() {
    let (server, body, dir) = setup();
    server.redirect("/old", &server.url("/f"));
    run(
        &quick(0),
        &server.url("/old"),
        &dir,
        &body,
        &AtomicBool::new(false),
    )
    .unwrap();
}

#[test]
fn a_redirect_loop_ends() {
    let (server, body, dir) = setup();
    server.redirect("/a", &server.url("/b"));
    server.redirect("/b", &server.url("/a"));
    let r = run(
        &quick(0),
        &server.url("/a"),
        &dir,
        &body,
        &AtomicBool::new(false),
    );
    assert!(matches!(r, Err(SetupError::Download(_))), "{r:?}");
}

#[test]
fn a_cut_connection_is_resumed_until_complete() {
    let (server, body, dir) = setup();
    server.cut_after.store(80_000, Ordering::SeqCst);
    run(
        &quick(2),
        &server.url("/f"),
        &dir,
        &body,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(fs::read(dir.path().join("f")).unwrap(), body);
}

#[test]
fn a_truncated_body_fails_and_leaves_no_final_file() {
    let (server, body, dir) = setup();
    server.cut_after.store(80_000, Ordering::SeqCst);
    let r = run(
        &quick(0),
        &server.url("/f"),
        &dir,
        &body,
        &AtomicBool::new(false),
    );
    assert!(matches!(r, Err(SetupError::Download(_))), "{r:?}");
    assert!(!dir.path().join("f").exists());
}

#[test]
fn a_server_that_ignores_ranges_restarts_clean() {
    let (server, body, dir) = setup();
    server.no_ranges.store(true, Ordering::SeqCst);
    fs::write(dir.path().join("f.part"), &body[..1000]).unwrap();
    run(
        &quick(0),
        &server.url("/f"),
        &dir,
        &body,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(fs::read(dir.path().join("f")).unwrap(), body);
}

#[test]
fn a_bad_partial_file_is_dropped_and_fetched_again() {
    let (server, body, dir) = setup();
    fs::write(dir.path().join("f.part"), vec![9u8; 1000]).unwrap();
    run(
        &quick(0),
        &server.url("/f"),
        &dir,
        &body,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(fs::read(dir.path().join("f")).unwrap(), body);
}

#[test]
fn a_missing_file_is_a_status_error() {
    let (server, body, dir) = setup();
    let r = run(
        &quick(2),
        &server.url("/nope"),
        &dir,
        &body,
        &AtomicBool::new(false),
    );
    assert!(matches!(r, Err(SetupError::Status(404))), "{r:?}");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn a_wrong_checksum_is_refused() {
    let (server, _, dir) = setup();
    let r = download_with(
        &quick(0),
        &server.url("/f"),
        &dir.path().join("f"),
        &"0".repeat(64),
        &AtomicBool::new(false),
        &mut |_| {},
    );
    assert!(matches!(r, Err(SetupError::Checksum)));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn nothing_is_listening_means_offline() {
    let dir = tempfile::tempdir().unwrap();
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    // Windows answers a refused connection only after about two seconds of its own retries, so the
    // connect limit must be longer than that or the refusal is reported as a timeout.
    let limits = Limits {
        stall: Duration::from_secs(15),
        ..quick(2)
    };
    let started = std::time::Instant::now();
    let r = download_with(
        &limits,
        &format!("http://127.0.0.1:{port}/f"),
        &dir.path().join("f"),
        &"0".repeat(64),
        &AtomicBool::new(false),
        &mut |_| {},
    );
    assert!(matches!(r, Err(SetupError::Offline)), "{r:?}");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "refusal took too long"
    );
}

#[test]
fn a_full_disk_is_told_apart() {
    let e = std::io::Error::from(std::io::ErrorKind::StorageFull);
    assert!(matches!(
        sharpcut_train::download::disk(e),
        SetupError::DiskFull
    ));
    let other = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
    assert!(matches!(
        sharpcut_train::download::disk(other),
        SetupError::Io(_)
    ));
}
