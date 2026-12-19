//! libav writes the Dolby Vision box only for `.mp4`. This adds it to a MOV, in
//! the video sample entry.

use std::fs::OpenOptions;
use std::io::{Error, ErrorKind, Read, Result, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::Path;

/// `AVDOVIDecoderConfigurationRecord`, one byte per field.
pub(super) type Record = [u8; 9];

/// (type, whole box, payload) of each box in `range` of `data`.
fn boxes(data: &[u8], range: Range<usize>) -> Vec<([u8; 4], Range<usize>, Range<usize>)> {
    let mut out = Vec::new();
    let mut at = range.start;
    while at + 8 <= range.end {
        let size =
            u32::from_be_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]) as usize;
        if size < 8 || at + size > range.end {
            break;
        }
        let kind = [data[at + 4], data[at + 5], data[at + 6], data[at + 7]];
        out.push((kind, at..at + size, at + 8..at + size));
        at += size;
    }
    out
}

fn config_box(r: &Record) -> Vec<u8> {
    let [
        major,
        minor,
        profile,
        level,
        rpu,
        el,
        bl,
        compat,
        compression,
    ] = *r;
    let name = match profile {
        0..=7 => b"dvcC",
        8..=10 => b"dvvC",
        _ => b"dvwC",
    };
    let bits = u16::from(profile) << 9
        | u16::from(level) << 3
        | u16::from(rpu) << 2
        | u16::from(el) << 1
        | u16::from(bl);
    let mut out = 32u32.to_be_bytes().to_vec();
    out.extend_from_slice(name);
    out.extend([major, minor]);
    out.extend(bits.to_be_bytes());
    out.push(compat << 4 | compression << 2);
    out.resize(32, 0);
    out
}

/// The boxes from `trak` down to the HEVC sample entry, outermost first.
fn hevc_entry(data: &[u8], trak: (Range<usize>, Range<usize>)) -> Option<Vec<Range<usize>>> {
    let mut chain = vec![trak.0];
    let mut payload = trak.1;
    for name in [b"mdia", b"minf", b"stbl", b"stsd"] {
        let found = boxes(data, payload).into_iter().find(|b| &b.0 == name)?;
        chain.push(found.1);
        payload = found.2;
    }
    // Version, flags and entry count come before the entries.
    let entry = boxes(data, payload.start + 8..payload.end)
        .into_iter()
        .next()?;
    matches!(&entry.0, b"hvc1" | b"hev1").then(|| {
        chain.push(entry.1);
        chain
    })
}

/// A newer libav may write the box itself. 78 bytes of a video sample entry
/// come before its child boxes.
fn has_config(data: &[u8], entry: &Range<usize>) -> bool {
    boxes(data, (entry.start + 86).min(entry.end)..entry.end)
        .iter()
        .any(|b| matches!(&b.0, b"dvcC" | b"dvvC" | b"dvwC"))
}

/// `moov` with `records[n]` added to its `n`th HEVC track.
fn patched(mut moov: Vec<u8>, records: &[Option<Record>]) -> Option<Vec<u8>> {
    let mut tracks = Vec::new();
    for (kind, whole, payload) in boxes(&moov, 8..moov.len()) {
        if &kind == b"trak"
            && let Some(chain) = hevc_entry(&moov, (whole, payload))
        {
            tracks.push(chain);
        }
    }
    if tracks.len() != records.len() {
        return None;
    }
    // Last first, so that earlier offsets stay true.
    for (chain, record) in tracks.iter().zip(records).rev() {
        let Some(record) = record else { continue };
        let added = config_box(record);
        let entry = chain.last()?;
        if has_config(&moov, entry) {
            continue;
        }
        let end = entry.end;
        let outer = 0..moov.len();
        for b in std::iter::once(&outer).chain(chain) {
            let size = u32::try_from(b.len() + added.len()).ok()?;
            moov[b.start..b.start + 4].copy_from_slice(&size.to_be_bytes());
        }
        moov.splice(end..end, added);
    }
    Some(moov)
}

/// Adds the boxes to a finished file whose `moov` is last, so that no sample moves.
pub(super) fn add_records(path: &Path, records: &[Option<Record>]) -> Result<()> {
    let bad = || Error::from(ErrorKind::InvalidData);
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let len = file.metadata()?.len();
    let mut at = 0;
    while at + 8 <= len {
        let mut head = [0; 16];
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut head[..8])?;
        let mut size = u64::from(u32::from_be_bytes([head[0], head[1], head[2], head[3]]));
        if size == 1 {
            file.read_exact(&mut head[8..])?;
            size = u64::from_be_bytes(head[8..].try_into().map_err(|_| bad())?);
        }
        if size < 8 {
            break;
        }
        if &head[4..8] == b"moov" {
            if at + size != len {
                break;
            }
            let mut moov = vec![0; usize::try_from(size).map_err(|_| bad())?];
            file.seek(SeekFrom::Start(at))?;
            file.read_exact(&mut moov)?;
            let moov = patched(moov, records).ok_or_else(bad)?;
            file.seek(SeekFrom::Start(at))?;
            return file.write_all(&moov);
        }
        at = at.saturating_add(size);
    }
    Err(bad())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boxed(kind: &[u8], payload: Vec<u8>) -> Vec<u8> {
        let mut out = (payload.len() as u32 + 8).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend(payload);
        out
    }

    #[test]
    fn the_record_is_added_once() {
        let mut stsd = vec![0, 0, 0, 0, 0, 0, 0, 1];
        stsd.extend(boxed(b"hvc1", vec![0; 78]));
        let mut moov = boxed(b"stsd", stsd);
        for kind in [b"stbl", b"minf", b"mdia", b"trak", b"moov"] {
            moov = boxed(kind, moov);
        }
        let records = [Some([1, 0, 8, 6, 1, 0, 1, 4, 0])];
        let once = patched(moov.clone(), &records).unwrap();
        assert_eq!(once.len(), moov.len() + 32);
        assert_eq!(once[..4], (once.len() as u32).to_be_bytes());
        assert_eq!(patched(once.clone(), &records).unwrap(), once);
    }
}
