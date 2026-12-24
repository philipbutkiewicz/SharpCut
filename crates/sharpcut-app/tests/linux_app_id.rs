use sharpcut_app::LINUX_APP_ID;

#[test]
fn the_menu_entry_is_named_after_the_app_id_and_claims_its_windows() {
    let path = format!(
        "{}/../../packaging/linux/{LINUX_APP_ID}.desktop",
        env!("CARGO_MANIFEST_DIR")
    );
    let entry = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    for key in ["Icon", "StartupWMClass"] {
        let line = format!("{key}={LINUX_APP_ID}");
        assert!(entry.lines().any(|l| l == line), "{line}");
    }
}
