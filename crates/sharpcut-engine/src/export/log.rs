//! The plain English `<output>.log` written next to an exported file.

use sharpcut_media::remote;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use sharpcut_media::export::{CutMode, SnapMode, StreamType, VideoMethod};
use sharpcut_media::transcode::AudioTarget;
use sharpcut_media::{Rational, Timestamp};

use super::outputs::OutputSet;
use super::types::*;
use crate::messages::MessageKey;

/// First line of every log: a file without it is never replaced.
const MARKER: &str = "SharpCut export log\n";

pub(super) fn write(
    plan: &ExportPlan,
    options: &LogOptions,
    output: &OutputPlan,
    result: &OutputResult,
    outcome: &Outcome,
) -> io::Result<()> {
    let text = render(plan, options, output, result, outcome);
    let mut name = result.path.file_name().unwrap_or_default().to_os_string();
    name.push(".log");
    let planned = result.path.with_file_name(name);
    let mut files = OutputSet::new();
    let part = files.part_path(&planned)?;
    fs::write(&part, text)?;
    let file = result
        .path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    for n in 0..1000 {
        let path: PathBuf = match n {
            0 => planned.clone(),
            _ => planned.with_file_name(format!("{file} ({n}).log")),
        };
        if plan.protected.contains(&path) {
            continue;
        }
        let ours = is_ours(&path);
        match files.commit_to(&planned, &path, ours) {
            Ok(()) => return Ok(()),
            Err(e) if !ours && e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::from(io::ErrorKind::AlreadyExists))
}

fn is_ours(path: &Path) -> bool {
    // Not followed: a link may lead anywhere.
    if !fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) {
        return false;
    }
    let mut head = [0; MARKER.len()];
    fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut head))
        .is_ok_and(|()| head == MARKER.as_bytes())
}

/// Without the `\\?\` prefix that canonical Windows paths carry.
fn shown(path: &Path) -> String {
    if remote::is_remote(path) {
        return remote::display_url(path);
    }
    let s = path.display().to_string();
    match (s.strip_prefix(r"\\?\UNC\"), s.strip_prefix(r"\\?\")) {
        (Some(share), _) => format!(r"\\{share}"),
        (None, Some(local)) => local.to_string(),
        (None, None) => s,
    }
}

pub(super) enum Outcome {
    Done,
    Cancelled,
    Failed(MessageKey),
}

fn english(key: &MessageKey) -> String {
    key.args()
        .into_iter()
        .fold(key.msgid().to_string(), |s, (k, v)| {
            s.replace(&format!("{{{k}}}"), &v)
        })
}

fn render(
    plan: &ExportPlan,
    options: &LogOptions,
    output: &OutputPlan,
    result: &OutputResult,
    outcome: &Outcome,
) -> String {
    let mut s = MARKER.to_string();
    // Writing into a String cannot fail.
    macro_rules! line {
        ($($t:tt)*) => {
            let _ = writeln!(s, $($t)*);
        };
    }
    line!("SharpCut {}", env!("CARGO_PKG_VERSION"));
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    line!("Date: {}", utc(now));
    let name = result.path.file_name().unwrap_or_default();
    line!("Output: {}", name.to_string_lossy());
    let mut clips = Vec::new();
    for part in &output.parts {
        if !clips.contains(&part.clip) {
            clips.push(part.clip);
        }
    }
    for source in clips
        .iter()
        .filter_map(|c| plan.sources.iter().find(|s| s.clip == *c))
    {
        line!("Source: {}", shown(&source.path));
    }
    let mode = match plan.mode {
        ExportMode::Separate => "separate",
        ExportMode::Merge => "merge",
    };
    line!("Mode: {mode}");
    if let Some(o) = &plan.reencode {
        line!("Cut mode: exact, re-encoded");
        let audio = match o.audio {
            AudioTarget::Copy => "copy",
            AudioTarget::Drop => "removed",
            AudioTarget::Encode { .. } => "re-encoded",
        };
        line!("Audio: {audio}");
    } else {
        let cut_mode = match options.cut_mode {
            CutMode::Keyframe => "keyframe",
            CutMode::Exact => "exact",
        };
        line!("Cut mode: {cut_mode}");
        let snap = match options.snap {
            SnapMode::Nearest => "nearest",
            SnapMode::Before => "before",
            SnapMode::After => "after",
        };
        line!("Snap: {snap}");
    }
    line!("Container: {}", plan.container.ext().to_uppercase());
    for warning in &plan.warnings {
        line!("Warning: {}", english(warning));
    }

    for part in &output.parts {
        line!("");
        line!("Segment: {}", part.title);
        line!(
            "  Requested: {} - {}",
            time(part.requested_start),
            time(part.end)
        );
        let end = part.cut.display_end;
        line!("  Actual: {} - {}", time(part.actual_start), time(end));
        let moved: Vec<String> = [
            ("start", ms(part.actual_start) - ms(part.requested_start)),
            ("end", ms(end) - ms(part.end)),
        ]
        .into_iter()
        .filter(|&(_, by)| by != 0)
        .map(|(which, by)| format!("{which} {:+.3} s", by as f64 / 1000.0))
        .collect();
        if moved.is_empty() {
            line!("  Moved by: nothing");
        } else {
            line!("  Moved by: {}", moved.join(", "));
        }
        let method = match &part.video {
            VideoMethod::Copy => "copy".to_string(),
            VideoMethod::KeyframeSnap => "snapped to keyframe".to_string(),
            VideoMethod::EditList { lead_in_frames } => {
                format!("edit list lead-in {lead_in_frames} frames")
            }
            VideoMethod::BoundaryReencode {
                frames,
                codec,
                encoder,
            } => format!("re-encoded {frames} frames with {codec}/{encoder}"),
            VideoMethod::Reencode { encoder } => format!("re-encoded with {encoder}"),
            VideoMethod::Unsupported(_) => "unsupported".to_string(),
        };
        line!("  Method: {method}");
        let done = result.parts.iter().find(|p| p.0 == part.segment);
        let offset = match done {
            Some((
                _,
                PartResult::Done {
                    audio_offset_us, ..
                },
            )) => *audio_offset_us,
            _ => part.audio_offset_us,
        };
        line!("  Audio offset: {:.0} ms", offset as f64 / 1000.0);
        let dropped: Vec<String> = plan
            .streams
            .iter()
            .filter(|p| p.key.clip == part.clip && p.action == StreamAction::Drop)
            .map(|p| format!("#{} {} ({})", p.key.index, p.codec, kind(p.kind)))
            .collect();
        if dropped.is_empty() {
            line!("  Dropped streams: none");
        } else {
            line!("  Dropped streams: {}", dropped.join(", "));
        }
        if let Some((_, PartResult::Failed(key))) = done {
            line!("  Error: {}", english(key));
        }
    }

    line!("");
    match outcome {
        Outcome::Done => {
            line!("Result: done");
        }
        Outcome::Cancelled => {
            line!("Result: cancelled");
        }
        Outcome::Failed(key) => {
            line!("Result: failed: {}", english(key));
        }
    }
    s
}

fn kind(k: StreamType) -> &'static str {
    match k {
        StreamType::Video => "video",
        StreamType::Audio => "audio",
        StreamType::Subtitle => "subtitles",
        StreamType::Data => "data",
        StreamType::AttachedPic => "cover image",
        StreamType::Attachment => "attachment",
    }
}

fn ms(t: Timestamp) -> i64 {
    t.rescale(Rational::new(1, 1000)).pts
}

fn time(t: Timestamp) -> String {
    let ms = ms(t).max(0);
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

/// `secs` since 1970 as a civil date (Howard Hinnant's days algorithm).
fn utc(secs: u64) -> String {
    let z = (secs / 86_400) as i64 + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let t = secs % 86_400;
    format!(
        "{year}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC",
        t / 3600,
        t / 60 % 60,
        t % 60
    )
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{shown, utc};

    #[test]
    fn verbatim_prefix_is_not_shown() {
        for (path, want) in [
            (r"\\?\C:\a.mp4", r"C:\a.mp4"),
            (r"\\?\UNC\host\share\a.mp4", r"\\host\share\a.mp4"),
            ("/a.mp4", "/a.mp4"),
        ] {
            assert_eq!(shown(Path::new(path)), want);
        }
    }

    #[test]
    fn utc_dates() {
        assert_eq!(utc(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(utc(951_827_696), "2000-02-29 12:34:56 UTC");
        assert_eq!(utc(1_798_761_599), "2026-12-31 23:59:59 UTC");
    }
}
