//! Renders a showcase window to PNG with the software renderer, no display needed.
//! SNAPSHOT_SMALL=1 drops the low 3 bits per channel for smaller committed files.
//! Usage: cargo run -p sharpcut-app --example snapshot -- [gallery|mock] [dark|light] [1|2] [out.png]
mod support;

use std::fs::File;
use std::io::BufWriter;
use std::path::PathBuf;

use slint::platform::software_renderer::MinimalSoftwareWindow;
use slint::platform::{PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition};

fn write_png(path: &PathBuf, w: u32, h: u32, rgb: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let file = BufWriter::new(File::create(path).unwrap());
    let mut enc = png::Encoder::new(file, w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::High);
    enc.set_filter(png::Filter::Adaptive);
    enc.write_header().unwrap().write_image_data(rgb).unwrap();
}

/// SNAPSHOT_POINTER="move x y;click x y;..." acts on the window before the picture is taken.
fn pointer(window: &std::rc::Rc<MinimalSoftwareWindow>, scale: f32, size: (u32, u32)) {
    let Some(script) = std::env::var("SNAPSHOT_POINTER")
        .ok()
        .filter(|s| !s.is_empty())
    else {
        return;
    };
    for step in script.split(';') {
        let mut words = step.split_whitespace();
        let verb = words.next().unwrap_or_default();
        let n: Vec<f32> = words.map(|w| w.parse().unwrap()).collect();
        let position = LogicalPosition::new(n[0], n[1]);
        window.dispatch_event(WindowEvent::PointerMoved { position });
        if verb == "click" {
            let button = PointerEventButton::Left;
            window.dispatch_event(WindowEvent::PointerPressed { position, button });
            window.dispatch_event(WindowEvent::PointerReleased { position, button });
        }
        std::thread::sleep(std::time::Duration::from_millis(700));
        support::render_rgb(window, size.0, size.1, scale);
    }
}

/// SNAPSHOT_KEYS="Tab Tab Escape" presses keys (Tab, Backtab, Return, Escape, Space or a character) before the picture is taken.
fn keys(window: &std::rc::Rc<MinimalSoftwareWindow>, scale: f32, size: (u32, u32)) {
    use slint::platform::Key;
    let Some(script) = std::env::var("SNAPSHOT_KEYS")
        .ok()
        .filter(|s| !s.is_empty())
    else {
        return;
    };
    for name in script.split_whitespace() {
        let text: slint::SharedString = match name {
            "Tab" => Key::Tab.into(),
            "Backtab" => Key::Backtab.into(),
            "Return" => Key::Return.into(),
            "Escape" => Key::Escape.into(),
            "Space" => " ".into(),
            other => other.into(),
        };
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
        support::render_rgb(window, size.0, size.1, scale);
    }
}

/// `real <scenario> <dark|light> <1|2> <WxH> <lang> <out.png>`; scenarios: main, empty, long, many, or a dialog
/// name (rename, typed, shortcuts, about, prompt, notices, recovery, settings).
fn real(args: &[String]) {
    use sharpcut_app::{MainWindow, Theme};
    let get = |i: usize, d: &str| args.get(i).cloned().unwrap_or_else(|| d.to_string());
    let scenario = get(0, "main");
    let dark = get(1, "dark") != "light";
    let scale: f32 = get(2, "1").parse().unwrap();
    let size = get(3, "1180x640");
    let lang = get(4, "en");
    let out = PathBuf::from(get(5, "target/ui-snapshots/real.png"));
    let (w, h) = size.split_once('x').unwrap();
    let (w, h): (u32, u32) = (w.parse().unwrap(), h.parse().unwrap());

    support::install();
    let win = MainWindow::new().unwrap();
    let language = sharpcut_app::language::Language::from_tag(&lang);
    sharpcut_app::language::apply(language);
    win.global::<sharpcut_app::AppState>()
        .set_ui_font_family(language.ui_font_family().into());
    win.global::<Theme>().set_os(if dark { 2 } else { 1 });
    win.global::<Theme>()
        .set_appearance(if dark { 2 } else { 1 });
    win.global::<Theme>().set_scheme(scheme_from_env());
    let opts = support::real::Options {
        scenario: scenario.clone(),
        long_names: scenario == "long",
        many: scenario == "many",
    };
    if scenario == "empty" {
        support::real::populate_empty(&win);
    } else {
        support::real::populate_main(&win, &opts);
    }
    support::real::open_dialog(&win, &scenario);
    win.show().unwrap();
    let window = support::last_window();
    for _ in 0..3 {
        support::render_rgb(&window, w, h, scale);
    }
    pointer(&window, scale, (w, h));
    keys(&window, scale, (w, h));
    let (pw, ph, rgb) = support::render_rgb(&window, w, h, scale);
    let rgb: Vec<u8> = if std::env::var_os("SNAPSHOT_SMALL").is_some() {
        rgb.iter().map(|v| (v & 0xf8) | 4).collect()
    } else {
        rgb
    };
    write_png(&out, pw, ph, &rgb);
    println!("{}", out.display());
}

/// SNAPSHOT_SCHEME=blue_green selects the second colour scheme.
fn scheme_from_env() -> i32 {
    (std::env::var("SNAPSHOT_SCHEME").as_deref() == Ok("blue_green")) as i32
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("real") {
        return real(&args[1..]);
    }
    let which = args.first().map(String::as_str).unwrap_or("gallery");
    let dark = args.get(1).map(String::as_str) != Some("light");
    let scale: f32 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1.0);
    let scheme = if dark { "dark" } else { "light" };
    let out = args.get(3).map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(format!(
            "target/ui-snapshots/{which}-{scheme}@{}x.png",
            scale as u32
        ))
    });

    support::install();
    let (w, h, rgb) = match which {
        "mock" => {
            let ui = support::MockWindow::new().unwrap();
            ui.set_dark(dark);
            ui.global::<support::Theme>().set_scheme(scheme_from_env());
            ui.show().unwrap();
            support::render_rgb(&support::last_window(), 1280, 780, scale)
        }
        _ => {
            let ui = support::GalleryWindow::new().unwrap();
            ui.set_dark(dark);
            ui.global::<support::Theme>().set_scheme(scheme_from_env());
            ui.show().unwrap();
            support::render_rgb(&support::last_window(), 1180, 1260, scale)
        }
    };
    let rgb: Vec<u8> = if std::env::var_os("SNAPSHOT_SMALL").is_some() {
        rgb.iter().map(|v| (v & 0xf8) | 4).collect()
    } else {
        rgb
    };
    write_png(&out, w, h, &rgb);
    println!("{}", out.display());
}
