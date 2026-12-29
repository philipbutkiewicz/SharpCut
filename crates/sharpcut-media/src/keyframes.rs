use std::path::Path;

use ff::media::Type;
use ffmpeg_next as ff;

use crate::error::MediaError;
use crate::probe::{open, rational, read_packet};
use crate::time::Timestamp;

#[derive(Clone, Debug)]
pub struct KeyframeIndex {
    pub keyframes: Vec<Timestamp>,
    /// A cut of 2 s or less with a clean EOF, or in a container without stream duration (MKV, TS),
    /// is not detected.
    pub complete: bool,
}

impl KeyframeIndex {
    pub fn at_or_before(&self, t: Timestamp) -> Option<Timestamp> {
        let n = self.keyframes.partition_point(|k| *k <= t);
        n.checked_sub(1).map(|i| self.keyframes[i])
    }

    pub fn next_after(&self, t: Timestamp) -> Option<Timestamp> {
        let n = self.keyframes.partition_point(|k| *k <= t);
        self.keyframes.get(n).copied()
    }
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IncompleteSignal {
    DemuxerError,
    ShortTail,
}

pub(crate) const MAX_CONSECUTIVE_ERRORS: u32 = 8;

pub fn scan_keyframes(path: &Path) -> Result<KeyframeIndex, MediaError> {
    scan_keyframes_diagnostic(path).map(|(idx, _)| idx)
}

#[doc(hidden)]
pub fn scan_keyframes_diagnostic(
    path: &Path,
) -> Result<(KeyframeIndex, Option<IncompleteSignal>), MediaError> {
    let mut ctx = open(path)?;
    let (index, tb, duration) = {
        let s = ctx
            .streams()
            .best(Type::Video)
            .ok_or(MediaError::NoStreams)?;
        (s.index(), rational(s.time_base()), s.duration())
    };

    let mut keyframes = Vec::new();
    let mut last_end: Option<i64> = None;
    let mut complete = true;
    let mut signal = None;
    let mut errors = 0u32;
    let mut packet = ff::Packet::empty();
    loop {
        match read_packet(&mut packet, &mut ctx) {
            Ok(()) => {
                errors = 0;
                if packet.stream() != index {
                    continue;
                }
                if packet.is_key()
                    && !packet.is_corrupt()
                    && let Some(pts) = packet.pts().or(packet.dts())
                {
                    keyframes.push(Timestamp::new(pts, tb));
                }
                if let Some(t) = packet.dts().or(packet.pts()) {
                    last_end = Some(t.saturating_add(packet.duration().max(0)));
                }
            }
            Err(ff::Error::Eof) => break,
            Err(ff::Error::InvalidData) => {
                complete = false;
                signal = Some(IncompleteSignal::DemuxerError);
                errors += 1;
                if errors >= MAX_CONSECUTIVE_ERRORS {
                    break;
                }
            }
            Err(_) => {
                complete = false;
                signal = Some(IncompleteSignal::DemuxerError);
                break;
            }
        }
    }

    // A cut MP4 can hit a clean EOF; compare against the claimed duration.
    if complete
        && duration > 0
        && tb.num > 0
        && tb.den > 0
        && let Some(end) = last_end
    {
        let slack = 2 * tb.den as i64 / tb.num as i64;
        let start = ctx
            .stream(index)
            .map(|s| s.start_time())
            .unwrap_or(0)
            .max(0);
        if end.saturating_add(slack) < start.saturating_add(duration) {
            complete = false;
            signal = Some(IncompleteSignal::ShortTail);
        }
    }

    keyframes.sort();
    keyframes.dedup();
    Ok((
        KeyframeIndex {
            keyframes,
            complete,
        },
        signal,
    ))
}
