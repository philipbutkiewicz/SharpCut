//! Saved option sets in `presets.ron`.

use std::fs;
use std::io;
use std::path::Path;

use super::TranscodeOptions;
use crate::fsutil::atomic_write;

const FILE: &str = "presets.ron";

pub struct Presets;

impl Presets {
    /// A corrupt file is moved to a free `presets.ron.bad*` name so the next save does not overwrite it.
    pub fn load(dir: &Path) -> Vec<(String, TranscodeOptions)> {
        read(dir).unwrap_or_default()
    }

    pub fn save(dir: &Path, name: &str, options: &TranscodeOptions) -> io::Result<()> {
        let mut all = read(dir)?;
        match all.iter_mut().find(|(n, _)| n == name) {
            Some((_, o)) => *o = options.clone(),
            None => all.push((name.to_string(), options.clone())),
        }
        write(dir, &all)
    }

    pub fn delete(dir: &Path, name: &str) -> io::Result<()> {
        let mut all = read(dir)?;
        all.retain(|(n, _)| n != name);
        write(dir, &all)
    }
}

/// An unreadable file is an error, so that saving cannot replace it with less.
fn read(dir: &Path) -> io::Result<Vec<(String, TranscodeOptions)>> {
    let path = dir.join(FILE);
    let bytes = match fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    if let Some(all) = std::str::from_utf8(&bytes)
        .ok()
        .and_then(|t| ron::from_str(t).ok())
    {
        return Ok(all);
    }
    let mut bad = dir.join(format!("{FILE}.bad"));
    let mut n = 1;
    while bad.symlink_metadata().is_ok() {
        n += 1;
        bad = dir.join(format!("{FILE}.bad{n}"));
    }
    fs::rename(&path, bad)?;
    Ok(Vec::new())
}

fn write(dir: &Path, all: &[(String, TranscodeOptions)]) -> io::Result<()> {
    let text = ron::ser::to_string_pretty(all, ron::ser::PrettyConfig::default())
        .map_err(io::Error::other)?;
    fs::create_dir_all(dir)?;
    atomic_write(&dir.join(FILE), text.as_bytes())
}
