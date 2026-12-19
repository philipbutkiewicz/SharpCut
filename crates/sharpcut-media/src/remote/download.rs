//! Whole files fetched ahead of use: `downloads/<name>-<key>.<ext>` in the
//! cache folder, next to a `.meta` file that says what it is a copy of.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use super::source::{Source, Transport, io_error};
use super::{Credentials, RemoteError, hold, registry};
use crate::export::CancelCheck;

const TICK: Duration = Duration::from_millis(50);
const HEAD_WAIT: Duration = Duration::from_secs(40);
const CHUNK: usize = 64 * 1024;
const MAGIC: &str = "SCD1";

/// What a finished download is a copy of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Local {
    pub path: PathBuf,
    /// As the server announced it, 0 if it did not: the same as a block cache reports.
    pub size: u64,
    pub validator: String,
    pub mtime_ms: i64,
}

struct Meta {
    local: Local,
    /// Bytes the file has when complete.
    actual: u64,
    done: bool,
}

pub(super) fn dir() -> PathBuf {
    super::cache_dir().join("downloads")
}

fn is_web(url: &str) -> bool {
    url.starts_with("http:") || url.starts_with("https:")
}

fn clean(text: &str, max: usize) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() || "/\\:*?\"<>|".contains(c) {
                '_'
            } else {
                c
            }
        })
        .take(max)
        .collect()
}

/// `name-<8 hex>.ext`, the name from the address.
fn file_name(path: &Path, key: &str) -> String {
    let name = super::name(path);
    let name = name.to_string_lossy();
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e))
            if !s.is_empty() && e.len() <= 8 && e.chars().all(|c| c.is_ascii_alphanumeric()) =>
        {
            (s, format!(".{e}"))
        }
        _ => (&*name, String::new()),
    };
    let stem = clean(stem, 80);
    let stem = stem.trim_matches(|c: char| c == '.' || c == ' ');
    let stem = if stem.is_empty() { "download" } else { stem };
    format!("{stem}-{}{ext}", &key[..8])
}

fn target(path: &Path, login: Option<&Credentials>) -> Result<PathBuf, RemoteError> {
    let url = super::request_url(path).ok_or(RemoteError::Confirm)?;
    if !is_web(&url) {
        return Err(RemoteError::Server);
    }
    let user = login.map_or("", |c| c.user.as_str());
    let key = super::digest(&format!("{user}\n{url}"));
    Ok(dir().join(file_name(path, &key)))
}

fn with_suffix(file: &Path, suffix: &str) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

fn write_meta(file: &Path, m: &Meta) -> io::Result<()> {
    let text = format!(
        "{MAGIC}\n{}\n{}\n{}\n{}\n{}\n",
        m.local.size,
        m.actual,
        m.local.mtime_ms,
        u8::from(m.done),
        m.local.validator
    );
    let part = with_suffix(file, ".meta.part");
    fs::write(&part, text)?;
    fs::rename(part, with_suffix(file, ".meta"))
}

fn read_meta(file: &Path) -> Option<Meta> {
    let text = fs::read_to_string(with_suffix(file, ".meta")).ok()?;
    let mut lines = text.lines();
    (lines.next()? == MAGIC).then_some(())?;
    let mut num = || lines.next()?.parse::<i64>().ok();
    let (size, actual, mtime_ms, done) = (num()?, num()?, num()?, num()?);
    let validator = lines.next().unwrap_or_default().to_string();
    Some(Meta {
        local: Local {
            path: file.to_path_buf(),
            size: size.try_into().ok()?,
            validator,
            mtime_ms,
        },
        actual: actual.try_into().ok()?,
        done: done == 1,
    })
}

fn discard(file: &Path) {
    for p in [
        file.to_path_buf(),
        with_suffix(file, ".part"),
        with_suffix(file, ".meta"),
        with_suffix(file, ".meta.part"),
    ] {
        let _ = fs::remove_file(p);
    }
}

/// A finished copy that is whole on disk.
fn finished(file: &Path) -> Option<Local> {
    let meta = read_meta(file)?;
    let len = fs::metadata(file).ok()?.len();
    (meta.done && len == meta.actual).then_some(meta.local)
}

pub(super) fn adopt(url: &Path, local: Local) {
    registry(|r| r.locals.insert(url.to_path_buf(), local));
}

/// The file that stands in for the address while it is in use.
pub fn local_copy(path: &Path) -> Option<PathBuf> {
    registry(|r| r.locals.get(path).map(|l| l.path.clone()))
}

/// Size and stand-in for the modification time, as an open source would give.
pub fn local_identity(path: &Path) -> Option<(u64, i64)> {
    registry(|r| {
        let l = r.locals.get(path)?;
        Some((l.size, super::source::stamp_of(l.mtime_ms, &l.validator)))
    })
}

/// A finished download of this address, if any, whether or not it is in use.
pub fn has_download(path: &Path, credentials: Option<Credentials>) -> bool {
    let login = credentials.or_else(|| registry(|r| r.logins.get(path).cloned()));
    target(path, login.as_ref()).is_ok_and(|f| finished(&f).is_some())
}

/// Uses a finished download of the address for reading, when the server says
/// it is still the same file. A server that cannot be asked leaves it in use;
/// a changed file is deleted. Honours [`super::with_cancel`].
pub fn attach(path: &Path, credentials: Option<Credentials>) -> Result<bool, RemoteError> {
    if local_copy(path).is_some() {
        return Ok(true);
    }
    let login = credentials.or_else(|| registry(|r| r.logins.get(path).cloned()));
    let Ok(file) = target(path, login.as_ref()) else {
        return Ok(false);
    };
    let Some(local) = finished(&file) else {
        return Ok(false);
    };
    if let Some(login) = login {
        registry(|r| r.logins.insert(path.to_path_buf(), login));
    }
    let stamp = hold::Stamp {
        size: local.size,
        validator: local.validator.clone(),
        mtime_ms: local.mtime_ms,
    };
    match hold::revalidate(path, &stamp) {
        Err(RemoteError::Changed) => {
            discard(&file);
            return Ok(false);
        }
        Err(e @ (RemoteError::Auth | RemoteError::Confirm | RemoteError::Cancelled)) => {
            return Err(e);
        }
        _ => {}
    }
    adopt(path, local);
    Ok(true)
}

/// Bytes the downloads take.
pub(super) fn size() -> u64 {
    let Ok(entries) = fs::read_dir(dir()) else {
        return 0;
    };
    entries
        .filter_map(|e| e.ok()?.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum()
}

/// Removes every download that is not in use.
pub(super) fn clear() {
    let used: Vec<PathBuf> = registry(|r| {
        let mut used: Vec<PathBuf> = r.locals.values().map(|l| l.path.clone()).collect();
        used.extend(r.fetching.iter().cloned());
        used
    });
    let Ok(entries) = fs::read_dir(dir()) else {
        return;
    };
    for path in entries.filter_map(|e| Some(e.ok()?.path())) {
        let base = path
            .to_str()
            .and_then(|s| {
                [".meta.part", ".meta", ".part"]
                    .iter()
                    .find_map(|x| s.strip_suffix(x))
            })
            .map_or_else(|| path.clone(), PathBuf::from);
        if !used.contains(&base) {
            let _ = fs::remove_file(&path);
        }
    }
}

/// A download under way is not cleared with the cache.
struct Fetching(PathBuf);

impl Fetching {
    fn new(file: &Path) -> Fetching {
        registry(|r| r.fetching.insert(file.to_path_buf()));
        Fetching(file.to_path_buf())
    }
}

impl Drop for Fetching {
    fn drop(&mut self) {
        registry(|r| r.fetching.remove(&self.0));
    }
}

struct Head {
    ranged: bool,
    size: Option<u64>,
    validator: String,
    mtime_ms: i64,
}

enum Msg {
    Head(Head),
    Data(Vec<u8>),
    End,
    Fail(RemoteError),
}

/// One request on its own thread, so that waiting for it can be cancelled.
fn stream(transport: Arc<dyn Transport>, offset: u64) -> Receiver<Msg> {
    let (tx, rx) = mpsc::sync_channel(16);
    thread::spawn(move || {
        let got = match transport.fetch(offset, None, true) {
            Ok(got) => got,
            Err(e) => {
                let _ = tx.send(Msg::Fail(e));
                return;
            }
        };
        let head = Head {
            ranged: got.ranged,
            size: got.size,
            validator: got.validator,
            mtime_ms: got.mtime_ms,
        };
        if tx.send(Msg::Head(head)).is_err() {
            return;
        }
        let mut body = got.body;
        loop {
            let mut buf = vec![0; CHUNK];
            let msg = match body.read(&mut buf) {
                Ok(0) => Msg::End,
                Ok(n) => {
                    buf.truncate(n);
                    Msg::Data(buf)
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => Msg::Fail(io_error(&e)),
            };
            let last = !matches!(msg, Msg::Data(_));
            if tx.send(msg).is_err() || last {
                return;
            }
        }
    });
    rx
}

fn disk(e: &io::Error) -> RemoteError {
    if e.kind() == io::ErrorKind::StorageFull {
        RemoteError::DiskFull
    } else {
        RemoteError::Cache
    }
}

/// An unfinished download that a new request can continue.
fn resumable(part: &Path, file: &Path) -> Option<(u64, Meta)> {
    let meta = read_meta(file).filter(|m| !m.done && !m.local.validator.is_empty())?;
    let len = fs::metadata(part).ok()?.len();
    (len > 0 && meta.local.size > 0 && len <= meta.local.size).then_some((len, meta))
}

/// Network. Fetches all of the file (an http or https address) into the
/// downloads folder and puts it in use for reading. A finished copy that is
/// still current is not fetched again; an unfinished one is continued where
/// the server allows. `progress` gets bytes so far and the total, when known.
pub fn download(
    path: &Path,
    credentials: Option<Credentials>,
    progress: &dyn Fn(u64, Option<u64>),
    cancel: CancelCheck,
) -> Result<PathBuf, RemoteError> {
    let login = credentials
        .clone()
        .or_else(|| registry(|r| r.logins.get(path).cloned()));
    let file = target(path, login.as_ref())?;
    if let Some(login) = &login {
        registry(|r| r.logins.insert(path.to_path_buf(), login.clone()));
    }
    if let Some(local) = finished(&file) {
        let size = fs::metadata(&file).map_or(0, |m| m.len());
        match fresh(path, &local, cancel)? {
            true => {
                adopt(path, local);
                progress(size, Some(size));
                return Ok(file);
            }
            false => discard(&file),
        }
    }
    fs::create_dir_all(dir()).map_err(|e| disk(&e))?;
    let _active = Fetching::new(&file);
    let transport: Arc<dyn Transport> = Arc::from(Source::transport(path, login)?);
    let part = with_suffix(&file, ".part");
    let out = fetch_into(&transport, &file, &part, progress, cancel);
    if let Err(e) = &out {
        // Without a validator the bytes could not be told from another file's.
        let keep = !matches!(
            e,
            RemoteError::DiskFull
                | RemoteError::Auth
                | RemoteError::NotFound
                | RemoteError::Confirm
        ) && resumable(&part, &file).is_some();
        if !keep {
            discard(&file);
        }
    }
    let local = out?;
    adopt(path, local);
    Ok(file)
}

/// Whether the server still has what `local` is a copy of.
fn fresh(path: &Path, local: &Local, cancel: CancelCheck) -> Result<bool, RemoteError> {
    let (send, receive) = mpsc::channel();
    let path = path.to_path_buf();
    let stamp = hold::Stamp {
        size: local.size,
        validator: local.validator.clone(),
        mtime_ms: local.mtime_ms,
    };
    thread::spawn(move || send.send(hold::ask(&path, &stamp)));
    let answer = wait_for(&receive, HEAD_WAIT, cancel)?;
    match answer {
        Ok(()) => Ok(true),
        Err(RemoteError::Changed) => Ok(false),
        Err(e @ (RemoteError::Auth | RemoteError::Confirm)) => Err(e),
        // The server cannot be asked: the file is whole and was sized when it arrived.
        Err(_) => Ok(true),
    }
}

fn wait_for<T>(rx: &Receiver<T>, limit: Duration, cancel: CancelCheck) -> Result<T, RemoteError> {
    let mut since = Instant::now();
    loop {
        match rx.recv_timeout(TICK) {
            Ok(v) => return Ok(v),
            Err(RecvTimeoutError::Disconnected) => return Err(RemoteError::Unreachable),
            Err(RecvTimeoutError::Timeout) => {
                let asked = Instant::now();
                if cancel() {
                    return Err(RemoteError::Cancelled);
                }
                // A pause blocks the check; that is not the server's silence.
                since += asked.elapsed();
                if since.elapsed() >= limit {
                    return Err(RemoteError::Timeout);
                }
            }
        }
    }
}

fn fetch_into(
    transport: &Arc<dyn Transport>,
    file: &Path,
    part: &Path,
    progress: &dyn Fn(u64, Option<u64>),
    cancel: CancelCheck,
) -> Result<Local, RemoteError> {
    let mut offset = resumable(part, file).map_or(0, |(len, _)| len);
    let old = read_meta(file);
    let mut rx = stream(transport.clone(), offset);
    let head = loop {
        let msg = wait_for(&rx, HEAD_WAIT, cancel);
        let head = match msg {
            // A server that cannot continue from there starts over.
            Ok(Msg::Fail(RemoteError::Server)) | Ok(Msg::End) if offset > 0 => None,
            Ok(Msg::Fail(e)) | Err(e) => return Err(e),
            Ok(Msg::Head(h)) => Some(h),
            Ok(_) => return Err(RemoteError::Server),
        };
        let Some(head) = head else {
            offset = 0;
            rx = stream(transport.clone(), 0);
            continue;
        };
        if offset > 0 {
            let same = old.as_ref().is_some_and(|m| {
                m.local.validator == head.validator && Some(m.local.size) == head.size
            });
            if head.ranged && !same {
                offset = 0;
                rx = stream(transport.clone(), 0);
                continue;
            }
            // The whole file is coming instead of the rest.
            if !head.ranged {
                offset = 0;
            }
        }
        break head;
    };
    let declared = head.size;
    let meta = |actual, done| Meta {
        local: Local {
            path: file.to_path_buf(),
            size: declared.unwrap_or(0),
            validator: head.validator.clone(),
            mtime_ms: head.mtime_ms,
        },
        actual,
        done,
    };
    write_meta(file, &meta(0, false)).map_err(|e| disk(&e))?;
    let mut out = open_part(part, offset).map_err(|e| disk(&e))?;
    let mut written = offset;
    progress(written, declared);
    let mut last = Instant::now();
    loop {
        if declared.is_some_and(|d| written >= d) {
            break;
        }
        let msg = wait_for(&rx, super::stall_timeout(), cancel)?;
        match msg {
            Msg::Data(mut data) => {
                if let Some(d) = declared {
                    data.truncate((d - written) as usize);
                }
                out.write_all(&data).map_err(|e| disk(&e))?;
                written += data.len() as u64;
                if last.elapsed() >= Duration::from_millis(100) || declared == Some(written) {
                    progress(written, declared);
                    last = Instant::now();
                }
            }
            Msg::End => break,
            Msg::Fail(e) => return Err(e),
            Msg::Head(_) => return Err(RemoteError::Server),
        }
    }
    if declared.is_some_and(|d| written != d) || written == 0 {
        return Err(RemoteError::Unreachable);
    }
    out.sync_all().map_err(|e| disk(&e))?;
    drop(out);
    let _ = fs::remove_file(file);
    fs::rename(part, file).map_err(|e| disk(&e))?;
    let done = meta(written, true);
    write_meta(file, &done).map_err(|e| disk(&e))?;
    progress(written, Some(written));
    Ok(done.local)
}

fn open_part(part: &Path, offset: u64) -> io::Result<File> {
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(offset == 0)
        .open(part)?;
    if offset > 0 {
        file.set_len(offset)?;
        let mut file = file;
        io::Seek::seek(&mut file, io::SeekFrom::Start(offset))?;
        return Ok(file);
    }
    Ok(file)
}
