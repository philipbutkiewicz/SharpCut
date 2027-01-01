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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DetectionData {
    #[serde(with = "clip_id_serde")]
    pub clip: ClipId,
    pub every_ms: u32,
    pub classes: Vec<String>,
    #[serde(with = "frames_serde")]
    pub frames: Vec<FrameBoxes>,
}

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_folder: Option<PathBuf>,
}

#[derive(Debug)]
pub enum ProjectError {
    Io(io::Error),
    Syntax(ron::error::SpannedError),
    Serialize(ron::Error),
    UnsupportedVersion { found: u32 },
    Reference,
}

impl ProjectError {
    /// A format above this version's: such a file stays as it is.
    pub fn newer(&self) -> bool {
        matches!(self, ProjectError::UnsupportedVersion { found } if *found > FORMAT_VERSION)
    }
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

/// The version `text` states if it is above this one's; newer text may not parse.
fn newer_version(text: &str) -> Option<u32> {
    let found = match ron::from_str::<VersionProbe>(text) {
        Ok(probe) => Some(probe.format_version),
        Err(_) => scan_version(text),
    };
    found.filter(|&v| v > FORMAT_VERSION)
}

fn is_word(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || !c.is_ascii()
}

/// Past white space and comments, which nest.
fn skip_blank(text: &[u8], mut at: usize) -> usize {
    let mut open = 0usize;
    while let Some(&c) = text.get(at) {
        let next = text.get(at + 1);
        if c == b'/' && next == Some(&b'*') {
            open += 1;
            at += 2;
        } else if open > 0 {
            let closes = c == b'*' && next == Some(&b'/');
            open -= usize::from(closes);
            at += if closes { 2 } else { 1 };
        } else if c == b'/' && next == Some(&b'/') {
            at += text[at..].iter().take_while(|&&c| c != b'\n').count();
        } else if c.is_ascii_whitespace() {
            at += 1;
        } else {
            break;
        }
    }
    at
}

/// Past the closing quote of the string that opens at `at`.
fn skip_quoted(text: &[u8], mut at: usize) -> usize {
    at += 1;
    while let Some(&c) = text.get(at) {
        match c {
            b'"' => return at + 1,
            b'\\' => at += 2,
            _ => at += 1,
        }
    }
    text.len()
}

/// `at` is past the `r`; `None` when no raw string follows.
fn skip_raw(text: &[u8], at: usize) -> Option<usize> {
    let hashes = text.get(at..)?.iter().take_while(|&&c| c == b'#').count();
    let mut at = at + hashes;
    if text.get(at) != Some(&b'"') {
        return None;
    }
    at += 1;
    while let Some(&c) = text.get(at) {
        at += 1;
        if c == b'"' {
            let after = text[at..].iter().take(hashes).take_while(|&&c| c == b'#');
            if after.count() == hashes {
                return Some(at + hashes);
            }
        }
    }
    Some(text.len())
}

/// Past a character literal, or past a lone apostrophe.
fn skip_char(text: &[u8], at: usize) -> usize {
    const LONGEST: usize = 12;
    let mut end = at + 1;
    while end < text.len() && end <= at + LONGEST {
        match text[end] {
            b'\'' => return end + 1,
            b'\\' => end += 2,
            _ => end += 1,
        }
    }
    at + 1
}

fn number(text: &[u8], at: usize) -> Option<u32> {
    let mut rest = text.get(at..)?.iter();
    let mut value = None;
    let after = rest.find(|&&c| match c {
        b'0'..=b'9' => {
            let tens = value.unwrap_or(0u32).saturating_mul(10);
            value = Some(tens.saturating_add(u32::from(c - b'0')));
            false
        }
        b'_' => value.is_none(),
        _ => true,
    });
    let ends = after.is_none_or(|&c| c.is_ascii_whitespace() || b",)]}/".contains(&c));
    value.filter(|_| ends)
}

/// The top-level `format_version` of text that does not parse. No recursion: the text is untrusted.
fn scan_version(text: &str) -> Option<u32> {
    let text = text.trim_start_matches('\u{feff}').as_bytes();
    let (mut at, mut depth, mut attribute) = (0, 0usize, false);
    loop {
        at = skip_blank(text, at);
        match *text.get(at)? {
            b'"' => at = skip_quoted(text, at),
            b'\'' => at = skip_char(text, at),
            // `#![enable(..)]` before the struct.
            b'#' if depth == 0 => {
                attribute = true;
                at += 1;
            }
            b'[' if attribute => {
                let inside = text[at..].iter().take_while(|&&c| c != b']').count();
                attribute = false;
                at += inside + 1;
            }
            b'(' | b'[' | b'{' => {
                depth += 1;
                at += 1;
            }
            b')' | b']' | b'}' => {
                depth = depth.checked_sub(1).filter(|&d| d > 0)?;
                at += 1;
            }
            c if is_word(c) => {
                let end = at + text[at..].iter().take_while(|&&c| is_word(c)).count();
                let word = &text[at..end];
                if matches!(word, b"r" | b"br")
                    && let Some(past) = skip_raw(text, end)
                {
                    at = past;
                    continue;
                }
                if depth == 1 && word == b"format_version" {
                    let colon = skip_blank(text, end);
                    if text.get(colon) == Some(&b':') {
                        return number(text, skip_blank(text, colon + 1));
                    }
                }
                at = end;
            }
            _ => at += 1,
        }
    }
}

/// Refused for a newer project and for a file that cannot be read: neither may be lost.
pub(crate) fn keep_newer(path: &Path) -> Result<(), ProjectError> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    // What is not text is damaged.
    match std::str::from_utf8(&bytes).ok().and_then(newer_version) {
        Some(found) => Err(ProjectError::UnsupportedVersion { found }),
        None => Ok(()),
    }
}

#[derive(Deserialize)]
struct ClipProbe {
    clips: Vec<serde::de::IgnoredAny>,
}

/// The number of clips of a newer version's project, where it still parses.
pub(crate) fn newer_clips(path: &Path) -> Option<usize> {
    let text = std::fs::read_to_string(path).ok()?;
    newer_version(&text)?;
    Some(ron::from_str::<ClipProbe>(&text).ok()?.clips.len())
}

impl Project {
    pub fn to_ron(&self) -> Result<String, ProjectError> {
        let cfg = ron::ser::PrettyConfig::default().struct_names(false);
        ron::ser::to_string_pretty(self, cfg).map_err(ProjectError::Serialize)
    }

    pub fn from_ron(text: &str) -> Result<Project, ProjectError> {
        if let Some(found) = newer_version(text) {
            return Err(ProjectError::UnsupportedVersion { found });
        }
        let probe: VersionProbe = ron::from_str(text).map_err(ProjectError::Syntax)?;
        if probe.format_version == 0 {
            return Err(ProjectError::UnsupportedVersion { found: 0 });
        }
        let mut project: Project = ron::from_str(text).map_err(ProjectError::Syntax)?;
        for clip in &mut project.clips {
            match remote::classify(&clip.path).map_err(|_| ProjectError::Reference)? {
                remote::Reference::Local => {}
                // Login and query written into the file are dropped, so they are asked for.
                remote::Reference::Remote => {
                    let text = clip.path.to_str().ok_or(ProjectError::Reference)?;
                    clip.path = remote::file_url(text).map_err(|_| ProjectError::Reference)?;
                }
            }
        }
        Ok(project)
    }

    /// Media in the project file's folder is named relative to it.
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
        self.write_with_hook(path, || Ok(()))
    }

    #[doc(hidden)]
    pub fn write_with_hook(
        &self,
        path: &Path,
        before_rename: impl FnOnce() -> io::Result<()>,
    ) -> Result<(), ProjectError> {
        keep_newer(path)?;
        let text = self.to_file_text(path)?;
        let mut refused = None;
        // Again directly before the rename: the file may have changed meanwhile.
        let check = || {
            keep_newer(path).map_err(|e| {
                refused = Some(e);
                io::Error::from(io::ErrorKind::PermissionDenied)
            })
        };
        let written = fsutil::atomic_write_checked(path, text.as_bytes(), before_rename, check);
        match refused {
            Some(e) => Err(e),
            None => Ok(written?),
        }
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
                // A whole file stays whole when relinked to one of another length.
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
            match validate(editor, s) {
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

fn validate(editor: &Editor, s: &SegmentData) -> Result<Option<Timestamp>, RejectReason> {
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
    Ok(end)
}
