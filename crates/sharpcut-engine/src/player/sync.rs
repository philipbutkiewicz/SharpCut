use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use sharpcut_media::Timestamp;

use super::seek::Goal;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone, Copy, Debug)]
pub(super) struct SeekReq {
    pub generation: u64,
    pub clip: usize,
    /// Container time of that clip, not timeline time.
    pub target: Timestamp,
}

#[derive(Clone, Debug)]
pub(super) struct GateState {
    pub stop: bool,
    pub playing: bool,
    /// Bumped by every seek, so decoders know to flush.
    pub seek_gen: u64,
    /// Bumped by every seek and every pause: the audio ring discards older items.
    pub epoch: u64,
    pub seek: Option<SeekReq>,
    /// What the video thread presents for `seek_gen`; absent for the first generation.
    pub goal: Option<Goal>,
    /// The clock stays put until the first frame of the generation is up.
    pub hold: bool,
    /// The video decoder continues from the goal frame with no gap, so a
    /// forward step needs no new generation.
    pub contiguous: bool,
    /// A step was answered from the history, so the demuxer and the audio are
    /// not at the playhead: playing has to seek first.
    pub detached: bool,
    version: u64,
}

impl GateState {
    pub fn version(&self) -> u64 {
        self.version
    }
}

/// Every thread polls this with a bounded wait, so none can sleep through a
/// stop, a seek or a pause.
pub(super) struct Gate {
    state: Mutex<GateState>,
    cv: Condvar,
}

impl Gate {
    pub fn new(seek_gen: u64, epoch: u64) -> Gate {
        Gate {
            state: Mutex::new(GateState {
                stop: false,
                playing: false,
                seek_gen,
                epoch,
                seek: None,
                goal: None,
                hold: false,
                contiguous: false,
                detached: false,
                version: 0,
            }),
            cv: Condvar::new(),
        }
    }

    pub fn snapshot(&self) -> GateState {
        lock(&self.state).clone()
    }

    pub fn update<R>(&self, f: impl FnOnce(&mut GateState) -> R) -> R {
        let mut s = lock(&self.state);
        let r = f(&mut s);
        s.version += 1;
        drop(s);
        self.cv.notify_all();
        r
    }

    pub fn take_seek(&self) -> Option<SeekReq> {
        lock(&self.state).seek.take()
    }

    /// Returns early when the state changed after `seen`.
    pub fn wait(&self, seen: u64, timeout: Duration) {
        let s = lock(&self.state);
        if s.version != seen || s.stop {
            return;
        }
        let _ = self
            .cv
            .wait_timeout(s, timeout)
            .unwrap_or_else(|e| e.into_inner());
    }
}

pub(super) enum Push<T> {
    Done,
    Full(T),
    Closed,
}

pub(super) enum Pop<T> {
    Item(T),
    Empty,
    Closed,
}

struct QueueState<T> {
    items: VecDeque<T>,
    closed: bool,
}

pub(super) struct Queue<T> {
    state: Mutex<QueueState<T>>,
    not_empty: Condvar,
    not_full: Condvar,
    capacity: usize,
}

impl<T> Queue<T> {
    pub fn new(capacity: usize) -> Queue<T> {
        Queue {
            state: Mutex::new(QueueState {
                items: VecDeque::new(),
                closed: false,
            }),
            not_empty: Condvar::new(),
            not_full: Condvar::new(),
            capacity,
        }
    }

    /// Waits for room below `limit` (which may exceed the capacity) for at
    /// most `timeout`; a full queue hands the item back.
    pub fn push_wait(&self, item: T, limit: usize, timeout: Duration) -> Push<T> {
        let deadline = Instant::now() + timeout;
        let mut s = lock(&self.state);
        while s.items.len() >= limit && !s.closed {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Push::Full(item);
            }
            s = self
                .not_full
                .wait_timeout(s, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        if s.closed {
            return Push::Closed;
        }
        s.items.push_back(item);
        drop(s);
        self.not_empty.notify_one();
        Push::Done
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn pop_timeout(&self, timeout: Duration) -> Pop<T> {
        let deadline = Instant::now() + timeout;
        let mut s = lock(&self.state);
        loop {
            if let Some(item) = s.items.pop_front() {
                drop(s);
                self.not_full.notify_one();
                return Pop::Item(item);
            }
            if s.closed {
                return Pop::Closed;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Pop::Empty;
            }
            s = self
                .not_empty
                .wait_timeout(s, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        lock(&self.state).items.len()
    }

    pub fn clear(&self) {
        lock(&self.state).items.clear();
        self.not_full.notify_all();
    }

    pub fn close(&self) {
        let mut s = lock(&self.state);
        s.closed = true;
        s.items.clear();
        drop(s);
        self.not_full.notify_all();
        self.not_empty.notify_all();
    }
}
