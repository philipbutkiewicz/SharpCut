//! "Same as source": the container a source came in, or the nearest one that can hold its streams.

use std::path::Path;

use sharpcut_media::export::Container;

use super::ClipInput;
use super::planner::StreamParams;
use super::types::{ExportRequest, StreamAction, StreamKey};
use crate::segments::ClipId;
use crate::tools::InputInfo;

pub struct Resolved {
    pub container: Container,
    /// The source's own container, when the streams do not fit it.
    pub changed_from: Option<Container>,
}

/// The container of a source file, from its extension, else from the format FFmpeg probed.
pub fn container_of_source(path: &Path, probed_format: &str) -> Option<Container> {
    let ext = sharpcut_media::remote::name(path)
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase());
    let by_ext = match ext.as_deref() {
        Some("mp4" | "m4v" | "3gp" | "3g2" | "f4v") => Some(Container::Mp4),
        Some("mov" | "qt") => Some(Container::Mov),
        Some("mkv" | "mk3d") => Some(Container::Mkv),
        Some("webm") => Some(Container::WebM),
        Some("ts") => Some(Container::MpegTs),
        Some("mts" | "m2ts") => Some(Container::M2ts),
        Some("mpg" | "mpeg" | "mpe" | "vob") => Some(Container::MpegPs),
        Some("avi") => Some(Container::Avi),
        Some("flv") => Some(Container::Flv),
        Some("wmv" | "asf") => Some(Container::Asf),
        Some("ogv" | "ogg") => Some(Container::Ogg),
        _ => None,
    };
    by_ext.or_else(|| {
        let names: Vec<&str> = probed_format.split(',').collect();
        let has = |n: &str| names.contains(&n);
        if has("matroska") {
            Some(Container::Mkv)
        } else if has("webm") {
            Some(Container::WebM)
        } else if has("mpegts") {
            Some(Container::MpegTs)
        } else if has("mov") || has("mp4") {
            Some(Container::Mp4)
        } else if has("avi") {
            Some(Container::Avi)
        } else if has("flv") {
            Some(Container::Flv)
        } else if has("asf") {
            Some(Container::Asf)
        } else if has("ogg") {
            Some(Container::Ogg)
        } else if has("mpeg") {
            Some(Container::MpegPs)
        } else {
            None
        }
    })
}

/// What to try after `wanted`, nearest first; MKV takes nearly everything.
pub(crate) fn fallbacks(wanted: Container) -> &'static [Container] {
    use Container::*;
    match wanted {
        Mp4 => &[Mov, Mkv],
        Mov => &[Mp4, Mkv],
        MpegPs => &[MpegTs, Mkv],
        M2ts => &[MpegTs, Mkv],
        MpegTs => &[M2ts, Mkv],
        Mkv => &[Mp4],
        _ => &[Mkv],
    }
}

fn kept_fit(p: &StreamParams, clip: ClipId, req: &ExportRequest, c: Container) -> bool {
    let kept = |index| {
        req.streams
            .get(&StreamKey { clip, index })
            .is_none_or(|a| *a != StreamAction::Drop)
    };
    let fits = |stream, unsupported_in: &[Container]| !kept(stream) || !unsupported_in.contains(&c);
    p.video
        .as_ref()
        .is_none_or(|v| fits(v.stream, &v.unsupported_in))
        && p.audio.iter().all(|a| fits(a.stream, &a.unsupported_in))
        && p.other.iter().all(|o| fits(o.stream, &o.unsupported_in))
}

/// Resolves against the first clip's container and the streams of every clip in `clips`.
pub fn resolve(clips: &[&ClipInput], req: &ExportRequest) -> Resolved {
    let wanted = clips
        .first()
        .and_then(|c| container_of_source(&c.path, &c.info.container));
    resolve_with(wanted, |c| {
        clips
            .iter()
            .all(|clip| kept_fit(&clip.params, clip.id, req, c))
    })
}

/// As [`resolve`], for the inputs of a tool, all of whose streams are kept.
pub fn resolve_inputs(inputs: &[InputInfo]) -> Resolved {
    let wanted = inputs
        .first()
        .and_then(|i| container_of_source(&i.path, &i.media.container));
    let params: Vec<&StreamParams> = inputs.iter().map(|i| &i.params).collect();
    resolve_params(wanted, &params)
}

/// As [`resolve_inputs`], from the source's own container and the streams alone.
pub(crate) fn resolve_params(wanted: Option<Container>, params: &[&StreamParams]) -> Resolved {
    let fits = |p: &StreamParams, c| {
        let all = |u: &[Container]| !u.contains(&c);
        p.video.as_ref().is_none_or(|v| all(&v.unsupported_in))
            && p.audio.iter().all(|a| all(&a.unsupported_in))
            && p.other.iter().all(|o| all(&o.unsupported_in))
    };
    resolve_with(wanted, |c| params.iter().all(|p| fits(p, c)))
}

fn resolve_with(wanted: Option<Container>, fits: impl Fn(Container) -> bool) -> Resolved {
    let Some(wanted) = wanted else {
        return Resolved {
            container: Container::Mkv,
            changed_from: None,
        };
    };
    if fits(wanted) {
        return Resolved {
            container: wanted,
            changed_from: None,
        };
    }
    let used = fallbacks(wanted)
        .iter()
        .copied()
        .find(|&c| fits(c))
        .unwrap_or(Container::Mkv);
    Resolved {
        container: used,
        changed_from: Some(wanted),
    }
}
