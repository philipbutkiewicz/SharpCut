use sharpcut_engine::export::types::ExportMode;
use sharpcut_media::export::CutMode;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::sync::Mutex;

use sharpcut_engine::audio::{AudioSettings, BitDepth};
use sharpcut_engine::settings::{
    AfterMode, Appearance, ColorScheme, Renderer, Settings, VideoFiltering, VideoScaling,
    config_dir, settings_path,
};

static ENV: Mutex<()> = Mutex::new(());

fn sample() -> Settings {
    Settings {
        show_thumbnails: false,
        show_waveform: false,
        show_detection_boxes: false,
        segments_collapsed: true,
        jobs_collapsed: false,
        advanced: sharpcut_engine::settings::AdvancedViews {
            objects: true,
            ..Default::default()
        },
        timeline_collapsed: true,
        hardware_decode: false,
        video_scaling: VideoScaling::Fill,
        video_filtering: VideoFiltering::Nearest,
        renderer: Renderer::Metal,
        color_scheme: ColorScheme::BlueGreen,
        appearance: Appearance::Dark,
        autosave_project: false,
        download_first: true,
        select_cut_under_playhead: true,
        check_for_updates: false,
        wheel_step_ms: 250,
        wheel_reverse: true,
        cache_limit_percent: 20,
        cache_folder: Some("/d/cache".into()),
        history_mb: 2048,
        hardware_encode: false,
        chapters_start_name: "Intro".into(),
        audio: AudioSettings {
            device: Some("スピーカー".into()),
            sample_rate: Some(48000),
            bit_depth: Some(BitDepth::I24),
            exclusive: true,
        },
        export: sharpcut_engine::settings::ExportSettings::default(),
        after: sharpcut_engine::settings::AfterSettings {
            export: AfterMode::Delete,
            batch: AfterMode::SaveList,
            ..Default::default()
        },
        split_minutes: 45,
        volume: 0.25,
        muted: true,
        window: Some((1280, 720)),
        language: Some("ja".into()),
        keymap: [("insert-cut".to_string(), "Mod+K".to_string())].into(),
    }
}

#[test]
fn defaults() {
    let s = Settings::default();
    assert!(!s.select_cut_under_playhead);
    assert!(s.jobs_collapsed);
    let old: Settings = ron::from_str("(volume: 0.5)").unwrap();
    assert!(!old.select_cut_under_playhead);
    assert!(s.check_for_updates && old.check_for_updates);
    assert!(s.hardware_decode);
    assert_eq!((s.cache_limit_percent, old.cache_limit_percent), (5, 5));
    let old: Settings = ron::from_str("(cache_limit_gb: 20, volume: 0.5)").unwrap();
    assert_eq!((old.cache_limit_percent, old.volume), (5, 0.5));
    assert_eq!((s.history_mb, old.history_mb), (512, 512));
    assert_eq!(s.audio.device, None);
    assert_eq!(s.window, None);
    assert!(!s.muted);
}

#[test]
fn round_trip() {
    let d = tempfile::tempdir().unwrap();
    let p = settings_path(d.path());
    assert_eq!(p.file_name().unwrap(), "settings.ron");
    sample().save(&p).unwrap();
    assert_eq!(Settings::load(&p), sample());
}

#[test]
fn missing_file_gives_defaults() {
    let d = tempfile::tempdir().unwrap();
    assert_eq!(
        Settings::load(&settings_path(d.path())),
        Settings::default()
    );
}

#[test]
fn corrupt_file_loads_defaults_and_keeps_bad_copy() {
    let d = tempfile::tempdir().unwrap();
    let p = settings_path(d.path());
    let bad = d.path().join("settings.ron.bad");
    fs::write(&p, "(((nonsense").unwrap();
    assert_eq!(Settings::load(&p), Settings::default());
    assert!(!p.exists());
    assert_eq!(fs::read_to_string(&bad).unwrap(), "(((nonsense");

    fs::write(&p, "also broken").unwrap();
    assert_eq!(Settings::load(&p), Settings::default());
    assert_eq!(fs::read_to_string(&bad).unwrap(), "also broken");
}

#[test]
fn unknown_fields_are_ignored() {
    let d = tempfile::tempdir().unwrap();
    let p = settings_path(d.path());
    fs::write(
        &p,
        "(muted: true, from_the_future: 7, audio: (device: Some(\"x\"), extra: 1))",
    )
    .unwrap();
    let s = Settings::load(&p);
    assert!(s.muted);
    assert_eq!(s.audio.device.as_deref(), Some("x"));
    assert!(!d.path().join("settings.ron.bad").exists());
}

#[test]
fn older_file_with_missing_fields_takes_defaults() {
    let d = tempfile::tempdir().unwrap();
    let p = settings_path(d.path());
    fs::write(&p, "(volume: 0.5)").unwrap();
    let s = Settings::load(&p);
    assert_eq!(s.volume, 0.5);
    assert!(s.hardware_decode);
    assert_eq!(s.window, None);
}

fn load_text(text: &str) -> Settings {
    let d = tempfile::tempdir().unwrap();
    let p = settings_path(d.path());
    fs::write(&p, text).unwrap();
    Settings::load(&p)
}

#[test]
fn volume_is_clamped_and_nan_becomes_default() {
    assert_eq!(load_text("(volume: 3.0)").volume, 1.0);
    assert_eq!(load_text("(volume: -2.0)").volume, 0.0);
    assert_eq!(
        load_text("(volume: NaN)").volume,
        Settings::default().volume
    );
}

#[test]
fn absurd_window_sizes_are_dropped() {
    assert_eq!(load_text("(window: Some((0, 600)))").window, None);
    assert_eq!(load_text("(window: Some((800, 0)))").window, None);
    assert_eq!(load_text("(window: Some((16385, 600)))").window, None);
    assert_eq!(
        load_text("(window: Some((16384, 600)))").window,
        Some((16384, 600))
    );
}

#[test]
fn a_file_from_before_the_language_field_still_loads() {
    let s = load_text("(hardware_decode: false, volume: 0.5, muted: false, window: None)");
    assert_eq!(s.language, None);
    assert!(!s.hardware_decode);
}

#[test]
fn unknown_language_becomes_none_and_known_ones_survive() {
    assert_eq!(load_text("(language: Some(\"nl\"))").language, None);
    assert_eq!(load_text("(language: Some(\"\"))").language, None);
    assert_eq!(
        load_text("(language: Some(\"pl\"))").language.as_deref(),
        Some("pl")
    );
    for code in ["en", "de", "es", "fr", "it", "ja", "ko", "pl", "zh-Hans"] {
        let s = load_text(&format!("(language: Some(\"{code}\"))"));
        assert_eq!(s.language.as_deref(), Some(code));
    }
}

#[test]
fn saving_twice_never_leaves_a_partial_file() {
    let d = tempfile::tempdir().unwrap();
    let p = settings_path(d.path());
    sample().save(&p).unwrap();
    let mut newer = sample();
    newer.volume = 0.75;
    let r = newer.save_with_hook(&p, || {
        assert_eq!(Settings::load(&p), sample());
        Err(io::Error::other("simulated crash"))
    });
    assert!(r.is_err());
    assert_eq!(Settings::load(&p), sample());
    assert!(!d.path().join("settings.ron.bad").exists());
    newer.save(&p).unwrap();
    assert_eq!(Settings::load(&p), newer);
}

#[test]
fn config_dir_honours_override() {
    let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let old: Option<OsString> = std::env::var_os("SHARPCUT_CONFIG_DIR");
    unsafe { std::env::set_var("SHARPCUT_CONFIG_DIR", "/some/where") };
    assert_eq!(config_dir(), std::path::PathBuf::from("/some/where"));
    unsafe { std::env::remove_var("SHARPCUT_CONFIG_DIR") };
    assert!(config_dir().ends_with("SharpCut"));
    if let Some(v) = old {
        unsafe { std::env::set_var("SHARPCUT_CONFIG_DIR", v) };
    }
}

#[test]
fn autosave_project_defaults_on_and_old_files_load_as_on() {
    assert!(Settings::default().autosave_project);
    let d = tempfile::tempdir().unwrap();
    let p = settings_path(d.path());
    fs::write(&p, "(volume: 0.5)").unwrap();
    assert!(Settings::load(&p).autosave_project);
}

#[test]
fn video_defaults() {
    let s = Settings::default();
    assert_eq!(s.video_scaling, VideoScaling::Fit);
    assert_eq!(s.video_filtering, VideoFiltering::Linear);
    assert_eq!(s.renderer, Renderer::Auto);
    assert!(s.autosave_project);
}

#[test]
fn a_file_from_before_the_video_fields_loads_with_defaults() {
    let s = load_text("(hardware_decode: false, volume: 0.5)");
    assert!(!s.hardware_decode);
    assert_eq!(s.video_scaling, VideoScaling::Fit);
    assert_eq!(s.video_filtering, VideoFiltering::Linear);
    assert_eq!(s.renderer, Renderer::Auto);
    assert!(s.autosave_project);
}

#[test]
fn unknown_video_values_become_the_default() {
    let s = load_text(
        r#"(video_scaling: "zoom", video_filtering: "bicubic", renderer: "opengl", volume: 0.5)"#,
    );
    assert_eq!(s.video_scaling, VideoScaling::Fit);
    assert_eq!(s.video_filtering, VideoFiltering::Linear);
    assert_eq!(s.renderer, Renderer::Auto);
    assert_eq!(s.volume, 0.5);
}

#[test]
fn known_video_values_survive() {
    let s =
        load_text(r#"(video_scaling: "original", video_filtering: "nearest", renderer: "dx12")"#);
    assert_eq!(s.video_scaling, VideoScaling::Original);
    assert_eq!(s.video_filtering, VideoFiltering::Nearest);
    assert_eq!(s.renderer, Renderer::Dx12);
}

#[test]
fn a_file_from_before_the_keymap_field_still_loads_with_no_overrides() {
    let s = load_text("(hardware_decode: false, volume: 0.5, muted: false, window: None)");
    assert!(s.keymap.is_empty());
}

#[test]
fn the_color_scheme_defaults_to_red_and_survives_a_round_trip() {
    assert_eq!(Settings::default().color_scheme, ColorScheme::Red);
    assert_eq!(load_text("(volume: 0.5)").color_scheme, ColorScheme::Red);
    assert_eq!(
        load_text(r#"(color_scheme: "blue_green")"#).color_scheme,
        ColorScheme::BlueGreen
    );
    assert_eq!(
        load_text(r#"(color_scheme: "purple")"#).color_scheme,
        ColorScheme::Red
    );
}

#[test]
fn appearance_defaults_to_system_for_old_and_unknown_values() {
    assert_eq!(Settings::default().appearance, Appearance::System);
    assert_eq!(load_text("(volume: 0.5)").appearance, Appearance::System);
    assert_eq!(
        load_text(r#"(appearance: "light")"#).appearance,
        Appearance::Light
    );
    assert_eq!(
        load_text(r#"(appearance: "sepia")"#).appearance,
        Appearance::System
    );
}

#[test]
fn write_log_defaults_off_and_is_stored() {
    assert!(!Settings::default().export.write_log);
    let s: Settings = ron::from_str("(export: (output_mode: \"merge\"))").unwrap();
    assert!(!s.export.write_log);
    let s: Settings = ron::from_str("(export: (write_log: true))").unwrap();
    assert!(s.export.write_log);
    let back: Settings = ron::from_str(&ron::to_string(&s).unwrap()).unwrap();
    assert!(back.export.write_log);
}

#[test]
fn merge_is_the_default_export_mode_and_a_saved_choice_stays() {
    assert_eq!(Settings::default().export.mode, ExportMode::Merge);
    assert_eq!(load_text("(export: ())").export.mode, ExportMode::Merge);
    let s = load_text("(export: (output_mode: \"separate\"))");
    assert_eq!(s.export.mode, ExportMode::Separate);
}

#[test]
fn the_old_export_mode_key_is_ignored_and_the_other_export_settings_stay() {
    let s = load_text(
        "(volume: 0.5, export: (mode: \"separate\", cut_mode: \"exact\", write_log: true))",
    );
    assert_eq!(s.export.mode, ExportMode::Merge);
    assert_eq!(s.export.cut_mode, CutMode::Exact);
    assert!(s.export.write_log);
    assert_eq!(s.volume, 0.5);
}

#[test]
fn after_choices_default_to_keep_and_are_stored() {
    use sharpcut_engine::settings::AfterSettings;
    assert_eq!(Settings::default().after, AfterSettings::default());
    assert_eq!(Settings::default().after.export, AfterMode::Keep);
    let s: Settings =
        ron::from_str("(after: (batch: \"list\", merge: \"delete\", remux: \"bogus\"))").unwrap();
    assert_eq!(s.after.batch, AfterMode::SaveList);
    assert_eq!(s.after.merge, AfterMode::Delete);
    assert_eq!(s.after.remux, AfterMode::Keep);
    let back: Settings = ron::from_str(&ron::to_string(&s).unwrap()).unwrap();
    assert_eq!(back.after, s.after);
}

#[test]
fn the_part_length_is_an_hour_and_never_none() {
    assert_eq!(Settings::default().split_minutes, 60);
    let dir = tempfile::tempdir().unwrap();
    let path = settings_path(dir.path());
    fs::write(&path, "(split_minutes: 0, after: (split: \"delete\"))").unwrap();
    let s = Settings::load(&path);
    assert_eq!((s.split_minutes, s.after.split), (60, AfterMode::Delete));
}

#[test]
fn the_capture_format_is_stored_and_an_unknown_one_reads_as_png() {
    use sharpcut_media::ImageFormat;
    let dir = tempfile::tempdir().unwrap();
    let path = settings_path(dir.path());
    let mut s = Settings::default();
    assert_eq!(s.export.capture_format, ImageFormat::Png);
    s.export.capture_format = ImageFormat::Jpeg;
    s.save(&path).unwrap();
    assert_eq!(
        Settings::load(&path).export.capture_format,
        ImageFormat::Jpeg
    );
    let text = fs::read_to_string(&path)
        .unwrap()
        .replace("capture_format: \"jpeg\"", "capture_format: \"webp\"");
    fs::write(&path, text).unwrap();
    assert_eq!(
        Settings::load(&path).export.capture_format,
        ImageFormat::Png
    );
}
