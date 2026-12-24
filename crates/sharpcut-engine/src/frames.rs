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

/// The read gives up after this long, so a stated length far too short for a big file cannot hold
/// the control thread.
const LAST_FRAME_READ: std::time::Duration = std::time::Duration::from_millis(500);

/// The time of the last frame, from the packets of the last group read to the real end of the
/// file, relative to `start` in `tb`. `None` unless every packet up to the end was read and had a
/// time, and the read started before the place asked for: a stated length too long can land a seek
/// (MPEG-TS) on the last packet alone, whose time is not the largest with reordered frames.
pub(crate) fn last_frame(
    path: &Path,
    start: Timestamp,
    tb: Rational,
    duration_us: i64,
) -> Option<i64> {
    if remote::is_remote(path) {
        return None;
    }
    let start = start.rescale(tb).pts;
    let margin = Timestamp::new(MARGIN_US, MICROS).rescale(tb).pts;
    let deadline = std::time::Instant::now() + LAST_FRAME_READ;
    let first_ask = Timestamp::new(duration_us.saturating_sub(MARGIN_US), MICROS)
        .rescale(tb)
        .pts;
    let mut at = (first_ask > 0).then_some(first_ask);
    for _ in 0..2 {
        let tail = read_tail(path, tb, start, at, deadline)?;
        // Landing mid-group, or in a container without key frame flags, proves nothing.
        if at.is_some() && !tail.first_key {
            return None;
        }
        match judge_tail(tail.first, tail.last, at, margin) {
            Tail::Accept(last) => return Some(last),
            Tail::Retry(from) => at = (from > 0).then_some(from),
        }
    }
    None
}

#[derive(Debug, PartialEq, Eq)]
enum Tail {
    Accept(i64),
    /// Read again, from a key frame at or before this time (none when it is not after the start).
    Retry(i64),
}

/// What a read of the last group says, given the time `at` the seek was asked for: it counts only
/// if it began no later than `at` and reached `at` or beyond. A stated length too long lands the
/// seek past the tail: read again from `last - margin`. A key frame whose decode time is before
/// `at` but whose picture time is after it (mp4, mov) starts too late: read again from `at - margin`.
fn judge_tail(first: i64, last: i64, at: Option<i64>, margin: i64) -> Tail {
    match at {
        None => Tail::Accept(last),
        Some(at) if first > at => Tail::Retry(at - margin),
        Some(at) if last < at => Tail::Retry(last - margin),
        Some(_) => Tail::Accept(last),
    }
}

struct TailRead {
    first: i64,
    /// The first video packet read was a key frame.
    first_key: bool,
    last: i64,
}

/// Reads video packets from the key frame at or before `at` to the end of the file; `None` unless
/// the read reached the end with a time on every packet.
fn read_tail(
    path: &Path,
    tb: Rational,
    start: i64,
    at: Option<i64>,
    deadline: std::time::Instant,
) -> Option<TailRead> {
    let mut demuxer = Demuxer::open(path, Some(usize::MAX)).ok()?;
    if let Some(at) = at {
        let to = Timestamp::new(at.saturating_add(start), tb);
        demuxer.seek_to_keyframe(to).ok()?;
    }
    let mut read: Option<TailRead> = None;
    loop {
        if std::time::Instant::now() > deadline {
            return None;
        }
        match demuxer.read() {
            Ok(Some(packet)) if packet.kind == StreamKind::Video => {
                let p = packet.pts?.rescale(tb).pts - start;
                let r = read.get_or_insert(TailRead {
                    first: p,
                    first_key: packet.keyframe,
                    last: p,
                });
                r.last = r.last.max(p);
            }
            Ok(Some(_)) => {}
            Ok(None) => return read,
            Err(_) => return None,
        }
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

    fn encode(dir: &Path, name: &str, extra: &[&str]) -> PathBuf {
        let path = dir.join(name);
        let status = std::process::Command::new(sharpcut_testmedia::ffmpeg_bin())
            .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi"])
            .args(["-i", "testsrc2=size=160x120:rate=25:duration=6"])
            .args(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-g", "50"])
            .args(extra)
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success());
        path
    }

    /// The last time of a straight read, and what `last_frame` says for a given container length.
    fn last_two_ways(path: &Path, duration_us: i64) -> (Option<i64>, Option<i64>) {
        let mut demuxer = Demuxer::open(path, Some(usize::MAX)).unwrap();
        let start = demuxer.info().start;
        let tb = demuxer.info().video.as_ref().unwrap().time_base;
        let mut straight = None;
        while let Ok(Some(packet)) = demuxer.read() {
            if packet.kind == StreamKind::Video {
                let p = packet.pts.unwrap().rescale(tb).pts - start.rescale(tb).pts;
                straight = straight.max(Some(p));
            }
        }
        (straight, last_frame(path, start, tb, duration_us))
    }

    #[test]
    fn the_last_frame_does_not_depend_on_the_container_length() {
        let dir = tempfile::tempdir().unwrap();
        for (name, extra) in [
            ("plain.mkv", &["-bf", "0"][..]),
            ("reordered.mp4", &["-bf", "3"][..]),
        ] {
            let path = encode(dir.path(), name, extra);
            // Shorter than the video by more than a second, none, exact, and far too long.
            for d in [0, 500_000, 1_000_000, 3_000_000, 6_000_000, 60_000_000] {
                let (straight, found) = last_two_ways(&path, d);
                assert!(straight.is_some());
                assert_eq!(found, straight, "{name} with a length of {d} us");
            }
        }
    }

    #[test]
    fn the_last_frame_ignores_audio_that_runs_longer_than_the_video() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("long_audio.mkv");
        let status = std::process::Command::new(sharpcut_testmedia::ffmpeg_bin())
            .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi"])
            .args(["-i", "testsrc2=size=160x120:rate=25:duration=3"])
            .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=9"])
            .args([
                "-c:v", "libx264", "-pix_fmt", "yuv420p", "-g", "50", "-bf", "2",
            ])
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success());
        let (straight, found) = last_two_ways(&path, 9_000_000);
        assert_eq!(found, straight);
    }

    #[test]
    fn a_damaged_or_cut_tail_never_gives_a_frame_that_is_not_the_last() {
        let dir = tempfile::tempdir().unwrap();
        let path = encode(dir.path(), "cut.ts", &["-bf", "2"]);
        let bytes = std::fs::read(&path).unwrap();
        // Cut inside a packet, and with the rest of the file replaced by noise.
        let mut noisy = bytes[..bytes.len() * 7 / 10].to_vec();
        noisy.extend(std::iter::repeat_n(0xa5, 4000));
        for (name, data) in [
            ("cut.ts", bytes[..bytes.len() * 7 / 10 - 91].to_vec()),
            ("noisy.ts", noisy),
        ] {
            let p = dir.path().join(format!("x_{name}"));
            std::fs::write(&p, data).unwrap();
            let (straight, found) = last_two_ways(&p, 6_000_000);
            // Either it says it does not know, or it is what a read to the end found.
            assert!(
                found.is_none() || found == straight,
                "{name}: {found:?} against {straight:?}"
            );
        }
    }

    #[test]
    fn mpeg_ts_with_a_stated_length_far_too_long_never_gives_a_frame_that_is_not_the_last() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("long_audio.ts");
        let status = std::process::Command::new(sharpcut_testmedia::ffmpeg_bin())
            .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi"])
            .args(["-i", "testsrc2=size=160x120:rate=25:duration=4"])
            .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=30"])
            .args([
                "-c:v", "libx264", "-pix_fmt", "yuv420p", "-g", "25", "-bf", "2",
            ])
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success());
        for d in [4_000_000, 6_000_000, 10_000_000, 30_000_000, 600_000_000] {
            let (straight, found) = last_two_ways(&path, d);
            assert!(
                found.is_none() || found == straight,
                "length {d}: {found:?} against {straight:?}"
            );
        }
    }

    #[test]
    fn a_tail_read_counts_only_from_the_place_asked_for() {
        let m = 1000;
        assert_eq!(judge_tail(10, 20, None, m), Tail::Accept(20));
        // The seek landed past the tail: read again from before the last time seen.
        assert_eq!(judge_tail(4500, 4900, Some(5000), m), Tail::Retry(3900));
        assert_eq!(judge_tail(5000, 4999, Some(5000), m), Tail::Retry(3999));
        // A key frame by decode time whose picture is later: read again from before the ask.
        assert_eq!(judge_tail(5001, 9000, Some(5000), m), Tail::Retry(4000));
        // The boundaries count.
        assert_eq!(judge_tail(5000, 5000, Some(5000), m), Tail::Accept(5000));
        assert_eq!(judge_tail(4000, 5000, Some(5000), m), Tail::Accept(5000));
        assert_eq!(judge_tail(0, 9000, Some(5000), m), Tail::Accept(9000));
    }
}
