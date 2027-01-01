//! Work runs on low priority threads; every call returns at once.

mod order;
mod precache;
#[cfg(test)]
mod tests;
mod thumbs;
mod wave;

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::thread;
use std::time::{Duration, Instant};

use sharpcut_media::{Demuxer, MediaError, MediaInfo, Packet, Rational, Timestamp, remote};
use sharpcut_previews::{Peak, PreviewCache, Waveform, cache_key};

use crate::job::CancelToken;
use crate::priority;
use crate::store::MediaIdentity;

pub use precache::{precache, trim};

pub const THUMB_HEIGHT: u32 = 144;
const THUMBS_PER_MINUTE: u32 = 12;
const MICROS: Rational = Rational::new(1, 1_000_000);
const AFTER_SEEK: Duration = Duration::from_millis(300);
/// For a file that can only be read from the start.
const AFTER_SEEK_SEQUENTIAL: Duration = Duration::from_secs(2);
const NAP: Duration = Duration::from_millis(10);
const PLAYING_NAP: Duration = Duration::from_millis(25);
const PLAYING_BYTES_PER_SEC: u64 = 4 << 20;
const SAVE_EVERY: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PreviewConfig {
    pub thumbnails: bool,
    pub waveform: bool,
    pub cache_limit: u64,
}

#[derive(Default)]
struct Thumbs {
    spacing_us: i64,
    /// Empty marks a slot that could not be made.
    frames: Vec<Option<Arc<Vec<u8>>>>,
}

#[derive(Default)]
struct Wave {
    track: Option<usize>,
    peaks: Option<Waveform>,
    finished: bool,
}

struct FileData {
    path: PathBuf,
    key: Mutex<String>,
    thumbs: Mutex<Thumbs>,
    wave: Mutex<Wave>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Every file any service or worker of the process has in hand.
static IN_USE: Mutex<Vec<Weak<FileData>>> = Mutex::new(Vec::new());

impl FileData {
    fn new(path: &Path) -> Arc<FileData> {
        let data = Arc::new(FileData {
            path: path.into(),
            key: Mutex::default(),
            thumbs: Mutex::default(),
            wave: Mutex::default(),
        });
        let mut all = lock(&IN_USE);
        all.retain(|f| f.strong_count() > 0);
        all.push(Arc::downgrade(&data));
        data
    }
}

/// Spares what another worker writes and what the open project shows.
fn evict_unused(cache: &PreviewCache, limit: u64) {
    // One at a time: a held file looks in use to another eviction, which would remove too much.
    static EVICTING: Mutex<()> = Mutex::new(());
    let _evicting = lock(&EVICTING);
    let files: Vec<_> = lock(&IN_USE).iter().filter_map(Weak::upgrade).collect();
    let keep: Vec<String> = files.iter().map(|f| lock(&f.key).clone()).collect();
    let shared = lock(&SHARED).as_deref() == Some(cache.root());
    if shared {
        cache.evict_with(limit, &keep, remote::cached(), &remote::remove_cached);
    } else {
        cache.evict(limit, &keep);
    }
}

static SHARED: Mutex<Option<PathBuf>> = Mutex::new(None);

/// From here on the previews in `dir` and the URL cache keep to one limit, longest unused first.
pub fn share_limit(dir: PathBuf) {
    *lock(&SHARED) = Some(dir);
    remote::set_evictor(|limit| {
        let dir = lock(&SHARED).clone();
        if let Some(dir) = dir {
            evict_unused(&PreviewCache::new(dir), limit);
        }
    });
}

/// Former folders: a worker that still saves there saves in the one now shared.
static LEFT: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

pub(crate) fn moved_to(dir: PathBuf) {
    let Some(old) = lock(&SHARED)
        .as_mut()
        .map(|d| std::mem::replace(d, dir.clone()))
    else {
        return;
    };
    let mut left = lock(&LEFT);
    left.push(old);
    left.retain(|d| *d != dir);
}

fn root_now(cache: &PreviewCache) -> PathBuf {
    if lock(&LEFT).iter().any(|d| d == cache.root())
        && let Some(dir) = lock(&SHARED).clone()
    {
        return dir;
    }
    cache.root().to_path_buf()
}

#[derive(Default)]
struct Focus {
    /// (file, from, to), in clip-local microseconds.
    view: Vec<(usize, i64, i64)>,
    playhead: (usize, i64),
}

#[derive(Default)]
struct Shared {
    playing: AtomicBool,
    hold: AtomicBool,
    activity: Mutex<Option<Instant>>,
    focus: Mutex<Focus>,
    revision: AtomicU64,
    workers: AtomicUsize,
    /// 0 picks from the cores.
    max_workers: AtomicUsize,
    limit: AtomicU64,
}

#[derive(Clone)]
struct Ctx {
    shared: Arc<Shared>,
    files: Vec<Arc<FileData>>,
    cache: Arc<PreviewCache>,
    cancel: CancelToken,
    config: PreviewConfig,
    track: Option<usize>,
    /// Pictures spread over each file before the rest.
    spread_first: usize,
}

impl Ctx {
    fn yield_to_user(&self, sequential: bool) -> bool {
        let quiet = if sequential {
            AFTER_SEEK_SEQUENTIAL
        } else {
            AFTER_SEEK
        };
        loop {
            if self.cancel.is_cancelled() {
                return false;
            }
            let playing = self.shared.playing.load(Ordering::Relaxed);
            let busy = self.shared.hold.load(Ordering::Relaxed)
                || (sequential && playing)
                || lock(&self.shared.activity).is_some_and(|t| t.elapsed() < quiet);
            if !busy {
                if playing {
                    thread::sleep(PLAYING_NAP);
                }
                return !self.cancel.is_cancelled();
            }
            thread::sleep(NAP);
        }
    }

    fn pace(&self, bytes: u64) {
        let pause = Duration::from_secs_f64(bytes as f64 / PLAYING_BYTES_PER_SEC as f64);
        let began = Instant::now();
        while self.shared.playing.load(Ordering::Relaxed)
            && !self.cancel.is_cancelled()
            && began.elapsed() < pause
        {
            thread::sleep(NAP.min(pause.saturating_sub(began.elapsed())));
        }
    }

    fn changed(&self) {
        self.shared.revision.fetch_add(1, Ordering::Release);
    }

    fn view_of(&self, file: usize) -> Option<(i64, i64)> {
        lock(&self.shared.focus)
            .view
            .iter()
            .find(|v| v.0 == file)
            .map(|v| (v.1, v.2))
    }

    fn evict(&self) {
        evict_unused(&self.cache, self.shared.limit.load(Ordering::Relaxed));
    }
}

struct Opened {
    key: String,
    start: Timestamp,
    duration_us: i64,
    seekable: bool,
}

fn file_key(path: &Path, info: &MediaInfo) -> Option<String> {
    let id = MediaIdentity::of(path).ok()?;
    let video = info.video.as_ref()?;
    let mut key = cache_key(&id.path, id.size, id.mtime_unix_ms);
    // Pictures cached before they were turned or cropped must not be reused.
    if video.rotation != 0 {
        key = format!("{key}r{}", video.rotation);
    }
    let c = video.crop;
    if c != Default::default() {
        key = format!("{key}c{}-{}-{}-{}", c.top, c.bottom, c.left, c.right);
    }
    Some(key)
}

fn open_file(ctx: &Ctx, file: &FileData) -> Option<Opened> {
    // Reading a URL here would download it.
    if remote::is_remote(&file.path) {
        return None;
    }
    let mut demuxer = Demuxer::open(&file.path, Some(usize::MAX)).ok()?;
    let info = demuxer.info();
    let video = info.video.as_ref()?;
    let duration = video.duration.or(info.duration)?;
    let key = file_key(&file.path, info)?;
    let start = info.start;
    let seekable = demuxer.has_seek_index();
    {
        let mut old = lock(&file.key);
        if *old != key {
            *lock(&file.thumbs) = Thumbs::default();
            *lock(&file.wave) = Wave::default();
            old.clone_from(&key);
            ctx.changed();
        }
    }
    Some(Opened {
        key,
        start,
        duration_us: duration.rescale(MICROS).pts.max(1),
        seekable,
    })
}

#[cfg(test)]
thread_local! {
    static FAIL_AFTER: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
    static OPENS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static READS: std::cell::RefCell<Vec<u64>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn read(demuxer: &mut Demuxer) -> Result<Option<Packet>, MediaError> {
    #[cfg(test)]
    match FAIL_AFTER.get() {
        Some(0) => return Err(MediaError::Io),
        Some(n) => FAIL_AFTER.set(Some(n - 1)),
        None => {}
    }
    let r = demuxer.read();
    #[cfg(test)]
    READS.with_borrow_mut(|r| r.push(demuxer.position()));
    match r {
        Ok(None) if demuxer.io_failed() => Err(MediaError::Io),
        r => r,
    }
}

/// Writes through a temporary name, so nobody sees half a file.
fn save_as(cache: &PreviewCache, path: &Path, write: impl FnOnce(&Path) -> bool) {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let root = root_now(cache);
    let Some(name) = path.file_name() else { return };
    let path = &root.join(name);
    if std::fs::create_dir_all(&root).is_err() {
        return;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(
        ".{}-{}.part",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let tmp = PathBuf::from(tmp);
    if write(&tmp) {
        let _ = std::fs::rename(&tmp, path);
    }
    let _ = std::fs::remove_file(&tmp);
}

pub struct PreviewService {
    shared: Arc<Shared>,
    cache: Arc<PreviewCache>,
    files: Vec<Arc<FileData>>,
    config: PreviewConfig,
    track: Option<usize>,
    cancel: CancelToken,
}

impl PreviewService {
    /// `dir` must be a cache folder of its own, never one holding media.
    pub fn new(dir: PathBuf, config: PreviewConfig) -> PreviewService {
        let shared = Arc::new(Shared::default());
        shared.limit.store(config.cache_limit, Ordering::Relaxed);
        PreviewService {
            shared,
            cache: Arc::new(PreviewCache::new(dir)),
            files: Vec::new(),
            config,
            track: None,
            cancel: CancelToken::new(),
        }
    }

    /// What is made already stays in memory.
    pub fn set_dir(&mut self, dir: PathBuf) {
        self.cache = Arc::new(PreviewCache::new(dir));
        self.restart();
    }

    pub fn set_files(&mut self, paths: &[PathBuf], audio_track: Option<usize>) {
        if self.track == audio_track && self.files.iter().map(|f| &f.path).eq(paths.iter()) {
            return;
        }
        self.track = audio_track;
        self.files = paths
            .iter()
            .map(|p| {
                self.files
                    .iter()
                    .find(|f| &f.path == p)
                    .cloned()
                    .unwrap_or_else(|| FileData::new(p))
            })
            .collect();
        self.restart();
    }

    pub fn close(&mut self) {
        self.cancel.cancel();
        self.files.clear();
        lock(&self.shared.focus).view.clear();
        self.shared.playing.store(false, Ordering::Relaxed);
        self.shared.hold.store(false, Ordering::Relaxed);
        self.shared.revision.fetch_add(1, Ordering::Release);
    }

    pub fn set_config(&mut self, config: PreviewConfig) {
        self.shared
            .limit
            .store(config.cache_limit, Ordering::Relaxed);
        let restart =
            (config.thumbnails, config.waveform) != (self.config.thumbnails, self.config.waveform);
        if config.cache_limit < self.config.cache_limit {
            self.evict();
        }
        self.config = config;
        if restart {
            self.restart();
        }
    }

    fn evict(&self) {
        let (cache, shared) = (self.cache.clone(), self.shared.clone());
        thread::spawn(move || evict_unused(&cache, shared.limit.load(Ordering::Relaxed)));
    }

    fn restart(&mut self) {
        self.cancel.cancel();
        self.cancel = CancelToken::new();
        self.shared.revision.fetch_add(1, Ordering::Release);
        if self.files.is_empty() || !(self.config.thumbnails || self.config.waveform) {
            return;
        }
        let ctx = Ctx {
            shared: self.shared.clone(),
            files: self.files.clone(),
            cache: self.cache.clone(),
            cancel: self.cancel.clone(),
            config: self.config,
            track: self.track,
            spread_first: order::COARSE,
        };
        let spawn = |name: &str, run: fn(&Ctx)| {
            let ctx = ctx.clone();
            ctx.shared.workers.fetch_add(1, Ordering::SeqCst);
            let shared = ctx.shared.clone();
            let spawned = thread::Builder::new().name(name.into()).spawn(move || {
                priority::lower();
                run(&ctx);
                ctx.shared.workers.fetch_sub(1, Ordering::SeqCst);
            });
            if spawned.is_err() {
                shared.workers.fetch_sub(1, Ordering::SeqCst);
            }
        };
        spawn("sharpcut-thumbs", thumbs::run);
        if self.config.waveform {
            spawn("sharpcut-wave", wave::run);
        }
    }

    pub fn set_hold(&self, hold: bool) {
        self.shared.hold.store(hold, Ordering::Relaxed);
    }

    pub fn set_playing(&self, playing: bool) {
        self.shared.playing.store(playing, Ordering::Relaxed);
    }

    pub fn activity(&self) {
        *lock(&self.shared.activity) = Some(Instant::now());
    }

    /// (file, clip-local microseconds)
    pub fn set_focus(&self, view: Vec<(usize, i64, i64)>, playhead: (usize, i64)) {
        let mut f = lock(&self.shared.focus);
        f.view = view;
        f.playhead = playhead;
    }

    pub fn revision(&self) -> u64 {
        self.shared.revision.load(Ordering::Acquire)
    }

    pub fn thumbnail(&self, file: usize, at_us: i64) -> Option<Arc<Vec<u8>>> {
        let t = lock(&self.files.get(file)?.thumbs);
        let last = t.frames.len().checked_sub(1)?;
        let at = ((at_us + t.spacing_us / 2) / t.spacing_us.max(1)).clamp(0, last as i64) as usize;
        let ready = |i: usize| t.frames[i].as_ref().filter(|f| !f.is_empty());
        (0..=last)
            .find_map(|d| {
                at.checked_sub(d)
                    .and_then(ready)
                    .or_else(|| (at + d <= last).then(|| ready(at + d)).flatten())
            })
            .cloned()
    }

    /// (made, wanted)
    pub fn thumbnail_progress(&self, file: usize) -> (usize, usize) {
        self.files.get(file).map_or((0, 0), |f| {
            let t = lock(&f.thumbs);
            (
                t.frames.iter().filter(|f| f.is_some()).count(),
                t.frames.len(),
            )
        })
    }

    pub fn peak(&self, file: usize, from_us: i64, to_us: i64) -> Option<Peak> {
        let w = lock(&self.files.get(file)?.wave);
        let peaks = w.peaks.as_ref()?;
        let pps = i64::from(peaks.peaks_per_second());
        let from = from_us.max(0) * pps / 1_000_000;
        let to = (to_us.max(0) * pps / 1_000_000).max(from + 1);
        peaks.range(from as usize, to as usize)
    }

    pub fn waveform_finished(&self, file: usize) -> bool {
        self.files.get(file).is_some_and(|f| lock(&f.wave).finished)
    }

    pub fn clear_cache(&self) {
        let cache = self.cache.clone();
        thread::spawn(move || cache.clear());
    }

    /// 0 chooses from the cores.
    #[doc(hidden)]
    pub fn set_wave_threads(&self, n: usize) {
        self.shared.max_workers.store(n, Ordering::Relaxed);
    }

    #[doc(hidden)]
    pub fn workers(&self) -> usize {
        self.shared.workers.load(Ordering::SeqCst)
    }
}

impl Drop for PreviewService {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

fn slot_range(view: Option<(i64, i64)>, spacing_us: i64) -> Range<usize> {
    view.map_or(0..0, |(a, b)| {
        let s = spacing_us.max(1);
        (a.max(0) / s) as usize..(b.max(0) / s) as usize + 1
    })
}
