//! Frame times read around one position by a targeted seek, for files that
//! seek without being read first.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use sharpcut_media::{Demuxer, MediaError, Rational, StreamKind, Timestamp, remote};

const MICROS: Rational = Rational::new(1, 1_000_000);
const MARGIN_US: i64 = 1_000_000;

#[derive(Debug)]
pub(crate) struct LazyFrames {
    path: PathBuf,
    /// Container start; frame times are relative to it.
    start: Timestamp,
    tb: Rational,
    windows: Mutex<Vec<Window>>,
    #[cfg(test)]
    pub(crate) reads: std::sync::atomic::AtomicUsize,
}

/// Every frame from `from_us` up to the last one in `pts`.
#[derive(Debug, Default)]
struct Window {
    from_us: i64,
    pts: Vec<i64>,
    at_end: bool,
    /// A read failed, so frames are missing.
    failed: bool,
}

impl Window {
    /// Holds the neighbours of `t` on both sides, where the file has any.
    fn covers(&self, t: Timestamp, tb: Rational) -> bool {
        let at_start = self.from_us <= 0;
        (at_start || self.from_us <= t.rescale(MICROS).pts)
            && (at_start || self.pts.iter().any(|&p| Timestamp::new(p, tb) < t))
            && (self.at_end || self.pts.iter().any(|&p| Timestamp::new(p, tb) > t))
    }
}

impl LazyFrames {
    pub(crate) fn new(path: &Path, start: Timestamp, tb: Rational) -> LazyFrames {
        LazyFrames {
            path: path.to_path_buf(),
            start,
            tb,
            windows: Mutex::default(),
            #[cfg(test)]
            reads: Default::default(),
        }
    }

    /// The frame at `t` and the ones on either side of it, among others.
    /// Empty when the file cannot be read, or for a URL on a thread that does
    /// not wait and lacks the data.
    pub(crate) fn around(&self, t: Timestamp) -> Vec<i64> {
        if let Some(w) = self.lock().iter().find(|w| w.covers(t, self.tb)) {
            return w.pts.clone();
        }
        // Read unlocked: a slow server must not hold up another thread.
        let mut margin = MARGIN_US;
        let window = loop {
            let from_us = t.rescale(MICROS).pts.saturating_sub(margin);
            let failures = remote::failures(&self.path);
            let read = self.read(from_us, t);
            // A window cut short by the network must not be kept.
            if remote::missed()
                || remote::failures(&self.path) != failures
                || (remote::is_remote(&self.path) && read.as_ref().is_ok_and(|w| w.failed))
            {
                return Vec::new();
            }
            match read {
                Ok(w) if w.from_us <= 0 || self.landed_before(&w, t) => break w,
                Err(_) if from_us <= 0 => return Vec::new(),
                // Some containers land past the target, or cannot seek near the end.
                _ => margin = margin.saturating_mul(4),
            }
        };
        let pts = window.pts.clone();
        // Reading a URL again could mean waiting again.
        let keep = if remote::is_remote(&self.path) { 64 } else { 1 };
        let mut windows = self.lock();
        windows.push(window);
        let extra = windows.len().saturating_sub(keep);
        windows.drain(..extra);
        pts
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Window>> {
        self.windows.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A seek near the end can land inside the last reordered group and miss
    /// frames, which shows as almost nothing read.
    fn landed_before(&self, w: &Window, t: Timestamp) -> bool {
        let seconds = |p: Option<&i64>| p.map_or(0.0, |&p| self.at(p).to_seconds());
        w.pts.iter().any(|&p| self.at(p) < t)
            && (!w.at_end || seconds(w.pts.iter().max()) - seconds(w.pts.iter().min()) >= 0.5)
    }

    fn at(&self, pts: i64) -> Timestamp {
        Timestamp::new(pts, self.tb)
    }

    fn read(&self, from_us: i64, t: Timestamp) -> Result<Window, MediaError> {
        #[cfg(test)]
        self.reads
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut demuxer = Demuxer::open(&self.path, Some(usize::MAX))?;
        let start = self.start.rescale(self.tb).pts;
        if from_us > 0 {
            let from = Timestamp::new(from_us, MICROS).rescale(self.tb).pts;
            demuxer.seek_to_keyframe(self.at(from.saturating_add(start)))?;
        }
        let stop = Timestamp::new(t.rescale(MICROS).pts.saturating_add(MARGIN_US), MICROS);
        let mut pts = Vec::new();
        let mut after: Option<i64> = None;
        let mut first_dts: Option<i64> = None;
        let mut delay = 0;
        let mut at_end = false;
        let mut failed = false;
        loop {
            let packet = match demuxer.read() {
                Ok(Some(p)) => p,
                end @ (Ok(None) | Err(_)) => {
                    failed = end.is_err();
                    at_end = true;
                    break;
                }
            };
            if packet.kind != StreamKind::Video {
                continue;
            }
            let Some(p) = packet.pts.or(packet.dts) else {
                continue;
            };
            let p = p.rescale(self.tb).pts - start;
            pts.push(p);
            if self.at(p) > t {
                after = Some(after.map_or(p, |a| a.min(p)));
            }
            // Later packets decode later than this one, so nothing up to it is missing.
            let dts = packet.dts.map_or(p, |d| d.rescale(self.tb).pts - start);
            first_dts.get_or_insert(dts);
            delay = delay.max(p.saturating_sub(dts));
            if self.at(dts) > stop && after.is_some_and(|a| dts >= a) {
                pts.retain(|&p| p <= dts);
                break;
            }
        }
        // A seek can land mid-group (MPEG-TS): frames decoded before the landing
        // but shown after it are missing, all of them below this.
        if let Some(first) = first_dts.filter(|_| from_us > 0) {
            pts.retain(|&p| p >= first.saturating_add(delay));
        }
        Ok(Window {
            from_us,
            pts,
            at_end,
            failed,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_read_again_and_again_backwards_through_mpeg_ts_lacks_no_frame() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("b.ts");
        let status = std::process::Command::new(sharpcut_testmedia::ffmpeg_bin())
            .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi"])
            .args(["-i", "testsrc2=size=320x240:rate=25:duration=8"])
            .args([
                "-c:v", "libx264", "-pix_fmt", "yuv420p", "-g", "30", "-bf", "3",
            ])
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success());
        let mut demuxer = Demuxer::open(&path, None).unwrap();
        let start = demuxer.info().start;
        let tb = demuxer.info().video.as_ref().unwrap().time_base;
        let mut all = Vec::new();
        while let Some(packet) = demuxer.read().unwrap() {
            if packet.kind == StreamKind::Video {
                all.push(packet.pts.unwrap().rescale(tb).pts - start.rescale(tb).pts);
            }
        }
        all.sort();
        let lazy = LazyFrames::new(&path, start, tb);
        for i in (1..all.len()).rev() {
            let near = lazy.around(Timestamp::new(all[i], tb));
            let before = near.into_iter().filter(|&p| p < all[i]).max();
            assert_eq!(before, Some(all[i - 1]), "the frame before frame {i}");
        }
    }
}
