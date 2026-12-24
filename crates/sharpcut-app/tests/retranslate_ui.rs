use std::sync::Arc;

use sharpcut_app::app::{AppDirs, AppHandle};
use sharpcut_app::bind::{bind_all, on_event};
use sharpcut_app::message_text::message_text_in;
use sharpcut_app::{AppState, JobsState, MainWindow};
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::jobs::{JobId, JobKind, JobState, JobView};
use sharpcut_engine::player::{PresentedFrame, VideoSink};
use sharpcut_engine::project::MediaRef;
use sharpcut_engine::session::{ProjectInfo, SessionEvent};
use sharpcut_engine::settings::Settings;
use sharpcut_engine::tools::ToolEvent;
use sharpcut_engine::{ClipId, MessageKey};
use slint::{ComponentHandle, Model};

struct NullSink;
impl VideoSink for NullSink {
    fn present(&self, _frame: PresentedFrame) {}
}

fn language(code: &str) -> SessionEvent {
    SessionEvent::SettingsChanged(Settings {
        language: Some(code.into()),
        ..Settings::default()
    })
}

#[test]
fn text_already_on_screen_follows_a_language_switch() {
    i_slint_backend_testing::init_no_event_loop();
    let win = MainWindow::new().unwrap();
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
    bind_all(&win, &app);
    let state = win.global::<AppState>();
    let jobs = win.global::<JobsState>();

    on_event(&win, &language("en"));
    on_event(
        &win,
        &SessionEvent::ProjectState(ProjectInfo {
            explicit_path: None,
            clips: vec![MediaRef {
                id: ClipId(1),
                path: "a.mp4".into(),
                size: 0,
                mtime_unix_ms: 0,
                duration: None,
            }],
            needs_relink: false,
            audio_track: None,
            working_folder: None,
        }),
    );
    let failure = MessageKey::JobFailed { name: "a".into() };
    let warning = MessageKey::PlayerHwFallback;
    on_event(
        &win,
        &SessionEvent::Tools(ToolEvent::Jobs(vec![JobView {
            id: JobId(1),
            kind: JobKind::Remux,
            title: "a".into(),
            state: JobState::Failed,
            progress: None,
            outputs: Vec::new(),
            error: Some(failure.clone()),
            warnings: vec![warning.clone()],
            can_retry_software: false,
        }])),
    );
    state.invoke_show_settings();
    state.set_settings_export_template_cut("{NOPE}".into());
    state.invoke_settings_export_changed();

    let title = state.get_project_title();
    let issue = || {
        state
            .get_settings_export_template_cut_issues()
            .row_data(0)
            .unwrap()
            .text
    };
    let english_issue = issue();

    let toast_key = MessageKey::EditNoVideo;
    on_event(&win, &SessionEvent::Rejected(toast_key.clone()));
    let toast = || state.get_toasts().row_data(0).unwrap().text;
    assert_eq!(toast().as_str(), message_text_in("en", &toast_key));

    on_event(&win, &language("pl"));

    assert_eq!(state.get_toasts().row_count(), 1);
    assert_eq!(toast().as_str(), message_text_in("pl", &toast_key));
    let row = jobs.get_rows().row_data(0).unwrap();
    assert_eq!(row.error.as_str(), message_text_in("pl", &failure));
    assert_eq!(row.warnings.as_str(), message_text_in("pl", &warning));
    assert_ne!(state.get_project_title(), title);
    assert_ne!(issue(), english_issue);
    app.shutdown();
}
