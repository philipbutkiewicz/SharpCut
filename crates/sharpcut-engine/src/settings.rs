use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::audio::AudioSettings;
use crate::export::types::{ExportMode, OnExists, OutputLocation};
use crate::fsutil;
use crate::naming::{DEFAULT_CUT_MERGED_TEMPLATE, DEFAULT_CUT_TEMPLATE};
use sharpcut_media::ImageFormat;
use sharpcut_media::export::{Container, CutMode, SnapMode};

const MAX_WINDOW_DIM: u32 = 16384;
pub const LANGUAGES: [&str; 9] = ["en", "de", "es", "fr", "it", "ja", "ko", "pl", "zh-Hans"];

/// A closed set stored in RON as a plain string; an unknown or foreign value reads as the default.
macro_rules! str_enum {
    ($(#[$m:meta])* $name:ident { $($var:ident = $s:literal),+ $(,)? } default $def:ident) => {
        $(#[$m])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $name { $($var),+ }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$var),+];

            pub fn as_str(self) -> &'static str {
                match self { $($name::$var => $s),+ }
            }

            pub fn parse(s: &str) -> Option<$name> {
                match s { $($s => Some($name::$var),)+ _ => None }
            }
        }

        impl Default for $name {
            fn default() -> Self { $name::$def }
        }

        impl Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_str(self.as_str())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let s = String::deserialize(d)?;
                Ok($name::parse(&s).unwrap_or_default())
            }
        }
    };
}

str_enum! {
    VideoScaling { Fit = "fit", Fill = "fill", Original = "original", Stretch = "stretch" } default Fit
}

str_enum! {
    VideoFiltering { Linear = "linear", Nearest = "nearest" } default Linear
}

str_enum! {
    /// The wgpu backend; read once at start. `Auto` picks the platform's native one.
    Renderer { Auto = "auto", Metal = "metal", Dx12 = "dx12" } default Auto
}

str_enum! {
    /// What a dialog does with its source files once its job succeeded.
    AfterMode { Keep = "keep", SaveList = "list", Delete = "delete" } default Keep
}

str_enum! {
    ColorScheme { Red = "red", BlueGreen = "blue_green" } default Red
}

str_enum! {
    Appearance { System = "system", Light = "light", Dark = "dark" } default System
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub hardware_decode: bool,
    pub video_scaling: VideoScaling,
    pub video_filtering: VideoFiltering,
    pub renderer: Renderer,
    pub color_scheme: ColorScheme,
    pub appearance: Appearance,
    pub autosave_project: bool,
    /// Open URL: fetch the whole file before opening it.
    pub download_first: bool,
    pub select_cut_under_playhead: bool,
    /// At start, at most daily. Help > Check for Updates works either way.
    pub check_for_updates: bool,
    pub show_thumbnails: bool,
    pub show_waveform: bool,
    pub show_detection_boxes: bool,
    pub segments_collapsed: bool,
    pub timeline_collapsed: bool,
    pub jobs_collapsed: bool,
    /// Which dialogs show their advanced view.
    pub advanced: AdvancedViews,
    /// Playhead move per wheel notch.
    pub wheel_step_ms: u32,
    /// Wheel up goes forward; this turns it around.
    pub wheel_reverse: bool,
    /// Share of the cache disk for the URL and preview caches together.
    pub cache_limit_percent: u32,
    pub hardware_encode: bool,
    /// Back-step frame history bound in MB, for the next opened project.
    pub history_mb: u32,
    /// Name of the chapter added at zero; empty means the localized "Start".
    pub chapters_start_name: String,
    pub audio: AudioSettings,
    pub export: ExportSettings,
    /// The last choice of each dialog.
    pub after: AfterSettings,
    pub volume: f32,
    pub muted: bool,
    pub window: Option<(u32, u32)>,
    pub language: Option<String>,
    /// Action id to key sequence; only overrides of the app's defaults. An empty value unassigns the action. The app drops unknown ids and unparsable keys.
    pub keymap: BTreeMap<String, String>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            hardware_decode: true,
            video_scaling: VideoScaling::default(),
            video_filtering: VideoFiltering::default(),
            renderer: Renderer::default(),
            color_scheme: ColorScheme::default(),
            appearance: Appearance::default(),
            autosave_project: true,
            download_first: false,
            select_cut_under_playhead: false,
            check_for_updates: true,
            show_thumbnails: true,
            show_waveform: true,
            show_detection_boxes: true,
            wheel_step_ms: 1000,
            wheel_reverse: false,
            segments_collapsed: false,
            timeline_collapsed: false,
            jobs_collapsed: true,
            advanced: AdvancedViews::default(),
            cache_limit_percent: 5,
            hardware_encode: true,
            history_mb: 512,
            chapters_start_name: String::new(),
            audio: AudioSettings::default(),
            export: ExportSettings::default(),
            after: AfterSettings::default(),
            volume: 1.0,
            muted: false,
            window: None,
            language: None,
            keymap: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AfterSettings {
    pub export: AfterMode,
    pub batch: AfterMode,
    pub remux: AfterMode,
    pub merge: AfterMode,
    pub transcode: AfterMode,
    /// Rotate, Crop and Resize.
    pub transform: AfterMode,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AdvancedViews {
    pub detect: bool,
    pub objects: bool,
    pub models: bool,
    pub training: bool,
}

/// Stored as plain strings; an unknown value reads as the default.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(from = "ExportSettingsRaw", into = "ExportSettingsRaw")]
pub struct ExportSettings {
    pub mode: ExportMode,
    pub cut_mode: CutMode,
    pub snap: SnapMode,
    /// None means the source's container.
    pub container: Option<Container>,
    pub chapters_merge: bool,
    pub chapters_separate: bool,
    pub template_cut: String,
    pub template_cut_merged: String,
    pub location: OutputLocation,
    pub working_folder: Option<PathBuf>,
    pub on_exists: OnExists,
    /// The last choice in the export dialog.
    pub write_log: bool,
    pub capture_format: ImageFormat,
}

impl Default for ExportSettings {
    fn default() -> Self {
        ExportSettings {
            mode: ExportMode::Merge,
            cut_mode: CutMode::default(),
            snap: SnapMode::default(),
            container: None,
            chapters_merge: true,
            chapters_separate: false,
            template_cut: DEFAULT_CUT_TEMPLATE.to_string(),
            template_cut_merged: DEFAULT_CUT_MERGED_TEMPLATE.to_string(),
            location: OutputLocation::NextToSource,
            working_folder: None,
            on_exists: OnExists::default(),
            write_log: false,
            capture_format: ImageFormat::Png,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct ExportSettingsRaw {
    // Not `mode`: files saved with the old default must not pin it.
    #[serde(rename = "output_mode")]
    mode: String,
    cut_mode: String,
    snap: String,
    container: Option<String>,
    chapters_merge: bool,
    chapters_separate: bool,
    template_cut: String,
    template_cut_merged: String,
    location: String,
    working_folder: Option<PathBuf>,
    on_exists: String,
    write_log: bool,
    capture_format: String,
}

impl Default for ExportSettingsRaw {
    fn default() -> Self {
        ExportSettings::default().into()
    }
}

fn container_name(c: Container) -> &'static str {
    c.ext()
}

fn container_parse(s: &str) -> Option<Container> {
    [
        Container::Mp4,
        Container::Mov,
        Container::Mkv,
        Container::WebM,
        Container::MpegTs,
    ]
    .into_iter()
    .find(|c| container_name(*c) == s)
}

impl From<ExportSettings> for ExportSettingsRaw {
    fn from(s: ExportSettings) -> Self {
        ExportSettingsRaw {
            mode: match s.mode {
                ExportMode::Separate => "separate",
                ExportMode::Merge => "merge",
            }
            .into(),
            cut_mode: match s.cut_mode {
                CutMode::Keyframe => "keyframe",
                CutMode::Exact => "exact",
            }
            .into(),
            snap: match s.snap {
                SnapMode::Nearest => "nearest",
                SnapMode::Before => "before",
                SnapMode::After => "after",
            }
            .into(),
            container: s.container.map(|c| container_name(c).to_string()),
            chapters_merge: s.chapters_merge,
            chapters_separate: s.chapters_separate,
            template_cut: s.template_cut,
            template_cut_merged: s.template_cut_merged,
            location: match s.location {
                OutputLocation::NextToSource => "next_to_source",
                OutputLocation::WorkingFolder => "working_folder",
            }
            .into(),
            working_folder: s.working_folder,
            write_log: s.write_log,
            capture_format: match s.capture_format {
                ImageFormat::Png => "png",
                ImageFormat::Jpeg => "jpeg",
            }
            .into(),
            on_exists: match s.on_exists {
                OnExists::AutoNumber => "auto_number",
                OnExists::Overwrite => "overwrite",
            }
            .into(),
        }
    }
}

impl From<ExportSettingsRaw> for ExportSettings {
    fn from(r: ExportSettingsRaw) -> Self {
        let d = ExportSettings::default();
        ExportSettings {
            mode: match r.mode.as_str() {
                "merge" => ExportMode::Merge,
                "separate" => ExportMode::Separate,
                _ => d.mode,
            },
            cut_mode: match r.cut_mode.as_str() {
                "exact" => CutMode::Exact,
                _ => d.cut_mode,
            },
            snap: match r.snap.as_str() {
                "nearest" => SnapMode::Nearest,
                "after" => SnapMode::After,
                _ => d.snap,
            },
            container: r.container.as_deref().and_then(container_parse),
            chapters_merge: r.chapters_merge,
            chapters_separate: r.chapters_separate,
            template_cut: r.template_cut,
            template_cut_merged: r.template_cut_merged,
            location: match r.location.as_str() {
                "working_folder" => OutputLocation::WorkingFolder,
                _ => d.location,
            },
            working_folder: r.working_folder,
            write_log: r.write_log,
            capture_format: match r.capture_format.as_str() {
                "jpeg" => ImageFormat::Jpeg,
                _ => d.capture_format,
            },
            on_exists: match r.on_exists.as_str() {
                "overwrite" => OnExists::Overwrite,
                _ => d.on_exists,
            },
        }
    }
}

pub fn config_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("SHARPCUT_CONFIG_DIR") {
        return PathBuf::from(dir);
    }
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("SharpCut")
}

pub fn settings_path(dir: &Path) -> PathBuf {
    dir.join("settings.ron")
}

impl Settings {
    /// Never fails: a corrupt file is moved to `settings.ron.bad` (replacing any older one) so it is not overwritten by the next save.
    pub fn load(path: &Path) -> Settings {
        let text = match fs::read(path) {
            Ok(bytes) => String::from_utf8(bytes).ok(),
            Err(_) => return Settings::default(),
        };
        match text.and_then(|t| ron::from_str::<Settings>(&t).ok()) {
            Some(s) => s.validated(),
            None => {
                let mut bad = path.as_os_str().to_os_string();
                bad.push(".bad");
                let bad = PathBuf::from(bad);
                let _ = fs::remove_file(&bad);
                let _ = fs::rename(path, &bad);
                Settings::default()
            }
        }
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        self.save_with_hook(path, || Ok(()))
    }

    pub fn save_with_hook(
        &self,
        path: &Path,
        before_rename: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        let text = ron::ser::to_string_pretty(self, ron::ser::PrettyConfig::default())
            .map_err(io::Error::other)?;
        fsutil::atomic_write_with_hook(path, text.as_bytes(), before_rename)
    }

    fn validated(mut self) -> Settings {
        self.volume = if self.volume.is_nan() {
            Settings::default().volume
        } else {
            self.volume.clamp(0.0, 1.0)
        };
        if let Some((w, h)) = self.window
            && (w == 0 || h == 0 || w > MAX_WINDOW_DIM || h > MAX_WINDOW_DIM)
        {
            self.window = None;
        }
        if self
            .language
            .as_deref()
            .is_some_and(|l| !LANGUAGES.contains(&l))
        {
            self.language = None;
        }
        self
    }
}
