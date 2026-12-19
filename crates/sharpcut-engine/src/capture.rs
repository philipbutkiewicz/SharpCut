//! Saving the frame at the playhead as an image file.

use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use sharpcut_media::remote;
use sharpcut_media::{ImageFormat, Timestamp, capture_at};

use crate::export::types::OutputLocation;
use crate::fs_profile::FsProfile;
use crate::messages::MessageKey;
use crate::naming::sanitise;
use crate::settings::ExportSettings;

pub struct CaptureJob {
    pub source: PathBuf,
    /// From the start of the source.
    pub at: Timestamp,
    pub format: ImageFormat,
    pub dir: PathBuf,
}

/// Next to the source, or the export working folder as set. An address, or an unset working folder, has the pictures folder.
pub fn output_dir(source: &Path, export: &ExportSettings) -> PathBuf {
    let next_to = || {
        source
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
    };
    let fallback = || {
        dirs::picture_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."))
    };
    if remote::is_remote(source) {
        return export.working_folder.clone().unwrap_or_else(fallback);
    }
    match export.location {
        OutputLocation::WorkingFolder => export.working_folder.clone().or_else(next_to),
        OutputLocation::NextToSource => next_to(),
    }
    .unwrap_or_else(|| PathBuf::from("."))
}

fn timecode(t: Timestamp) -> String {
    let ms = (t.to_seconds().max(0.0) * 1000.0).round() as u64;
    format!(
        "{:02}-{:02}-{:02}.{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

/// `<video>-<hh-mm-ss.mmm>.<ext>`
pub fn file_name(source: &Path, shown: Timestamp, format: ImageFormat) -> String {
    let named = remote::name(source);
    let stem = named
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "frame".into());
    let raw = format!("{stem}-{}.{}", timecode(shown), format.extension());
    sanitise(&raw, &FsProfile::strictest())
}

/// Creates the file, numbering the name (`-2`, `-3`) while it is taken. Nothing is ever replaced.
fn create_new(dir: &Path, name: &str) -> std::io::Result<(std::fs::File, PathBuf)> {
    let path = Path::new(name);
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let ext = path.extension().map(|e| e.to_string_lossy());
    for n in 1u32.. {
        let candidate = match (n, &ext) {
            (1, _) => name.to_string(),
            (n, Some(e)) => format!("{stem}-{n}.{e}"),
            (n, None) => format!("{stem}-{n}"),
        };
        let target = dir.join(candidate);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
        {
            Ok(f) => return Ok((f, target)),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    unreachable!("an unused name")
}

pub fn capture(job: &CaptureJob) -> Result<PathBuf, MessageKey> {
    let _hold = remote::is_remote(&job.source).then(|| remote::retain(&job.source));
    let picture = capture_at(&job.source, job.at).map_err(|_| MessageKey::CaptureFailed)?;
    let bytes = picture
        .encode(job.format)
        .map_err(|_| MessageKey::CaptureFailed)?;
    std::fs::create_dir_all(&job.dir).map_err(|_| MessageKey::CaptureNotWritten)?;
    let name = file_name(&job.source, job.at, job.format);
    let (mut file, path) =
        create_new(&job.dir, &name).map_err(|_| MessageKey::CaptureNotWritten)?;
    let written = file.write_all(&bytes).and_then(|()| file.sync_all());
    drop(file);
    if let Err(e) = written {
        let _ = std::fs::remove_file(&path);
        return Err(if e.kind() == ErrorKind::StorageFull {
            MessageKey::ExportDiskFull
        } else {
            MessageKey::CaptureNotWritten
        });
    }
    Ok(path)
}
