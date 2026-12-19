use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, SystemTime};

use sharpcut_engine::update::{RELEASES_PAGE, check, claim_daily, newest};

const PAGE: &str = "https://github.com/philipbutkiewicz/SharpCut/releases/tag/";

fn release(tag: &str, body: &str, extra: &str) -> String {
    format!(r#"{{"tag_name":"{tag}","body":"{body}","html_url":"{PAGE}{tag}"{extra}}}"#)
}

fn list(items: &[String]) -> String {
    format!("[{}]", items.join(","))
}

/// Answers one request and hands back its head.
fn serve(status: &str, body: String) -> (String, Receiver<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/releases", listener.local_addr().unwrap());
    let status = status.to_string();
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let head: Vec<String> = BufReader::new(&stream)
            .lines()
            .map(Result::unwrap)
            .take_while(|l| !l.is_empty())
            .collect();
        write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let _ = tx.send(head);
    });
    (url, rx)
}

#[test]
fn v1_releases_are_never_offered() {
    let json = list(&[release("v1.4.11", "", ""), release("v1.4.10", "", "")]);
    assert_eq!(newest(&json, "2.0.0").unwrap(), None);
    assert_eq!(newest(&json, "1.0.0").unwrap(), None);
}

#[test]
fn the_highest_newer_release_wins_whatever_the_order() {
    let json = list(&[
        release("v2.0.1", "old", ""),
        release("v2.10.0", "- **New:** a\\r\\n## Fixes\\r\\n- b", ""),
        release("2.9.0", "", ""),
        release("v1.9.9", "", ""),
    ]);
    let got = newest(&json, "2.0.0").unwrap().unwrap();
    assert_eq!(got.version, "2.10.0");
    assert_eq!(got.notes, "- New: a\nFixes\n- b");
    assert_eq!(got.page, format!("{PAGE}v2.10.0"));
}

#[test]
fn same_older_draft_prerelease_and_odd_tags_are_skipped() {
    let json = list(&[
        release("v2.0.0", "", ""),
        release("v3.0.0", "", r#","draft":true"#),
        release("v3.1.0", "", r#","prerelease":true"#),
        release("v3.2.0-rc1", "", ""),
        release("nightly", "", ""),
    ]);
    assert_eq!(newest(&json, "2.0.0").unwrap(), None);
    assert_eq!(newest("[]", "2.0.0").unwrap(), None);
}

#[test]
fn missing_notes_are_empty_and_a_foreign_link_becomes_the_releases_page() {
    let json = r#"[{"tag_name":"v2.1.0","body":null,"html_url":"https://example.com/x"}]"#;
    let got = newest(json, "2.0.0").unwrap().unwrap();
    assert_eq!((got.notes.as_str(), got.page.as_str()), ("", RELEASES_PAGE));
}

#[test]
fn long_notes_are_cut() {
    let json = list(&[release("v2.1.0", &"é".repeat(20_000), "")]);
    let notes = newest(&json, "2.0.0").unwrap().unwrap().notes;
    assert_eq!(notes.chars().count(), 8001);
    assert!(notes.ends_with('…'));
}

#[test]
fn an_answer_that_is_not_a_release_list_is_a_failure() {
    assert!(newest(r#"{"message":"rate limited"}"#, "2.0.0").is_err());
    assert!(newest("<html>", "2.0.0").is_err());
}

#[test]
fn the_request_names_only_sharpcut() {
    let (url, head) = serve("200 OK", list(&[release("v2.1.0", "n", "")]));
    assert_eq!(check(&url, "2.0.0").unwrap().unwrap().version, "2.1.0");
    let head = head.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(head[0], "GET /releases HTTP/1.1");
    let mut names: Vec<&str> = head[1..]
        .iter()
        .map(|l| l.split(':').next().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["Accept", "Host", "User-Agent"]);
    assert!(
        head.contains(&"User-Agent: SharpCut".to_string()),
        "{head:?}"
    );
}

#[test]
fn an_http_error_or_no_server_is_a_failure() {
    let (url, _head) = serve("403 Forbidden", "[]".into());
    assert!(check(&url, "2.0.0").is_err());
    let closed = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    assert!(check(&format!("http://{closed}/"), "2.0.0").is_err());
}

#[test]
fn a_check_is_claimed_at_most_once_a_day() {
    let dir = tempfile::tempdir().unwrap();
    let stamp = dir.path().join("config").join("update-check");
    let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    let hours = |h: u64| start + Duration::from_secs(h * 3600);
    assert!(claim_daily(&stamp, start));
    assert!(!claim_daily(&stamp, hours(23)));
    assert!(claim_daily(&stamp, hours(24)));
    assert!(!claim_daily(&stamp, hours(25)));
    // A clock that went back must not switch checking off.
    assert!(claim_daily(&stamp, hours(1)));
    std::fs::write(&stamp, "junk").unwrap();
    assert!(claim_daily(&stamp, start));
}

#[test]
fn an_unrecordable_check_is_not_made() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("file");
    std::fs::write(&file, "").unwrap();
    assert!(!claim_daily(&file.join("update-check"), SystemTime::now()));
}
