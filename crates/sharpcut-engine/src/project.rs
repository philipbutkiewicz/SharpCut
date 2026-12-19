use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sharpcut_media::remote;
use sharpcut_media::{Rational, Timestamp};

use crate::detect::FrameBoxes;
use crate::fsutil;
use crate::markers::Marker;
use crate::segments::{ClipId, Editor, Rgb};

pub const FORMAT_VERSION: u32 = 1;

mod ts_serde {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use sharpcut_media::{Rational, Timestamp};

    fn tick<E: serde::de::Error>(pts: i64, num: i32, den: i32) -> Result<Timestamp, E> {
        if num <= 0 || den <= 0 {
            return Err(E::custom("time base must be positive"));
        }
        Ok(Timestamp::new(pts, Rational::new(num, den)))
    }

    pub fn serialize<S: Serializer>(t: &Timestamp, s: S) -> Result<S::Ok, S::Error> {
        (t.pts, (t.tb.num, t.tb.den)).serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Timestamp, D::Error> {
        let (pts, (num, den)) = <(i64, (i32, i32))>::deserialize(d)?;
        tick(pts, num, den)
    }

    pub mod opt {
        use super::*;

        use super::tick;

        pub fn serialize<S: Serializer>(t: &Option<Timestamp>, s: S) -> Result<S::Ok, S::Error> {
            t.map(|t| (t.pts, (t.tb.num, t.tb.den))).serialize(s)
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Timestamp>, D::Error> {
            <Option<(i64, (i32, i32))>>::deserialize(d)?
                .map(|(pts, (n, den))| tick(pts, n, den))
                .transpose()
        }
    }
}

mod clip_id_serde {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use crate::segments::ClipId;

    pub fn serialize<S: Serializer>(c: &ClipId, s: S) -> Result<S::Ok, S::Error> {
        c.0.serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<ClipId, D::Error> {
        Ok(ClipId(u64::deserialize(d)?))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaRef {
    #[serde(with = "clip_id_serde")]
    pub id: ClipId,
    pub path: PathBuf,
    pub size: u64,
    pub mtime_unix_ms: i64,
    #[serde(default, with = "ts_serde::opt")]
    pub duration: Option<Timestamp>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndSpec {
    At(Timestamp),
    Open,
    ToMediaEnd,
}

#[derive(Serialize, Deserialize)]
enum EndRepr {
    At(#[serde(with = "ts_serde")] Timestamp),
    Open,
    ToMediaEnd,
}

impl Serialize for EndSpec {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match *self {
            EndSpec::At(t) => EndRepr::At(t),
            EndSpec::Open => EndRepr::Open,
            EndSpec::ToMediaEnd => EndRepr::ToMediaEnd,
        }
        .serialize(s)
    }
}

impl<'de> Deserialize<'de> for EndSpec {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(match EndRepr::deserialize(d)? {
            EndRepr::At(t) => EndSpec::At(t),
            EndRepr::Open => EndSpec::Open,
            EndRepr::ToMediaEnd => EndSpec::ToMediaEnd,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SegmentData {
    #[serde(with = "clip_id_serde")]
    pub clip: ClipId,
    #[serde(with = "ts_serde")]
    pub start: Timestamp,
    pub end: EndSpec,
    pub name: String,
    pub color: (u8, u8, u8),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MarkerData {
    #[serde(with = "clip_id_serde")]
    pub clip: ClipId,
    pub marker: Marker,
}

/// The boxes object detection saw in one clip.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DetectionData {
    #[serde(with = "clip_id_serde")]
    pub clip: ClipId,
    pub every_ms: u32,
    pub classes: Vec<String>,
    #[serde(with = "frames_serde")]
    pub frames: Vec<FrameBoxes>,
}

/// One line per clip: a box per line would make a long video's file huge.
/// `time class score x y w h [class score x y w h]...;time ...`, fractions in 1/10000.
mod frames_serde {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};
    use sharpcut_ml::Detection;
    use std::fmt::Write;

    use crate::detect::FrameBoxes;

    const UNIT: f32 = 10_000.0;

    pub fn serialize<S: Serializer>(frames: &[FrameBoxes], s: S) -> Result<S::Ok, S::Error> {
        let mut text = String::new();
        for frame in frames.iter().filter(|f| !f.boxes.is_empty()) {
            if !text.is_empty() {
                text.push(';');
            }
            let _ = write!(text, "{}", frame.time_ms);
            for b in &frame.boxes {
                let _ = write!(text, " {}", b.class);
                for v in [b.score, b.x, b.y, b.w, b.h] {
                    let _ = write!(text, " {}", (v * UNIT).round() as i32);
                }
            }
        }
        s.serialize_str(&text)
    }

    fn frame(text: &str) -> Option<FrameBoxes> {
        let mut words = text.split(' ');
        let time_ms = words.next()?.parse().ok()?;
        let rest: Vec<i32> = words.map(|w| w.parse().ok()).collect::<Option<_>>()?;
        if !rest.len().is_multiple_of(6) {
            return None;
        }
        let part = |v: i32| v as f32 / UNIT;
        let boxes = rest
            .chunks(6)
            .map(|c| {
                Some(Detection {
                    class: usize::try_from(c[0]).ok()?,
                    score: part(c[1]),
                    x: part(c[2]),
                    y: part(c[3]),
                    w: part(c[4]),
                    h: part(c[5]),
                })
            })
            .collect::<Option<_>>()?;
        Some(FrameBoxes { time_ms, boxes })
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<FrameBoxes>, D::Error> {
        String::deserialize(d)?
            .split_terminator(';')
            .map(|t| frame(t).ok_or_else(|| D::Error::custom("bad detection frame")))
            .collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ViewState {
    pub zoom: f64,
    pub scroll: f64,
}

impl Default for ViewState {
    fn default() -> Self {
        ViewState {
            zoom: 1.0,
            scroll: 0.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub format_version: u32,
    pub clips: Vec<MediaRef>,
    pub segments: Vec<SegmentData>,
    #[serde(default)]
    pub audio_track: Option<usize>,
    #[serde(default)]
    pub view: ViewState,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub markers: Vec<MarkerData>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub detections: Vec<DetectionData>,
    /// Where this project's exports go when they go to the working folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_folder: Option<PathBuf>,
}

#[derive(Debug)]
pub enum ProjectError {
    Io(io::Error),
    Syntax(ron::error::SpannedError),
    Serialize(ron::Error),
    UnsupportedVersion {
        found: u32,
    },
    /// A clip names a protocol that is not allowed.
    Reference,
}

impl From<io::Error> for ProjectError {
    fn from(e: io::Error) -> Self {
        ProjectError::Io(e)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RejectReason {
    UnknownClip,
    StartNegative,
    StartAtOrAfterDuration,
    EndNotAfterStart,
    EndPastDuration,
    DuplicateStart,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SegmentRejected {
    pub index: usize,
    pub reason: RejectReason,
}

#[derive(Deserialize)]
struct VersionProbe {
    #[serde(default)]
    format_version: u32,
}

impl Project {
    pub fn to_ron(&self) -> Result<String, ProjectError> {
        let cfg = ron::ser::PrettyConfig::default().struct_names(false);
        ron::ser::to_string_pretty(self, cfg).map_err(ProjectError::Serialize)
    }

    pub fn from_ron(text: &str) -> Result<Project, ProjectError> {
        let probe: VersionProbe = ron::from_str(text).map_err(ProjectError::Syntax)?;
        if probe.format_version == 0 || probe.format_version > FORMAT_VERSION {
            return Err(ProjectError::UnsupportedVersion {
                found: probe.format_version,
            });
        }
        let mut project: Project = ron::from_str(text).map_err(ProjectError::Syntax)?;
        for clip in &mut project.clips {
            match remote::classify(&clip.path).map_err(|_| ProjectError::Reference)? {
                remote::Reference::Local => {}
                // Any login or query written into it is dropped, so it is asked for.
                remote::Reference::Remote => {
                    let text = clip.path.to_str().ok_or(ProjectError::Reference)?;
                    clip.path = remote::file_url(text).map_err(|_| ProjectError::Reference)?;
                }
            }
        }
        Ok(project)
    }

    /// Media in the project file's own folder is named relative to it.
    fn to_file_text(&self, path: &Path) -> Result<String, ProjectError> {
        let dir = folder(path);
        let mut stored = self.clone();
        for clip in &mut stored.clips {
            let local = matches!(remote::classify(&clip.path), Ok(remote::Reference::Local));
            if local
                && clip.path.is_absolute()
                && clip.path.parent().is_some_and(|p| same_folder(p, &dir))
                && let Some(name) = clip.path.file_name()
            {
                // A bare name with a colon would read as a protocol.
                clip.path = if name.to_string_lossy().contains(':') {
                    Path::new(".").join(name)
                } else {
                    PathBuf::from(name)
                };
            }
        }
        if let Some(w) = &stored.working_folder
            && w.is_absolute()
            && let Some(inside) = inside_folder(w, &dir)
        {
            stored.working_folder = Some(inside);
        }
        stored.to_ron()
    }

    pub fn write(&self, path: &Path) -> Result<(), ProjectError> {
        Ok(fsutil::atomic_write(
            path,
            self.to_file_text(path)?.as_bytes(),
        )?)
    }

    #[doc(hidden)]
    pub fn write_with_hook(
        &self,
        path: &Path,
        before_rename: impl FnOnce() -> io::Result<()>,
    ) -> Result<(), ProjectError> {
        Ok(fsutil::atomic_write_with_hook(
            path,
            self.to_file_text(path)?.as_bytes(),
            before_rename,
        )?)
    }

    pub fn read(path: &Path) -> Result<Project, ProjectError> {
        let text = std::fs::read_to_string(path)?;
        let mut project = Project::from_ron(&text)?;
        let dir = folder(path);
        for clip in &mut project.clips {
            let local = matches!(remote::classify(&clip.path), Ok(remote::Reference::Local));
            if local && !clip.path.has_root() {
                let relative = clip.path.strip_prefix(".").unwrap_or(&clip.path);
                clip.path = dir.join(relative);
            }
        }
        if let Some(w) = &mut project.working_folder {
            if w.as_os_str().is_empty() {
                project.working_folder = None;
            } else if !w.has_root() {
                let relative = w.strip_prefix(".").unwrap_or(w);
                *w = dir.join(relative);
            }
        }
        Ok(project)
    }

    pub fn from_editor(
        clips: Vec<MediaRef>,
        editor: &Editor,
        audio_track: Option<usize>,
        view: ViewState,
    ) -> Project {
        let segments = editor
            .segments()
            .iter()
            .map(|s| SegmentData {
                clip: s.clip,
                start: s.start,
                // A whole file stays whole when it is relinked to one of another length.
                end: match s.end {
                    None => EndSpec::Open,
                    Some(end)
                        if s.start.pts == 0
                            && editor
                                .clips()
                                .iter()
                                .any(|c| c.id == s.clip && c.duration == end) =>
                    {
                        EndSpec::ToMediaEnd
                    }
                    Some(end) => EndSpec::At(end),
                },
                name: s.name.clone(),
                color: (s.color.0, s.color.1, s.color.2),
            })
            .collect();
        Project {
            format_version: FORMAT_VERSION,
            clips,
            segments,
            audio_track,
            view,
            markers: Vec::new(),
            detections: Vec::new(),
            working_folder: None,
        }
    }

    pub fn apply_to(&self, editor: &mut Editor) -> Vec<SegmentRejected> {
        let mut rejected = Vec::new();
        let mut accepted: Vec<(ClipId, Timestamp, Option<Timestamp>, String, Rgb)> = Vec::new();
        for (index, s) in self.segments.iter().enumerate() {
            match validate(editor, s, &accepted) {
                Ok(end) => accepted.push((
                    s.clip,
                    s.start,
                    end,
                    s.name.clone(),
                    Rgb(s.color.0, s.color.1, s.color.2),
                )),
                Err(reason) => rejected.push(SegmentRejected { index, reason }),
            }
        }
        editor.load_segments(accepted);
        rejected
    }
}

fn folder(file: &Path) -> PathBuf {
    file.parent().map(Path::to_path_buf).unwrap_or_default()
}

/// `dir` itself is `.`; a folder below it is named relative to it.
fn inside_folder(path: &Path, dir: &Path) -> Option<PathBuf> {
    let rest = path
        .strip_prefix(dir)
        .ok()
        .map(Path::to_path_buf)
        .or_else(|| {
            let (p, d) = (
                std::fs::canonicalize(path).ok()?,
                std::fs::canonicalize(dir).ok()?,
            );
            p.strip_prefix(d).ok().map(Path::to_path_buf)
        })?;
    Some(if rest.as_os_str().is_empty() {
        PathBuf::from(".")
    } else if rest
        .components()
        .next()
        .is_some_and(|c| c.as_os_str().to_string_lossy().contains(':'))
    {
        Path::new(".").join(rest)
    } else {
        rest
    })
}

fn same_folder(a: &Path, b: &Path) -> bool {
    a == b
        || matches!(
            (std::fs::canonicalize(a), std::fs::canonicalize(b)),
            (Ok(a), Ok(b)) if a == b
        )
}

fn validate(
    editor: &Editor,
    s: &SegmentData,
    accepted: &[(ClipId, Timestamp, Option<Timestamp>, String, Rgb)],
) -> Result<Option<Timestamp>, RejectReason> {
    let clip = editor
        .clips()
        .iter()
        .find(|c| c.id == s.clip)
        .ok_or(RejectReason::UnknownClip)?;
    if s.start < Timestamp::new(0, Rational::new(1, 1)) {
        return Err(RejectReason::StartNegative);
    }
    if s.start >= clip.duration {
        return Err(RejectReason::StartAtOrAfterDuration);
    }
    let end = match s.end {
        EndSpec::Open => None,
        EndSpec::ToMediaEnd => Some(clip.duration),
        EndSpec::At(e) => {
            if e <= s.start {
                return Err(RejectReason::EndNotAfterStart);
            }
            if e > clip.duration {
                return Err(RejectReason::EndPastDuration);
            }
            Some(e)
        }
    };
    if accepted.iter().any(|a| a.0 == s.clip && a.1 == s.start) {
        return Err(RejectReason::DuplicateStart);
    }
    Ok(end)
}
