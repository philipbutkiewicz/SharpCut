slint::slint! {
    #[edition = "1.19"]
    import { DialogsProject } from "ui/dialogs_project.slint";
    export { AppState } from "ui/state.slint";
    export component ModalProbe inherits Window {
        width: 600px;
        height: 400px;
        DialogsProject { }
    }
}

use std::cell::Cell;
use std::rc::Rc;

use slint::ComponentHandle;

fn setup(prompt: bool) -> ModalProbe {
    i_slint_backend_testing::init_no_event_loop();
    let probe = ModalProbe::new().unwrap();
    let s = probe.global::<AppState>();
    if prompt {
        s.set_prompt_visible(true);
    } else {
        s.set_notices_visible(true);
    }
    probe.show().unwrap();
    probe
}

fn counter() -> Rc<Cell<i32>> {
    Rc::new(Cell::new(0))
}

fn keys(probe: &ModalProbe, text: &str) {
    for c in text.chars() {
        let t: slint::SharedString = c.to_string().into();
        probe
            .window()
            .dispatch_event(slint::platform::WindowEvent::KeyPressed { text: t.clone() });
        probe
            .window()
            .dispatch_event(slint::platform::WindowEvent::KeyReleased { text: t });
    }
}

#[test]
fn escape_cancels_and_enter_chooses_the_selected_choice() {
    let probe = setup(true);
    let s = probe.global::<AppState>();
    let cancelled = counter();
    let chosen = Rc::new(Cell::new(-1));
    let c = cancelled.clone();
    s.on_prompt_cancel(move || c.set(c.get() + 1));
    let ch = chosen.clone();
    s.on_prompt_choose(move |i| ch.set(i));
    s.set_prompt_selected(1);

    keys(&probe, "\n");
    assert_eq!(chosen.get(), 1);
    keys(&probe, "\u{1b}");
    assert_eq!(cancelled.get(), 1);
}

#[test]
fn tab_is_trapped_and_asks_to_move_selection() {
    let probe = setup(true);
    let s = probe.global::<AppState>();
    let moves = Rc::new(Cell::new(0));
    let m = moves.clone();
    s.on_prompt_move(move |d| m.set(m.get() + d));
    let opened = counter();
    let o = opened.clone();
    s.on_open_media(move || o.set(o.get() + 1));
    keys(&probe, "\t\t");
    assert_eq!(moves.get(), 2);
    assert_eq!(opened.get(), 0);
}

#[test]
fn notices_dialog_closes_on_escape_and_enter() {
    let probe = setup(false);
    let s = probe.global::<AppState>();
    let closed = counter();
    let c = closed.clone();
    s.on_notices_close(move || c.set(c.get() + 1));
    keys(&probe, "\u{1b}");
    keys(&probe, "\n");
    assert_eq!(closed.get(), 2);
}
