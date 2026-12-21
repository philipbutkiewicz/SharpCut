//! Makes one file's previews ahead of opening it, with the workers the timeline uses.

use super::*;

/// Blocks until the thumbnails and waveform of `path` are in `dir`, skipping what is there
/// already, on a thread it turns low priority. Returns the file's cache files; `None` when no
/// thumbnails could be made, or once cancelled.
pub fn precache(
    dir: PathBuf,
    path: &Path,
    cache_limit: u64,
    cancel: &CancelToken,
) -> Option<Vec<PathBuf>> {
    priority::lower();
    let shared = Arc::new(Shared::default());
    shared.limit.store(cache_limit, Ordering::Relaxed);
    let ctx = Ctx {
        shared,
        files: vec![FileData::new(path)],
        cache: Arc::new(PreviewCache::new(dir)),
        cancel: cancel.clone(),
        config: PreviewConfig {
            thumbnails: true,
            waveform: true,
            cache_limit,
        },
        track: None,
    };
    thumbs::run(&ctx);
    wave::run(&ctx);
    let key = lock(&ctx.files[0].key).clone();
    let root = ctx.cache.root();
    if cancel.is_cancelled() || key.is_empty() || !root.join(format!("{key}.scpreview")).exists() {
        return None;
    }
    let made = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with(&key))
        })
        .collect();
    Some(made)
}

/// Brings the cache in `dir` back under `limit`, once the workers that held it over are done.
pub fn trim(dir: PathBuf, limit: u64) {
    evict_unused(&PreviewCache::new(dir), limit);
}
