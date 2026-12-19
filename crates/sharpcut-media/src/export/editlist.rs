use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use super::VideoMethod;
use super::cutplan::VideoCut;
use super::index::StreamIndex;
use crate::error::MediaError;
use crate::time::Timestamp;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LeadIn {
    /// Raw stream time of the first displayed frame. Subtract it from the pts
    /// and dts of every copied stream; the muxer then hides what is negative.
    pub shift: Timestamp,
}

pub fn prepare_edit_list_part(cut: &VideoCut, v: &StreamIndex) -> LeadIn {
    let lead = match cut.method {
        VideoMethod::EditList { lead_in_frames } => lead_in_frames as usize,
        _ => 0,
    };
    let key = v.packets.get(cut.first_pos).and_then(|p| p.time());
    let mut times: Vec<i64> = (cut.first_pos..cut.end_pos.min(v.packets.len()))
        .filter(|i| !cut.drop.contains(i))
        .filter_map(|i| v.packets[i].time())
        .filter(|&t| key.is_some_and(|k| t >= k))
        .collect();
    times.sort_unstable();
    let raw = times.get(lead).copied().or(key).unwrap_or(0);
    LeadIn {
        shift: Timestamp::new(raw, v.time_base),
    }
}

/// Offsets are into `moov`.
struct Elst {
    moov_at: u64,
    moov: Vec<u8>,
    movie_scale: i32,
    /// The entry that plays media, past any empty edit.
    entry: usize,
    wide: bool,
}

fn be(data: &[u8], at: usize, len: usize) -> Result<u64, MediaError> {
    let bytes = data.get(at..at + len).ok_or(MediaError::Unsupported)?;
    Ok(bytes.iter().fold(0, |v, &b| v << 8 | b as u64))
}

/// Payload ranges of the boxes called `name` directly inside `data`.
fn boxes(data: &[u8], name: &[u8; 4]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut at = 0;
    while let Ok(size) = be(data, at, 4) {
        let (head, size) = match size {
            1 => (16, be(data, at + 8, 8).unwrap_or(0)),
            0 => (8, (data.len() - at) as u64),
            n => (8, n),
        };
        let size = usize::try_from(size).unwrap_or(usize::MAX);
        if size < head || size > data.len() - at {
            break;
        }
        if data.get(at + 4..at + 8) == Some(name) {
            out.push((at + head, at + size));
        }
        at += size;
    }
    out
}

fn child(data: &[u8], range: (usize, usize), name: &[u8; 4]) -> Result<(usize, usize), MediaError> {
    boxes(&data[range.0..range.1], name)
        .first()
        .map(|&(a, b)| (range.0 + a, range.0 + b))
        .ok_or(MediaError::Unsupported)
}

/// Position and payload of the top-level `moov`, without reading `mdat`.
fn read_moov(file: &mut File) -> Result<(u64, Vec<u8>), MediaError> {
    let io = |_| MediaError::Io;
    let len = file.metadata().map_err(io)?.len();
    let mut at = 0u64;
    while at + 8 <= len {
        let mut head = [0u8; 16];
        file.seek(SeekFrom::Start(at)).map_err(io)?;
        file.read_exact(&mut head[..8]).map_err(io)?;
        let (skip, size) = match be(&head, 0, 4)? {
            1 => {
                file.read_exact(&mut head[8..]).map_err(io)?;
                (16, be(&head, 8, 8)?)
            }
            0 => (8, len - at),
            n => (8, n),
        };
        if size < skip || size > len - at {
            break;
        }
        if &head[4..8] == b"moov" {
            let mut moov = vec![0; (size - skip) as usize];
            file.seek(SeekFrom::Start(at + skip)).map_err(io)?;
            file.read_exact(&mut moov).map_err(io)?;
            return Ok((at + skip, moov));
        }
        at += size;
    }
    Err(MediaError::Unsupported)
}

fn find_elst(file: &mut File, track: u32) -> Result<Elst, MediaError> {
    let (moov_at, moov) = read_moov(file)?;
    let mvhd = child(&moov, (0, moov.len()), b"mvhd")?;
    // Version 1 headers hold 64-bit dates before the fields read here.
    let skip = |at: usize| if moov.get(at) == Some(&1) { 20 } else { 12 };
    let movie_scale = be(&moov, mvhd.0 + skip(mvhd.0), 4)?;
    let movie_scale = i32::try_from(movie_scale).map_err(|_| MediaError::Unsupported)?;
    for (a, b) in boxes(&moov, b"trak") {
        let tkhd = child(&moov, (a, b), b"tkhd")?;
        if be(&moov, tkhd.0 + skip(tkhd.0), 4)? != u64::from(track) {
            continue;
        }
        let edts = child(&moov, (a, b), b"edts")?;
        let (at, end) = child(&moov, edts, b"elst")?;
        let wide = moov.get(at) == Some(&1);
        let width = if wide { 8 } else { 4 };
        let count = be(&moov, at + 4, 4)? as usize;
        for i in 0..count {
            let entry = at + 8 + i * (2 * width + 4);
            if entry + 2 * width + 4 > end {
                break;
            }
            let time = be(&moov, entry + width, width)?;
            let empty = if wide { u64::MAX } else { u32::MAX.into() };
            if time != empty {
                return Ok(Elst {
                    moov_at,
                    moov,
                    movie_scale,
                    entry,
                    wide,
                });
            }
        }
        break;
    }
    Err(MediaError::Unsupported)
}

fn open(path: &Path) -> Result<File, MediaError> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|_| MediaError::Io)
}

fn write_entry(
    file: &mut File,
    elst: &Elst,
    media_time: i64,
    duration: i64,
) -> Result<(), MediaError> {
    if media_time < 0 || duration < 0 {
        return Err(MediaError::Unsupported);
    }
    let mut data = Vec::with_capacity(16);
    if elst.wide {
        data.extend(duration.to_be_bytes());
        data.extend(media_time.to_be_bytes());
    } else {
        let duration = u32::try_from(duration).map_err(|_| MediaError::Unsupported)?;
        let media_time = i32::try_from(media_time).map_err(|_| MediaError::Unsupported)?;
        data.extend(duration.to_be_bytes());
        data.extend(media_time.to_be_bytes());
    }
    file.seek(SeekFrom::Start(elst.moov_at + elst.entry as u64))
        .and_then(|_| file.write_all(&data))
        .map_err(|_| MediaError::Io)
}

/// Rewrites the edit of `track` (`tkhd` id) in place. `media_time` is in the
/// track's `mdhd` timescale, `duration` in the movie's `mvhd` timescale.
pub fn patch_edit_list(
    path: &Path,
    track: u32,
    media_time: i64,
    duration: i64,
) -> Result<(), MediaError> {
    let mut file = open(path)?;
    let elst = find_elst(&mut file, track)?;
    write_entry(&mut file, &elst, media_time, duration)
}

/// Shortens the edit of `track` to `duration`, keeping its media time. The muxer
/// runs it to the last copied frame, which can be a reference past the cut.
pub fn trim_edit_list(path: &Path, track: u32, duration: Timestamp) -> Result<(), MediaError> {
    let mut file = open(path)?;
    let elst = find_elst(&mut file, track)?;
    let width = if elst.wide { 8 } else { 4 };
    let old = be(&elst.moov, elst.entry, width)?;
    let media_time = be(&elst.moov, elst.entry + width, width)?;
    // Rounded down: rounding up past the next frame's pts would show it.
    let new = i128::from(duration.pts) * i128::from(duration.tb.num) * i128::from(elst.movie_scale)
        / i128::from(duration.tb.den.max(1));
    let new = u64::try_from(new.max(0)).unwrap_or(u64::MAX).min(old);
    write_entry(&mut file, &elst, media_time as i64, new as i64)
}
