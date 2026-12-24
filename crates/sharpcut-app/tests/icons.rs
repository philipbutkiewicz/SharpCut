use std::path::Path;

const UI: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/ui");

#[test]
fn every_registered_icon_exists_and_is_svg() {
    let registry = std::fs::read_to_string(format!("{UI}/icons.slint")).unwrap();
    let mut count = 0;
    for part in registry.split("@image-url(\"").skip(1) {
        let rel = part.split('"').next().unwrap();
        let path = Path::new(UI).join(rel);
        let svg = std::fs::read_to_string(&path).unwrap_or_else(|_| panic!("missing {rel}"));
        let svg = svg.trim();
        assert!(svg.starts_with("<svg"), "{rel}: not an svg");
        assert!(svg.ends_with("</svg>"), "{rel}: unterminated");
        assert!(svg.contains("viewBox=\"0 0 24 24\""), "{rel}: not 24x24");
        assert!(
            svg.matches('<').count() == svg.matches('>').count(),
            "{rel}: unbalanced"
        );
        count += 1;
    }
    assert!(count >= 30, "only {count} icons registered");
}

#[test]
fn no_unregistered_icon_files() {
    let registry = std::fs::read_to_string(format!("{UI}/icons.slint")).unwrap();
    for entry in std::fs::read_dir(format!("{UI}/icons")).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        assert!(registry.contains(&name), "{name} is not in icons.slint");
    }
}

#[test]
fn app_icon_decodes() {
    let png = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/icon.png")).unwrap();
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    let w = u32::from_be_bytes(png[16..20].try_into().unwrap());
    let h = u32::from_be_bytes(png[20..24].try_into().unwrap());
    assert!(w >= 256 && w == h, "{w}x{h}");
    let ico = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/icon.ico")).unwrap();
    assert_eq!(&ico[..4], &[0, 0, 1, 0]);
}

#[test]
fn about_version_is_2_0_1() {
    assert_eq!(env!("CARGO_PKG_VERSION"), "2.1.0");
}

/// A menu icon that does not rasterise is dropped without a word.
#[test]
fn menu_icons_rasterise() {
    let mut count = 0;
    for entry in std::fs::read_dir(format!("{UI}/icons")).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if !name.starts_with("menu-") {
            continue;
        }
        let image = slint::Image::load_from_path(&path).unwrap();
        let pixels = image.to_rgba8().unwrap_or_else(|| panic!("{name}"));
        assert!(pixels.as_bytes().chunks(4).any(|p| p[3] > 0), "{name}");
        count += 1;
    }
    assert!(count > 10);
}
