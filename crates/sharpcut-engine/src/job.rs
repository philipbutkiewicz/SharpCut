use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct JobId(pub u64);

#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<Control>);

#[derive(Debug, Default)]
struct Control {
    cancelled: AtomicBool,
    paused: Mutex<bool>,
    changed: Condvar,
    #[cfg(test)]
    checks: AtomicU64,
    #[cfg(test)]
    cancel_at: Option<u64>,
}

impl CancelToken {
    pub fn new() -> CancelToken {
        CancelToken::default()
    }

    /// Cancels itself at this checkpoint, counted from 1.
    #[cfg(test)]
    pub(crate) fn cancelling_at(check: u64) -> CancelToken {
        CancelToken(Arc::new(Control {
            cancel_at: Some(check),
            ..Control::default()
        }))
    }

    #[cfg(test)]
    pub(crate) fn checks(&self) -> u64 {
        self.0.checks.load(Ordering::SeqCst)
    }

    pub fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::SeqCst);
        // Locked so that a waiter cannot miss the wake between its check and its wait.
        drop(self.paused());
        self.0.changed.notify_all();
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::SeqCst)
    }

    pub fn set_paused(&self, paused: bool) {
        *self.paused() = paused;
        self.0.changed.notify_all();
    }

    /// Never call it holding a lock that others need.
    pub fn checkpoint(&self) -> bool {
        #[cfg(test)]
        if Some(self.0.checks.fetch_add(1, Ordering::SeqCst) + 1) == self.0.cancel_at {
            self.cancel();
        }
        let mut paused = self.paused();
        while *paused && !self.is_cancelled() {
            paused = self
                .0
                .changed
                .wait(paused)
                .unwrap_or_else(|e| e.into_inner());
        }
        self.is_cancelled()
    }

    fn paused(&self) -> std::sync::MutexGuard<'_, bool> {
        self.0.paused.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub trait Job: Send + 'static {
    type Progress: Send + 'static;
    type Output: Send + 'static;
    fn run(self, ctx: &JobCtx<Self::Progress>) -> Self::Output;
    fn failed() -> Self::Output;
}

pub struct JobCtx<P> {
    cancel: CancelToken,
    progress: Box<dyn Fn(P, bool) + Send + Sync>,
}

impl<P: 'static> JobCtx<P> {
    pub fn new(cancel: CancelToken, progress: Box<dyn Fn(P) + Send + Sync>) -> JobCtx<P> {
        JobCtx {
            cancel,
            progress: Box::new(move |p, _| progress(p)),
        }
    }

    pub fn token(&self) -> CancelToken {
        self.cancel.clone()
    }

    pub fn cancel_check(&self) -> bool {
        self.cancel.checkpoint()
    }

    pub fn progress(&self, p: P) {
        (self.progress)(p, false);
    }

    pub fn progress_now(&self, p: P) {
        (self.progress)(p, true);
    }
}

pub enum JobEvent<P, O> {
    Progress(JobId, P),
    Finished(JobId, O),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JobBusy;

pub struct JobHandle {
    pub id: JobId,
    cancel: CancelToken,
    thread: Option<JoinHandle<()>>,
}

impl JobHandle {
    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    pub fn set_paused(&self, paused: bool) {
        self.cancel.set_paused(paused);
    }

    pub fn join(mut self) {
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[derive(Default)]
pub struct JobRunner {
    busy: Arc<AtomicBool>,
    next_id: AtomicU64,
}

struct Throttle<P> {
    last: Option<Instant>,
    pending: Option<P>,
}

impl JobRunner {
    pub fn new() -> JobRunner {
        JobRunner::default()
    }

    #[allow(clippy::type_complexity)]
    pub fn spawn<J: Job>(
        &self,
        job: J,
        sink: Arc<dyn Fn(JobEvent<J::Progress, J::Output>) + Send + Sync>,
    ) -> Result<JobHandle, JobBusy> {
        if self
            .busy
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(JobBusy);
        }
        let id = JobId(self.next_id.fetch_add(1, Ordering::SeqCst) + 1);
        let cancel = CancelToken::new();
        let busy = self.busy.clone();
        let token = cancel.clone();
        let spawned = std::thread::Builder::new()
            .name("sharpcut-job".into())
            .spawn(move || {
                let throttle = Arc::new(Mutex::new(Throttle {
                    last: None,
                    pending: None,
                }));
                let (t, s) = (throttle.clone(), sink.clone());
                let ctx = JobCtx {
                    cancel: token,
                    progress: Box::new(move |p, now| {
                        let emit = {
                            let mut t = t.lock().unwrap_or_else(|e| e.into_inner());
                            let due =
                                now || t.last.is_none_or(|l| l.elapsed() >= PROGRESS_INTERVAL);
                            if due {
                                t.last = Some(Instant::now());
                                t.pending = None;
                                Some(p)
                            } else {
                                t.pending = Some(p);
                                None
                            }
                        };
                        if let Some(p) = emit {
                            s(JobEvent::Progress(id, p));
                        }
                    }),
                };
                let out = catch_unwind(AssertUnwindSafe(|| job.run(&ctx)))
                    .unwrap_or_else(|_| J::failed());
                let pending = throttle
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .pending
                    .take();
                if let Some(p) = pending {
                    // A panicking sink must not leave the runner busy.
                    let _ = catch_unwind(AssertUnwindSafe(|| sink(JobEvent::Progress(id, p))));
                }
                busy.store(false, Ordering::SeqCst);
                sink(JobEvent::Finished(id, out));
            });
        match spawned {
            Ok(t) => Ok(JobHandle {
                id,
                cancel,
                thread: Some(t),
            }),
            Err(_) => {
                self.busy.store(false, Ordering::SeqCst);
                Err(JobBusy)
            }
        }
    }
}
