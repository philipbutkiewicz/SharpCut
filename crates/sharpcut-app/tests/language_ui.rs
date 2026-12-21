use std::sync::{Arc, Mutex};

use i_slint_backend_testing::ElementHandle;
use sharpcut_app::app::{AppDirs, AppHandle};
use sharpcut_app::bind::{bind_all, on_event};
use sharpcut_app::language::Language;
use sharpcut_app::message_text::{language, message_text, message_text_in};
use sharpcut_app::{AppState, AudioTrackRow, BannerRow, MainWindow, Theme};
use sharpcut_engine::MessageKey;
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::player::{PresentedFrame, VideoSink};
use sharpcut_engine::session::{SessionEvent, UiCommand};
use sharpcut_engine::settings::Settings;
use slint::{ComponentHandle, Model, ModelRc, VecModel};

struct NullSink;
impl VideoSink for NullSink {
    fn present(&self, _frame: PresentedFrame) {}
}

fn with_language(code: Option<&str>) -> SessionEvent {
    SessionEvent::SettingsChanged(Settings {
        language: code.map(String::from),
        ..Settings::default()
    })
}

fn has_label(win: &MainWindow, label: &str) -> bool {
    ElementHandle::find_by_accessible_label(win, label).count() > 0
}

fn assert_translated(win: &MainWindow, lang: &str) {
    let state = win.global::<AppState>();
    let (default, banner, empty, track_name, track) = match lang {
        "pl" => (
            "Domyślne systemowe",
            "Plik a.mp4 zmienił się od zapisania projektu, więc segmenty mogą już do niego nie pasować",
            "Otwórz wideo lub upuść tu pliki",
            "Ścieżka dźwiękowa",
            "Ścieżka 1 (stereo, 48 kHz, eng, domyślna)",
        ),
        _ => (
            "システム既定",
            "a.mp4 はプロジェクトの保存後に変更されたため、セグメントが一致しない可能性があります",
            "動画を開くか、ファイルをここにドロップしてください",
            "音声トラック",
            "トラック 1 (ステレオ, 48 kHz, eng, デフォルト)",
        ),
    };
    state.invoke_show_settings();
    for model in [
        state.get_settings_devices(),
        state.get_settings_rates(),
        state.get_settings_depths(),
        state.get_settings_language_options(),
    ] {
        assert_eq!(model.row_data(0).unwrap(), default, "{lang}");
    }
    assert!(has_label(win, banner), "{lang} banner");
    assert!(has_label(win, empty), "{lang} empty state");
    state.set_media_open(true);
    state.set_selected_audio_track(0);
    let combo = ElementHandle::find_by_accessible_label(win, track_name)
        .next()
        .unwrap_or_else(|| panic!("{lang} track dropdown"));
    assert_eq!(combo.accessible_value().unwrap(), track, "{lang}");
    state.set_media_open(false);
}

// One test: the language is process-wide, so the steps must not interleave with another test.
#[test]
fn language_switches_at_runtime_and_the_dialog_sends_only_that_field() {
    i_slint_backend_testing::init_no_event_loop();
    let win = MainWindow::new().unwrap();
    // The dropdown entry picks the same font as the Chinese UI.
    let theme = win.global::<Theme>();
    let chinese = Language::ZhHans;
    assert_eq!(
        theme.invoke_family_for(chinese.native_name().into()),
        chinese.ui_font_family()
    );
    assert_eq!(theme.invoke_family_for("日本語".into()), "");
    let dir = tempfile::tempdir().unwrap();
    let app = AppHandle::start(
        AppDirs {
            config: dir.path().join("cfg"),
            data: dir.path().join("data"),
        },
        Arc::new(NullSink),
        Box::new(NullBackend::new()),
        Box::new(|_| {}),
    );
    let sent: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = sent.clone();
    app.set_tap(move |c| log.lock().unwrap().push(format!("{c:?}")));
    bind_all(&win, &app);
    let state = win.global::<AppState>();
    win.show().unwrap();
    state.set_settings_open(true);

    on_event(&win, &with_language(Some("en")));
    assert_eq!(language(), Language::En);
    assert!(has_label(&win, "Settings"));
    assert_eq!(state.get_settings_system_default_text(), "System default");

    state.set_banners(ModelRc::new(VecModel::from(vec![BannerRow {
        kind: 0,
        name: "a.mp4".into(),
    }])));
    let track = |index: i32| AudioTrackRow {
        index,
        channels: 2,
        sample_rate_khz: "48".into(),
        language: "eng".into(),
        is_default: index == 0,
    };
    state.set_audio_tracks(ModelRc::new(VecModel::from(vec![track(0), track(1)])));
    state.set_media_open(false);

    on_event(&win, &with_language(Some("pl")));
    assert_eq!(language(), Language::Pl);
    assert_translated(&win, "pl");
    assert!(has_label(&win, "Ustawienia"));
    assert!(!has_label(&win, "Settings"));
    assert_ne!(state.get_settings_system_default_text(), "System default");
    let sample = MessageKey::PlayerNoVideo;
    assert_eq!(
        message_text(&sample).as_str(),
        message_text_in("pl", &sample)
    );

    on_event(&win, &with_language(Some("ja")));
    assert_eq!(language(), Language::Ja);
    assert!(has_label(&win, "設定"));
    assert_translated(&win, "ja");
    assert!(!has_label(&win, "Ustawienia"));
    assert_eq!(
        message_text(&sample).as_str(),
        message_text_in("ja", &sample)
    );
    assert_ne!(
        message_text_in("ja", &sample),
        message_text_in("en", &sample)
    );

    for (code, lang, settings) in [
        ("de", Language::De, "Einstellungen"),
        ("es", Language::Es, "Ajustes"),
        ("fr", Language::Fr, "Réglages"),
        ("it", Language::It, "Impostazioni"),
        ("ko", Language::Ko, "설정"),
        ("zh-Hans", Language::ZhHans, "设置"),
    ] {
        on_event(&win, &with_language(Some(code)));
        assert_eq!(language(), lang, "{code}");
        assert!(has_label(&win, settings), "{code}");
        assert!(!has_label(&win, "Settings"), "{code}");
        assert_eq!(
            message_text(&sample).as_str(),
            message_text_in(code, &sample)
        );
        assert_ne!(
            message_text_in(code, &sample),
            message_text_in("en", &sample)
        );
    }

    on_event(&win, &with_language(Some("en")));
    assert!(has_label(&win, "Settings"));

    on_event(&win, &with_language(None));
    sent.lock().unwrap().clear();
    state.invoke_show_settings();
    let pl_row = Language::Pl.index() as i32 + 1;
    state.invoke_settings_language_selected(pl_row);
    assert_eq!(state.get_settings_language_index(), pl_row);
    state.invoke_settings_apply();
    let expected = format!(
        "{:?}",
        UiCommand::UpdateSettings(Settings {
            language: Some("pl".into()),
            ..Settings::default()
        })
    );
    assert_eq!(*sent.lock().unwrap(), [expected]);

    on_event(&win, &with_language(Some("pl")));
    sent.lock().unwrap().clear();
    state.invoke_settings_language_selected(0);
    state.invoke_settings_apply();
    let expected = format!("{:?}", UiCommand::UpdateSettings(Settings::default()));
    assert_eq!(*sent.lock().unwrap(), [expected]);
    app.shutdown();
}
