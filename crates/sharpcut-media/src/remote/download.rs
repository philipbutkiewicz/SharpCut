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
/// About how much of an unfinished download a cancel, a quit or a power loss can cost.
const SYNC_EVERY: Duration = Duration::from_secs(1);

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
    /// Bytes the file has when complete; before that, how many are known to be on disk.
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
    let _in_use = InUse::new(&file);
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
    #[cfg(test)]
    super::tests::reached("asking");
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
    let Ok(entries) = fs::read_dir(dir()) else {
        return;
    };
    #[cfg(test)]
    super::tests::reached("clearing");
    for path in entries.filter_map(|e| Some(e.ok()?.path())) {
        let base = path
            .to_str()
            .and_then(|s| {
                [".meta.part", ".meta", ".part"]
                    .iter()
                    .find_map(|x| s.strip_suffix(x))
            })
            .map_or_else(|| path.clone(), PathBuf::from);
        super::unless_open(&base.to_string_lossy(), &|| {
            if !registry(|r| r.locals.values().any(|l| l.path == base)) {
                let _ = fs::remove_file(&path);
            }
        });
    }
}

/// Not cleared with the cache: a download under way, or a finished one about to be used.
struct InUse(String);

impl InUse {
    fn new(file: &Path) -> InUse {
        let file = file.to_string_lossy().into_owned();
        super::hold(&file);
        InUse(file)
    }
}

impl Drop for InUse {
    fn drop(&mut self) {
        super::let_go(&self.0);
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

/// An unfinished download that a new request can continue, and from where. Not by the length of
/// the file: after a power loss its end can be zeros.
fn resumable(part: &Path, file: &Path) -> Option<(u64, Meta)> {
    let meta = read_meta(file).filter(|m| !m.done && !m.local.validator.is_empty())?;
    let len = fs::metadata(part).ok()?.len().min(meta.actual);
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
    let _in_use = InUse::new(&file);
    if let Some(local) = finished(&file) {
        let size = fs::metadata(&file).map_or(0, |m| m.len());
        #[cfg(test)]
        super::tests::reached("asking");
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
    write_meta(file, &meta(offset, false)).map_err(|e| disk(&e))?;
    let mut out = open_part(part, offset).map_err(|e| disk(&e))?;
    let mut syncer = Syncer {
        file: out.try_clone().map_err(|e| disk(&e))?,
        asked: offset,
        last: None,
        running: None,
    };
    let note = |known| {
        let _ = write_meta(file, &meta(known, false));
    };
    let mut written = offset;
    progress(written, declared);
    let got = receive(
        &rx,
        &mut out,
        &mut written,
        declared,
        cancel,
        &mut |written| {
            // Noted before the next sync starts: on a slow disk the note would wait for it.
            if let Some(known) = syncer.poll()? {
                note(known);
            }
            syncer.wrote(written)?;
            progress(written, declared);
            Ok(())
        },
    );
    let got = got.and_then(|()| {
        if declared.is_some_and(|d| written != d) || written == 0 {
            return Err(RemoteError::Unreachable);
        }
        Ok(())
    });
    match got {
        Ok(()) => syncer.finish(written, cancel)?,
        // The disk may be what is slow: what it has not said yet is fetched again.
        Err(e @ RemoteError::Cancelled) => {
            if let Ok(Some(known)) = syncer.poll() {
                note(known);
            }
            return Err(e);
        }
        Err(e @ (RemoteError::Cache | RemoteError::DiskFull)) => return Err(e),
        Err(e) => {
            syncer.finish(written, cancel)?;
            note(written);
            return Err(e);
        }
    }
    drop((out, syncer));
    let _ = fs::remove_file(file);
    fs::rename(part, file).map_err(|e| disk(&e))?;
    let done = meta(written, true);
    write_meta(file, &done).map_err(|e| disk(&e))?;
    progress(written, Some(written));
    Ok(done.local)
}

/// Writes what arrives until the end. `wrote` is told now and then.
fn receive(
    rx: &Receiver<Msg>,
    out: &mut File,
    written: &mut u64,
    declared: Option<u64>,
    cancel: CancelCheck,
    wrote: &mut dyn FnMut(u64) -> Result<(), RemoteError>,
) -> Result<(), RemoteError> {
    let mut last = Instant::now();
    while declared.is_none_or(|d| *written < d) {
        // `wait_for` only asks when nothing comes.
        if cancel() {
            return Err(RemoteError::Cancelled);
        }
        match wait_for(rx, super::stall_timeout(), cancel)? {
            Msg::Data(mut data) => {
                if let Some(d) = declared {
                    data.truncate((d - *written) as usize);
                }
                out.write_all(&data).map_err(|e| disk(&e))?;
                *written += data.len() as u64;
                if last.elapsed() >= Duration::from_millis(100) || declared == Some(*written) {
                    wrote(*written)?;
                    last = Instant::now();
                }
            }
            Msg::End => break,
            Msg::Fail(e) => return Err(e),
            Msg::Head(_) => return Err(RemoteError::Server),
        }
    }
    Ok(())
}

/// Syncs a growing file behind the back of its writer, who would otherwise wait for the disk.
struct Syncer {
    file: File,
    /// Bytes at the last sync asked for, and when that was.
    asked: u64,
    last: Option<Instant>,
    running: Option<(u64, Receiver<io::Result<()>>)>,
}

impl Syncer {
    fn wrote(&mut self, written: u64) -> Result<(), RemoteError> {
        // The first at once: a part without a note is not kept.
        if self.running.is_none() && self.last.is_none_or(|l| l.elapsed() >= SYNC_EVERY) {
            self.start(written)?;
        }
        Ok(())
    }

    fn start(&mut self, written: u64) -> Result<(), RemoteError> {
        let file = self.file.try_clone().map_err(|e| disk(&e))?;
        let (send, result) = mpsc::channel();
        self.asked = written;
        self.last = Some(Instant::now());
        self.running = Some((written, result));
        thread::spawn(move || {
            let synced = super::sync(&file);
            // Ahead of the answer: the file is renamed next.
            drop(file);
            let _ = send.send(synced);
        });
        Ok(())
    }

    /// How many bytes are on disk, when that has just become known.
    fn poll(&mut self) -> Result<Option<u64>, RemoteError> {
        self.wait(Duration::ZERO)
    }

    /// `None` when nothing is running or it takes longer than `limit`.
    fn wait(&mut self, limit: Duration) -> Result<Option<u64>, RemoteError> {
        let Some((bytes, result)) = &self.running else {
            return Ok(None);
        };
        let (bytes, result) = (*bytes, result.recv_timeout(limit));
        if matches!(result, Err(RecvTimeoutError::Timeout)) {
            return Ok(None);
        }
        self.running = None;
        match result {
            Ok(Ok(())) => Ok(Some(bytes)),
            Ok(Err(e)) => Err(disk(&e)),
            Err(_) => Err(RemoteError::Cache),
        }
    }

    /// Waits until all of it is on disk. A cancel leaves the sync behind: it cannot be stopped.
    fn finish(&mut self, written: u64, cancel: CancelCheck) -> Result<(), RemoteError> {
        while self.running.is_some() || self.asked != written {
            if self.running.is_none() {
                self.start(written)?;
            }
            self.wait(TICK)?;
            if self.running.is_some() && cancel() {
                return Err(RemoteError::Cancelled);
            }
        }
        Ok(())
    }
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

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    use sharpcut_testmedia::net::Server;

    use super::super::tests::{alone, at, lose_once, with_disk};
    use super::super::{clear_cache, release};
    use super::*;

    #[test]
    fn a_download_that_starts_during_a_clear_keeps_its_part() {
        static STARTED: Mutex<Option<InUse>> = Mutex::new(None);
        let (_one, _dir) = alone();
        fs::create_dir_all(dir()).unwrap();
        let file = dir().join("v-01234567.mp4");
        let part = with_suffix(&file, ".part");
        let meta = with_suffix(&file, ".meta");
        fs::write(&part, "some").unwrap();
        fs::write(&meta, MAGIC).unwrap();
        at("clearing", move || {
            *STARTED.lock().unwrap() = Some(InUse::new(&file));
        });
        clear_cache();
        assert!(part.exists() && meta.exists());
        STARTED.lock().unwrap().take();
        clear_cache();
        assert!(!part.exists() && !meta.exists());
    }

    /// What a power loss in the middle of a transfer can still count on.
    #[test]
    fn a_transfer_under_way_notes_how_much_is_on_disk() {
        let (_one, _dir) = alone();
        let server = Server::http();
        server.put("/v.mp4", vec![7; 24 << 20]);
        server.throttle_ms.store(1, Ordering::SeqCst);
        let url = PathBuf::from(server.url("/v.mp4"));
        let file = target(&url, None).unwrap();
        let noted = AtomicU64::new(0);
        let progress = |written: u64, _| {
            let known = read_meta(&file).filter(|m| !m.done).map_or(0, |m| m.actual);
            assert!(known <= written, "{known} of {written}");
            noted.fetch_max(known, Ordering::SeqCst);
        };
        download(&url, None, &progress, &|| false).unwrap();
        assert!(noted.load(Ordering::SeqCst) > 0);
        release(&url);
    }

    /// 40 MB without a gap, about ten seconds long.
    fn steady() -> (Server, PathBuf) {
        let server = Server::http();
        server.put(
            "/v.mp4",
            (0..40 << 20).map(|i| (i % 251 + 1) as u8).collect(),
        );
        server.throttle_ms.store(4, Ordering::SeqCst);
        let url = PathBuf::from(server.url("/v.mp4"));
        (server, url)
    }

    #[test]
    fn a_steady_download_can_be_cancelled_and_goes_on_from_there() {
        let (_one, _dir) = alone();
        let (server, url) = steady();
        let file = target(&url, None).unwrap();
        for wanted in [1u64 << 20, 12 << 20] {
            let (written, at) = (AtomicU64::new(0), Mutex::new(None));
            let progress = |n: u64, _| {
                written.store(n, Ordering::SeqCst);
                if n >= wanted {
                    at.lock().unwrap().get_or_insert_with(Instant::now);
                }
            };
            let cancel = || written.load(Ordering::SeqCst) >= wanted;
            let got = download(&url, None, &progress, &cancel);
            assert_eq!(got, Err(RemoteError::Cancelled));
            let took = at.lock().unwrap().unwrap().elapsed();
            assert!(took < Duration::from_secs(1), "{took:?}");
            let kept = resumable(&with_suffix(&file, ".part"), &file).map_or(0, |r| r.0);
            let lost = written.load(Ordering::SeqCst) - kept;
            // A second is about 4 MB here.
            assert!(
                kept > 0 && lost < 8 << 20,
                "{wanted}: kept {kept}, lost {lost}"
            );
        }
        server.throttle_ms.store(0, Ordering::SeqCst);
        let asked = server.requests().len();
        let file = download(&url, None, &|_, _| {}, &|| false).unwrap();
        assert!(!server.requests()[asked].contains("bytes=0-"), "resumed");
        let right = |(i, b): (usize, &u8)| *b == (i % 251 + 1) as u8;
        assert!(fs::read(file).unwrap().iter().enumerate().all(right));
        release(&url);
    }

    #[test]
    fn a_steady_download_pauses() {
        static PAUSED: AtomicBool = AtomicBool::new(false);
        static WRITTEN: AtomicU64 = AtomicU64::new(0);
        let (_one, _dir) = alone();
        let (_server, url) = steady();
        PAUSED.store(true, Ordering::SeqCst);
        let (send, ended) = mpsc::channel();
        thread::spawn(move || {
            // Blocks like the check of a paused job.
            let cancel = || {
                while PAUSED.load(Ordering::SeqCst) && WRITTEN.load(Ordering::SeqCst) > 0 {
                    thread::sleep(Duration::from_millis(5));
                }
                WRITTEN.load(Ordering::SeqCst) > 4 << 20
            };
            let progress = |n: u64, _| WRITTEN.store(n, Ordering::SeqCst);
            send.send(download(&url, None, &progress, &cancel))
        });
        let end = Instant::now() + Duration::from_secs(5);
        while WRITTEN.load(Ordering::SeqCst) == 0 {
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(5));
        }
        thread::sleep(Duration::from_millis(300));
        let at = WRITTEN.load(Ordering::SeqCst);
        thread::sleep(Duration::from_millis(700));
        assert_eq!(WRITTEN.load(Ordering::SeqCst), at, "goes on while paused");
        PAUSED.store(false, Ordering::SeqCst);
        let got = ended.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(got, Err(RemoteError::Cancelled));
        assert!(WRITTEN.load(Ordering::SeqCst) > at);
    }

    #[test]
    fn a_failed_sync_in_the_background_fails_the_download() {
        let (_one, _dir) = alone();
        let server = Server::http();
        let data: Vec<u8> = (0..24 << 20).map(|i| (i % 251 + 1) as u8).collect();
        server.put("/v.mp4", data.clone());
        server.throttle_ms.store(2, Ordering::SeqCst);
        let url = PathBuf::from(server.url("/v.mp4"));
        let file = target(&url, None).unwrap();
        lose_once(4 << 20..5 << 20);
        let got = download(&url, None, &|_, _| {}, &|| false);
        assert_eq!(got, Err(RemoteError::Cache));
        let kept = resumable(&with_suffix(&file, ".part"), &file).map_or(0, |r| r.0);
        // How far the syncs before the loss had come; nothing lost may be in it.
        assert!(!file.exists() && kept < 5 << 20, "{kept}");
        let file = download(&url, None, &|_, _| {}, &|| false).unwrap();
        assert!(fs::read(file).unwrap() == data);
        release(&url);
    }

    /// A download from `server`, cancelled while the disk is stuck in a sync.
    fn cancel_while_the_disk_hangs(server: &Server) -> (PathBuf, Option<RemoteError>) {
        static STUCK: AtomicBool = AtomicBool::new(false);
        static CANCEL: AtomicBool = AtomicBool::new(false);
        let syncing = std::sync::Arc::new(AtomicBool::new(false));
        STUCK.store(true, Ordering::SeqCst);
        CANCEL.store(false, Ordering::SeqCst);
        let entered = syncing.clone();
        with_disk(move |_| {
            entered.store(true, Ordering::SeqCst);
            while STUCK.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(5));
            }
            None
        });
        let url = PathBuf::from(server.url("/v.mp4"));
        let (send, ended) = mpsc::channel();
        let asked = url.clone();
        thread::spawn(move || {
            let cancel = || CANCEL.load(Ordering::SeqCst);
            send.send(download(&asked, None, &|_, _| {}, &cancel).err())
        });
        let end = Instant::now() + Duration::from_secs(10);
        while !syncing.load(Ordering::SeqCst) {
            assert!(Instant::now() < end, "no sync");
            thread::sleep(Duration::from_millis(5));
        }
        CANCEL.store(true, Ordering::SeqCst);
        let got = ended.recv_timeout(Duration::from_secs(3));
        STUCK.store(false, Ordering::SeqCst);
        (url, got.expect("waits for the disk"))
    }

    #[test]
    fn a_cancel_does_not_wait_for_a_slow_disk() {
        let (_one, _dir) = alone();
        let server = Server::http();
        let data: Vec<u8> = (0..8 << 20).map(|i| (i % 251 + 1) as u8).collect();
        server.put("/v.mp4", data.clone());
        for (what, cut, throttle) in [
            ("while data arrives", 0, 2),
            ("after a lost connection", 500_000, 0),
            ("at the end", 0, 0),
        ] {
            if what == "at the end" {
                server.put("/v.mp4", data[..500_000].to_vec());
            }
            server.cut_after.store(cut, Ordering::SeqCst);
            server.throttle_ms.store(throttle, Ordering::SeqCst);
            let (url, got) = cancel_while_the_disk_hangs(&server);
            assert_eq!(got, Some(RemoteError::Cancelled), "{what}");
            server.cut_after.store(0, Ordering::SeqCst);
            server.throttle_ms.store(0, Ordering::SeqCst);
            let file = download(&url, None, &|_, _| {}, &|| false).unwrap();
            let want = if what == "at the end" {
                500_000
            } else {
                data.len()
            };
            assert!(fs::read(file).unwrap() == data[..want], "{what}");
            release(&url);
            clear_cache();
        }
    }

    #[test]
    fn a_finished_download_is_not_cleared_while_the_server_is_asked_about_it() {
        let (_one, _dir) = alone();
        let server = Server::http();
        server.put("/v.mp4", vec![7; 100_000]);
        let url = PathBuf::from(server.url("/v.mp4"));
        let get = || download(&url, None, &|_, _| {}, &|| false);
        let file = get().unwrap();
        release(&url);
        at("asking", clear_cache);
        assert_eq!(attach(&url, None), Ok(true));
        assert!(file.exists(), "attached");
        release(&url);
        at("asking", clear_cache);
        assert_eq!(get().as_ref(), Ok(&file));
        assert!(file.exists(), "asked for again");
        release(&url);
        clear_cache();
        assert!(!file.exists());
    }
}
