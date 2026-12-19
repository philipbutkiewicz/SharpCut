use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use super::Candidate;

/// The folder and name stem for a run's list: the first output's.
pub fn list_target(outputs: &[PathBuf]) -> Option<(PathBuf, String)> {
    let first = outputs.first()?;
    let stem = first.file_stem()?.to_string_lossy().into_owned();
    let dir = first.parent().filter(|p| !p.as_os_str().is_empty());
    Some((dir.unwrap_or(Path::new(".")).to_path_buf(), stem))
}

/// `<stem>-delete-list.txt`, numbered when taken; one absolute path per line.
pub fn write_list(candidates: &[Candidate], dir: &Path, stem: &str) -> io::Result<PathBuf> {
    let mut text = String::new();
    for c in candidates {
        let abs = std::path::absolute(&c.path)?;
        let line = abs.to_str().ok_or(io::ErrorKind::InvalidData)?;
        text.push_str(line);
        text.push('\n');
    }
    for n in 1u32.. {
        let name = match n {
            1 => format!("{stem}-delete-list.txt"),
            n => format!("{stem}-delete-list ({n}).txt"),
        };
        let path = dir.join(name);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                let written = file
                    .write_all(text.as_bytes())
                    .and_then(|()| file.sync_all());
                if let Err(e) = written {
                    drop(file);
                    let _ = std::fs::remove_file(&path);
                    return Err(e);
                }
                return Ok(path);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}
