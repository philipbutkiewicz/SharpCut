use std::cell::Cell;
use std::rc::Rc;

use sharpcut_app::{AppState, MainWindow, ModelRow, ModelsState};
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, ModelRc, PhysicalSize, SharedString, VecModel};

fn pass() {
    for _ in 0..5 {
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(110));
    }
}

#[test]
fn esc_still_closes_a_dialog_whose_focused_button_went_away() {
    i_slint_backend_testing::init_no_event_loop();
    let win = MainWindow::new().unwrap();
    win.window().set_size(PhysicalSize::new(1100, 800));
    win.show().unwrap();
    sharpcut_app::bind::watch_focus(&win);
    let s = win.global::<ModelsState>();
    s.set_rows(ModelRc::new(VecModel::from(vec![ModelRow {
        id: "a".into(),
        name: "A".into(),
        readable: true,
        ..ModelRow::default()
    }])));
    let closed = Rc::new(Cell::new(0));
    let c = closed.clone();
    s.on_close(move || c.set(c.get() + 1));
    s.set_shown(true);
    win.global::<AppState>().set_tool_dialog_open(true);
    pass();

    let remove = i_slint_backend_testing::ElementHandle::find_by_accessible_label(&win, "Remove")
        .find(|e| e.absolute_position().x > 230.0)
        .unwrap();
    let (p, size) = (remove.absolute_position(), remove.size());
    let position = LogicalPosition::new(p.x + size.width / 2.0, p.y + size.height / 2.0);
    let button = PointerEventButton::Left;
    win.window()
        .dispatch_event(WindowEvent::PointerMoved { position });
    win.window()
        .dispatch_event(WindowEvent::PointerPressed { position, button });
    win.window()
        .dispatch_event(WindowEvent::PointerReleased { position, button });
    assert_eq!(s.get_confirm(), "a");
    pass();

    let text: SharedString = Key::Escape.into();
    win.window()
        .dispatch_event(WindowEvent::KeyPressed { text });
    assert_eq!(closed.get(), 1);
}
