use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use sharpcut_app::bind::{bind_keys, set_keymap};
use sharpcut_app::shortcuts::{ACTIONS, Combo, Keymap, dispatch};
use sharpcut_app::{AppState, MainWindow};
use slint::platform::{Key, WindowEvent};
use slint::{ComponentHandle, SharedString};

type Log = Rc<RefCell<Vec<String>>>;

fn window() -> (MainWindow, Log) {
    i_slint_backend_testing::init_no_event_loop();
    let win = MainWindow::new().unwrap();
    bind_keys(&win);
    win.show().unwrap();
    let log: Log = Rc::default();
    let s = win.global::<AppState>();
    macro_rules! record {
        ($($on:ident => $name:literal),* $(,)?) => {$({
            let l = log.clone();
            s.$on(move || l.borrow_mut().push($name.into()));
        })*};
    }
    record! {
        on_play_pause => "play-pause", on_prev_cut => "prev-cut", on_next_cut => "next-cut",
        on_go_to_start => "go-to-start", on_go_to_end => "go-to-end",
        on_go_to_segment_start => "go-to-segment-start", on_go_to_segment_end => "go-to-segment-end",
        on_insert_cut => "insert-cut", on_split_cut => "split-cut", on_remove_cut => "remove-cut", on_set_start => "set-start",
        on_set_end => "set-end", on_open_media => "open-media", on_add_media => "add-media",
        on_open_folder => "open-folder", on_open_url => "open-url", on_save_project => "save", on_save_as => "save-as", on_show_settings => "show-settings", on_undo => "undo", on_redo => "redo",
        on_export => "export", on_capture_frame => "capture-frame", on_toggle_fullscreen => "toggle-fullscreen",
        on_timeline_zoom_in => "zoom-in", on_timeline_zoom_out => "zoom-out",
        on_timeline_zoom_fit => "zoom-fit",
        on_toggle_segments => "toggle-segments", on_toggle_timeline => "toggle-timeline",
        on_toggle_jobs => "toggle-jobs",
        on_toggle_markers => "toggle-markers", on_close_file => "close-file", on_working_folder => "working-folder",
    }
    let l = log.clone();
    s.on_step(move |fwd| {
        l.borrow_mut()
            .push(if fwd { "step-forward" } else { "step-back" }.into())
    });
    (win, log)
}

fn key_text(name: &str) -> String {
    match name {
        "Space" => " ".into(),
        "Left" => SharedString::from(Key::LeftArrow).to_string(),
        "Right" => SharedString::from(Key::RightArrow).to_string(),
        "Home" => SharedString::from(Key::Home).to_string(),
        "End" => SharedString::from(Key::End).to_string(),
        "F11" => SharedString::from(Key::F11).to_string(),
        k if k.len() == 1 => k.to_lowercase(),
        other => panic!("no text for {other}"),
    }
}

fn press_combo(win: &MainWindow, combo: &Combo, repeats: usize) {
    let w = win.window();
    let held: Vec<SharedString> = [
        (combo.shift, Key::Shift),
        (combo.alt, Key::Alt),
        (combo.modifier, Key::Control),
    ]
    .iter()
    .filter(|(on, _)| *on)
    .map(|(_, k)| SharedString::from(*k))
    .collect();
    for m in &held {
        w.dispatch_event(WindowEvent::KeyPressed { text: m.clone() });
    }
    let text = SharedString::from(key_text(&combo.key));
    w.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    for _ in 0..repeats {
        w.dispatch_event(WindowEvent::KeyPressRepeated { text: text.clone() });
    }
    w.dispatch_event(WindowEvent::KeyReleased { text });
    for m in held.into_iter().rev() {
        w.dispatch_event(WindowEvent::KeyReleased { text: m });
    }
}

fn overrides(pairs: &[(&str, &str)]) -> Keymap {
    let map: BTreeMap<String, String> = pairs
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
    Keymap::from_overrides(&map)
}

fn take(log: &Log) -> Vec<String> {
    std::mem::take(&mut *log.borrow_mut())
}

#[test]
fn dispatch_runs_the_callback_of_every_action() {
    let (win, log) = window();
    let s = win.global::<AppState>();
    for a in ACTIONS {
        dispatch(&s, a.id);
        assert_eq!(take(&log), [a.id], "{}", a.id);
    }
}

#[test]
fn every_plain_default_key_fires_its_action() {
    let (win, log) = window();
    for a in ACTIONS {
        let combo = Combo::parse(a.keys).unwrap();
        if combo.modifier {
            continue;
        }
        press_combo(&win, &combo, 0);
        assert_eq!(take(&log), [a.id], "{}", a.keys);
    }
}

#[test]
fn a_remapped_key_fires_and_the_old_one_stops() {
    let (win, log) = window();
    set_keymap(
        &win,
        overrides(&[("insert-cut", "K"), ("remove-cut", "Alt+X")]),
    );
    press_combo(&win, &Combo::parse("K").unwrap(), 0);
    assert_eq!(take(&log), ["insert-cut"]);
    press_combo(&win, &Combo::parse("I").unwrap(), 0);
    press_combo(&win, &Combo::parse("O").unwrap(), 0);
    assert!(take(&log).is_empty());
    press_combo(&win, &Combo::parse("Alt+X").unwrap(), 0);
    assert_eq!(take(&log), ["remove-cut"]);
}

#[test]
fn an_unassigned_action_has_no_key() {
    let (win, log) = window();
    set_keymap(&win, overrides(&[("insert-cut", "")]));
    press_combo(&win, &Combo::parse("I").unwrap(), 0);
    assert!(take(&log).is_empty());
}

#[test]
fn a_swapped_pair_follows_the_new_keys() {
    let (win, log) = window();
    set_keymap(&win, overrides(&[("insert-cut", "O"), ("remove-cut", "I")]));
    press_combo(&win, &Combo::parse("I").unwrap(), 0);
    press_combo(&win, &Combo::parse("O").unwrap(), 0);
    assert_eq!(take(&log), ["remove-cut", "insert-cut"]);
}

#[test]
fn a_remapped_mod_key_goes_to_the_native_menu_not_the_handler() {
    let (win, log) = window();
    set_keymap(&win, overrides(&[("insert-cut", "Mod+K")]));
    press_combo(&win, &Combo::parse("Mod+K").unwrap(), 0);
    assert!(take(&log).is_empty());
    let keys = win.global::<AppState>().get_menu_keys();
    use slint::Model;
    assert_eq!(keys.row_count(), ACTIONS.len());
    let i = sharpcut_app::shortcuts::action_index("insert-cut").unwrap();
    assert_ne!(keys.row_data(i).unwrap(), slint::Keys::default());
    let open = sharpcut_app::shortcuts::action_index("open-media").unwrap();
    assert_ne!(keys.row_data(open).unwrap(), slint::Keys::default());
}

#[test]
fn plain_keys_are_blocked_while_a_dialog_is_open() {
    let (win, log) = window();
    let s = win.global::<AppState>();
    s.set_segment_dialog(2);
    slint::platform::update_timers_and_animations();
    for k in ["I", "Alt+Left", "Space"] {
        press_combo(&win, &Combo::parse(k).unwrap(), 0);
    }
    assert!(take(&log).is_empty());
}

#[test]
fn editing_keys_ignore_repeats_and_navigation_keys_repeat() {
    let (win, log) = window();
    press_combo(&win, &Combo::parse("I").unwrap(), 4);
    press_combo(&win, &Combo::parse("Alt+Right").unwrap(), 4);
    assert_eq!(take(&log), ["insert-cut", "go-to-segment-end"]);
    press_combo(&win, &Combo::parse("Left").unwrap(), 3);
    assert_eq!(take(&log), ["step-back"; 4]);
    set_keymap(&win, overrides(&[("step-back", "J")]));
    press_combo(&win, &Combo::parse("J").unwrap(), 2);
    assert_eq!(take(&log), ["step-back"; 3]);
}

#[test]
fn settings_changed_updates_the_keymap() {
    let (win, log) = window();
    let mut settings = sharpcut_engine::settings::Settings::default();
    settings.keymap.insert("insert-cut".into(), "K".into());
    settings.keymap.insert("bogus".into(), "Z".into());
    sharpcut_app::bind::on_event(
        &win,
        &sharpcut_engine::session::SessionEvent::SettingsChanged(settings),
    );
    press_combo(&win, &Combo::parse("K").unwrap(), 0);
    press_combo(&win, &Combo::parse("I").unwrap(), 0);
    assert_eq!(take(&log), ["insert-cut"]);
}
