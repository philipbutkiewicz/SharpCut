//! Interactive design gallery. Usage: cargo run -p sharpcut-app --example gallery -- [light|dark|mock]
mod support;

use slint::ComponentHandle;

fn main() {
    let arg = std::env::args().nth(1);
    let dark = arg.as_deref() != Some("light");
    if arg.as_deref() == Some("mock") {
        let ui = support::MockWindow::new().unwrap();
        ui.run().unwrap();
    } else {
        let ui = support::GalleryWindow::new().unwrap();
        ui.set_dark(dark);
        ui.run().unwrap();
    }
}
