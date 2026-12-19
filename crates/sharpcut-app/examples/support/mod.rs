#![allow(dead_code)]

pub mod real;

use std::cell::RefCell;
use std::rc::Rc;

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter, WindowEvent};
use slint::{PhysicalSize, PlatformError, Rgb8Pixel};

slint::slint! {
    #[edition = "1.19"]
    export { GalleryWindow, MockWindow, Theme } from "../../ui/gallery.slint";
}

thread_local! {
    static LAST: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
}

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        LAST.with(|l| *l.borrow_mut() = Some(window.clone()));
        Ok(window)
    }
}

pub fn install() {
    slint::platform::set_platform(Box::new(Headless)).expect("platform already set");
}

pub fn last_window() -> Rc<MinimalSoftwareWindow> {
    LAST.with(|l| l.borrow().clone().expect("no window created"))
}

pub fn render_rgb(
    window: &Rc<MinimalSoftwareWindow>,
    width: u32,
    height: u32,
    scale: f32,
) -> (u32, u32, Vec<u8>) {
    let (pw, ph) = (
        (width as f32 * scale) as u32,
        (height as f32 * scale) as u32,
    );
    window.dispatch_event(WindowEvent::ScaleFactorChanged {
        scale_factor: scale,
    });
    window.set_size(PhysicalSize::new(pw, ph));
    slint::platform::update_timers_and_animations();
    let mut buffer = vec![Rgb8Pixel::new(0, 0, 0); (pw * ph) as usize];
    window.request_redraw();
    window.draw_if_needed(|renderer| {
        renderer.render(&mut buffer, pw as usize);
    });
    let bytes = buffer.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
    (pw, ph, bytes)
}
