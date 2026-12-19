//! `.scwave`: audio peaks at several resolutions. All integers little-endian.
//!
//! | Offset | Size | Field |
//! | --- | --- | --- |
//! | 0 | 8 | magic `SCWAVE\x1a\0` |
//! | 8 | 2 | version, 1 |
//! | 10 | 2 | channel count of the peaks (this writer stores 1, the envelope of all) |
//! | 12 | 4 | sample rate of the source audio |
//! | 16 | 4 | peaks per second of level 0 |
//! | 20 | 4 | level count |
//! | 24 | 4 each | bins in each level; level n covers 16^n level 0 bins per bin |
//! | | 2 per bin and channel | levels in order, `min i8, max i8`, channels interleaved |
//!
//! `min > max` marks a bin that has not been computed.

use std::fs;
use std::io::{ErrorKind, Read};
use std::path::Path;

use crate::PreviewError;

const MAGIC: &[u8; 8] = b"SCWAVE\x1a\0";
const VERSION: u16 = 1;
const FACTOR: usize = 16;
const MAX_LEVELS: u32 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Peak {
    pub min: i8,
    pub max: i8,
}

impl Peak {
    const NONE: Peak = Peak {
        min: i8::MAX,
        max: i8::MIN,
    };

    fn union(self, o: Peak) -> Peak {
        Peak {
            min: self.min.min(o.min),
            max: self.max.max(o.max),
        }
    }

    fn known(self) -> bool {
        self.min <= self.max
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Waveform {
    sample_rate: u32,
    peaks_per_second: u32,
    levels: Vec<Vec<Peak>>,
}

fn level_lens(bins: usize) -> Vec<usize> {
    let mut lens = vec![bins];
    while *lens.last().expect("not empty") > FACTOR && lens.len() < MAX_LEVELS as usize {
        lens.push(lens.last().expect("not empty").div_ceil(FACTOR));
    }
    lens
}

impl Waveform {
    pub fn new(sample_rate: u32, peaks_per_second: u32, bins: usize) -> Waveform {
        Waveform {
            sample_rate,
            peaks_per_second,
            levels: level_lens(bins)
                .into_iter()
                .map(|n| vec![Peak::NONE; n])
                .collect(),
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn peaks_per_second(&self) -> u32 {
        self.peaks_per_second
    }

    /// Level 0 bins.
    pub fn len(&self) -> usize {
        self.levels[0].len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn levels(&self) -> usize {
        self.levels.len()
    }

    pub fn has(&self, bin: usize) -> bool {
        self.levels[0].get(bin).is_some_and(|p| p.known())
    }

    /// Widens the bin, and the coarser bins above it, to include `peak`.
    pub fn add(&mut self, mut bin: usize, peak: Peak) {
        if bin >= self.len() {
            return;
        }
        for level in &mut self.levels {
            level[bin] = level[bin].union(peak);
            bin /= FACTOR;
        }
    }

    /// The envelope of bins `from..to`; `None` when none of them is computed.
    pub fn range(&self, from: usize, to: usize) -> Option<Peak> {
        let (mut from, mut to) = (from, to.min(self.len()));
        let mut all = Peak::NONE;
        for (n, level) in self.levels.iter().enumerate() {
            let top = n + 1 == self.levels.len();
            while from < to && (top || from % FACTOR != 0) {
                all = all.union(level[from]);
                from += 1;
            }
            while from < to && to % FACTOR != 0 {
                to -= 1;
                all = all.union(level[to]);
            }
            from /= FACTOR;
            to /= FACTOR;
        }
        all.known().then_some(all)
    }

    pub fn read(path: &Path) -> Result<Waveform, PreviewError> {
        let mut file = fs::File::open(path)?;
        let file_len = file.metadata()?.len();
        let mut bytes = |n: usize| -> Result<Vec<u8>, PreviewError> {
            // Checked against the file first: a hostile count must not reserve memory.
            if n as u64 > file_len {
                return Err(PreviewError::Truncated);
            }
            let mut v = vec![0; n];
            file.read_exact(&mut v).map_err(|e| match e.kind() {
                ErrorKind::UnexpectedEof => PreviewError::Truncated,
                k => PreviewError::Io(k),
            })?;
            Ok(v)
        };
        let u16_at = |v: &[u8], i: usize| u16::from_le_bytes([v[i], v[i + 1]]);
        let u32_at = |v: &[u8], i: usize| u32::from_le_bytes([v[i], v[i + 1], v[i + 2], v[i + 3]]);

        if bytes(8).map_err(|_| PreviewError::BadMagic)? != MAGIC {
            return Err(PreviewError::BadMagic);
        }
        let head = bytes(16)?;
        let channels = usize::from(u16_at(&head, 2));
        let sample_rate = u32_at(&head, 4);
        let peaks_per_second = u32_at(&head, 8);
        let count = u32_at(&head, 12);
        if u16_at(&head, 0) != VERSION
            || channels == 0
            || peaks_per_second == 0
            || count == 0
            || count > MAX_LEVELS
        {
            return Err(PreviewError::BadHeader);
        }
        let table = bytes(count as usize * 4)?;
        let lens: Vec<usize> = (0..count as usize)
            .map(|i| u32_at(&table, i * 4) as usize)
            .collect();
        let mut levels = Vec::new();
        for &len in &lens {
            let raw = bytes(len.saturating_mul(channels * 2))?;
            levels.push(
                raw.chunks_exact(channels * 2)
                    .map(|bin| {
                        bin.as_chunks::<2>().0.iter().fold(Peak::NONE, |a, p| {
                            a.union(Peak {
                                min: p[0] as i8,
                                max: p[1] as i8,
                            })
                        })
                    })
                    .collect::<Vec<_>>(),
            );
        }
        if level_lens(lens[0]) != lens {
            return Err(PreviewError::BadHeader);
        }
        Ok(Waveform {
            sample_rate,
            peaks_per_second,
            levels,
        })
    }

    pub fn write(&self, path: &Path) -> Result<(), PreviewError> {
        let mut out = MAGIC.to_vec();
        out.extend(VERSION.to_le_bytes());
        out.extend(1u16.to_le_bytes());
        out.extend(self.sample_rate.to_le_bytes());
        out.extend(self.peaks_per_second.to_le_bytes());
        out.extend((self.levels.len() as u32).to_le_bytes());
        for l in &self.levels {
            out.extend((l.len() as u32).to_le_bytes());
        }
        for p in self.levels.iter().flatten() {
            out.extend([p.min as u8, p.max as u8]);
        }
        let mut part = path.as_os_str().to_owned();
        part.push(".part");
        let result = fs::write(&part, out).and_then(|()| fs::rename(&part, path));
        if let Err(e) = result {
            let _ = fs::remove_file(&part);
            return Err(e.into());
        }
        Ok(())
    }
}
