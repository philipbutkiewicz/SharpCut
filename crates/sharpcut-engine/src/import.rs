use std::io;
use std::path::{Path, PathBuf};

use serde_json::Value;
use sharpcut_media::{Rational, Timestamp, remote};

use crate::project::{
    EndSpec, FORMAT_VERSION, MediaRef, Project, ProjectError, SegmentData, ViewState,
};
use crate::segments::{ClipId, FrameIndex, TIMELINE_BASE};

pub struct MediaProbe {
    pub duration: Timestamp,
    pub time_base: Rational,
    pub frames: FrameIndex,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportNotice {
    SegmentDropped { index: usize },
    EndClamped { index: usize },
    MediaMissing,
}

#[derive(Debug)]
pub struct Imported {
    pub project: Project,
    pub notices: Vec<ImportNotice>,
}

#[derive(Debug)]
pub enum ImportError {
    Io(io::Error),
    Syntax(json5::Error),
    NotAProject,
    Project(ProjectError),
}

impl From<io::Error> for ImportError {
    fn from(e: io::Error) -> Self {
        ImportError::Io(e)
    }
}

impl From<ProjectError> for ImportError {
    fn from(e: ProjectError) -> Self {
        ImportError::Project(e)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ImportOptions {
    pub seed: u64,
}

impl Default for ImportOptions {
    fn default() -> Self {
        ImportOptions {
            seed: 0x5348_4152_5043_5554,
        }
    }
}

struct SplitMix(u64);

impl SplitMix {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn colour(&mut self) -> (u8, u8, u8) {
        let v = self.next();
        ((v >> 16) as u8, (v >> 8) as u8, v as u8)
    }
}

/// Newtonsoft writes System.Drawing.Color as an object with upper-case R, G, B.
fn parse_colour(v: Option<&Value>) -> Option<(u8, u8, u8)> {
    match v? {
        Value::String(s) => {
            let hex = s.strip_prefix('#')?;
            if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            let hex = match hex.len() {
                6 => hex,
                8 => &hex[2..],
                _ => return None,
            };
            let n = u32::from_str_radix(hex, 16).ok()?;
            Some(((n >> 16) as u8, (n >> 8) as u8, n as u8))
        }
        Value::Object(o) => {
            let ch = |k: &str| {
                o.iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case(k))
                    .and_then(|(_, v)| v.as_u64())
                    .and_then(|n| u8::try_from(n).ok())
            };
            Some((ch("r")?, ch("g")?, ch("b")?))
        }
        _ => None,
    }
}

fn micros(secs: f64) -> Timestamp {
    Timestamp::new((secs * 1_000_000.0).round() as i64, TIMELINE_BASE)
}

/// The conversion goes through microseconds so that an exact tie between two
/// frames is decided by `FrameIndex::snap` (earlier frame), not by rounding.
fn to_frame(media: &MediaProbe, t: Timestamp) -> Timestamp {
    if media.frames.is_empty() {
        t.rescale(media.time_base)
    } else {
        media.frames.snap(t)
    }
}

/// `json5` recurses without a limit, and a stack overflow ends the process.
fn parse(text: &str) -> Result<Value, ImportError> {
    let mut depth = 0i32;
    for b in text.bytes() {
        match b {
            b'[' | b'{' => depth += 1,
            b']' | b'}' => depth -= 1,
            _ => {}
        }
        if depth > 128 {
            return Err(ImportError::NotAProject);
        }
    }
    json5::from_str(text).map_err(ImportError::Syntax)
}

pub fn import_v1(json: &str, media: Option<&MediaProbe>) -> Result<Imported, ImportError> {
    import_v1_with(json, media, ImportOptions::default())
}

pub fn import_v1_with(
    json: &str,
    media: Option<&MediaProbe>,
    options: ImportOptions,
) -> Result<Imported, ImportError> {
    let json = json.strip_prefix('\u{feff}').unwrap_or(json);
    let root = parse(json)?;
    // v1 renamed `sections` to `cutSegments` in the text before reading it.
    let segs = root
        .get("cutSegments")
        .or_else(|| root.get("sections"))
        .and_then(Value::as_array);
    let file = root.get("mediaFileName").and_then(Value::as_str);
    let (Some(segs), Some(file)) = (segs, file) else {
        return Err(ImportError::NotAProject);
    };

    let clip = ClipId(0);
    let mut rng = SplitMix(options.seed);
    let mut notices = Vec::new();
    if media.is_none() {
        notices.push(ImportNotice::MediaMissing);
    }
    let mut segments = Vec::new();
    for (index, seg) in segs.iter().enumerate() {
        let start_secs = seg
            .get("start")
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            .max(0.0);
        let end_secs = seg.get("end").and_then(Value::as_f64);
        let start_raw = micros(start_secs);
        if media.is_some_and(|m| start_raw >= m.duration) {
            notices.push(ImportNotice::SegmentDropped { index });
            continue;
        }
        let start = media.map_or(start_raw, |m| to_frame(m, start_raw));
        let end = match end_secs {
            Some(e) if e <= 0.0 || micros(e) <= start_raw => EndSpec::Open,
            Some(e) => {
                let raw = micros(e);
                match media {
                    Some(m) if raw > m.duration => {
                        notices.push(ImportNotice::EndClamped { index });
                        EndSpec::At(m.duration)
                    }
                    Some(m) if raw == m.duration => EndSpec::At(m.duration),
                    Some(m) => {
                        let mut snapped = to_frame(m, raw);
                        let last_frame = !m.frames.is_empty()
                            && snapped == to_frame(m, m.duration)
                            && raw > snapped;
                        if last_frame {
                            snapped = m.duration;
                        } else if snapped <= start {
                            snapped = m
                                .frames
                                .next_after(start)
                                .filter(|n| *n < m.duration)
                                .unwrap_or(m.duration);
                        }
                        EndSpec::At(snapped.min(m.duration))
                    }
                    None => EndSpec::At(raw),
                }
            }
            None => media.map_or(EndSpec::ToMediaEnd, |m| EndSpec::At(m.duration)),
        };
        let end = match end {
            EndSpec::At(e) if e <= start => EndSpec::Open,
            other => other,
        };
        let color = parse_colour(seg.get("sectionColor")).unwrap_or_else(|| rng.colour());
        let name = seg
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        segments.push(SegmentData {
            clip,
            start,
            end,
            name,
            color,
        });
    }

    let project = Project {
        detections: Vec::new(),
        format_version: FORMAT_VERSION,
        clips: vec![MediaRef {
            id: clip,
            path: PathBuf::from(file),
            size: 0,
            mtime_unix_ms: 0,
            duration: media.map(|m| m.duration),
        }],
        segments,
        audio_track: None,
        view: ViewState::default(),
        markers: Vec::new(),
        working_folder: None,
    };
    Ok(Imported { project, notices })
}

/// The same clips and segments: converting again would only duplicate `p`.
fn same_import(p: &Project, imported: &Project) -> bool {
    let canon = |m: &MediaRef| std::fs::canonicalize(&m.path).unwrap_or_else(|_| m.path.clone());
    p.segments == imported.segments
        && p.clips
            .iter()
            .map(canon)
            .eq(imported.clips.iter().map(canon))
}

/// A free name beside `v1_path`, or an earlier conversion that still says the same.
fn output_for(v1_path: &Path, imported: &Project) -> io::Result<(PathBuf, Option<Project>)> {
    let dir = v1_path.parent().unwrap_or(Path::new(""));
    let stem = v1_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    for n in 1u32.. {
        let name = if n == 1 {
            format!("{stem}.sharpcut")
        } else {
            format!("{stem}-{n}.sharpcut")
        };
        let candidate = dir.join(name);
        if !candidate.try_exists()? {
            return Ok((candidate, None));
        }
        if let Ok(p) = Project::read(&candidate)
            && same_import(&p, imported)
        {
            return Ok((candidate, Some(p)));
        }
    }
    unreachable!()
}

/// A foreign file is read on open; real ones are a few kilobytes.
const LLC_LIMIT: u64 = 4 << 20;

pub fn list_llc(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("llc")))
        .collect()
}

/// LosslessCut's `<stem>-proj.llc`, else `<stem>.llc`. `listing` is `list_llc` of the video's folder.
pub fn find_llc(video: &Path, listing: &[PathBuf]) -> Option<PathBuf> {
    let stem = video.file_stem()?.to_string_lossy().into_owned();
    [format!("{stem}-proj"), stem].iter().find_map(|want| {
        listing
            .iter()
            .find(|p| p.file_stem().is_some_and(|s| *s == **want))
            .cloned()
    })
}

/// None when the file cannot be read or belongs to other media. Nothing is written.
pub fn read_llc(llc: &Path, video: &Path, media: &MediaProbe) -> Option<Imported> {
    let meta = std::fs::metadata(llc).ok()?;
    if !meta.is_file() || meta.len() > LLC_LIMIT {
        return None;
    }
    let bytes = std::fs::read(llc).ok()?;
    let mut imported = import_v1(&String::from_utf8_lossy(&bytes), Some(media)).ok()?;
    let named = imported.project.clips[0]
        .path
        .to_string_lossy()
        .into_owned();
    let named = named.rsplit(['/', '\\']).next().unwrap_or_default();
    if named.to_lowercase() != video.file_name()?.to_string_lossy().to_lowercase() {
        return None;
    }
    imported.project.clips[0].path = video.to_path_buf();
    Some(imported)
}

fn looks_windows_absolute(f: &str) -> bool {
    let b = f.as_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':') || f.starts_with("\\\\")
}

fn resolve_media(dir: &Path, f: &str) -> PathBuf {
    if remote::is_remote(Path::new(f)) {
        return PathBuf::from(f);
    }
    if cfg!(windows) {
        return dir.join(f);
    }
    if looks_windows_absolute(f) {
        return PathBuf::from(f);
    }
    dir.join(f.replace('\\', "/"))
}

/// The project and the file it belongs in. Nothing is written.
pub fn convert_file(
    v1_path: &Path,
    probe: impl Fn(&Path) -> Option<MediaProbe>,
) -> Result<(PathBuf, Imported), ImportError> {
    let bytes = std::fs::read(v1_path)?;
    let text = String::from_utf8_lossy(&bytes);
    let parsed = parse(text.strip_prefix('\u{feff}').unwrap_or(&text))?;
    let dir = v1_path.parent().unwrap_or(Path::new(""));
    let raw = parsed
        .get("mediaFileName")
        .and_then(Value::as_str)
        .map(str::to_string);
    let resolved = raw.as_deref().map(|f| resolve_media(dir, f));
    let media = resolved
        .as_deref()
        .filter(|p| !remote::is_remote(p))
        .and_then(&probe);
    let mut imported = import_v1(&text, media.as_ref())?;
    if resolved.as_deref().is_some_and(remote::is_remote) {
        imported
            .notices
            .retain(|n| *n != ImportNotice::MediaMissing);
    }
    if let Some(p) = resolved {
        imported.project.clips[0].path = p;
    }
    let (out, earlier) = output_for(v1_path, &imported.project)?;
    if let Some(project) = earlier {
        imported.project = project;
    }
    Ok((out, imported))
}
