//! Keeping a source for the length of a job.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use super::source::{BLOCK, Source};
use super::{ReadError, RemoteError, registry};
use crate::export::CancelCheck;

const TICK: Duration = Duration::from_millis(20);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub size: u64,
    pub validator: String,
    pub mtime_ms: i64,
}

/// Releases on drop.
#[derive(Debug)]
pub struct RemoteHold(PathBuf);

impl Drop for RemoteHold {
    fn drop(&mut self) {
        let closed = registry(|r| {
            let count = r.holds.get_mut(&self.0)?;
            *count -= 1;
            if *count > 0 {
                return None;
            }
            r.holds.remove(&self.0);
            if !r.released.remove(&self.0) {
                return None;
            }
            r.locals.remove(&self.0);
            r.sources.remove(&self.0)
        });
        if let Some(source) = closed {
            super::close(source);
        }
    }
}

/// Of an open source.
pub fn stamp(path: &Path) -> Option<Stamp> {
    let source = super::source(path)?;
    Some(Stamp {
        size: source.opened_size(),
        validator: source.validator().to_string(),
        mtime_ms: source.mtime_ms(),
    })
}

pub fn retain(path: &Path) -> RemoteHold {
    registry(|r| *r.holds.entry(path.to_path_buf()).or_default() += 1);
    RemoteHold(path.to_path_buf())
}

/// Asks the server whether the file is still what `was` describes. Honours
/// [`super::with_cancel`].
pub fn revalidate(path: &Path, was: &Stamp) -> Result<(), RemoteError> {
    let Some(cancel) = super::cancel_of_thread() else {
        return ask(path, was);
    };
    // The request cannot be interrupted, so it is left behind on a cancel.
    let (send, receive) = mpsc::channel();
    let (path, was) = (path.to_path_buf(), was.clone());
    thread::spawn(move || send.send(ask(&path, &was)));
    loop {
        match receive.recv_timeout(TICK) {
            Ok(result) => return result,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(RemoteError::Unreachable),
            Err(mpsc::RecvTimeoutError::Timeout) if cancel() => return Err(RemoteError::Cancelled),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

pub(super) fn ask(path: &Path, was: &Stamp) -> Result<(), RemoteError> {
    let login = registry(|r| r.logins.get(path).cloned());
    let now = Source::transport(path, login)?.fetch(0, Some(1), false)?;
    // 0: the length was not known.
    let resized = now.size.is_some_and(|s| was.size != 0 && s != was.size);
    if resized || now.validator != was.validator || now.mtime_ms != was.mtime_ms {
        return Err(RemoteError::Changed);
    }
    Ok(())
}

/// Downloads all of the file into the cache. Opens it first if need be; an
/// opening made here closes with the last hold.
pub fn fetch_all(
    path: &Path,
    progress: &dyn Fn(u64, u64),
    cancel: CancelCheck,
) -> Result<(), RemoteError> {
    if let Some(file) = super::local_copy(path) {
        let size = std::fs::metadata(file).map_or(0, |m| m.len());
        progress(size, size);
        return Ok(());
    }
    let source = match super::source(path) {
        Some(source) => source,
        None => open_cancellable(path, cancel)?,
    };
    let mut pos = 0;
    let mut byte = [0];
    loop {
        if cancel() {
            return Err(RemoteError::Cancelled);
        }
        // One byte waits for the whole block it is in.
        match source.read(pos, &mut byte, Some(&|| cancel())) {
            Ok(0) => break,
            Ok(_) => {}
            Err(ReadError::Failed(e)) => return Err(e),
            Err(_) => return Err(RemoteError::Cancelled),
        }
        pos += BLOCK;
        let total = source.size().unwrap_or(0);
        progress(if total == 0 { pos } else { pos.min(total) }, total);
    }
    let size = source.size().unwrap_or(0);
    progress(size, size);
    source.sync()
}

/// Opening cannot be interrupted, so it is left behind on a cancel.
fn open_cancellable(path: &Path, cancel: CancelCheck) -> Result<Arc<Source>, RemoteError> {
    let (send, receive) = mpsc::channel();
    // Sending and giving up must not interleave, or the source stays open.
    let gate = Arc::new(Mutex::new(()));
    let theirs = Arc::clone(&gate);
    let path = path.to_path_buf();
    thread::spawn(move || {
        super::open_with(&path, None, |result, created| {
            let abandoned = {
                let _gate = theirs.lock();
                send.send(result).is_err()
            };
            if !created {
                return;
            }
            let closed = registry(|r| {
                if r.holds.contains_key(&path) {
                    r.released.insert(path.clone());
                    None
                } else if abandoned {
                    r.sources.remove(&path)
                } else {
                    None
                }
            });
            if let Some(source) = closed {
                super::close(source);
            }
        });
    });
    loop {
        match receive.recv_timeout(TICK) {
            Ok(result) => return result,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(RemoteError::Unreachable),
            Err(mpsc::RecvTimeoutError::Timeout) if cancel() => {
                let _gate = gate.lock();
                let sent = receive.try_recv();
                drop(receive);
                return sent.unwrap_or(Err(RemoteError::Cancelled));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}
