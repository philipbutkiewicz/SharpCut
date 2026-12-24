use sharpcut_engine::audio::{AudioSettings, BitDepth, DeviceFormat, DeviceInfo};
use sharpcut_engine::cache::{self, CacheDisk};
use sharpcut_engine::settings::{
    Appearance, ColorScheme, Renderer, Settings, VideoFiltering, VideoScaling,
};

use crate::language::Language;

pub const TONE_HZ: f32 = 440.0;
const TONE_LEVEL: f32 = 0.2;
const FADE_MILLIS: u32 = 8;

/// Translated by the UI (`@tr`) and handed in, because the model has no gettext.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Texts {
    pub system_default: String,
    pub not_connected: String,
    pub float_depth: String,
}

/// Translated by the UI (`@tr`) and handed in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoTexts {
    pub fit: String,
    pub fill: String,
    pub original: String,
    pub stretch: String,
    pub linear: String,
    pub nearest: String,
    pub automatic: String,
}

pub fn bit_depth_name(depth: BitDepth) -> &'static str {
    match depth {
        BitDepth::I16 => "16-bit",
        BitDepth::I24 => "24-bit",
        BitDepth::I32 => "32-bit",
        BitDepth::F32 => "32-bit float",
    }
}

pub fn rate_name(rate: u32) -> String {
    if rate.is_multiple_of(1000) {
        format!("{} kHz", rate / 1000)
    } else {
        format!("{:.1} kHz", rate as f64 / 1000.0)
    }
}

/// Edits a copy of the audio settings against the devices found on the machine.
/// Option index 0 is always "System default"; a stored device that is gone is kept
/// as the last option so that Apply never silently drops it.
#[derive(Clone, Debug)]
pub struct DialogModel {
    devices: Vec<DeviceInfo>,
    missing: Option<String>,
    device: Option<String>,
    rate: Option<u32>,
    depth: Option<BitDepth>,
    /// Override the system settings; without it rate and depth are only shown.
    pub exclusive: bool,
    pub hardware_decode: bool,
    pub hardware_encode: bool,
    pub autosave_project: bool,
    pub follow_playhead: bool,
    pub check_updates: bool,
    pub scaling: VideoScaling,
    pub filtering: VideoFiltering,
    pub renderer: Renderer,
    pub color_scheme: ColorScheme,
    pub appearance: Appearance,
    language: Option<Language>,
    pub wheel_step_ms: u32,
    pub wheel_reverse: bool,
    pub cache_limit_percent: u32,
    pub history_mb: u32,
    pub disk: CacheDisk,
}

/// Renderers this platform can run; the first is always `Auto`.
pub fn renderers() -> &'static [Renderer] {
    #[cfg(target_os = "macos")]
    return &[Renderer::Auto, Renderer::Metal];
    #[cfg(target_os = "windows")]
    return &[Renderer::Auto, Renderer::Dx12];
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    &[Renderer::Auto]
}

/// The backend a setting really selects. Mirrors `gpu::backends_for`: one native backend per platform.
pub fn resolved_renderer(_: Renderer) -> Renderer {
    if cfg!(target_os = "windows") {
        Renderer::Dx12
    } else if cfg!(target_os = "macos") {
        Renderer::Metal
    } else {
        Renderer::Auto
    }
}

/// Whether the choice can change anything; it cannot while every option resolves to one backend.
pub fn renderer_choice_matters() -> bool {
    let mut all = renderers().iter().map(|&r| resolved_renderer(r));
    let first = all.next();
    all.any(|r| Some(r) != first)
}

/// Falls back to `Auto` for a renderer this platform lacks.
pub fn effective_renderer(r: Renderer) -> Renderer {
    if renderers().contains(&r) {
        r
    } else {
        Renderer::Auto
    }
}

fn size_text(bytes: u64) -> String {
    let gb = bytes as f64 / f64::from(1u32 << 30);
    if gb < 1.0 {
        format!("{} MB", bytes >> 20)
    } else if gb < 10.0 {
        format!("{gb:.1} GB")
    } else {
        format!("{gb:.0} GB")
    }
}

impl DialogModel {
    pub fn new(devices: Vec<DeviceInfo>, stored: &Settings) -> DialogModel {
        let mut devices = devices;
        let mut missing = None;
        if let Some(name) = &stored.audio.device
            && !devices.iter().any(|d| &d.name == name)
        {
            missing = Some(name.clone());
            devices.push(DeviceInfo {
                name: name.clone(),
                is_default: false,
                current: None,
                formats: Vec::new(),
            });
        }
        let mut model = DialogModel {
            devices,
            missing,
            device: stored.audio.device.clone(),
            rate: stored.audio.sample_rate,
            depth: stored.audio.bit_depth,
            exclusive: stored.audio.exclusive,
            hardware_decode: stored.hardware_decode,
            hardware_encode: stored.hardware_encode,
            autosave_project: stored.autosave_project,
            follow_playhead: stored.select_cut_under_playhead,
            check_updates: stored.check_for_updates,
            scaling: stored.video_scaling,
            filtering: stored.video_filtering,
            renderer: stored.renderer,
            color_scheme: stored.color_scheme,
            appearance: stored.appearance,
            language: stored.language.as_deref().and_then(Language::parse),
            wheel_step_ms: stored.wheel_step_ms,
            wheel_reverse: stored.wheel_reverse,
            cache_limit_percent: stored.cache_limit_percent,
            history_mb: stored.history_mb,
            disk: CacheDisk::default(),
        };
        model.drop_unsupported();
        model
    }

    pub fn with_disk(self, disk: CacheDisk) -> DialogModel {
        DialogModel { disk, ..self }
    }

    fn current(&self) -> Option<&DeviceInfo> {
        match &self.device {
            Some(name) => self.devices.iter().find(|d| &d.name == name),
            None => self.devices.iter().find(|d| d.is_default),
        }
    }

    pub fn device_labels(&self, texts: &Texts) -> Vec<String> {
        std::iter::once(texts.system_default.clone())
            .chain(self.devices.iter().map(|d| {
                if self.missing.as_ref() != Some(&d.name) {
                    d.name.clone()
                } else {
                    format!("{} ({})", d.name, texts.not_connected)
                }
            }))
            .collect()
    }

    pub fn device_index(&self) -> usize {
        match &self.device {
            None => 0,
            Some(name) => {
                1 + self
                    .devices
                    .iter()
                    .position(|d| &d.name == name)
                    .unwrap_or(0)
            }
        }
    }

    fn formats(&self) -> &[DeviceFormat] {
        self.current().map_or(&[], |d| &d.formats)
    }

    fn system(&self) -> Option<DeviceFormat> {
        self.current().and_then(|d| d.current)
    }

    /// A choice the device's list cannot confirm (it is not connected) is listed as it is.
    fn rates(&self) -> Vec<u32> {
        let mut rates: Vec<u32> = self.formats().iter().map(|f| f.rate).collect();
        if rates.is_empty() {
            rates.extend(self.rate);
        }
        rates.sort_unstable();
        rates.dedup();
        rates
    }

    /// Those that go with the rate in effect.
    fn depths(&self) -> Vec<BitDepth> {
        let rate = self.rate.or(self.system().map(|f| f.rate));
        let at_rate = |f: &&DeviceFormat| Some(f.rate) == rate;
        let any = !self.formats().iter().any(|f| at_rate(&f));
        let mut depths: Vec<BitDepth> = self
            .formats()
            .iter()
            .filter(|f| any || at_rate(f))
            .map(|f| f.depth)
            .collect();
        if self.formats().is_empty() {
            depths.extend(self.depth);
        }
        depths.sort_unstable();
        depths.dedup();
        depths
    }

    fn drop_unsupported(&mut self) {
        if !self.exclusive || self.formats().is_empty() {
            return;
        }
        if self.rate.is_some_and(|r| !self.rates().contains(&r)) {
            self.rate = None;
        }
        if self.depth.is_some_and(|d| !self.depths().contains(&d)) {
            self.depth = None;
        }
    }

    fn depth_label(depth: BitDepth, texts: &Texts) -> String {
        match depth {
            BitDepth::F32 => texts.float_depth.clone(),
            d => bit_depth_name(d).to_string(),
        }
    }

    pub fn rate_labels(&self, texts: &Texts) -> Vec<String> {
        if !self.exclusive {
            let rate = self.system().map(|f| rate_name(f.rate));
            return vec![rate.unwrap_or_else(|| texts.system_default.clone())];
        }
        std::iter::once(texts.system_default.clone())
            .chain(self.rates().into_iter().map(rate_name))
            .collect()
    }

    pub fn depth_labels(&self, texts: &Texts) -> Vec<String> {
        if !self.exclusive {
            let depth = self.system().map(|f| Self::depth_label(f.depth, texts));
            return vec![depth.unwrap_or_else(|| texts.system_default.clone())];
        }
        std::iter::once(texts.system_default.clone())
            .chain(
                self.depths()
                    .into_iter()
                    .map(|d| Self::depth_label(d, texts)),
            )
            .collect()
    }

    pub fn rate_index(&self) -> usize {
        self.rate
            .filter(|_| self.exclusive)
            .and_then(|r| self.rates().iter().position(|&x| x == r))
            .map_or(0, |i| i + 1)
    }

    pub fn depth_index(&self) -> usize {
        self.depth
            .filter(|_| self.exclusive)
            .and_then(|d| self.depths().iter().position(|&x| x == d))
            .map_or(0, |i| i + 1)
    }

    pub fn set_exclusive(&mut self, on: bool) {
        self.exclusive = on;
        self.drop_unsupported();
    }

    /// Index 0 means "System default" and clears the device, rate and depth.
    /// A device keeps the rate and depth it also supports and drops the rest.
    pub fn select_device(&mut self, index: usize) {
        let Some(device) = index.checked_sub(1).and_then(|i| self.devices.get(i)) else {
            self.device = None;
            self.rate = None;
            self.depth = None;
            return;
        };
        self.device = Some(device.name.clone());
        self.drop_unsupported();
    }

    pub fn select_rate(&mut self, index: usize) {
        if !self.exclusive {
            return;
        }
        self.rate = index
            .checked_sub(1)
            .and_then(|i| self.rates().get(i).copied());
        self.drop_unsupported();
    }

    pub fn select_depth(&mut self, index: usize) {
        if !self.exclusive {
            return;
        }
        self.depth = index
            .checked_sub(1)
            .and_then(|i| self.depths().get(i).copied());
    }

    pub fn select_language(&mut self, index: usize) {
        self.language = index
            .checked_sub(1)
            .and_then(|i| Language::ALL.get(i).copied());
    }

    pub fn language_index(&self) -> usize {
        self.language.map_or(0, |l| l.index() + 1)
    }

    pub fn language_labels(texts: &Texts) -> Vec<String> {
        std::iter::once(texts.system_default.clone())
            .chain(Language::ALL.iter().map(|l| l.native_name().to_string()))
            .collect()
    }

    /// The offered steps, and a hand-edited one so that it stays.
    pub fn wheel_steps(&self) -> Vec<u32> {
        let mut steps = vec![250, 500, 1000, 5000, 10_000, self.wheel_step_ms];
        steps.sort_unstable();
        steps.dedup();
        steps
    }

    pub fn wheel_step_labels(&self) -> Vec<String> {
        self.wheel_steps()
            .iter()
            .map(|&ms| format!("{} s", f64::from(ms) / 1000.0))
            .collect()
    }

    pub fn wheel_step_index(&self) -> usize {
        self.wheel_steps()
            .iter()
            .position(|&s| s == self.wheel_step_ms)
            .unwrap_or(0)
    }

    pub fn select_wheel_step(&mut self, index: usize) {
        if let Some(&s) = self.wheel_steps().get(index) {
            self.wheel_step_ms = s;
        }
    }

    /// The offered percentages, and one set by hand in the settings file.
    fn cache_percents(&self) -> Vec<u32> {
        let mut percents = vec![1, 2, 5, 10, 20, 30, self.cache_limit_percent];
        percents.sort_unstable();
        percents.dedup();
        percents
    }

    pub fn cache_labels(&self) -> Vec<String> {
        self.cache_percents()
            .into_iter()
            .map(|p| format!("{p} % ({})", size_text(cache::limit_bytes(p, &self.disk))))
            .collect()
    }

    pub fn cache_used(&self) -> String {
        size_text(self.disk.used)
    }

    pub fn cache_index(&self) -> usize {
        self.cache_percents()
            .iter()
            .position(|&p| p == self.cache_limit_percent)
            .unwrap_or(0)
    }

    pub fn select_cache(&mut self, index: usize) {
        if let Some(&p) = self.cache_percents().get(index) {
            self.cache_limit_percent = p;
        }
    }

    pub const HISTORY_MB: [u32; 5] = [128, 256, 512, 1024, 2048];

    pub fn history_labels() -> Vec<String> {
        Self::HISTORY_MB
            .iter()
            .map(|&mb| size_text(u64::from(mb) << 20))
            .collect()
    }

    pub fn history_index(&self) -> usize {
        Self::HISTORY_MB
            .iter()
            .position(|&mb| mb == self.history_mb)
            .unwrap_or(2)
    }

    pub fn select_history(&mut self, index: usize) {
        if let Some(&mb) = Self::HISTORY_MB.get(index) {
            self.history_mb = mb;
        }
    }

    pub fn color_scheme_index(&self) -> usize {
        ColorScheme::ALL
            .iter()
            .position(|&v| v == self.color_scheme)
            .unwrap_or(0)
    }

    pub fn select_color_scheme(&mut self, index: usize) {
        self.color_scheme = ColorScheme::ALL.get(index).copied().unwrap_or_default();
    }

    pub fn appearance_index(&self) -> usize {
        Appearance::ALL
            .iter()
            .position(|&v| v == self.appearance)
            .unwrap_or(0)
    }

    pub fn select_appearance(&mut self, index: usize) {
        self.appearance = Appearance::ALL.get(index).copied().unwrap_or_default();
    }

    pub fn scaling_labels(texts: &VideoTexts) -> Vec<String> {
        vec![
            texts.fit.clone(),
            texts.fill.clone(),
            texts.original.clone(),
            texts.stretch.clone(),
        ]
    }

    pub fn scaling_index(&self) -> usize {
        VideoScaling::ALL
            .iter()
            .position(|&v| v == self.scaling)
            .unwrap_or(0)
    }

    pub fn select_scaling(&mut self, index: usize) {
        self.scaling = VideoScaling::ALL.get(index).copied().unwrap_or_default();
    }

    pub fn filtering_labels(texts: &VideoTexts) -> Vec<String> {
        vec![texts.linear.clone(), texts.nearest.clone()]
    }

    pub fn filtering_index(&self) -> usize {
        VideoFiltering::ALL
            .iter()
            .position(|&v| v == self.filtering)
            .unwrap_or(0)
    }

    pub fn select_filtering(&mut self, index: usize) {
        self.filtering = VideoFiltering::ALL.get(index).copied().unwrap_or_default();
    }

    pub fn renderer_labels(texts: &VideoTexts) -> Vec<String> {
        renderers()
            .iter()
            .map(|r| match r {
                Renderer::Auto => texts.automatic.clone(),
                Renderer::Metal => "Metal".to_string(),
                Renderer::Dx12 => "DirectX 12".to_string(),
            })
            .collect()
    }

    pub fn renderer_index(&self) -> usize {
        renderers()
            .iter()
            .position(|&r| r == effective_renderer(self.renderer))
            .unwrap_or(0)
    }

    pub fn select_renderer(&mut self, index: usize) {
        self.renderer = renderers().get(index).copied().unwrap_or_default();
    }

    pub fn audio_settings(&self) -> AudioSettings {
        AudioSettings {
            device: self.device.clone(),
            sample_rate: self.rate,
            bit_depth: self.depth,
            exclusive: self.exclusive,
        }
    }

    /// Only the edited fields change; volume, mute and window stay as the Session last reported.
    pub fn apply_to(&self, latest: &Settings) -> Settings {
        Settings {
            hardware_decode: self.hardware_decode,
            hardware_encode: self.hardware_encode,
            autosave_project: self.autosave_project,
            select_cut_under_playhead: self.follow_playhead,
            check_for_updates: self.check_updates,
            wheel_step_ms: self.wheel_step_ms,
            wheel_reverse: self.wheel_reverse,
            cache_limit_percent: self.cache_limit_percent,
            history_mb: self.history_mb,
            video_scaling: self.scaling,
            video_filtering: self.filtering,
            renderer: self.renderer,
            color_scheme: self.color_scheme,
            appearance: self.appearance,
            audio: self.audio_settings(),
            language: self.language.map(|l| l.code().to_string()),
            ..latest.clone()
        }
    }
}

/// Interleaved f32 with short fades so that the start and end do not click.
pub fn tone(sample_rate: u32, channels: u16, millis: u32) -> Vec<f32> {
    let frames = (sample_rate as u64 * millis as u64 / 1000) as usize;
    let fade = ((sample_rate as u64 * FADE_MILLIS as u64 / 1000) as usize).max(1);
    let channels = channels.max(1) as usize;
    let mut out = Vec::with_capacity(frames * channels);
    for i in 0..frames {
        let phase = 2.0 * std::f32::consts::PI * TONE_HZ * (i as f32 / sample_rate as f32);
        let edge = i.min(frames - 1 - i);
        let envelope = (edge as f32 / fade as f32).min(1.0);
        let v = phase.sin() * TONE_LEVEL * envelope;
        out.extend(std::iter::repeat_n(v, channels));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(name: &str, default: bool, rates: &[u32], depths: &[BitDepth]) -> DeviceInfo {
        let formats = rates
            .iter()
            .flat_map(|&rate| {
                depths
                    .iter()
                    .map(move |&depth| DeviceFormat { rate, depth })
            })
            .collect::<Vec<_>>();
        DeviceInfo {
            name: name.into(),
            is_default: default,
            current: formats.first().copied(),
            formats,
        }
    }

    fn texts() -> Texts {
        Texts {
            system_default: "System default".into(),
            not_connected: "not connected".into(),
            float_depth: "32-bit float".into(),
        }
    }

    fn devices() -> Vec<DeviceInfo> {
        vec![
            dev(
                "Speakers",
                true,
                &[44_100, 48_000],
                &[BitDepth::I16, BitDepth::F32],
            ),
            dev(
                "DAC",
                false,
                &[48_000, 96_000, 192_000],
                &[BitDepth::I24, BitDepth::I32],
            ),
        ]
    }

    fn overriding(
        device: Option<&str>,
        rate: Option<u32>,
        depth: Option<BitDepth>,
    ) -> AudioSettings {
        AudioSettings {
            device: device.map(str::to_string),
            sample_rate: rate,
            bit_depth: depth,
            exclusive: true,
        }
    }

    fn model(stored: AudioSettings) -> DialogModel {
        DialogModel::new(
            devices(),
            &Settings {
                audio: stored,
                ..Settings::default()
            },
        )
    }

    #[test]
    fn system_default_is_first_and_selected_by_default() {
        let m = model(overriding(None, None, None));
        let labels = m.device_labels(&texts());
        assert_eq!(labels, ["System default", "Speakers", "DAC"]);
        assert_eq!(m.device_index(), 0);
        assert_eq!(m.rate_index(), 0);
        assert_eq!(m.depth_index(), 0);
        assert_eq!(m.rate_labels(&texts())[0], "System default");
        assert_eq!(m.depth_labels(&texts())[0], "System default");
    }

    #[test]
    fn the_override_is_off_by_default_and_shows_the_system_values() {
        let mut m = model(AudioSettings::default());
        assert!(!m.exclusive);
        assert_eq!(m.rate_labels(&texts()), ["44.1 kHz"]);
        assert_eq!(m.depth_labels(&texts()), ["16-bit"]);
        m.select_device(2);
        assert_eq!(m.rate_labels(&texts()), ["48 kHz"]);
        assert_eq!(m.depth_labels(&texts()), ["24-bit"]);
        assert_eq!((m.rate_index(), m.depth_index()), (0, 0));
        m.select_rate(1);
        assert_eq!(m.audio_settings().sample_rate, None);
    }

    #[test]
    fn switching_the_override_off_keeps_the_choices_for_next_time() {
        let stored = overriding(Some("DAC"), Some(96_000), Some(BitDepth::I32));
        let mut m = model(stored.clone());
        m.set_exclusive(false);
        assert_eq!(m.rate_labels(&texts()), ["48 kHz"]);
        assert!(!m.audio_settings().exclusive);
        assert_eq!(m.audio_settings().sample_rate, Some(96_000));
        m.set_exclusive(true);
        assert_eq!(m.audio_settings(), stored);
    }

    #[test]
    fn only_valid_combinations_are_offered() {
        let mut list = devices();
        list[1].formats = vec![
            DeviceFormat {
                rate: 48_000,
                depth: BitDepth::I16,
            },
            DeviceFormat {
                rate: 96_000,
                depth: BitDepth::I24,
            },
        ];
        list[1].current = Some(list[1].formats[0]);
        let mut m = DialogModel::new(list, &Settings::default());
        m.set_exclusive(true);
        m.select_device(2);
        assert_eq!(m.depth_labels(&texts()), ["System default", "16-bit"]);
        m.select_depth(1);
        m.select_rate(2);
        assert_eq!(m.depth_labels(&texts()), ["System default", "24-bit"]);
        assert_eq!(m.audio_settings().bit_depth, None);
    }

    #[test]
    fn a_stored_value_the_connected_device_lacks_is_dropped_under_the_override() {
        let m = model(overriding(
            Some("Speakers"),
            Some(32_000),
            Some(BitDepth::I32),
        ));
        assert_eq!(m.audio_settings(), overriding(Some("Speakers"), None, None));
    }

    #[test]
    fn selecting_system_default_clears_everything() {
        let mut m = model(AudioSettings {
            device: Some("DAC".into()),
            sample_rate: Some(96_000),
            bit_depth: Some(BitDepth::I24),
            exclusive: true,
        });
        m.select_device(0);
        assert_eq!(m.audio_settings(), overriding(None, None, None));
    }

    #[test]
    fn selecting_a_device_and_a_rate_yields_exactly_those_values() {
        let mut m = model(overriding(None, None, None));
        m.select_device(2);
        assert_eq!(
            m.rate_labels(&texts()),
            ["System default", "48 kHz", "96 kHz", "192 kHz"]
        );
        m.select_rate(2);
        assert_eq!(
            m.audio_settings(),
            overriding(Some("DAC"), Some(96_000), None)
        );
        m.select_depth(1);
        assert_eq!(m.audio_settings().bit_depth, Some(BitDepth::I24));
        assert_eq!(m.rate_index(), 2);
        assert_eq!(m.depth_index(), 1);
    }

    #[test]
    fn changing_device_resets_unsupported_rate_and_depth_only() {
        let mut m = model(overriding(Some("DAC"), Some(48_000), Some(BitDepth::I24)));
        m.select_device(1);
        assert_eq!(
            m.audio_settings(),
            overriding(Some("Speakers"), Some(48_000), None)
        );
        m.select_rate(1);
        m.select_device(2);
        assert_eq!(m.audio_settings().sample_rate, None);
    }

    #[test]
    fn system_default_offers_the_default_devices_formats() {
        let m = model(overriding(None, None, None));
        assert_eq!(
            m.rate_labels(&texts()),
            ["System default", "44.1 kHz", "48 kHz"]
        );
        assert_eq!(
            m.depth_labels(&texts()),
            ["System default", "16-bit", "32-bit float"]
        );
    }

    #[test]
    fn a_missing_device_stays_selectable_and_survives_apply() {
        let stored = overriding(Some("USB Headset"), Some(32_000), Some(BitDepth::I16));
        let m = model(stored.clone());
        let labels = m.device_labels(&texts());
        assert_eq!(labels.last().unwrap(), "USB Headset (not connected)");
        assert_eq!(m.device_index(), 3);
        assert_eq!(m.rate_index(), 1);
        assert_eq!(m.depth_index(), 1);
        assert_eq!(m.audio_settings(), stored);
    }

    #[test]
    fn apply_changes_only_the_edited_fields() {
        let latest = Settings {
            volume: 0.3,
            muted: true,
            window: Some((800, 600)),
            ..Settings::default()
        };
        let mut m = DialogModel::new(devices(), &latest);
        m.hardware_decode = false;
        m.select_device(1);
        let out = m.apply_to(&latest);
        assert!(!out.hardware_decode);
        assert_eq!(out.audio.device.as_deref(), Some("Speakers"));
        assert_eq!(
            (out.volume, out.muted, out.window),
            (0.3, true, Some((800, 600)))
        );
    }

    #[test]
    fn bit_depth_names() {
        assert_eq!(bit_depth_name(BitDepth::I16), "16-bit");
        assert_eq!(bit_depth_name(BitDepth::I24), "24-bit");
        assert_eq!(bit_depth_name(BitDepth::I32), "32-bit");
        assert_eq!(bit_depth_name(BitDepth::F32), "32-bit float");
        assert_eq!(rate_name(44_100), "44.1 kHz");
    }

    #[test]
    fn tone_has_the_right_length_frequency_and_quiet_edges() {
        let t = tone(48_000, 2, 250);
        assert_eq!(t.len(), 12_000 * 2);
        assert!(t.chunks(2).all(|f| f[0] == f[1]));
        assert_eq!(t[0], 0.0);
        assert!(t.iter().all(|s| s.abs() <= TONE_LEVEL + 1e-6));
        let left: Vec<f32> = t.chunks(2).map(|f| f[0]).collect();
        let crossings = left
            .windows(2)
            .filter(|w| w[0] <= 0.0 && w[1] > 0.0)
            .count();
        assert!((crossings as i32 - 110).abs() <= 1, "{crossings}");
        assert!(left.iter().cloned().fold(0.0, f32::max) > 0.19);
    }

    #[test]
    fn tone_handles_degenerate_input() {
        assert!(tone(48_000, 2, 0).is_empty());
        assert_eq!(tone(44_100, 0, 10).len(), 441);
    }

    #[test]
    fn language_selection_maps_indexes_and_applies_only_that_field() {
        let latest = Settings {
            volume: 0.3,
            ..Settings::default()
        };
        let mut m = DialogModel::new(Vec::new(), &latest);
        assert_eq!(
            DialogModel::language_labels(&texts()),
            [
                "System default",
                "English",
                "Deutsch",
                "Español",
                "Français",
                "Italiano",
                "日本語",
                "한국어",
                "Polski",
                "简体中文"
            ]
        );
        assert_eq!(m.language_index(), 0);
        m.select_language(6);
        assert_eq!(m.language_index(), 6);
        let out = m.apply_to(&latest);
        assert_eq!(out.language.as_deref(), Some("ja"));
        assert_eq!(
            Settings {
                language: None,
                ..out
            },
            latest
        );
        m.select_language(0);
        assert_eq!(m.apply_to(&latest), latest);
    }

    #[test]
    fn color_scheme_selection_maps_indexes() {
        let latest = Settings::default();
        let mut m = DialogModel::new(Vec::new(), &latest);
        assert_eq!(m.color_scheme_index(), 0);
        m.select_color_scheme(1);
        assert_eq!(m.color_scheme_index(), 1);
        let out = m.apply_to(&latest);
        assert_eq!(out.color_scheme, ColorScheme::BlueGreen);
        m.select_color_scheme(99);
        assert_eq!(m.apply_to(&latest), latest);
    }

    #[test]
    fn appearance_selection_maps_indexes() {
        let latest = Settings::default();
        let mut m = DialogModel::new(Vec::new(), &latest);
        assert_eq!(m.appearance_index(), 0);
        m.select_appearance(2);
        assert_eq!(m.apply_to(&latest).appearance, Appearance::Dark);
        m.select_appearance(99);
        assert_eq!(m.apply_to(&latest), latest);
    }

    fn video_texts() -> VideoTexts {
        VideoTexts {
            fit: "Fit".into(),
            fill: "Fill".into(),
            original: "Original size".into(),
            stretch: "Stretch".into(),
            linear: "Linear".into(),
            nearest: "Nearest".into(),
            automatic: "Automatic".into(),
        }
    }

    #[test]
    fn video_selection_maps_indexes_and_defaults() {
        let t = video_texts();
        let mut m = DialogModel::new(Vec::new(), &Settings::default());
        assert_eq!(
            (m.scaling_index(), m.filtering_index(), m.renderer_index()),
            (0, 0, 0)
        );
        assert!(m.autosave_project);
        assert_eq!(
            DialogModel::scaling_labels(&t),
            ["Fit", "Fill", "Original size", "Stretch"]
        );
        assert_eq!(DialogModel::filtering_labels(&t), ["Linear", "Nearest"]);
        assert_eq!(DialogModel::renderer_labels(&t)[0], "Automatic");
        for (i, want) in [
            VideoScaling::Fit,
            VideoScaling::Fill,
            VideoScaling::Original,
            VideoScaling::Stretch,
        ]
        .into_iter()
        .enumerate()
        {
            m.select_scaling(i);
            assert_eq!((m.scaling, m.scaling_index()), (want, i));
        }
        m.select_scaling(99);
        assert_eq!(m.scaling, VideoScaling::Fit);
        m.select_filtering(1);
        assert_eq!(m.filtering, VideoFiltering::Nearest);
        m.select_filtering(99);
        assert_eq!(m.filtering, VideoFiltering::Linear);
        m.select_renderer(99);
        assert_eq!(m.renderer, Renderer::Auto);
        if renderers().len() > 1 {
            m.select_renderer(1);
            assert_eq!(m.renderer, renderers()[1]);
            assert_eq!(m.renderer_index(), 1);
        }
    }

    #[test]
    fn video_edits_apply_only_their_fields_and_round_trip() {
        let latest = Settings {
            volume: 0.3,
            ..Settings::default()
        };
        let mut m = DialogModel::new(Vec::new(), &latest);
        m.select_scaling(2);
        m.select_filtering(1);
        m.autosave_project = false;
        let out = m.apply_to(&latest);
        assert_eq!(out.video_scaling, VideoScaling::Original);
        assert_eq!(out.video_filtering, VideoFiltering::Nearest);
        assert!(!out.autosave_project);
        assert_eq!(out.volume, 0.3);
        let m2 = DialogModel::new(Vec::new(), &out);
        assert_eq!((m2.scaling_index(), m2.filtering_index()), (2, 1));
        assert!(!m2.autosave_project);
    }

    #[test]
    fn a_renderer_this_platform_lacks_shows_as_automatic() {
        let foreign = if cfg!(target_os = "macos") {
            Renderer::Dx12
        } else {
            Renderer::Metal
        };
        assert_eq!(effective_renderer(foreign), Renderer::Auto);
        let m = DialogModel::new(
            Vec::new(),
            &Settings {
                renderer: foreign,
                ..Settings::default()
            },
        );
        assert_eq!(m.renderer_index(), 0);
    }
    #[test]
    fn history_options_are_the_five_sizes_and_the_choice_is_stored() {
        let mut m = DialogModel::new(Vec::new(), &Settings::default());
        assert_eq!(
            DialogModel::history_labels(),
            ["128 MB", "256 MB", "512 MB", "1.0 GB", "2.0 GB"]
        );
        assert_eq!(m.history_index(), 2);
        m.select_history(4);
        assert_eq!(m.apply_to(&Settings::default()).history_mb, 2048);
        m.select_history(9);
        assert_eq!(m.history_index(), 4);
    }

    #[test]
    fn cache_options_are_percentages_with_the_size_they_give() {
        const GB: u64 = 1 << 30;
        let mut m = model(AudioSettings::default());
        m.disk = CacheDisk {
            total: Some(931 * GB),
            free: Some(100 * GB),
            used: GB * 3 / 4,
        };
        assert_eq!(
            m.cache_labels(),
            [
                "1 % (9.3 GB)",
                "2 % (19 GB)",
                "5 % (47 GB)",
                "10 % (93 GB)",
                "20 % (101 GB)",
                "30 % (101 GB)",
            ]
        );
        assert_eq!(m.cache_index(), 2);
        assert_eq!(m.cache_used(), "768 MB");
        m.select_cache(3);
        assert_eq!(m.apply_to(&Settings::default()).cache_limit_percent, 10);
        m.cache_limit_percent = 7;
        assert_eq!(m.cache_labels()[3], "7 % (65 GB)");
    }
}
