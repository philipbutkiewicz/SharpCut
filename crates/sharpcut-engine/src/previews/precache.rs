use super::*;

pub(super) fn ctx(dir: PathBuf, path: &Path, cache_limit: u64, cancel: &CancelToken) -> Ctx {
    let shared = Arc::new(Shared::default());
    shared.limit.store(cache_limit, Ordering::Relaxed);
    Ctx {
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
        spread_first: 0,
    }
}

pub fn precache(
    dir: PathBuf,
    path: &Path,
    cache_limit: u64,
    cancel: &CancelToken,
) -> Option<Vec<PathBuf>> {
    priority::lower();
    let ctx = ctx(dir, path, cache_limit, cancel);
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

pub fn trim(dir: PathBuf, limit: u64) {
    evict_unused(&PreviewCache::new(dir), limit);
}
