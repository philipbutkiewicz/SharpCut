use std::cell::Cell;
use std::rc::Rc;

use i_slint_backend_testing::ElementHandle;
use sharpcut_app::{AppState, MainWindow};
use slint::platform::{Key, WindowEvent};
use slint::{ComponentHandle, SharedString};

fn press(win: &MainWindow, text: impl Into<SharedString>) {
    let text = text.into();
    win.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    win.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
}

fn hold(win: &MainWindow, text: &str, repeats: usize) {
    let text = SharedString::from(text);
    win.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    for _ in 0..repeats {
        win.window()
            .dispatch_event(WindowEvent::KeyPressRepeated { text: text.clone() });
    }
    win.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
}

fn with_shift(win: &MainWindow, key: Key) {
    let shift = SharedString::from(Key::Shift);
    win.window().dispatch_event(WindowEvent::KeyPressed {
        text: shift.clone(),
    });
    press(win, key);
    win.window()
        .dispatch_event(WindowEvent::KeyReleased { text: shift });
}

fn window() -> MainWindow {
    i_slint_backend_testing::init_no_event_loop();
    let win = MainWindow::new().unwrap();
    sharpcut_app::bind::bind_keys(&win);
    win.show().unwrap();
    win
}

fn counter(hits: &Rc<Cell<u32>>) -> impl Fn() + 'static {
    let h = hits.clone();
    move || h.set(h.get() + 1)
}

#[test]
fn plain_key_shortcuts_fire_their_callbacks_and_stop_while_a_dialog_is_open() {
    let win = window();
    let s = win.global::<AppState>();
    let (ins, start, end, pp, rm) = (
        Rc::default(),
        Rc::default(),
        Rc::default(),
        Rc::default(),
        Rc::default(),
    );
    s.on_insert_cut(counter(&ins));
    s.on_set_start(counter(&start));
    s.on_set_end(counter(&end));
    s.on_play_pause(counter(&pp));
    s.on_remove_cut(counter(&rm));

    press(&win, "i");
    press(&win, "[");
    press(&win, "]");
    press(&win, " ");
    press(&win, "o");
    let all = |ins: &Rc<Cell<u32>>| [ins.get(), start.get(), end.get(), pp.get(), rm.get()];
    assert_eq!(all(&ins), [1, 1, 1, 1, 1]);

    s.set_segment_dialog(1);
    press(&win, "i");
    press(&win, " ");
    assert_eq!(all(&ins), [1, 1, 1, 1, 1]);
}

#[test]
fn holding_an_editing_key_fires_once_but_stepping_repeats() {
    let win = window();
    let s = win.global::<AppState>();
    let (ins, rm, start, end, pp) = (
        Rc::default(),
        Rc::default(),
        Rc::default(),
        Rc::default(),
        Rc::default(),
    );
    s.on_insert_cut(counter(&ins));
    s.on_remove_cut(counter(&rm));
    s.on_set_start(counter(&start));
    s.on_set_end(counter(&end));
    s.on_play_pause(counter(&pp));
    for k in ["i", "o", "[", "]", " "] {
        hold(&win, k, 5);
    }
    for c in [&ins, &rm, &start, &end, &pp] {
        assert_eq!(c.get(), 1);
    }

    let steps = Rc::new(Cell::new(0));
    let st = steps.clone();
    s.on_step(move |_| st.set(st.get() + 1));
    hold(&win, SharedString::from(Key::RightArrow).as_str(), 3);
    assert_eq!(steps.get(), 4);
}

#[test]
fn navigation_keys_fire_their_callbacks() {
    let win = window();
    let s = win.global::<AppState>();
    let (back, fwd) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
    let (b, f) = (back.clone(), fwd.clone());
    s.on_step(move |forward| {
        if forward {
            f.set(f.get() + 1)
        } else {
            b.set(b.get() + 1)
        }
    });
    let (prev, next, home, end) = (Rc::default(), Rc::default(), Rc::default(), Rc::default());
    s.on_prev_cut(counter(&prev));
    s.on_next_cut(counter(&next));
    s.on_go_to_start(counter(&home));
    s.on_go_to_end(counter(&end));

    press(&win, Key::LeftArrow);
    press(&win, Key::RightArrow);
    assert_eq!((back.get(), fwd.get()), (1, 1));
    assert_eq!((prev.get(), next.get()), (0, 0));
    with_shift(&win, Key::LeftArrow);
    with_shift(&win, Key::RightArrow);
    assert_eq!((prev.get(), next.get()), (1, 1));
    assert_eq!((back.get(), fwd.get()), (1, 1));
    press(&win, Key::Home);
    press(&win, Key::End);
    assert_eq!((home.get(), end.get()), (1, 1));
}

#[test]
fn keys_work_again_after_a_dialog_closes() {
    let win = window();
    let s = win.global::<AppState>();
    let ins = Rc::new(Cell::new(0));
    s.on_insert_cut(counter(&ins));

    for dialog in [2, 1] {
        s.set_segment_dialog(dialog);
        slint::platform::update_timers_and_animations();
        assert!(s.get_modal_open());
        press(&win, "i");
        assert_eq!(ins.get(), 0);
        press(&win, Key::Escape);
        slint::platform::update_timers_and_animations();
        assert_eq!(s.get_segment_dialog(), 0);
        assert!(!s.get_modal_open());
        press(&win, "i");
        assert_eq!(ins.get(), 1);
        ins.set(0);
    }

    s.set_info_dialog(1);
    slint::platform::update_timers_and_animations();
    assert!(s.get_modal_open());
    press(&win, Key::Escape);
    slint::platform::update_timers_and_animations();
    assert!(!s.get_modal_open());
    press(&win, "i");
    assert_eq!(ins.get(), 1);
}

#[test]
fn space_after_a_toolbar_click_plays_instead_of_repeating_the_button() {
    let win = window();
    let s = win.global::<AppState>();
    s.set_media_open(true);
    let (ins, pp) = (Rc::default(), Rc::default());
    s.on_insert_cut(counter(&ins));
    s.on_play_pause(counter(&pp));
    let button = ElementHandle::find_by_accessible_label(&win, "Cut")
        .next()
        .unwrap();
    button.invoke_accessible_default_action();
    assert_eq!(ins.get(), 1);
    press(&win, " ");
    assert_eq!((ins.get(), pp.get()), (1, 1));
}

#[test]
fn export_action_defaults_to_mod_e() {
    let i = sharpcut_app::shortcuts::action_index("export").expect("export action");
    let a = &sharpcut_app::shortcuts::ACTIONS[i];
    assert_eq!(a.keys, "Mod+E");
    assert_eq!(a.call, "AppState.export()");
    assert!(a.remappable);
}

#[test]
fn mod_e_fires_the_export_callback_through_the_menu_key() {
    let win = window();
    let s = win.global::<AppState>();
    let hits = Rc::new(Cell::new(0));
    s.on_export(counter(&hits));
    sharpcut_app::shortcuts::dispatch(&s, "export");
    assert_eq!(hits.get(), 1);
}
