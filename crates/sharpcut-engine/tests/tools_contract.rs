use sharpcut_engine::settings::Settings;
use sharpcut_engine::tools::TranscodeOptions;

#[test]
fn default_options_round_trip_through_ron() {
    let text = ron::to_string(&TranscodeOptions::default()).unwrap();
    let back: TranscodeOptions = ron::from_str(&text).unwrap();
    assert_eq!(
        format!("{back:?}"),
        format!("{:?}", TranscodeOptions::default())
    );
}

#[test]
fn old_settings_files_turn_hardware_encoding_on() {
    let old: Settings = ron::from_str("(hardware_decode: false)").unwrap();
    assert!(old.hardware_encode);
    assert_eq!(old.chapters_start_name, "");
}
