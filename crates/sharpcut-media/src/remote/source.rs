//! One open remote file: which blocks are on disk and which are on the way.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use super::cache::CacheDir;
use super::{Buffering, Credentials, RemoteError, ftp, guard, http};

pub(crate) const BLOCK: u64 = 256 * 1024;
const MAX_SIZE: u64 = 1 << 42;
const FIRST_RUN: u64 = 2;
const MAX_RUN: u64 = 32;
/// A run about to reach a block is waited for instead of starting another.
const NEAR: u64 = 4;
const MAX_RUNS: usize = 3;
const BUFFERING_AFTER: Duration = Duration::from_millis(300);
const TICK: Duration = Duration::from_millis(20);

/// What one request gave.
pub(crate) struct Fetched {
    /// False: the server ignored the offset and sends the file from the start.
    pub ranged: bool,
    pub size: Option<u64>,
    /// Changes when the file does; empty when the server says nothing.
    pub validator: String,
    pub mtime_ms: i64,
    pub body: Box<dyn Read + Send>,
}

pub(crate) trait Transport: Send + Sync {
    /// Bytes from `from` up to `end`; a server may send more.
    fn fetch(&self, from: u64, end: Option<u64>, first: bool) -> Result<Fetched, RemoteError>;
}

struct Run {
    id: u64,
    next: u64,
    end: u64,
    abort: Arc<AtomicBool>,
}

impl Run {
    fn reaches(&self, block: u64) -> bool {
        self.next <= block && block < self.end && block - self.next <= NEAR
    }
}

struct State {
    blocks: Vec<bool>,
    /// The blocks of the last sync that succeeded.
    synced: Vec<bool>,
    /// Failed syncs since one last confirmed something new.
    failed_syncs: u32,
    size: Option<u64>,
    runs: Vec<Run>,
    next_id: u64,
    /// Bytes received, to tell a slow server from a stalled one.
    received: u64,
    failure: Option<(u64, RemoteError)>,
    failures: u64,
    unreported: Option<RemoteError>,
    dead: bool,
    run_len: u64,
    run_end: u64,
    last_block: u64,
    /// Since when, and for which block, readers are waiting.
    waiting: Vec<(Instant, u64)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadError {
    /// Not cached, on a thread that does not wait.
    Miss,
    Cancelled,
    Failed(RemoteError),
}

pub struct Source {
    key: String,
    transport: Box<dyn Transport>,
    ranged: bool,
    validator: String,
    mtime_ms: i64,
    opened_size: u64,
    /// Where a download of unknown length stops.
    unknown_cap: u64,
    dir: CacheDir,
    state: Mutex<State>,
    changed: Condvar,
    file: Mutex<File>,
    /// Of the cache file: opening it and saving its map exclude each other.
    gate: Arc<Mutex<()>>,
    /// Which opening of the cache file this is.
    opening: u64,
}

impl Source {
    pub(crate) fn open(
        path: &Path,
        credentials: Option<Credentials>,
        dir: CacheDir,
        unknown_cap: u64,
    ) -> Result<Arc<Source>, RemoteError> {
        let url = super::request_url(path).ok_or(RemoteError::Confirm)?;
        let transport = Source::transport(path, credentials.clone())?;
        let user = credentials.as_ref().map_or("", |c| c.user.as_str());
        let key = super::digest(&format!("{user}\n{url}"));
        let first = transport.fetch(0, Some(FIRST_RUN * BLOCK), true)?;
        // Sizes the block map: an absurd one would exhaust memory.
        if first.size.is_some_and(|s| s == 0 || s > MAX_SIZE) {
            return Err(RemoteError::Server);
        }
        let ranged = first.ranged && first.size.is_some();
        std::fs::create_dir_all(dir.root()).map_err(|_| RemoteError::Cache)?;
        let gate = super::gate(&key);
        let opened = gate.lock().unwrap_or_else(|e| e.into_inner());
        let opening = super::take_over(&key);
        super::hold(&key);
        let (file, blocks) = open_data(&dir, &key, &first).inspect_err(|_| super::let_go(&key))?;
        let source = Arc::new(Source {
            key,
            transport,
            ranged,
            validator: first.validator.clone(),
            mtime_ms: first.mtime_ms,
            opened_size: first.size.unwrap_or(0),
            unknown_cap,
            dir,
            state: Mutex::new(State {
                synced: blocks.clone(),
                failed_syncs: 0,
                blocks,
                size: first.size,
                runs: Vec::new(),
                next_id: 0,
                received: 0,
                failure: None,
                failures: 0,
                unreported: None,
                dead: false,
                run_len: FIRST_RUN,
                run_end: FIRST_RUN,
                last_block: 0,
                waiting: Vec::new(),
            }),
            changed: Condvar::new(),
            file: Mutex::new(file),
            gate: gate.clone(),
            opening,
        });
        source.write_map(false);
        drop(opened);
        {
            let mut s = source.lock();
            let end = if ranged {
                FIRST_RUN.min(s.blocks.len() as u64)
            } else {
                u64::MAX
            };
            // The answer to the opening request is the first run.
            if !ranged || s.blocks.iter().take(end as usize).any(|&b| !b) {
                source.spawn(&mut s, 0, end, Some(first.body));
            }
        }
        Ok(source)
    }

    /// A new connection to the address, under the same rules as opening it.
    pub(crate) fn transport(
        path: &Path,
        credentials: Option<Credentials>,
    ) -> Result<Box<dyn Transport>, RemoteError> {
        let url = super::request_url(path).ok_or(RemoteError::Confirm)?;
        let guarded = super::guarded(path);
        if guarded && guard::local_name(&url) {
            return Err(RemoteError::Confirm);
        }
        Ok(if url.starts_with("ftp:") {
            Box::new(ftp::Ftp::new(&url, credentials, guarded)?)
        } else {
            Box::new(http::Http::new(&url, credentials, guarded)?)
        })
    }

    pub(crate) fn validator(&self) -> &str {
        &self.validator
    }

    pub(crate) fn mtime_ms(&self) -> i64 {
        self.mtime_ms
    }

    /// Some file systems only report a full volume here.
    pub(crate) fn sync(&self) -> Result<(), RemoteError> {
        self.flush().map_err(|_| RemoteError::Cache)?;
        self.save(false);
        Ok(())
    }

    pub(crate) fn key(&self) -> &str {
        &self.key
    }

    /// `None` until an in-order download of unknown length has ended.
    pub fn size(&self) -> Option<u64> {
        self.lock().size
    }

    /// The size known at opening, 0 if none: stays the same for identity.
    pub fn opened_size(&self) -> u64 {
        self.opened_size
    }

    /// Stands in for the modification time when the server gives none.
    pub fn stamp(&self) -> i64 {
        stamp_of(self.mtime_ms, &self.validator)
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn save(&self, closing: bool) {
        let _gate = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        self.write_map(closing);
    }

    /// Under the gate. Only for the newest opening: an older one may have a file of its own that
    /// is no longer in the folder. A closed one was saved by [`Source::close`].
    fn write_map(&self, closing: bool) {
        if !super::is_newest(&self.key, self.opening) {
            return;
        }
        if self.lock().dead && !closing {
            return;
        }
        // The map must not reach the disk ahead of the blocks it lists.
        if let Ok((Some(size), blocks)) = self.flush() {
            let _ = self.dir.save(&self.key, size, &self.validator, &blocks);
        }
    }

    /// The size, and the blocks that are on disk for certain. Those written since the last sync
    /// count as not cached if this one fails.
    ///
    /// Only once: where no sync works, everything would be fetched over and over. After a second
    /// failure the blocks are used as they are, and no map of this opening is written any more.
    fn flush(&self) -> io::Result<(Option<u64>, Vec<bool>)> {
        // Held throughout: of two syncs at once, only one would be told of an error.
        let file = self.file.lock().unwrap_or_else(|e| e.into_inner());
        let (size, blocks) = {
            let s = self.lock();
            if s.failed_syncs > 1 {
                return Err(io::Error::other("the cache cannot be synced"));
            }
            (s.size, s.blocks.clone())
        };
        let result = super::sync(&file);
        let mut s = self.lock();
        match result {
            Ok(()) => {
                // One without news says nothing about a disk that has just failed.
                if (0..blocks.len()).any(|i| blocks[i] && s.synced.get(i) != Some(&true)) {
                    s.failed_syncs = 0;
                }
                s.synced.clone_from(&blocks);
                Ok((size, blocks))
            }
            Err(e) => {
                s.failed_syncs += 1;
                if s.failed_syncs > 1 {
                    return Err(e);
                }
                let State { blocks, synced, .. } = &mut *s;
                for (i, block) in blocks.iter_mut().enumerate() {
                    *block &= synced.get(i) == Some(&true);
                }
                // What they have written so far is in doubt too.
                for run in s.runs.drain(..) {
                    run.abort.store(true, Ordering::SeqCst);
                }
                drop(s);
                self.changed.notify_all();
                Err(e)
            }
        }
    }

    pub(crate) fn close(&self) {
        {
            let mut s = self.lock();
            s.dead = true;
            for r in &s.runs {
                r.abort.store(true, Ordering::SeqCst);
            }
        }
        self.changed.notify_all();
        self.save(true);
    }

    pub(crate) fn buffering(&self) -> Option<Buffering> {
        let s = self.lock();
        s.waiting
            .iter()
            .any(|w| w.0.elapsed() >= BUFFERING_AFTER)
            .then(|| Buffering {
                percent: s.size.filter(|_| !self.ranged).map(|size| {
                    let have = s.blocks.iter().take_while(|&&b| b).count() as u64 * BLOCK;
                    (have.saturating_mul(100) / size.max(1)).min(99) as u8
                }),
            })
    }

    pub(crate) fn failures(&self) -> u64 {
        self.lock().failures
    }

    pub(crate) fn take_error(&self) -> Option<RemoteError> {
        self.lock().unreported.take()
    }

    /// Waits for the block at `pos` if it has to. 0 is the end of the file.
    pub fn read_at(self: &Arc<Self>, pos: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
        let cancel = super::cancel_of_thread();
        match &cancel {
            Some(c) => self.read(pos, buf, Some(&**c)),
            None => self.read(pos, buf, None),
        }
    }

    pub(crate) fn read(
        self: &Arc<Self>,
        pos: u64,
        buf: &mut [u8],
        cancel: Option<&dyn Fn() -> bool>,
    ) -> Result<usize, ReadError> {
        loop {
            let n = self.wait_for(pos, buf.len(), cancel)?;
            #[cfg(test)]
            super::tests::reached("reading");
            if n == 0 {
                return Ok(0);
            }
            let mut file = self.file.lock().unwrap_or_else(|e| e.into_inner());
            // A sync may have failed since. None can now.
            let range = (pos / BLOCK) as usize..(pos + n as u64).div_ceil(BLOCK) as usize;
            if !self.lock().blocks[range].iter().all(|&b| b) {
                continue;
            }
            file.seek(SeekFrom::Start(pos))
                .and_then(|_| file.read_exact(&mut buf[..n]))
                .map_err(|_| ReadError::Failed(RemoteError::Cache))?;
            return Ok(n);
        }
    }

    /// Until there is something to read at `pos`: how many bytes of the `len`.
    fn wait_for(
        self: &Arc<Self>,
        pos: u64,
        len: usize,
        cancel: Option<&dyn Fn() -> bool>,
    ) -> Result<usize, ReadError> {
        let block = pos / BLOCK;
        let started = Instant::now();
        let mut s = self.lock();
        let failures = s.failures;
        let mut seen = (s.received, started);
        let out = loop {
            if let Some(cancel) = cancel {
                // Unlocked: a paused job waits in here, and others read this file.
                s.waiting.retain(|&w| w != (started, block));
                drop(s);
                let asked = Instant::now();
                let stop = cancel();
                s = self.lock();
                if asked.elapsed() > TICK {
                    seen.1 = Instant::now();
                }
                if stop {
                    break Err(ReadError::Cancelled);
                }
            }
            if s.dead {
                break Err(ReadError::Cancelled);
            }
            if s.size.is_some_and(|size| pos >= size) || len == 0 {
                break Ok(0);
            }
            if s.blocks.get(block as usize).copied().unwrap_or(false) {
                let mut end = block;
                while s.blocks.get(end as usize).copied().unwrap_or(false)
                    && end * BLOCK < pos + len as u64
                {
                    end += 1;
                }
                let end = (end * BLOCK).min(s.size.unwrap_or(u64::MAX));
                let n = len.min((end - pos) as usize);
                self.read_ahead(&mut s, block);
                break Ok(n);
            }
            if let Some((n, e)) = s.failure
                && n > failures
            {
                break Err(ReadError::Failed(e));
            }
            if self.ranged {
                self.demand(&mut s, block);
            } else if s.runs.is_empty() {
                self.spawn(&mut s, 0, u64::MAX, None);
            }
            if super::NONBLOCKING.get() {
                super::MISSED.set(true);
                break Err(ReadError::Miss);
            }
            if s.received != seen.0 {
                seen = (s.received, Instant::now());
            } else if seen.1.elapsed() > super::stall_timeout() {
                for r in &s.runs {
                    r.abort.store(true, Ordering::SeqCst);
                }
                s.runs.clear();
                self.fail(&mut s, RemoteError::Timeout);
                break Err(ReadError::Failed(RemoteError::Timeout));
            }
            if !s.waiting.contains(&(started, block)) {
                s.waiting.push((started, block));
            }
            s = self
                .changed
                .wait_timeout(s, TICK)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        };
        s.waiting.retain(|&w| w != (started, block));
        drop(s);
        out
    }

    #[cfg(test)]
    pub(super) fn forget_sync(&self, block: usize) {
        self.lock().synced[block] = false;
    }

    fn fail(&self, s: &mut State, e: RemoteError) {
        s.failures += 1;
        s.failure = Some((s.failures, e));
        s.unreported = Some(e);
    }

    /// Makes sure `block` is on its way.
    fn demand(self: &Arc<Self>, s: &mut State, block: u64) {
        if s.runs.iter().any(|r| r.reaches(block)) {
            return;
        }
        s.run_len = if block == s.run_end {
            (s.run_len * 2).min(MAX_RUN)
        } else {
            FIRST_RUN
        };
        self.start_run(s, block);
    }

    fn start_run(self: &Arc<Self>, s: &mut State, from: u64) {
        let mut end = from;
        while end < from + s.run_len && s.blocks.get(end as usize) == Some(&false) {
            end += 1;
        }
        if end == from {
            return;
        }
        // Dropping one that a reader waits for would have them cancel each other.
        if s.runs.len() >= MAX_RUNS
            && let Some(idle) = s
                .runs
                .iter()
                .position(|r| !s.waiting.iter().any(|w| r.reaches(w.1)))
        {
            s.runs.remove(idle).abort.store(true, Ordering::SeqCst);
        }
        s.run_end = end;
        self.spawn(s, from, end, None);
    }

    /// Playing on: have the next blocks there before they are asked for.
    fn read_ahead(self: &Arc<Self>, s: &mut State, block: u64) {
        let sequential = block == s.last_block + 1;
        s.last_block = block;
        if !self.ranged || !sequential || !s.runs.is_empty() {
            return;
        }
        let window = block + 1..block + 1 + s.run_len.max(NEAR);
        if let Some(missing) = window
            .clone()
            .find(|&b| s.blocks.get(b as usize) == Some(&false))
        {
            s.run_len = (s.run_len * 2).min(MAX_RUN);
            self.start_run(s, missing);
        }
    }

    fn spawn(
        self: &Arc<Self>,
        s: &mut State,
        from: u64,
        end: u64,
        body: Option<Box<dyn Read + Send>>,
    ) {
        s.next_id += 1;
        let id = s.next_id;
        let abort = Arc::new(AtomicBool::new(false));
        s.runs.push(Run {
            id,
            next: from,
            end,
            abort: abort.clone(),
        });
        let source = self.clone();
        thread::spawn(move || {
            let mut out = source.fill(id, from, end, body, &abort);
            // One retry, from the first block still missing.
            if out.is_err() && !abort.load(Ordering::SeqCst) {
                let next = source
                    .lock()
                    .runs
                    .iter()
                    .find(|r| r.id == id)
                    .map(|r| r.next);
                if let Some(next) = next {
                    out = source.fill(id, if source.ranged { next } else { 0 }, end, None, &abort);
                }
            }
            {
                let mut s = source.lock();
                let runs = s.runs.len();
                s.runs.retain(|r| r.id != id);
                // Given up. Saving now would fail like the save that gave it up, and take the
                // transfer with it that has replaced this one.
                if s.runs.len() == runs {
                    return;
                }
                if let Err(e) = out
                    && !abort.load(Ordering::SeqCst)
                    && !s.dead
                {
                    source.fail(&mut s, e);
                }
            }
            source.changed.notify_all();
            source.save(false);
        });
    }

    fn fill(
        &self,
        id: u64,
        from: u64,
        end: u64,
        body: Option<Box<dyn Read + Send>>,
        abort: &AtomicBool,
    ) -> Result<(), RemoteError> {
        let stop = (end != u64::MAX).then(|| end * BLOCK);
        let mut body = match body {
            Some(body) => body,
            None => {
                let got = self.transport.fetch(from * BLOCK, stop, false)?;
                if self.ranged && from > 0 && !got.ranged {
                    return Err(RemoteError::Server);
                }
                if got.size.zip(self.size()).is_some_and(|(a, b)| a != b)
                    || got.validator != self.validator
                {
                    return Err(RemoteError::Changed);
                }
                got.body
            }
        };
        let limit = stop
            .unwrap_or(u64::MAX)
            .min(self.size().unwrap_or(u64::MAX));
        let mut at = from * BLOCK;
        let mut chunk = vec![0; 64 * 1024];
        while at < limit {
            if abort.load(Ordering::SeqCst) {
                return Ok(());
            }
            let want = chunk.len().min((limit - at) as usize);
            let n = match body.read(&mut chunk[..want]) {
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(io_error(&e)),
            };
            if n == 0 {
                break;
            }
            {
                let mut file = self.file.lock().unwrap_or_else(|e| e.into_inner());
                file.seek(SeekFrom::Start(at))
                    .and_then(|_| file.write_all(&chunk[..n]))
                    .map_err(|_| RemoteError::Cache)?;
            }
            at += n as u64;
            if self.size().is_none() && at > self.unknown_cap {
                return Err(RemoteError::Cache);
            }
            self.mark(id, from * BLOCK, at, n as u64);
        }
        // Read past the body's end so the connection can be used again.
        if at == limit {
            let _ = body.read(&mut chunk);
        }
        let mut s = self.lock();
        if !s.runs.iter().any(|r| r.id == id) {
            return Ok(());
        }
        match s.size {
            Some(size) if at < limit.min(size) => Err(RemoteError::Unreachable),
            Some(_) => Ok(()),
            None => {
                s.size = Some(at);
                let count = at.div_ceil(BLOCK) as usize;
                s.blocks.resize(count, true);
                Ok(())
            }
        }
    }

    /// Bytes `from..at` of this run are written. Not for one that was given up: a failed sync
    /// may have lost them.
    fn mark(&self, id: u64, from: u64, at: u64, added: u64) {
        let mut s = self.lock();
        if !s.runs.iter().any(|r| r.id == id) {
            return;
        }
        s.received += added;
        let done = if s.size == Some(at) {
            at.div_ceil(BLOCK)
        } else {
            at / BLOCK
        };
        if s.blocks.len() < done as usize {
            s.blocks.resize(done as usize, false);
        }
        for b in from / BLOCK..done {
            s.blocks[b as usize] = true;
        }
        if let Some(r) = s.runs.iter_mut().find(|r| r.id == id) {
            r.next = r.next.max(done);
        }
        drop(s);
        self.changed.notify_all();
    }
}

/// The data file and which blocks of it can be used.
fn open_data(dir: &CacheDir, key: &str, first: &Fetched) -> Result<(File, Vec<bool>), RemoteError> {
    let open = || {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.data(key))
            .map_err(|_| RemoteError::Cache)
    };
    // Opened ahead of the map. The other way around, a file evicted in between would be made
    // anew, and its holes be played as if they had been fetched.
    let file = open()?;
    #[cfg(test)]
    super::tests::reached("opening");
    let len = file.metadata().map_or(0, |m| m.len());
    let count = first.size.map_or(0, |s| s.div_ceil(BLOCK) as usize);
    // Without a validator a changed file could pass for the cached one.
    let saved = dir.load(key, len).filter(|s| {
        Some(s.size) == first.size && !first.validator.is_empty() && s.validator == first.validator
    });
    if let Some(mut s) = saved {
        s.blocks.resize(count, false);
        return Ok((file, s.blocks));
    }
    #[cfg(test)]
    super::tests::reached("replacing");
    drop(file);
    dir.remove(key);
    Ok((open()?, vec![false; count]))
}

pub(super) fn stamp_of(mtime_ms: i64, validator: &str) -> i64 {
    if mtime_ms != 0 || validator.is_empty() {
        mtime_ms
    } else {
        i64::from_str_radix(&super::digest(validator)[..15], 16).unwrap_or(0)
    }
}

pub(crate) fn io_error(e: &io::Error) -> RemoteError {
    match e.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => RemoteError::Timeout,
        _ => RemoteError::Unreachable,
    }
}
