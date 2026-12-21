//! Tools > Other > Pre-cache Media Previews: a folder's thumbnails and waveforms, made ahead.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use sharpcut_engine::folder::videos_under;
use sharpcut_engine::job::CancelToken;
use sharpcut_engine::previews::{precache, trim};
use slint::{ComponentHandle, Timer, TimerMode};

use crate::bind::{previews, state};
use crate::{MainWindow, PrecacheState};

const POLL: Duration = Duration::from_millis(100);
/// The choices of the "Files at once" dropdown.
const PARALLEL: [usize; 4] = [1, 2, 4, 8];

/// What the worker reports.
#[derive(Clone, Default)]
struct Progress {
    total: usize,
    done: usize,
    failed: usize,
    current: String,
    finished: bool,
    overflowed: bool,
}

struct Run {
    cancel: CancelToken,
    progress: Arc<Mutex<Progress>>,
}

impl Drop for Run {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

thread_local! {
    static FOLDER: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    static RUN: RefCell<Option<Run>> = const { RefCell::new(None) };
    static TIMER: Timer = Timer::default();
}

pub fn bind(win: &MainWindow) {
    let s = win.global::<PrecacheState>();
    let app_state = state(win);
    on!(win, app_state, on_precache_previews, |win| open(&win));
    on!(win, s, on_pick, |win| pick(&win));
    on!(win, s, on_start, |win| start(&win));
    on!(win, s, on_close, |win| close(&win));
}

fn open(win: &MainWindow) {
    let s = win.global::<PrecacheState>();
    s.set_finished(false);
    s.set_shown(true);
    state(win).set_tool_dialog_open(true);
}

/// Stops the work too.
fn close(win: &MainWindow) {
    TIMER.with(Timer::stop);
    RUN.take();
    let s = win.global::<PrecacheState>();
    s.set_running(false);
    s.set_shown(false);
    state(win).set_tool_dialog_open(false);
}

pub fn choose(win: &MainWindow, folder: PathBuf) {
    let s = win.global::<PrecacheState>();
    s.set_folder(folder.display().to_string().into());
    s.set_finished(false);
    FOLDER.set(Some(folder));
}

fn pick(win: &MainWindow) {
    let weak = win.as_weak();
    let _ = slint::spawn_local(async move {
        let Some(picked) = rfd::AsyncFileDialog::new().pick_folder().await else {
            return;
        };
        if let Some(win) = weak.upgrade()
            && win.global::<PrecacheState>().get_shown()
        {
            choose(&win, picked.path().to_path_buf());
        }
    });
}

fn start(win: &MainWindow) {
    let s = win.global::<PrecacheState>();
    let (Some(folder), Some((dir, limit))) = (FOLDER.with_borrow(Clone::clone), previews::cache())
    else {
        return;
    };
    if s.get_running() {
        return;
    }
    let cancel = CancelToken::new();
    let progress = Arc::new(Mutex::new(Progress::default()));
    let job = Job {
        folder,
        subfolders: s.get_subfolders(),
        parallel: PARALLEL[(s.get_parallel().max(0) as usize).min(PARALLEL.len() - 1)],
        cache: dir,
        limit,
    };
    let (token, report) = (cancel.clone(), progress.clone());
    thread::spawn(move || {
        run(&job, &token, &report);
    });
    RUN.set(Some(Run { cancel, progress }));
    s.set_running(true);
    s.set_finished(false);
    show(win, &Progress::default());
    let weak = win.as_weak();
    TIMER.with(|t| {
        t.start(TimerMode::Repeated, POLL, move || {
            let now = RUN.with_borrow(|r| {
                r.as_ref()
                    .map(|r| r.progress.lock().unwrap_or_else(|e| e.into_inner()).clone())
            });
            let (Some(win), Some(now)) = (weak.upgrade(), now) else {
                return;
            };
            show(&win, &now);
            if now.finished {
                TIMER.with(Timer::stop);
                RUN.take();
            }
        });
    });
}

fn show(win: &MainWindow, p: &Progress) {
    let s = win.global::<PrecacheState>();
    s.set_total(p.total as i32);
    s.set_done(p.done as i32);
    s.set_failed(p.failed as i32);
    s.set_current(p.current.as_str().into());
    s.set_overflowed(p.overflowed);
    if p.finished {
        s.set_running(false);
        s.set_finished(true);
    }
}

struct Job {
    folder: PathBuf,
    subfolders: bool,
    parallel: usize,
    cache: PathBuf,
    limit: u64,
}

fn run(job: &Job, cancel: &CancelToken, progress: &Mutex<Progress>) {
    let update = |change: &dyn Fn(&mut Progress)| {
        change(&mut progress.lock().unwrap_or_else(|e| e.into_inner()));
    };
    let videos = videos_under(&job.folder, job.subfolders).unwrap_or_default();
    update(&|p| p.total = videos.len());
    let next = AtomicUsize::new(0);
    let made = Mutex::new(Vec::new());
    thread::scope(|scope| {
        for _ in 0..job.parallel.min(videos.len()) {
            scope.spawn(|| {
                while !cancel.is_cancelled() {
                    let Some(video) = videos.get(next.fetch_add(1, Ordering::Relaxed)) else {
                        break;
                    };
                    let name = video.file_name().unwrap_or_default().to_string_lossy();
                    update(&|p| p.current = name.to_string());
                    let files = precache(job.cache.clone(), video, job.limit, cancel);
                    let ok = files.is_some();
                    made.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .extend(files.into_iter().flatten());
                    update(&|p| {
                        p.done += 1;
                        p.failed += usize::from(!ok);
                    });
                }
            });
        }
    });
    if cancel.is_cancelled() {
        return;
    }
    trim(job.cache.clone(), job.limit);
    let made = made.into_inner().unwrap_or_else(|e| e.into_inner());
    let overflowed = made.iter().any(|f| !f.exists());
    update(&|p| {
        p.overflowed = overflowed;
        p.finished = true;
    });
}
