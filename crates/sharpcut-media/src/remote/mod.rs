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
    /// Cache keys that must not be evicted, from before their files exist.
    held: HashSet<String>,
    /// Finished downloads that stand in for their address while it is open.
    locals: HashMap<PathBuf, download::Local>,
    fetching: HashSet<PathBuf>,
    opening: HashMap<PathBuf, Arc<Mutex<()>>>,
    dir: Option<PathBuf>,
    limit: Option<u64>,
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

fn open_keys() -> Vec<String> {
    registry(|r| r.held.iter().cloned().collect())
}

fn hold(key: &str) {
    registry(|r| r.held.insert(key.to_string()));
}

fn evict() {
    let (dir, limit) = cache_settings();
    dir.evict(limit, &open_keys());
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
    dir.evict(0, &open_keys());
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
    // Two openings of one address would write the same cache files.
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
    registry(|r| r.held.remove(source.key()));
    source.close();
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
