//! Downloads that cannot hang: the network runs on a worker thread that is abandoned on
//! cancel or stall, so the caller is never blocked on a socket for more than a poll.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

use ureq::Agent;

use crate::setup::SetupError;

#[derive(Clone, Debug)]
pub struct Limits {
    /// No bytes (or no answer) for this long is a timeout.
    pub stall: Duration,
    /// How often cancellation is looked at.
    pub poll: Duration,
    /// Further attempts after a stall or a broken connection, each resuming where the last stopped.
    pub retries: u32,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            stall: Duration::from_secs(20),
            poll: Duration::from_millis(200),
            retries: 2,
        }
    }
}

enum Msg {
    Head {
        status: u16,
        range_start: Option<u64>,
    },
    Data(Vec<u8>),
    End,
    Fail(SetupError),
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buffer = vec![0; 1 << 16];
    loop {
        match file.read(&mut buffer)? {
            0 => return Ok(hex(hash.finish().as_ref())),
            n => hash.update(&buffer[..n]),
        }
    }
}

/// Writes `to` only when the content has the expected SHA-256. A partial file stays next to it
/// after a cancel or a network failure and is resumed by the next call.
pub fn download(
    url: &str,
    to: &Path,
    sha256: &str,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<(), SetupError> {
    download_with(&Limits::default(), url, to, sha256, cancel, progress)
}

pub fn download_with(
    limits: &Limits,
    url: &str,
    to: &Path,
    sha256: &str,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<(), SetupError> {
    let part = to.with_extension("part");
    let mut failures = 0;
    let mut resumed = false;
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err(SetupError::Cancelled);
        }
        let had = fs::metadata(&part).map_or(0, |m| m.len());
        resumed |= had > 0;
        let result = fetch(limits, url, &part, had, cancel, progress)
            .and_then(|()| Ok(sha256_file(&part)? == sha256));
        match result {
            Ok(true) => return fs::rename(&part, to).map_err(SetupError::Io),
            Ok(false) => {
                let _ = fs::remove_file(&part);
                if resumed {
                    resumed = false;
                    continue;
                }
                return Err(SetupError::Checksum);
            }
            Err(SetupError::Timeout | SetupError::Download(_)) if failures < limits.retries => {
                failures += 1;
            }
            Err(
                e @ (SetupError::Cancelled
                | SetupError::Timeout
                | SetupError::Offline
                | SetupError::Download(_)),
            ) => return Err(e),
            Err(e) => {
                let _ = fs::remove_file(&part);
                return Err(e);
            }
        }
    }
}

fn agent(limits: &Limits, url: &str) -> Agent {
    Agent::new_with_config(
        sharpcut_net::config()
            .https_only(url.starts_with("https:"))
            .http_status_as_error(false)
            .timeout_connect(Some(limits.stall))
            .timeout_recv_response(Some(limits.stall))
            .timeout_recv_body(Some(Duration::from_secs(6 * 3600)))
            .build(),
    )
}

fn request(url: String, from: u64, agent: Agent, out: SyncSender<Msg>) {
    let mut call = agent.get(&url);
    if from > 0 {
        call = call.header("Range", format!("bytes={from}-"));
    }
    let response = match call.call() {
        Ok(r) => r,
        Err(e) => {
            let _ = out.send(Msg::Fail(network(&e)));
            return;
        }
    };
    let range_start = response
        .headers()
        .get("content-range")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("bytes "))
        .and_then(|v| v.split(['-', '/']).next())
        .and_then(|v| v.parse().ok());
    let status = response.status().as_u16();
    if out
        .send(Msg::Head {
            status,
            range_start,
        })
        .is_err()
        || status >= 400
    {
        return;
    }
    let mut body = response.into_body().into_reader();
    let mut buffer = vec![0; 1 << 16];
    loop {
        let msg = match body.read(&mut buffer) {
            Ok(0) => Msg::End,
            Ok(n) => Msg::Data(buffer[..n].to_vec()),
            Err(e) => Msg::Fail(read_failure(&e)),
        };
        let last = !matches!(msg, Msg::Data(_));
        if out.send(msg).is_err() || last {
            return;
        }
    }
}

fn network(e: &ureq::Error) -> SetupError {
    match e {
        ureq::Error::Timeout(_) => SetupError::Timeout,
        ureq::Error::HostNotFound | ureq::Error::ConnectionFailed => SetupError::Offline,
        ureq::Error::Io(io) if io.kind() == io::ErrorKind::TimedOut => SetupError::Timeout,
        ureq::Error::Io(io)
            if matches!(
                io.kind(),
                io::ErrorKind::ConnectionRefused | io::ErrorKind::NotConnected
            ) =>
        {
            SetupError::Offline
        }
        e => SetupError::Download(e.to_string()),
    }
}

fn read_failure(e: &io::Error) -> SetupError {
    match e.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => SetupError::Timeout,
        _ => SetupError::Download(e.to_string()),
    }
}

/// Appends to `part` from `have` bytes on, or from the start when the server cannot resume.
fn fetch(
    limits: &Limits,
    url: &str,
    part: &Path,
    have: u64,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<(), SetupError> {
    let (tx, rx) = mpsc::sync_channel(8);
    let (u, a) = (url.to_string(), agent(limits, url));
    thread::spawn(move || request(u, have, a, tx));
    let mut file = None::<File>;
    let mut total = have;
    let mut seen = Instant::now();
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err(SetupError::Cancelled);
        }
        let msg = match rx.recv_timeout(limits.poll) {
            Ok(m) => m,
            Err(RecvTimeoutError::Timeout) => {
                if seen.elapsed() > limits.stall {
                    return Err(SetupError::Timeout);
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => {
                return Err(SetupError::Download("connection closed".into()));
            }
        };
        seen = Instant::now();
        match msg {
            Msg::Head {
                status,
                range_start,
            } => {
                file = Some(match status {
                    416 | 206 if !(status == 206 && have > 0 && range_start == Some(have)) => {
                        let _ = fs::remove_file(part);
                        return Err(SetupError::Download("resume refused".into()));
                    }
                    206 => OpenOptions::new().append(true).open(part).map_err(disk)?,
                    s if s >= 400 => return Err(SetupError::Status(s)),
                    _ => {
                        total = 0;
                        File::create(part).map_err(disk)?
                    }
                });
                progress(total);
            }
            Msg::Data(bytes) => {
                let out = file
                    .as_mut()
                    .ok_or(SetupError::Download("no answer".into()))?;
                out.write_all(&bytes).map_err(disk)?;
                total += bytes.len() as u64;
                progress(total);
            }
            Msg::End => {
                if let Some(f) = file {
                    f.sync_all().map_err(disk)?;
                }
                return Ok(());
            }
            Msg::Fail(e) => return Err(e),
        }
    }
}

/// A write that failed: a full disk is told apart, everything else is a plain I/O error.
pub fn disk(e: io::Error) -> SetupError {
    if e.kind() == io::ErrorKind::StorageFull {
        SetupError::DiskFull
    } else {
        SetupError::Io(e)
    }
}
