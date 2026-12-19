use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

const MAGIC_V2: &[u8; 10] = b"SCPREVIEW2";
const MAGIC_V3: &[u8; 10] = b"SCPREVIEW3";
const HEADER_V2: usize = 32 * 1024;
const HEADER_V3: usize = 64 * 1024;
const SEP: u8 = 0x1E;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScPreview {
    pub frames_per_minute: u32,
    pub frames: Vec<Vec<u8>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewError {
    BadMagic,
    BadHeader,
    Truncated,
    HeaderTooLarge { frames: usize },
    InvalidFramesPerMinute,
    Io(ErrorKind),
}

impl From<std::io::Error> for PreviewError {
    fn from(e: std::io::Error) -> Self {
        PreviewError::Io(e.kind())
    }
}

fn parse_decimal(field: &[u8]) -> Result<u64, PreviewError> {
    if field.is_empty() || !field.iter().all(u8::is_ascii_digit) {
        return Err(PreviewError::BadHeader);
    }
    std::str::from_utf8(field)
        .ok()
        .and_then(|s| s.parse().ok())
        .ok_or(PreviewError::BadHeader)
}

fn digits(n: u64) -> usize {
    n.checked_ilog10().map_or(1, |l| l as usize + 1)
}

fn header_len(frames_per_minute: u32, frames: usize, frame_len_digits: usize) -> usize {
    (MAGIC_V3.len() + 1)
        .saturating_add(digits(frames_per_minute.into()) + 1)
        .saturating_add(frames.saturating_mul(frame_len_digits.saturating_add(1)))
}

impl ScPreview {
    pub fn read(path: &Path) -> Result<ScPreview, PreviewError> {
        let mut file = File::open(path)?;
        let file_len = file.metadata()?.len();

        let mut magic = [0u8; 10];
        file.read_exact(&mut magic).map_err(|e| match e.kind() {
            ErrorKind::UnexpectedEof => PreviewError::BadMagic,
            k => PreviewError::Io(k),
        })?;
        let header_size = if &magic == MAGIC_V3 {
            HEADER_V3
        } else if &magic == MAGIC_V2 {
            HEADER_V2
        } else {
            return Err(PreviewError::BadMagic);
        };

        let mut header = magic.to_vec();
        (&mut file)
            .take((header_size - header.len()) as u64)
            .read_to_end(&mut header)?;

        // Trailing NULs then all trailing separators are dropped, as the reference reader does
        let end = header.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
        let mut content = &header[..end];
        while let [rest @ .., SEP] = content {
            content = rest;
        }
        let mut fields = content.split(|&b| b == SEP).skip(1);

        let fpm = parse_decimal(fields.next().ok_or(PreviewError::BadHeader)?)?;
        let frames_per_minute = u32::try_from(fpm)
            .ok()
            .filter(|&f| f >= 1)
            .ok_or(PreviewError::BadHeader)?;

        let mut remaining = file_len.saturating_sub(header_size as u64);
        let mut frames = Vec::new();
        for field in fields {
            let len = parse_decimal(field)?;
            // Checked against the file before allocating: a hostile length must not reserve memory
            if len > remaining {
                return Err(PreviewError::Truncated);
            }
            remaining -= len;
            let mut frame = vec![0u8; len as usize];
            file.read_exact(&mut frame).map_err(|e| match e.kind() {
                ErrorKind::UnexpectedEof => PreviewError::Truncated,
                k => PreviewError::Io(k),
            })?;
            frames.push(frame);
        }
        Ok(ScPreview {
            frames_per_minute,
            frames,
        })
    }

    pub fn write(&self, path: &Path) -> Result<(), PreviewError> {
        if self.frames_per_minute == 0 {
            return Err(PreviewError::InvalidFramesPerMinute);
        }
        let mut header = Vec::new();
        header.extend_from_slice(MAGIC_V3);
        header.push(SEP);
        header.extend_from_slice(self.frames_per_minute.to_string().as_bytes());
        header.push(SEP);
        for frame in &self.frames {
            header.extend_from_slice(frame.len().to_string().as_bytes());
            header.push(SEP);
            if header.len() > HEADER_V3 {
                return Err(PreviewError::HeaderTooLarge {
                    frames: self.frames.len(),
                });
            }
        }
        header.resize(HEADER_V3, 0);

        let mut part = path.as_os_str().to_owned();
        part.push(".part");
        let part = PathBuf::from(part);

        let result = (|| -> std::io::Result<()> {
            let mut out = File::create(&part)?;
            out.write_all(&header)?;
            for frame in &self.frames {
                out.write_all(frame)?;
            }
            out.flush()?;
            drop(out);
            fs::rename(&part, path)
        })();
        if let Err(e) = result {
            let _ = fs::remove_file(&part);
            return Err(e.into());
        }
        Ok(())
    }

    pub fn frame_time_secs(&self, index: usize) -> f64 {
        index as f64 * 60.0 / f64::from(self.frames_per_minute)
    }
}

/// `frame_len_digits` must be the maximum digit count of any frame length: an underestimate
/// makes a later `write` fail with `HeaderTooLarge`.
pub fn choose_frames_per_minute(
    requested: u32,
    duration_secs: f64,
    frame_len_digits: usize,
) -> u32 {
    let fits = |fpm: u32| {
        let frames = (duration_secs / 60.0 * f64::from(fpm)).round().max(0.0) as usize;
        header_len(fpm, frames, frame_len_digits) <= HEADER_V3
    };
    let (mut lo, mut hi) = (1u32, requested.max(1));
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if fits(mid) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    lo
}
