//! Installed models: one folder each under the store.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::manifest::Manifest;
use crate::session::{Accel, Detector};
use crate::{MANIFEST_FILE, MODEL_FILE, MlError};

const EXCLUDED: &str = "excluded.txt";

#[derive(Debug)]
pub struct ModelEntry {
    pub id: String,
    pub manifest: Result<Manifest, MlError>,
    pub bytes: u64,
}

#[derive(Clone, Debug)]
pub struct ModelStore {
    dir: PathBuf,
}

pub(crate) fn hex(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02x}")).collect()
}

fn digest(path: &Path) -> Result<String, MlError> {
    let mut file = fs::File::open(path)?;
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = vec![0; 1 << 16];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            return Ok(hex(hash.finish().as_ref()));
        }
        hash.update(&buf[..n]);
    }
}

/// A folder in the store that is removed unless kept. Its name starts with a
/// dot, which `list` skips.
pub(crate) struct Staging(pub PathBuf);

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Windows reports a folder held by another process as a sharing violation
/// (os error 32) as well as access denied.
fn held(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::PermissionDenied
        || (cfg!(windows) && e.raw_os_error() == Some(32))
}

/// Suspected, not confirmed: Windows refuses to rename or remove a folder for a moment while a
/// scanner or indexer has a file in it open. Retries for about a second, then gives up.
fn settle(mut rename: impl FnMut() -> std::io::Result<()>) -> std::io::Result<()> {
    let mut tries = 0;
    loop {
        match rename() {
            Err(e) if held(&e) && tries < 20 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            other => return other,
        }
    }
}

impl ModelStore {
    pub fn new(dir: PathBuf) -> ModelStore {
        ModelStore { dir }
    }

    pub(crate) fn staging(&self) -> Result<Staging, MlError> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = self
            .dir
            .join(format!(".staging-{}-{n}", std::process::id()));
        fs::create_dir_all(&path)?;
        Ok(Staging(path))
    }

    /// The folder of an installed model. Only a direct child of the store.
    pub fn path(&self, id: &str) -> Result<PathBuf, MlError> {
        let plain = !id.is_empty() && !id.starts_with('.') && !id.contains(['/', '\\', ':']);
        let path = self.dir.join(id);
        if plain && path.is_dir() {
            Ok(path)
        } else {
            Err(MlError::NotFound)
        }
    }

    pub fn list(&self) -> Vec<ModelEntry> {
        let Ok(dir) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut out: Vec<ModelEntry> = dir
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .filter_map(|e| {
                let id = e.file_name().into_string().ok()?;
                if id.starts_with('.') {
                    return None;
                }
                Some(ModelEntry {
                    manifest: Manifest::read(&e.path().join(MANIFEST_FILE)),
                    bytes: fs::metadata(e.path().join(MODEL_FILE)).map_or(0, |m| m.len()),
                    id,
                })
            })
            .collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    /// `source` is the model folder or either of its two files.
    pub fn import(&self, source: &Path) -> Result<String, MlError> {
        let folder = if source.is_dir() {
            source
        } else {
            source.parent().ok_or(MlError::NotFound)?
        };
        let mut manifest = Manifest::read(&folder.join(MANIFEST_FILE))?;
        let id = manifest.id();
        if self.dir.join(&id).exists() {
            return Err(MlError::Exists);
        }
        let staging = self.staging()?;
        let model = staging.0.join(MODEL_FILE);
        fs::copy(folder.join(MODEL_FILE), &model)?;
        let found = digest(&model)?;
        match &manifest.sha256 {
            Some(wanted) if !wanted.eq_ignore_ascii_case(&found) => return Err(MlError::Digest),
            Some(_) => {}
            None => manifest.sha256 = Some(found),
        }
        Detector::open(&model, manifest.clone(), Accel::Cpu)?;
        fs::write(staging.0.join(MANIFEST_FILE), manifest.to_toml()?)?;
        settle(|| fs::rename(&staging.0, self.dir.join(&id)))?;
        Ok(id)
    }

    /// Adds a bare `.onnx` file described by `manifest`. A taken name gets a
    /// numbered folder.
    pub fn install(&self, model: &Path, mut manifest: Manifest) -> Result<String, MlError> {
        manifest.check().map_err(|e| MlError::Manifest(e.into()))?;
        let base = manifest.id();
        let mut id = base.clone();
        let mut n = 1;
        while self.dir.join(&id).exists() {
            n += 1;
            id = format!("{base}-{n}");
        }
        let staging = self.staging()?;
        let copy = staging.0.join(MODEL_FILE);
        fs::copy(model, &copy)?;
        manifest.sha256 = Some(digest(&copy)?);
        Detector::open(&copy, manifest.clone(), Accel::Cpu)?;
        fs::write(staging.0.join(MANIFEST_FILE), manifest.to_toml()?)?;
        settle(|| fs::rename(&staging.0, self.dir.join(&id)))?;
        Ok(id)
    }

    /// Rewrites a model's manifest if the model runs with it. The folder, and so
    /// the id, stays.
    pub fn update(&self, id: &str, manifest: Manifest) -> Result<(), MlError> {
        manifest.check().map_err(|e| MlError::Manifest(e.into()))?;
        let folder = self.path(id)?;
        Detector::open(&folder.join(MODEL_FILE), manifest.clone(), Accel::Cpu)?;
        let part = folder.join(".manifest.part");
        fs::write(&part, manifest.to_toml()?)?;
        fs::rename(&part, folder.join(MANIFEST_FILE))?;
        Ok(())
    }

    /// Class names the user does not want looked for.
    pub fn excluded(&self, id: &str) -> Vec<String> {
        let read = self.path(id).map(|p| fs::read_to_string(p.join(EXCLUDED)));
        read.ok()
            .and_then(Result::ok)
            .map_or_else(Vec::new, |t| t.lines().map(Into::into).collect())
    }

    pub fn set_excluded(&self, id: &str, names: &[String]) -> Result<(), MlError> {
        let file = self.path(id)?.join(EXCLUDED);
        if names.is_empty() {
            match fs::remove_file(file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
                _ => Ok(()),
            }
        } else {
            fs::write(file, names.join("\n"))?;
            Ok(())
        }
    }

    pub fn remove(&self, id: &str) -> Result<(), MlError> {
        let folder = self.path(id)?;
        settle(|| fs::remove_dir_all(&folder))?;
        Ok(())
    }

    /// Checks the manifest and digest, then loads the model and runs it once.
    pub fn verify(&self, id: &str) -> Result<(), MlError> {
        let folder = self.path(id)?;
        let manifest = Manifest::read(&folder.join(MANIFEST_FILE))?;
        let model = folder.join(MODEL_FILE);
        if let Some(wanted) = &manifest.sha256
            && !wanted.eq_ignore_ascii_case(&digest(&model)?)
        {
            return Err(MlError::Digest);
        }
        Detector::open(&model, manifest, Accel::Cpu).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Error, ErrorKind};

    #[test]
    fn a_folder_held_open_for_a_moment_is_renamed_after() {
        let mut refused = 3;
        let result = super::settle(|| match refused {
            0 => Ok(()),
            _ => {
                refused -= 1;
                Err(Error::from(ErrorKind::PermissionDenied))
            }
        });
        assert!(result.is_ok());
    }

    #[test]
    fn a_folder_that_stays_refused_fails_after_the_bound() {
        let mut calls = 0;
        let started = std::time::Instant::now();
        let result = super::settle(|| {
            calls += 1;
            Err(Error::from(ErrorKind::PermissionDenied))
        });
        assert_eq!(result.unwrap_err().kind(), ErrorKind::PermissionDenied);
        assert_eq!(calls, 21);
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn another_failure_is_not_retried() {
        let mut calls = 0;
        let result = super::settle(|| {
            calls += 1;
            Err(Error::from(ErrorKind::NotFound))
        });
        assert!(result.is_err());
        assert_eq!(calls, 1);
    }
}
