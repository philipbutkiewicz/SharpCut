#[path = "../examples/support/mod.rs"]
mod support;

use slint::platform::WindowEvent;
use slint::platform::{Key, PointerEventButton};
use slint::{ComponentHandle, LogicalPosition};

// One #[test] only: the platform can be installed once per process.
#[test]
fn button_fires_on_click_and_on_keyboard_activation() {
    support::install();
    let ui = support::GalleryWindow::new().unwrap();
    ui.show().unwrap();
    let window = support::last_window();
    support::render_rgb(&window, 1180, 1260, 1.0);

    let pos = LogicalPosition::new(ui.get_test_x(), ui.get_test_y());
    window.dispatch_event(WindowEvent::PointerMoved { position: pos });
    window.dispatch_event(WindowEvent::PointerPressed {
        position: pos,
        button: PointerEventButton::Left,
    });
    window.dispatch_event(WindowEvent::PointerReleased {
        position: pos,
        button: PointerEventButton::Left,
    });
    assert_eq!(ui.get_click_count(), 1, "click");

    ui.invoke_focus_test_button();
    for (key, expected) in [(" ".into(), 2), (Key::Return.into(), 3)] {
        window.dispatch_event(WindowEvent::KeyPressed { text: key });
        assert_eq!(ui.get_click_count(), expected);
    }
}
