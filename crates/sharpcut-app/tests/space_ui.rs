use std::cell::{Cell, RefCell};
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

fn exists(win: &MainWindow, label: &str) -> bool {
    ElementHandle::find_by_accessible_label(win, label)
        .next()
        .is_some()
}

fn window() -> MainWindow {
    i_slint_backend_testing::init_no_event_loop();
    let win = MainWindow::new().unwrap();
    sharpcut_app::bind::bind_keys(&win);
    win.show().unwrap();
    let s = win.global::<AppState>();
    s.set_media_open(true);
    s.set_segment_list(slint::ModelRc::new(slint::VecModel::from(vec![
        sharpcut_app::SegmentListRow {
            name: "a".into(),
            number: 1,
            start_text: "0".into(),
            end_text: "1".into(),
            color: slint::Color::from_rgb_u8(10, 100, 200),
        },
    ])));
    win
}

fn counted(win: &MainWindow) -> Rc<Cell<u32>> {
    let hits = Rc::new(Cell::new(0));
    let h = hits.clone();
    win.global::<AppState>()
        .on_play_pause(move || h.set(h.get() + 1));
    hits
}

#[test]
fn space_toggles_playback_once_wherever_focus_sits() {
    let win = window();
    let pp = counted(&win);
    let others = Rc::new(RefCell::new(Vec::<&'static str>::new()));
    let s = win.global::<AppState>();
    let o = others.clone();
    s.on_step(move |_| o.borrow_mut().push("step"));
    let o = others.clone();
    s.on_go_to_start(move || o.borrow_mut().push("start"));
    let o = others.clone();
    s.on_go_to_end(move || o.borrow_mut().push("end"));
    let o = others.clone();
    s.on_go_to_segment_start(move || o.borrow_mut().push("seg"));
    let o = others.clone();
    s.on_toggle_mute(move || o.borrow_mut().push("mute"));
    let o = others.clone();
    s.on_insert_cut(move || o.borrow_mut().push("cut"));
    let o = others.clone();
    s.on_undo(move || o.borrow_mut().push("undo"));

    let mut stops = 0;
    for _ in 0..40 {
        press(&win, Key::Tab);
        let before = pp.get();
        press(&win, " ");
        assert_eq!(pp.get(), before + 1, "tab stop {stops}");
        stops += 1;
    }
    assert!(others.borrow().is_empty(), "{:?}", others.borrow());
    assert!(stops >= 20);
}

#[test]
fn a_held_space_does_not_repeat() {
    let win = window();
    let pp = counted(&win);
    press(&win, Key::Tab);
    win.window()
        .dispatch_event(WindowEvent::KeyPressed { text: " ".into() });
    for _ in 0..5 {
        win.window()
            .dispatch_event(WindowEvent::KeyPressRepeated { text: " ".into() });
    }
    win.window()
        .dispatch_event(WindowEvent::KeyReleased { text: " ".into() });
    assert_eq!(pp.get(), 1);
}

#[test]
fn space_is_ignored_while_the_time_is_edited_and_resumes_after_clicking_away() {
    let win = window();
    let pp = counted(&win);
    let times = Rc::new(RefCell::new(Vec::new()));
    let t = times.clone();
    win.global::<AppState>().on_go_to_time(move |text| {
        t.borrow_mut().push(text.to_string());
        true
    });
    let edit = |win: &MainWindow| {
        ElementHandle::find_by_accessible_label(win, "Position and duration")
            .next()
            .unwrap()
            .invoke_accessible_default_action();
    };
    edit(&win);
    assert!(exists(&win, "Go to time"));
    press(&win, " ");
    assert_eq!(pp.get(), 0);

    press(&win, Key::Tab);
    assert!(!exists(&win, "Go to time"));
    assert!(exists(&win, "Position and duration"));
    press(&win, " ");
    assert_eq!(pp.get(), 1);

    edit(&win);
    press(&win, Key::Escape);
    assert!(!exists(&win, "Go to time"));
    press(&win, " ");
    assert_eq!(pp.get(), 2);

    edit(&win);
    ElementHandle::find_by_accessible_label(&win, "Go to time")
        .next()
        .unwrap()
        .set_accessible_value("1:02");
    press(&win, Key::Return);
    assert_eq!(*times.borrow(), vec!["1:02"]);
    assert!(!exists(&win, "Go to time"));
    press(&win, " ");
    assert_eq!(pp.get(), 3);
}

#[test]
fn space_does_nothing_under_a_dialog() {
    let win = window();
    let pp = counted(&win);
    win.global::<AppState>().set_segment_dialog(1);
    press(&win, " ");
    assert_eq!(pp.get(), 0);
}

fn remap(win: &MainWindow, pairs: &[(&str, &str)]) {
    let o = pairs
        .iter()
        .map(|(a, k)| (a.to_string(), k.to_string()))
        .collect();
    sharpcut_app::bind::set_keymap(win, sharpcut_app::shortcuts::Keymap::from_overrides(&o));
}

#[test]
fn remapping_play_pause_frees_space() {
    let win = window();
    let pp = counted(&win);
    remap(&win, &[("play-pause", "K")]);
    press(&win, " ");
    assert_eq!(pp.get(), 0);
    press(&win, "k");
    assert_eq!(pp.get(), 1);
}

#[test]
fn space_can_be_assigned_to_another_action() {
    let win = window();
    let pp = counted(&win);
    let steps = Rc::new(Cell::new(0));
    let st = steps.clone();
    win.global::<AppState>()
        .on_step(move |fwd| st.set(st.get() + u32::from(fwd)));
    remap(&win, &[("play-pause", "K"), ("step-forward", "Space")]);
    press(&win, " ");
    assert_eq!((pp.get(), steps.get()), (0, 1));
}
