//! LosslessCut projects found beside a video that has no project of its own.

use super::*;
use crate::import::{find_llc, list_llc, read_llc};

/// The `.llc` of each video that has one and no `.sharpcut`.
pub(super) fn find<'a>(videos: impl Iterator<Item = &'a Path>) -> HashMap<PathBuf, PathBuf> {
    let mut listings: HashMap<&Path, Vec<PathBuf>> = HashMap::new();
    let mut found = HashMap::new();
    for video in videos.filter(|v| !remote::is_remote(v)) {
        let Some(dir) = video.parent() else {
            continue;
        };
        let listing = listings.entry(dir).or_insert_with(|| list_llc(dir));
        if let Some(llc) = find_llc(video, listing)
            && !project_candidates(video).any(|p| p.exists())
        {
            found.insert(video.to_path_buf(), llc);
        }
    }
    found
}

/// The segments of `llc` that fit `clip`, empty when it has none or cannot be used.
pub(super) fn segments(
    llc: &Path,
    video: &Path,
    clip: &ClipInfo,
    notices: &mut Vec<MessageKey>,
) -> Vec<Segment> {
    let name = llc
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let probe = MediaProbe {
        duration: clip.duration,
        time_base: clip.frames.tb,
        frames: clip.frames.clone(),
    };
    let Some(imported) = read_llc(llc, video, &probe) else {
        notices.push(MessageKey::LlcUnusable { name });
        return Vec::new();
    };
    let mut project = imported.project;
    for s in &mut project.segments {
        s.clip = clip.id;
    }
    let mut editor = Editor::with_clips(vec![ClipInfo {
        frames: probe.frames,
        ..clip.clone()
    }]);
    let rejected = project.apply_to(&mut editor).len();
    let dropped = imported
        .notices
        .iter()
        .filter(|n| matches!(n, ImportNotice::SegmentDropped { .. }))
        .count()
        + rejected;
    let segments = editor.segments().to_vec();
    if !segments.is_empty() {
        notices.push(MessageKey::LlcImported { name });
        if dropped > 0 {
            notices.push(MessageKey::SessionSegmentsSkipped { count: dropped });
        }
    } else if dropped > 0 {
        notices.push(MessageKey::LlcUnusable { name });
    }
    segments
}

impl Controller {
    pub(super) fn notify(&self, keys: Vec<MessageKey>) {
        for k in keys {
            self.emit(SessionEvent::Player(Event::Notice(k)));
        }
    }
}
