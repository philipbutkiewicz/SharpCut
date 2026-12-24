//! HTTP, HTTPS and FTP media, read through a sparse block cache on disk.
//! Nothing here touches the network on its own: [`open`] does, and afterwards
//! readers of that file fetch the blocks they miss.

mod avio;
mod cache;
mod download;
mod ftp;
mod guard;
mod hold;
mod http;
mod source;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use url::Url;

pub(crate) use avio::{Avio, input};
pub use cache::CacheDir;
pub use download::{attach, download, has_download, local_copy, local_identity};
pub use hold::{RemoteHold, Stamp, fetch_all, retain, revalidate, stamp};
pub use source::{ReadError, Source};

/// Why a remote file could not be read. Never carries the address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteError {
    Unreachable,
    Timeout,
    Auth,
    NotFound,
    Tls,
    Server,
    Changed,
    Cache,
    Cancelled,
    DiskFull,
    /// The address needs the user: its query was not saved, or a project
    /// file points it at this computer.
    Confirm,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reference {
    Local,
    Remote,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UrlError {
    Invalid,
    Scheme,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    pub user: String,
    pub password: String,
}

impl Credentials {
    pub fn new(user: String, password: String) -> Credentials {
        Credentials { user, password }
    }
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Credentials(..)")
    }
}

const SCHEMES: [&str; 3] = ["http://", "https://", "ftp://"];

pub fn is_remote(path: &Path) -> bool {
    path.to_str().is_some_and(|s| {
        SCHEMES
            .iter()
            .any(|p| s.get(..p.len()).is_some_and(|h| h.eq_ignore_ascii_case(p)))
    })
}

/// Anything FFmpeg would take for a protocol other than the three is refused.
pub fn classify(path: &Path) -> Result<Reference, UrlError> {
    if is_remote(path) {
        return Ok(Reference::Remote);
    }
    let text = path.to_string_lossy();
    let head = text.split(['/', '\\']).next().unwrap_or_default();
    let drive = head.len() == 2 && head.as_bytes()[0].is_ascii_alphabetic();
    if head.contains(':') && !drive {
        return Err(UrlError::Scheme);
    }
    Ok(Reference::Local)
}

/// The address without user, password and query, and the login apart. The
/// query is kept in memory only; a `#q` mark in the address stands for it.
pub fn parse_url(text: &str) -> Result<(PathBuf, Option<Credentials>), UrlError> {
    let (path, creds, query) = split_url(text)?;
    if let Some(query) = query {
        registry(|r| r.queries.insert(path.clone(), query));
    }
    Ok((path, creds))
}

/// As [`parse_url`] for an address from a file: its query is dropped, and it
/// may not reach this computer unless the user has entered it.
pub fn file_url(text: &str) -> Result<PathBuf, UrlError> {
    let path = split_url(text)?.0;
    registry(|r| r.untrusted.insert(path.clone()));
    Ok(path)
}

type Split = (PathBuf, Option<Credentials>, Option<String>);

fn split_url(text: &str) -> Result<Split, UrlError> {
    let mut url = Url::parse(text.trim()).map_err(|_| UrlError::Invalid)?;
    if !matches!(url.scheme(), "http" | "https" | "ftp") {
        return Err(UrlError::Scheme);
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err(UrlError::Invalid);
    }
    let user = decode(url.username());
    let password = decode(url.password().unwrap_or_default());
    let control = |s: &str| s.chars().any(char::is_control);
    // FTP sends these as command lines.
    if url.scheme() == "ftp"
        && [&decode(url.path()), &user, &password]
            .iter()
            .any(|s| control(s))
    {
        return Err(UrlError::Invalid);
    }
    let _ = url.set_password(None);
    let _ = url.set_username("");
    let mut mark = url.fragment().filter(|f| is_mark(f)).map(str::to_string);
    url.set_fragment(None);
    let query = url.query().filter(|q| !q.is_empty()).map(str::to_string);
    if query.is_some() {
        // Short, so that it tells addresses apart and nothing about the query.
        let digest = digest(url.as_str());
        mark = Some(format!("q{}", &digest[..4]));
    }
    url.set_query(None);
    url.set_fragment(mark.as_deref());
    let creds = (!user.is_empty()).then(|| Credentials::new(user, password));
    Ok((PathBuf::from(url.as_str()), creds, query))
}

fn is_mark(fragment: &str) -> bool {
    fragment
        .strip_prefix('q')
        .is_some_and(|h| h.len() == 4 && h.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub(crate) fn digest(text: &str) -> String {
    ring::digest::digest(&ring::digest::SHA256, text.as_bytes())
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// What to ask the server for. `None` when the query is not known.
fn request_url(path: &Path) -> Option<String> {
    let mut url = Url::parse(path.to_str()?).ok()?;
    let marked = url.fragment().is_some_and(is_mark);
    url.set_fragment(None);
    if marked {
        let query = registry(|r| r.queries.get(path).cloned())?;
        url.set_query(Some(query.as_str()).filter(|q| !q.is_empty()));
    }
    Some(url.into())
}

/// The user entered or confirmed this address.
pub fn approve(path: &Path) {
    registry(|r| r.approved.insert(path.to_path_buf()));
}

fn guarded(path: &Path) -> bool {
    registry(|r| r.untrusted.contains(path) && !r.approved.contains(path))
}

/// The address entered in answer to a question about `asked`: true when it is
/// the same file, whose query is then the one entered.
pub fn answers(entered: &Path, asked: &Path) -> bool {
    let bare = |p: &Path| display_url(p);
    if bare(entered) != bare(asked) {
        return false;
    }
    registry(|r| match r.queries.get(entered).cloned() {
        Some(query) => {
            r.queries.insert(asked.to_path_buf(), query);
        }
        None => {
            r.queries.entry(asked.to_path_buf()).or_default();
        }
    });
    true
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let hex = |i: usize| b.get(i).and_then(|&c| (c as char).to_digit(16));
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match (b[i], hex(i + 1), hex(i + 2)) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 3;
            }
            (c, ..) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// What to call the file: for a URL its last segment, safe as a file name.
pub fn name(path: &Path) -> PathBuf {
    let Some(url) = path
        .to_str()
        .filter(|_| is_remote(path))
        .and_then(|s| Url::parse(s).ok())
    else {
        return path.to_path_buf();
    };
    let last = url.path().rsplit('/').find(|s| !s.is_empty()).map(decode);
    let clean: String = last
        .unwrap_or_default()
        .chars()
        .map(|c| {
            if c.is_control() || "/\\:".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let clean = clean.trim_start_matches('.');
    if clean.is_empty() {
        PathBuf::from(url.host_str().unwrap_or("remote"))
    } else {
        PathBuf::from(clean)
    }
}

/// For logs: a query can carry a token.
pub fn display_url(path: &Path) -> String {
    let text = path.to_string_lossy();
    match Url::parse(&text) {
        Ok(mut url) if is_remote(path) => {
            url.set_query(None);
            url.set_fragment(None);
            let _ = url.set_password(None);
            let _ = url.set_username("");
            url.into()
        }
        _ => text.into_owned(),
    }
}

#[derive(Default)]
struct Registry {
    sources: HashMap<PathBuf, Arc<Source>>,
    holds: HashMap<PathBuf, usize>,
    /// Sources to close with their last hold.
    released: HashSet<PathBuf>,
    /// Kept in memory only, for as long as the program runs.
    logins: HashMap<PathBuf, Credentials>,
    /// Memory only, like the logins.
    queries: HashMap<PathBuf, String>,
    approved: HashSet<PathBuf>,
    untrusted: HashSet<PathBuf>,
    /// Cache keys and download files that must not be removed, from before the files exist, and
    /// how often each is open: a new opening can start before the old one has closed.
    held: HashMap<String, usize>,
    /// Finished downloads that stand in for their address while it is open.
    locals: HashMap<PathBuf, download::Local>,
    opening: HashMap<PathBuf, Arc<Mutex<()>>>,
    /// By cache key, which two addresses can share.
    files: HashMap<String, CacheFile>,
    dir: Option<PathBuf>,
    limit: Option<u64>,
}

#[derive(Default)]
struct CacheFile {
    gate: Arc<Mutex<()>>,
    openings: u64,
}

static REGISTRY: Mutex<Option<Registry>> = Mutex::new(None);
static STALL_MS: AtomicU64 = AtomicU64::new(20_000);
const DEFAULT_LIMIT: u64 = 5 << 30;

fn registry<R>(f: impl FnOnce(&mut Registry) -> R) -> R {
    let mut g: MutexGuard<'_, Option<Registry>> =
        REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(Registry::default))
}

fn default_dir() -> PathBuf {
    std::env::var_os("SHARPCUT_CACHE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            dirs::cache_dir()
                .unwrap_or_else(std::env::temp_dir)
                .join("SharpCut")
                .join("remote")
        })
}

fn cache_settings() -> (CacheDir, u64) {
    registry(|r| {
        let dir = r.dir.get_or_insert_with(default_dir).clone();
        (CacheDir::new(dir), r.limit.unwrap_or(DEFAULT_LIMIT))
    })
}

pub fn set_cache(dir: PathBuf, limit: u64) {
    registry(|r| {
        r.dir = Some(dir);
        r.limit = Some(limit);
    });
}

/// Applied at once when the cache has been used, else at first use.
pub fn set_cache_limit(limit: u64) {
    let used = registry(|r| {
        r.limit = Some(limit);
        r.dir.is_some()
    });
    if used {
        evict();
    }
}

/// Held while a cache file is removed, so that it cannot be opened at the same time.
static REMOVING: Mutex<()> = Mutex::new(());

fn hold(key: &str) {
    let _removing = REMOVING.lock().unwrap_or_else(|e| e.into_inner());
    registry(|r| *r.held.entry(key.to_string()).or_default() += 1);
}

/// Linux tells of a failed write once per open file, clones included. An error that is dropped
/// here is gone: the next sync succeeds, with the bytes still lost.
fn sync(file: &std::fs::File) -> std::io::Result<()> {
    #[cfg(test)]
    if let Some(result) = tests::disk(file) {
        return result;
    }
    file.sync_data()
}

fn gate(key: &str) -> Arc<Mutex<()>> {
    registry(|r| r.files.entry(key.to_string()).or_default().gate.clone())
}

/// The number of a new opening of this file.
fn take_over(key: &str) -> u64 {
    registry(|r| {
        let file = r.files.entry(key.to_string()).or_default();
        file.openings += 1;
        file.openings
    })
}

fn is_newest(key: &str, opening: u64) -> bool {
    registry(|r| r.files.get(key).is_some_and(|f| f.openings == opening))
}

fn let_go(key: &str) {
    registry(|r| {
        if let Some(count) = r.held.get_mut(key) {
            *count -= 1;
            if *count == 0 {
                r.held.remove(key);
            }
        }
    });
}

fn unless_open(key: &str, remove: &dyn Fn()) -> bool {
    let _removing = REMOVING.lock().unwrap_or_else(|e| e.into_inner());
    let open = registry(|r| r.held.contains_key(key));
    if !open {
        remove();
    }
    !open
}

fn evict() {
    let (dir, limit) = cache_settings();
    dir.evict(limit, &unless_open);
}

pub fn cache_dir() -> PathBuf {
    // Not `cache_settings`: remembering the folder here would count as using the cache.
    registry(|r| r.dir.clone()).unwrap_or_else(default_dir)
}

/// Bytes the cached files take.
pub fn cache_size() -> u64 {
    CacheDir::new(cache_dir()).size() + download::size()
}

/// Everything but the files in use.
pub fn clear_cache() {
    let (dir, _) = cache_settings();
    dir.clear(&unless_open);
    download::clear();
}

/// How long a read may see no bytes arrive.
pub fn set_stall_timeout(timeout: Duration) {
    STALL_MS.store(timeout.as_millis() as u64, Ordering::SeqCst);
}

pub(crate) fn stall_timeout() -> Duration {
    Duration::from_millis(STALL_MS.load(Ordering::SeqCst))
}

/// Network. Call from a worker thread. An already open file is returned as it is.
pub fn open(path: &Path, credentials: Option<Credentials>) -> Result<Arc<Source>, RemoteError> {
    open_with(path, credentials, |result, _| {
        if result.is_ok() {
            registry(|r| r.released.remove(path));
        }
        result
    })
}

/// `then` also learns whether the source is new, before anyone else can get it.
fn open_with<R>(
    path: &Path,
    credentials: Option<Credentials>,
    then: impl FnOnce(Result<Arc<Source>, RemoteError>, bool) -> R,
) -> R {
    // Two openings of one address are one source.
    let gate = registry(|r| r.opening.entry(path.to_path_buf()).or_default().clone());
    let _gate = gate.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(open) = source(path) {
        return then(Ok(open), false);
    }
    let remembered = registry(|r| r.logins.get(path).cloned());
    let credentials = credentials.or(remembered);
    let (dir, limit) = cache_settings();
    let opened = Source::open(path, credentials.clone(), dir, limit);
    if let Ok(source) = &opened {
        registry(|r| {
            if let Some(c) = credentials {
                r.logins.insert(path.to_path_buf(), c);
            }
            r.sources.insert(path.to_path_buf(), source.clone());
        });
        evict();
    }
    then(opened, true)
}

/// Logins, queries and approvals, as after a restart.
pub fn forget_secrets() {
    registry(|r| {
        r.logins.clear();
        r.queries.clear();
        r.approved.clear();
        r.untrusted.clear();
    });
}

pub fn source(path: &Path) -> Option<Arc<Source>> {
    registry(|r| r.sources.get(path).cloned())
}

/// Readers of the file fail at once from now on, or with the last hold if it is
/// held. The cache stays on disk.
pub fn release(path: &Path) {
    let closed = registry(|r| {
        if r.holds.contains_key(path) {
            r.released.insert(path.to_path_buf());
            return None;
        }
        r.locals.remove(path);
        r.sources.remove(path)
    });
    if let Some(source) = closed {
        close(source);
    }
}

fn close(source: Arc<Source>) {
    source.close();
    let_go(source.key());
    evict();
}

/// Open and not released: what the user sees.
fn shown() -> Vec<Arc<Source>> {
    registry(|r| {
        r.sources
            .iter()
            .filter(|(path, _)| !r.released.contains(*path))
            .map(|(_, s)| s.clone())
            .collect()
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Buffering {
    /// Only for a server that cannot seek, where the file arrives in order.
    pub percent: Option<u8>,
}

/// `Some` while a reader has been waiting on the network for a noticeable time.
pub fn buffering() -> Option<Buffering> {
    shown().iter().find_map(|s| s.buffering())
}

/// Failed reads of an open file so far.
pub fn failures(path: &Path) -> u64 {
    source(path).map_or(0, |s| s.failures())
}

/// The first failure not yet reported, once.
pub fn take_error() -> Option<RemoteError> {
    shown().iter().find_map(|s| s.take_error())
}

pub type Cancel = Arc<dyn Fn() -> bool + Send + Sync>;

thread_local! {
    static CANCEL: RefCell<Option<Cancel>> = const { RefCell::new(None) };
    static NONBLOCKING: Cell<bool> = const { Cell::new(false) };
    static MISSED: Cell<bool> = const { Cell::new(false) };
}

/// Reads of files opened by `f` on this thread stop when `cancel` turns true.
pub fn with_cancel<R>(cancel: Cancel, f: impl FnOnce() -> R) -> R {
    let before = CANCEL.replace(Some(cancel));
    let out = f();
    CANCEL.set(before);
    out
}

pub(crate) fn cancel_of_thread() -> Option<Cancel> {
    CANCEL.with_borrow(Clone::clone)
}

/// For threads that must never wait on the network: a read that is not cached
/// fails at once, is fetched behind the back and noted for [`take_miss`].
pub fn set_nonblocking(on: bool) {
    NONBLOCKING.set(on);
}

pub fn take_miss() -> bool {
    MISSED.replace(false)
}

pub fn missed() -> bool {
    MISSED.get()
}

#[cfg(test)]
mod tests {
    use super::source::BLOCK;
    use super::*;
    use sharpcut_testmedia::net::Server;

    type Step = (&'static str, Box<dyn FnOnce()>);

    thread_local! {
        /// Runs once, when this thread reaches the point of that name.
        static STEP: RefCell<Option<Step>> = const { RefCell::new(None) };
    }

    pub(super) fn reached(point: &str) {
        if let Some((_, run)) = STEP.with_borrow_mut(|s| s.take_if(|s| s.0 == point)) {
            run();
        }
    }

    type Disk = Arc<dyn Fn(&std::fs::File) -> Option<std::io::Result<()>> + Send + Sync>;

    static DISK: Mutex<Option<Disk>> = Mutex::new(None);

    pub(super) fn disk(file: &std::fs::File) -> Option<std::io::Result<()>> {
        let disk = DISK.lock().unwrap_or_else(|e| e.into_inner()).clone();
        disk.and_then(|d| d(file))
    }

    /// From now on `disk` answers every sync; for `None` the real one does.
    pub(super) fn with_disk(
        disk: impl Fn(&std::fs::File) -> Option<std::io::Result<()>> + Send + Sync + 'static,
    ) {
        *DISK.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(disk));
    }

    /// Like Linux after a failed write-back: what of `range` no sync has confirmed is lost, one
    /// sync says so, the next do not.
    pub(super) fn lose_once(range: std::ops::Range<u64>) -> Arc<std::sync::atomic::AtomicBool> {
        lose_once_and(range, || {})
    }

    /// `and` runs with the loss, to say that it was not synced: a disk keeps what it confirmed.
    fn lose_once_and(
        range: std::ops::Range<u64>,
        and: impl Fn() + Send + Sync + 'static,
    ) -> Arc<std::sync::atomic::AtomicBool> {
        use std::io::{Seek, SeekFrom, Write};
        let lost = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done = lost.clone();
        let confirmed = std::sync::atomic::AtomicU64::new(0);
        with_disk(move |file| {
            let len = file.metadata().unwrap().len();
            if len < range.end || done.swap(true, Ordering::SeqCst) {
                confirmed.fetch_max(len, Ordering::SeqCst);
                return None;
            }
            let start = range.start.max(confirmed.load(Ordering::SeqCst));
            let mut file = file;
            let at = file.stream_position().unwrap();
            file.seek(SeekFrom::Start(start)).unwrap();
            let zeros = vec![0; (range.end - start) as usize];
            file.write_all(&zeros).unwrap();
            file.seek(SeekFrom::Start(at)).unwrap();
            and();
            Some(Err(std::io::Error::other("write-back failed")))
        });
        lost
    }

    pub(super) fn at(point: &'static str, run: impl FnOnce() + 'static) {
        STEP.set(Some((point, Box::new(run))));
    }

    /// The cache is one for the process, and these tests empty it.
    pub(super) fn alone() -> (MutexGuard<'static, ()>, tempfile::TempDir) {
        static ONE: Mutex<()> = Mutex::new(());
        let one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        set_cache(dir.path().to_path_buf(), DEFAULT_LIMIT);
        *DISK.lock().unwrap_or_else(|e| e.into_inner()) = None;
        (one, dir)
    }

    fn read(source: &Arc<Source>, block: u64) -> Vec<u8> {
        let mut buf = vec![0; BLOCK as usize];
        assert_eq!(source.read_at(block * BLOCK, &mut buf), Ok(buf.len()));
        buf
    }

    #[test]
    fn a_file_opened_during_an_eviction_stays() {
        let (_one, dir) = alone();
        let store = CacheDir::new(dir.path().to_path_buf());
        // One is new and has no map yet, the other is cached and opened again.
        let (new, again) = ("a".repeat(64), "b".repeat(64));
        std::fs::write(store.data(&again), vec![1; BLOCK as usize]).unwrap();
        store.save(&again, BLOCK, "v", &[true]).unwrap();
        std::fs::write(store.data(&new), "").unwrap();
        let keys = [new.clone(), again.clone()];
        at("evicting", move || keys.iter().for_each(|k| hold(k)));
        clear_cache();
        assert!(store.data(&new).exists(), "new");
        assert!(store.data(&again).exists(), "opened again");
        let_go(&new);
        let_go(&again);
        clear_cache();
        assert!(!store.data(&again).exists());
    }

    /// Killed in the middle of a transfer in order, the map still says that nothing is there.
    #[test]
    fn a_file_whose_map_claims_nothing_counts_and_can_be_cleared() {
        let (_one, dir) = alone();
        let store = CacheDir::new(dir.path().to_path_buf());
        let (big, empty) = ("a".repeat(64), "b".repeat(64));
        let len = 8 * BLOCK;
        let leave = |key: &str, bytes: u64| {
            let mut file = std::fs::File::create(store.data(key)).unwrap();
            std::io::Write::write_all(&mut file, &vec![1; bytes as usize]).unwrap();
            file.sync_all().unwrap();
            store.save(key, len, "v", &[false; 8]).unwrap();
        };
        leave(&big, len);
        assert!(cache_size() >= len, "{}", cache_size());
        set_cache_limit(len / 2);
        assert!(!store.data(&big).exists(), "the limit");
        set_cache_limit(DEFAULT_LIMIT);
        leave(&big, len);
        leave(&empty, 0);
        std::fs::write(dir.path().join(format!("{empty}.map.part")), "cut").unwrap();
        clear_cache();
        let left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().flatten().collect();
        assert!(left.is_empty(), "{left:?}");
    }

    /// Only the parts that were fetched take room.
    #[cfg(unix)]
    #[test]
    fn holes_do_not_count() {
        let (_one, dir) = alone();
        let store = CacheDir::new(dir.path().to_path_buf());
        let key = "a".repeat(64);
        let mut file = std::fs::File::create(store.data(&key)).unwrap();
        std::io::Write::write_all(&mut file, &vec![1; BLOCK as usize]).unwrap();
        file.set_len(4000 * BLOCK).unwrap();
        file.sync_all().unwrap();
        store.save(&key, 4000 * BLOCK, "v", &[false; 4000]).unwrap();
        let size = cache_size();
        assert!((BLOCK..100 * BLOCK).contains(&size), "{size}");
    }

    /// Another copy of the program has the same cache but not our list of open files.
    #[test]
    fn a_cached_file_evicted_while_it_is_opened_is_not_played_as_zeros() {
        let (_one, dir) = alone();
        let server = Server::http();
        let block = |n: u8| vec![n + 1; BLOCK as usize];
        server.put("/v.bin", (0..40).flat_map(block).collect());
        let path = PathBuf::from(server.url("/v.bin"));
        let source = open(&path, None).unwrap();
        for n in 0..8 {
            assert_eq!(read(&source, n), block(n as u8));
        }
        release(&path);
        let root = dir.path().to_path_buf();
        at("opening", move || {
            for file in std::fs::read_dir(root).unwrap() {
                std::fs::remove_file(file.unwrap().path()).unwrap();
            }
        });
        let source = open(&path, None).unwrap();
        // Far ahead first, as a player does for an index at the end.
        assert_eq!(read(&source, 39), block(39));
        for n in 0..8 {
            assert!(read(&source, n) == block(n as u8), "block {n}");
        }
        release(&path);
        let source = open(&path, None).unwrap();
        assert!(read(&source, 0) == block(0), "opened again");
        release(&path);
    }

    /// Two addresses can differ in their mark only and ask for the same file.
    #[test]
    fn two_addresses_of_one_file_opened_at_once_are_not_played_as_zeros() {
        let (_one, _dir) = alone();
        let server = Server::http();
        let block = |n: u8| vec![n + 1; BLOCK as usize];
        server.put("/v.bin", (0..40).flat_map(block).collect());
        let [one, two] = ["#q1111", "#q2222"].map(|mark| {
            let path = PathBuf::from(server.url("/v.bin") + mark);
            registry(|r| r.queries.insert(path.clone(), String::new()));
            path
        });
        let other = two.clone();
        at("replacing", move || {
            let (send, done) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let source = open(&other, None).unwrap();
                (0..8).for_each(|n| drop(read(&source, n)));
                let _ = send.send(());
            });
            // It either gets all the way in here, or has to wait for us.
            let _ = done.recv_timeout(Duration::from_millis(500));
        });
        let first = open(&one, None).unwrap();
        assert_eq!(read(&first, 39), block(39));
        // In the end both are open, whoever came first.
        let second = open(&two, None).unwrap();
        for n in 0..8 {
            assert_eq!(read(&second, n), block(n as u8));
        }
        release(&one);
        release(&two);
        let again = open(&one, None).unwrap();
        for n in 0..8 {
            assert!(read(&again, n) == block(n as u8), "block {n}");
        }
        release(&one);
    }

    #[test]
    fn an_old_opening_closing_late_leaves_the_map_of_the_new_one() {
        let (_one, dir) = alone();
        let store = CacheDir::new(dir.path().to_path_buf());
        let server = Server::http();
        server.put("/v.bin", vec![1; 4 * BLOCK as usize]);
        let path = PathBuf::from(server.url("/v.bin"));
        let old = open(&path, None).unwrap();
        (0..4).for_each(|n| drop(read(&old, n)));
        // As in `release`, which closes it only after this.
        registry(|r| r.sources.remove(&path));
        server.put("/v.bin", vec![2; 4 * BLOCK as usize]);
        let new = open(&path, None).unwrap();
        assert_ne!(old.validator(), new.validator());
        let validator = || store.load(new.key(), u64::MAX).unwrap().validator;
        assert_eq!(validator(), new.validator());
        close(old);
        assert_eq!(validator(), new.validator());
        assert_eq!(read(&new, 3), vec![2; BLOCK as usize]);
        release(&path);
    }

    #[test]
    fn blocks_a_failed_sync_may_have_lost_are_fetched_again() {
        let (_one, _dir) = alone();
        let server = Server::http();
        let block = |n: u8| vec![n + 1; BLOCK as usize];
        server.put("/v.bin", (0..40).flat_map(block).collect());
        let path = PathBuf::from(server.url("/v.bin"));
        let source = open(&path, None).unwrap();
        assert_eq!(read(&source, 0), block(0));
        let same = source.clone();
        let lost = lose_once_and(20 * BLOCK..22 * BLOCK, move || {
            [20, 21].iter().for_each(|&n| same.forget_sync(n));
        });
        assert_eq!(read(&source, 20), block(20));
        let end = std::time::Instant::now() + Duration::from_secs(10);
        while !lost.load(Ordering::SeqCst) {
            assert!(std::time::Instant::now() < end, "no sync");
            std::thread::sleep(Duration::from_millis(5));
        }
        // The one that failed may still be busy with the result.
        std::thread::sleep(Duration::from_millis(100));
        for n in [20, 21] {
            assert!(read(&source, n) == block(n as u8), "same opening, {n}");
        }
        release(&path);
        let source = open(&path, None).unwrap();
        for n in [0, 20, 21] {
            assert!(read(&source, n) == block(n as u8), "opened again, {n}");
        }
        release(&path);
    }

    #[test]
    fn a_block_lost_just_before_it_is_read_is_fetched_again() {
        let (_one, _dir) = alone();
        let server = Server::http();
        let block = |n: u8| vec![n + 1; BLOCK as usize];
        server.put("/v.bin", (0..40).flat_map(block).collect());
        let path = PathBuf::from(server.url("/v.bin"));
        let source = open(&path, None).unwrap();
        for n in [20, 21] {
            assert!(read(&source, n) == block(n as u8));
        }
        assert!(read(&source, 30) == block(30));
        let same = source.clone();
        at("reading", move || {
            let source = same.clone();
            lose_once_and(30 * BLOCK..31 * BLOCK, move || source.forget_sync(30));
            let _ = same.sync();
        });
        assert!(read(&source, 30) == block(30));
        release(&path);
    }

    /// Plays 20 MB in order on a disk where `fails` says which syncs fail, counted from 0.
    /// Returns the requests it took and the bytes sent; every byte must be right.
    fn play_on(ranges: bool, fails: fn(u64) -> bool) -> (usize, u64) {
        const LEN: usize = 20 << 20;
        let (_one, _dir) = alone();
        let server = Server::http();
        let data: Vec<u8> = (0..LEN).map(|i| (i % 251 + 1) as u8).collect();
        server.put("/v.bin", data.clone());
        server.no_ranges.store(!ranges, Ordering::SeqCst);
        let count = AtomicU64::new(0);
        with_disk(move |_| {
            let failed = fails(count.fetch_add(1, Ordering::SeqCst));
            Some(if failed {
                Err(std::io::Error::other("no sync"))
            } else {
                Ok(())
            })
        });
        let path = PathBuf::from(server.url("/v.bin"));
        let source = open(&path, None).unwrap();
        let end = std::time::Instant::now() + Duration::from_secs(20);
        let mut buf = vec![0; 64 << 10];
        let mut at = 0;
        while at < LEN {
            assert!(std::time::Instant::now() < end, "stuck at {at}");
            let n = source.read_at(at as u64, &mut buf).unwrap();
            assert!(buf[..n] == data[at..at + n], "wrong at {at}");
            at += n;
        }
        release(&path);
        (server.requests().len(), server.sent.load(Ordering::SeqCst))
    }

    #[test]
    fn a_disk_that_never_syncs_still_plays() {
        for ranges in [true, false] {
            let good = play_on(ranges, |_| false);
            let bad = play_on(ranges, |_| true);
            assert!(bad.0 <= good.0 + 2, "ranges {ranges}: {bad:?} for {good:?}");
            assert!(
                bad.1 <= good.1 * 3 / 2,
                "ranges {ranges}: {bad:?} for {good:?}"
            );
        }
    }

    /// From the first transfer on, not from the opening.
    #[test]
    fn a_disk_that_stops_syncing_still_plays() {
        for ranges in [true, false] {
            let good = play_on(ranges, |_| false);
            let bad = play_on(ranges, |n| n > 0);
            assert!(bad.0 <= good.0 + 4, "ranges {ranges}: {bad:?} for {good:?}");
            assert!(
                bad.1 <= good.1 * 5 / 2,
                "ranges {ranges}: {bad:?} for {good:?}"
            );
        }
    }

    /// As when every write fails and each error is told once.
    #[test]
    fn a_disk_that_fails_every_other_sync_still_plays() {
        for ranges in [true, false] {
            let good = play_on(ranges, |_| false);
            let bad = play_on(ranges, |n| n % 2 == 1);
            // Each gap starts with a short transfer again. The file has 80 blocks.
            assert!(bad.0 <= 80, "ranges {ranges}: {bad:?} for {good:?}");
            assert!(
                bad.1 <= good.1 * 5 / 2,
                "ranges {ranges}: {bad:?} for {good:?}"
            );
        }
    }

    #[test]
    fn after_one_failed_sync_the_cache_is_whole_again() {
        const BLOCKS: u64 = 40;
        let (_one, _dir) = alone();
        let server = Server::http();
        let block = |n: u8| vec![n + 1; BLOCK as usize];
        server.put("/v.bin", (0..BLOCKS as u8).flat_map(block).collect());
        let path = PathBuf::from(server.url("/v.bin"));
        let source = open(&path, None).unwrap();
        lose_once(2 * BLOCK..3 * BLOCK);
        // Twice, so that what was given up is asked for again.
        for _ in 0..2 {
            for n in 0..BLOCKS {
                assert!(read(&source, n) == block(n as u8), "block {n}");
            }
        }
        assert!(server.requests().len() < 20, "{}", server.requests().len());
        release(&path);
        let asked = server.requests().len();
        let source = open(&path, None).unwrap();
        for n in 0..BLOCKS {
            assert!(read(&source, n) == block(n as u8), "again, block {n}");
        }
        assert_eq!(server.requests().len(), asked + 1, "only the opening");
        release(&path);
    }

    /// The old opening of an address can close after the new one began.
    #[test]
    fn closing_one_opening_does_not_give_up_the_other() {
        let (_one, dir) = alone();
        let store = CacheDir::new(dir.path().to_path_buf());
        let key = "c".repeat(64);
        std::fs::write(store.data(&key), "").unwrap();
        hold(&key);
        hold(&key);
        let_go(&key);
        clear_cache();
        assert!(store.data(&key).exists());
        let_go(&key);
        clear_cache();
        assert!(!store.data(&key).exists());
    }
}
