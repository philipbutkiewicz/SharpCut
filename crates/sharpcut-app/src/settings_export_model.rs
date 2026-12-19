//! Model behind the settings Export tab.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use sharpcut_engine::export::types::{ExportMode, OnExists, OutputLocation};
use sharpcut_engine::fs_profile::FsProfile;
use sharpcut_engine::naming::{
    ExportCounters, SegNameInfo, TemplateIssue, generate_cut_names, validate_template,
};
use sharpcut_engine::settings::ExportSettings;
use sharpcut_media::ImageFormat;
use sharpcut_media::export::{Container, CutMode, SnapMode};
use sharpcut_media::{Rational, Timestamp};

const MODES: [ExportMode; 2] = [ExportMode::Separate, ExportMode::Merge];
const CUT_MODES: [CutMode; 2] = [CutMode::Keyframe, CutMode::Exact];
const SNAPS: [SnapMode; 3] = [SnapMode::Nearest, SnapMode::Before, SnapMode::After];
const CONTAINERS: [Option<Container>; 6] = [
    None,
    Some(Container::Mp4),
    Some(Container::Mov),
    Some(Container::Mkv),
    Some(Container::WebM),
    Some(Container::MpegTs),
];
const LOCATIONS: [OutputLocation; 2] =
    [OutputLocation::NextToSource, OutputLocation::WorkingFolder];
const ON_EXISTS: [OnExists; 2] = [OnExists::AutoNumber, OnExists::Overwrite];
const CAPTURE_FORMATS: [ImageFormat; 2] = [ImageFormat::Png, ImageFormat::Jpeg];

fn index<T: PartialEq>(all: &[T], value: T) -> i32 {
    all.iter().position(|v| *v == value).unwrap_or(0) as i32
}

fn pick<T: Copy>(all: &[T], i: i32, keep: T) -> T {
    usize::try_from(i)
        .ok()
        .and_then(|i| all.get(i))
        .copied()
        .unwrap_or(keep)
}

/// The dropdown and checkbox values of the tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Choices {
    pub mode: i32,
    pub cut_mode: i32,
    pub snap: i32,
    pub container: i32,
    pub chapters_merge: bool,
    pub chapters_separate: bool,
    pub location: i32,
    pub on_exists: i32,
    pub capture_format: i32,
    pub write_log: bool,
}

impl Choices {
    pub fn of(s: &ExportSettings) -> Choices {
        Choices {
            mode: index(&MODES, s.mode),
            cut_mode: index(&CUT_MODES, s.cut_mode),
            snap: index(&SNAPS, s.snap),
            container: index(&CONTAINERS, s.container),
            chapters_merge: s.chapters_merge,
            chapters_separate: s.chapters_separate,
            location: index(&LOCATIONS, s.location),
            on_exists: index(&ON_EXISTS, s.on_exists),
            capture_format: index(&CAPTURE_FORMATS, s.capture_format),
            write_log: s.write_log,
        }
    }

    pub fn apply_to(&self, s: &mut ExportSettings) {
        s.mode = pick(&MODES, self.mode, s.mode);
        s.cut_mode = pick(&CUT_MODES, self.cut_mode, s.cut_mode);
        s.snap = pick(&SNAPS, self.snap, s.snap);
        s.container = pick(&CONTAINERS, self.container, s.container);
        s.chapters_merge = self.chapters_merge;
        s.chapters_separate = self.chapters_separate;
        s.location = pick(&LOCATIONS, self.location, s.location);
        s.on_exists = pick(&ON_EXISTS, self.on_exists, s.on_exists);
        s.capture_format = pick(&CAPTURE_FORMATS, self.capture_format, s.capture_format);
        s.write_log = self.write_log;
    }
}

pub struct Check {
    pub issues: Vec<TemplateIssue>,
    pub first: String,
    pub last: String,
}

fn extension(container: Option<Container>) -> String {
    format!(".{}", container.unwrap_or(Container::Mp4).ext())
}

fn sample(from: i64, to: i64, number: usize, total: usize, label: &str) -> SegNameInfo {
    let at = |s| Timestamp::new(s, Rational::new(1, 1));
    SegNameInfo {
        from: at(from),
        to: at(to),
        number,
        total,
        selected_number: number,
        label: label.to_string(),
    }
}

/// Validates against made-up segments; a merged export is a single file.
pub fn check(template: &str, merged: bool, container: Option<Container>) -> Check {
    // Labels would otherwise all be empty and make label templates look like duplicates.
    let label = if template.contains("SEG_LABEL") {
        "intro"
    } else {
        ""
    };
    let segs = if merged {
        vec![sample(5, 30, 1, 1, "")]
    } else {
        vec![sample(5, 10, 1, 2, ""), sample(20, 30, 2, 2, label)]
    };
    let source = Path::new("video.mp4");
    let ext = extension(container);
    let ext = ext.as_str();
    let fs = FsProfile::strictest();
    let issues = validate_template(template, &segs, source, ext, &fs);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    let names = if issues.is_empty() {
        generate_cut_names(
            template,
            source,
            ext,
            &segs,
            now,
            ExportCounters::default(),
            &fs,
        )
        .map(|r| r.names)
        .unwrap_or_default()
    } else {
        Vec::new()
    };
    Check {
        issues,
        first: names.first().cloned().unwrap_or_default(),
        last: names.last().cloned().unwrap_or_default(),
    }
}
