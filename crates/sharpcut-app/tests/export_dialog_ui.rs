use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use i_slint_backend_testing::{ElementHandle, mock_elapsed_time};
use sharpcut_app::app::{AppDirs, AppHandle};
use sharpcut_app::bind::{bind_all, export};
use sharpcut_app::{AppState, MainWindow, OptionsState};
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::export::types::{
    Blocker, BlockerKind, Consent, ConsentItem, ExportMode, ExportPlan, ExportRequest, OnExists,
    OutputLocation, StreamAction, StreamKey,
};
use sharpcut_engine::player::{PresentedFrame, VideoSink};
use sharpcut_engine::project::MediaRef;
use sharpcut_engine::session::{ProjectInfo, SessionEvent, UiCommand};
use sharpcut_engine::settings::Settings;
use sharpcut_engine::tools::ToolCommand;
use sharpcut_engine::{ClipId, MessageKey, Rgb, Segment, SegmentId};
use sharpcut_media::export::{Container, CutMode, SnapMode, VideoMethod};
use sharpcut_media::transcode::AudioTarget;
use sharpcut_media::{Rational, Timestamp};
use slint::platform::{Key, WindowEvent};
use slint::{ComponentHandle, Model, PhysicalSize, SharedString};

struct NullSink;
impl VideoSink for NullSink {
    fn present(&self, _frame: PresentedFrame) {}
}

struct Ui {
    win: MainWindow,
    sent: Arc<Mutex<Vec<UiCommand>>>,
    _app: AppHandle,
    _dir: tempfile::TempDir,
}

impl Drop for Ui {
    fn drop(&mut self) {
        // Its last write must not come after the folder is gone.
        self._app.shutdown();
    }
}

fn secs(s: i64) -> Timestamp {
    Timestamp::new(s, Rational::new(1, 1))
}

fn segment(id: u64, start: i64, name: &str) -> Segment {
    Segment {
        id: SegmentId(id),
        clip: ClipId(1),
        start: secs(start),
        end: Some(secs(start + 5)),
        name: name.into(),
        color: Rgb(1, 2, 3),
    }
}

fn settle() {
    slint::platform::update_timers_and_animations();
}

fn debounce() {
    mock_elapsed_time(Duration::from_millis(200));
    settle();
}

fn ui_with(source: &str, settings: Settings) -> Ui {
    i_slint_backend_testing::init_no_event_loop();
    let win = MainWindow::new().unwrap();
    win.window().set_size(PhysicalSize::new(1200, 800));
    win.show().unwrap();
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
    let sent: Arc<Mutex<Vec<UiCommand>>> = Arc::default();
    let log = sent.clone();
    app.set_tap(move |c| log.lock().unwrap().push(c.clone()));
    bind_all(&win, &app);
    export::on_event(&win, &SessionEvent::SettingsChanged(settings));
    export::on_event(
        &win,
        &SessionEvent::ProjectState(ProjectInfo {
            explicit_path: None,
            clips: vec![MediaRef {
                id: ClipId(1),
                path: PathBuf::from(source),
                size: 1,
                mtime_unix_ms: 0,
                duration: None,
            }],
            needs_relink: false,
            audio_track: None,
            working_folder: None,
        }),
    );
    export::on_event(
        &win,
        &SessionEvent::SegmentsChanged(vec![segment(1, 10, "Intro"), segment(2, 20, "")], None),
    );
    Ui {
        win,
        sent,
        _app: app,
        _dir: dir,
    }
}

fn open() -> Ui {
    let ui = ui_with("/media/clip.mp4", Settings::default());
    ui.state().invoke_export();
    settle();
    ui
}

impl Ui {
    fn state(&self) -> AppState<'_> {
        self.win.global::<AppState>()
    }

    fn prepares(&self) -> Vec<ExportRequest> {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .filter_map(|c| match c {
                UiCommand::ExportPrepare(r) => Some(r.clone()),
                _ => None,
            })
            .collect()
    }

    fn starts(&self) -> Vec<ExportRequest> {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .filter_map(|c| match c {
                UiCommand::ExportStart(r) => Some(r.clone()),
                _ => None,
            })
            .collect()
    }

    fn last(&self) -> ExportRequest {
        self.prepares().pop().expect("a prepare")
    }

    fn changed(&self) {
        self.state().invoke_export_changed();
        debounce();
    }

    fn plan_with(&self, f: impl FnOnce(&mut ExportPlan)) {
        let mut plan = ExportPlan::sample();
        plan.request_id = self.last().request_id;
        f(&mut plan);
        export::on_event(&self.win, &SessionEvent::ExportPlan(Box::new(plan)));
        settle();
    }

    fn visible(&self, label: &str) -> Vec<ElementHandle> {
        ElementHandle::find_by_accessible_label(&self.win, label)
            .filter(|e| e.size().width > 0.0)
            .collect()
    }

    fn click(&self, label: &str) {
        let hits = self.visible(label);
        assert!(!hits.is_empty(), "no element labelled {label:?}");
        hits.last().unwrap().invoke_accessible_default_action();
        settle();
    }

    fn export_enabled(&self) -> bool {
        // The toolbar button comes first in the tree, the dialog's last.
        self.visible("Export")
            .last()
            .is_some_and(|e| e.accessible_enabled() == Some(true))
    }

    fn press(&self, text: impl Into<SharedString>) {
        let text = text.into();
        self.win
            .window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        self.win
            .window()
            .dispatch_event(WindowEvent::KeyReleased { text });
        settle();
    }

    fn part_rows(&self) -> Vec<(String, String, bool)> {
        self.state()
            .get_export_outputs()
            .iter()
            .map(|r| (r.name.to_string(), r.detail.to_string(), r.warn))
            .collect()
    }
}

#[test]
fn opening_sends_prepare_with_settings_defaults() {
    let ui = open();
    assert!(ui.state().get_export_open());
    assert!(ui.state().get_modal_open());
    let r = ui.last();
    assert_eq!(ui.prepares().len(), 1);
    assert_eq!(r.mode, ExportMode::Merge);
    assert_eq!(r.cut_mode, CutMode::Keyframe);
    assert_eq!(r.snap, SnapMode::Before);
    assert_eq!(r.container, Container::Mp4);
    assert!(r.chapters);
    assert_eq!(r.template, Settings::default().export.template_cut_merged);
    assert_eq!(r.location, OutputLocation::NextToSource);
    assert_eq!(r.on_exists, OnExists::AutoNumber);
    assert!(r.consent.is_empty());
    assert!(r.streams.is_empty());
    assert!(r.segments.is_none());
    assert!(!ui.export_enabled(), "nothing planned yet");
}

#[test]
fn toolbar_button_opens_the_dialog_only_with_media() {
    let ui = ui_with("/media/clip.mp4", Settings::default());
    ui.state().set_media_open(false);
    let button = ui.visible("Export");
    assert_eq!(button.len(), 1);
    assert_eq!(button[0].accessible_enabled(), Some(false));
    button[0].invoke_accessible_default_action();
    settle();
    assert!(!ui.state().get_export_open());

    ui.state().set_media_open(true);
    ui.click("Export");
    assert!(ui.state().get_export_open());
}

#[test]
fn stored_settings_and_source_container_preselect_options() {
    let mut s = Settings::default();
    s.export.mode = ExportMode::Merge;
    s.export.snap = SnapMode::After;
    s.export.on_exists = OnExists::Overwrite;
    let ui = ui_with("/media/clip.avi", s);
    ui.state().invoke_export();
    let r = ui.last();
    assert_eq!(r.mode, ExportMode::Merge);
    assert_eq!(r.snap, SnapMode::After);
    assert_eq!(r.on_exists, OnExists::Overwrite);
    assert!(r.same_as_source);
    assert_eq!(r.container, Container::Avi);
    assert!(!r.chapters, "AVI has none");
    assert_eq!(r.template, Settings::default().export.template_cut_merged);
}

#[test]
fn changing_container_sends_new_request_id() {
    let ui = open();
    let first = ui.last().request_id;
    ui.state().set_export_container(3);
    ui.state().invoke_export_changed();
    settle();
    ui.state().invoke_export_changed();
    assert_eq!(ui.prepares().len(), 1, "debounced");
    debounce();
    assert_eq!(ui.prepares().len(), 2);
    assert!(ui.last().request_id > first);
    assert_eq!(ui.last().container, Container::Mkv);
}

#[test]
fn stale_plan_is_ignored() {
    let ui = open();
    let old = ui.last().request_id;
    ui.state().set_export_container(3);
    ui.state().invoke_export_changed();
    let mut plan = ExportPlan::sample();
    plan.request_id = old;
    export::on_event(&ui.win, &SessionEvent::ExportPlan(Box::new(plan)));
    assert_eq!(ui.state().get_export_outputs().row_count(), 0);
    assert!(!ui.state().get_export_can_start());
    debounce();
    ui.plan_with(|_| {});
    assert!(ui.state().get_export_outputs().row_count() > 0);
    assert!(ui.state().get_export_can_start());
}

#[test]
fn plan_rows_show_actual_start_only_where_the_cut_moves() {
    let ui = open();
    ui.plan_with(|_| {});
    let rows = ui.part_rows();
    assert_eq!(rows[0].0, "clip-1.mp4");
    assert_eq!(rows[1].0, "@snap");
    assert!(
        rows[1].1.contains("00:00:10.000 → 00:00:08.000"),
        "{}",
        rows[1].1
    );
    assert!(rows[1].1.starts_with("Intro"), "{}", rows[1].1);
    assert!(rows[1].1.contains("12 ms"), "{}", rows[1].1);
    assert!(rows[1].2);
    assert_eq!(rows[3].0, "@copy");
    assert!(rows[3].1.starts_with("Segment 2"), "{}", rows[3].1);
    assert!(!rows[3].1.contains('→'), "{}", rows[3].1);
    assert!(!rows[3].2);
    assert!(!ui.visible("clip-1.mp4").is_empty());
    assert_eq!(ui.visible("Start moves to keyframe").len(), 1);
    assert_eq!(ui.state().get_export_preview_first(), "clip-1.mp4");
    assert_eq!(ui.state().get_export_preview_last(), "clip-2.mp4");
    assert!(ui.visible("File system: APFS").is_empty());
}

#[test]
fn colliding_output_is_marked() {
    let ui = open();
    ui.plan_with(|p| p.outputs[0].collides = true);
    assert!(ui.part_rows()[0].2);
}

#[test]
fn blockers_listed_and_export_button_disabled() {
    let ui = open();
    ui.plan_with(|p| {
        p.blockers.push(Blocker {
            kind: BlockerKind::ReadOnlyDestination,
            message: MessageKey::ExportDestReadOnly,
        });
    });
    assert_eq!(ui.visible("The destination is read-only").len(), 1);
    assert!(!ui.export_enabled());
    ui.press("\n");
    assert!(ui.starts().is_empty());
}

fn needs_consent(p: &mut ExportPlan) {
    p.consent_needed.push(ConsentItem {
        segment: SegmentId(1),
        codec: "h264".into(),
        encoder: "libx264".into(),
        frames: 14,
    });
    p.outputs[0].parts[0].video = VideoMethod::BoundaryReencode {
        frames: 14,
        codec: "h264".into(),
        encoder: "libx264".into(),
    };
}

#[test]
fn consent_rows_toggle_updates_request_consent_map() {
    let ui = open();
    ui.state().set_export_cut_mode(1);
    ui.changed();
    ui.plan_with(needs_consent);
    let row = ui.state().get_export_consent().row_data(0).unwrap();
    assert_eq!(row.choice, 0, "never preselected");
    assert_eq!(row.segment, "Intro · h264 → libx264");
    assert_eq!(ui.visible("14 frames to re-encode").len(), 1);
    assert!(ui.last().consent.is_empty());

    ui.click("Re-encode start");
    debounce();
    assert_eq!(ui.last().consent[&SegmentId(1)], Consent::Reencode);

    ui.plan_with(|_| {});
    assert_eq!(
        ui.state().get_export_consent().row_count(),
        1,
        "a decided row stays so it can be changed"
    );
    ui.click("Use keyframe");
    debounce();
    assert_eq!(ui.last().consent[&SegmentId(1)], Consent::UseKeyframe);
}

#[test]
fn consent_is_withdrawn_when_what_was_agreed_to_changes() {
    let ui = open();
    ui.state().set_export_cut_mode(1);
    ui.changed();
    ui.plan_with(needs_consent);
    ui.click("Re-encode start");
    debounce();

    ui.plan_with(|p| {
        needs_consent(p);
        p.consent_needed[0].frames = 30;
    });
    assert_eq!(
        ui.state().get_export_consent().row_data(0).unwrap().choice,
        0
    );
    assert!(!ui.state().get_export_can_start());
    debounce();
    assert!(ui.last().consent.is_empty());

    ui.plan_with(needs_consent);
    ui.click("Re-encode start");
    debounce();
    ui.state().set_export_container(3);
    ui.changed();
    assert!(ui.last().consent.is_empty());
    assert_eq!(ui.state().get_export_consent().row_count(), 0);
}

#[test]
fn invalid_template_shows_issue_and_revert_restores_default() {
    let ui = open();
    ui.state().set_export_template("${NOPE}".into());
    ui.changed();
    ui.plan_with(|p| {
        p.outputs.clear();
        p.template_issues
            .push(sharpcut_engine::naming::TemplateIssue {
                kind: sharpcut_engine::naming::TemplateIssueKind::UnknownVariable("NOPE".into()),
                span: 0..7,
            });
    });
    let issue = ui.state().get_export_template_issues().row_data(0).unwrap();
    assert!(issue.text.contains("NOPE"), "{}", issue.text);
    assert_eq!(issue.start, 0);

    ui.click("Revert");
    debounce();
    let default = Settings::default().export.template_cut_merged;
    assert_eq!(ui.state().get_export_template().as_str(), default);
    assert_eq!(ui.last().template, default);
}

#[test]
fn each_mode_keeps_its_own_template_and_chapters_default() {
    let ui = open();
    ui.state().set_export_mode(0);
    ui.changed();
    ui.state().set_export_template("a-${SEG_NUM}${EXT}".into());
    ui.changed();
    ui.state().set_export_mode(1);
    ui.changed();
    assert_eq!(
        ui.last().template,
        Settings::default().export.template_cut_merged
    );
    assert!(ui.last().chapters);
    ui.state().set_export_mode(0);
    ui.changed();
    assert_eq!(ui.last().template, "a-${SEG_NUM}${EXT}");
    assert!(!ui.last().chapters);
}

#[test]
fn chapters_dim_with_a_note_for_containers_without_them() {
    let ui = open();
    ui.state().set_export_mode(1);
    ui.changed();
    ui.state().set_export_container(5);
    ui.changed();
    assert!(!ui.state().get_export_chapters_supported());
    assert!(ui.state().get_export_chapters_note().contains("MPEG-TS"));
    assert!(!ui.last().chapters);
    assert_eq!(ui.visible("Chapters")[0].accessible_enabled(), Some(false));
}

#[test]
fn start_sends_export_start_with_current_options() {
    let ui = open();
    ui.state().set_export_on_exists(1);
    ui.state().set_export_snap(0);
    ui.changed();
    ui.plan_with(|_| {});
    ui.click("Export");
    let start = ui.starts().pop().expect("ExportStart");
    assert_eq!(start.request_id, ui.last().request_id);
    assert_eq!(start.on_exists, OnExists::Overwrite);
    assert_eq!(start.snap, SnapMode::Nearest);
    assert!(!ui.state().get_export_open());
    assert!(ui.state().get_export_progress_open());
    assert!(!ui.state().get_export_done());
}

#[test]
fn dialog_blocks_shortcuts_while_open() {
    let ui = open();
    ui.press(" ");
    ui.press("i");
    ui.press("o");
    let played = ui.sent.lock().unwrap().iter().any(|c| {
        !matches!(
            c,
            UiCommand::ExportPrepare(_) | UiCommand::UpdateSettings(_)
        )
    });
    assert!(!played, "{:?}", ui.sent.lock().unwrap());
    ui.press(Key::Escape);
    assert!(!ui.state().get_export_open());
    debounce();
    assert_eq!(ui.prepares().len(), 1);
}

#[test]
fn scanning_event_shows_spinner() {
    let ui = open();
    export::on_event(&ui.win, &SessionEvent::ExportScanning);
    settle();
    assert!(ui.state().get_export_busy());
    assert_eq!(ui.visible("Preparing…").len(), 1);
    ui.plan_with(|_| {});
    assert!(!ui.state().get_export_busy());
    assert!(ui.visible("Preparing…").is_empty());
}

#[test]
fn drop_stream_choice_in_request() {
    let ui = open();
    ui.plan_with(|p| p.streams[1].compatible = false);
    assert_eq!(ui.visible("Not supported by this container").len(), 1);
    ui.click("Audio · aac #1");
    debounce();
    let key = StreamKey {
        clip: ClipId(1),
        index: 1,
    };
    assert_eq!(ui.last().streams[&key], StreamAction::Drop);
    ui.plan_with(|_| {});
    assert_eq!(
        ui.state().get_export_streams().row_data(1).unwrap().action,
        1
    );
    ui.click("Audio · aac #1");
    debounce();
    assert!(ui.last().streams.is_empty());
}

#[test]
fn a_segment_edit_while_open_replans() {
    let ui = open();
    export::on_event(
        &ui.win,
        &SessionEvent::SegmentsChanged(vec![segment(1, 11, "Intro")], None),
    );
    assert!(!ui.state().get_export_can_start());
    debounce();
    assert_eq!(ui.prepares().len(), 2);
}

#[test]
fn no_reencode_choice_without_an_encoder() {
    let ui = open();
    ui.state().set_export_cut_mode(1);
    ui.changed();
    ui.plan_with(|p| {
        needs_consent(p);
        p.consent_needed[0].codec = "hevc".into();
        p.consent_needed[0].encoder = "-".into();
    });
    let row = ui.state().get_export_consent().row_data(0).unwrap();
    assert_eq!(row.segment, "Intro · hevc");
    assert!(ui.visible("Re-encode start").is_empty());
    assert!(ui.visible("14 frames to re-encode").is_empty());
    assert_eq!(ui.visible("Use keyframe").len(), 1);
}

#[test]
fn a_long_template_stays_inside_the_dialog() {
    let ui = open();
    ui.state()
        .set_export_template("${FILENAME}-".repeat(40).into());
    ui.changed();
    let revert = ui.visible("Revert").pop().expect("Revert");
    let right = revert.absolute_position().x + revert.size().width;
    assert!(right <= (1200.0 + 780.0) / 2.0, "Revert ends at {right}");
}

#[test]
fn write_log_follows_the_last_choice_and_reaches_the_request() {
    let ui = open();
    assert!(!ui.last().write_log);
    ui.click("Write log");
    debounce();
    assert!(ui.last().write_log);
}

#[test]
fn a_stored_write_log_choice_preselects_the_checkbox() {
    let mut s = Settings::default();
    s.export.write_log = true;
    let ui = ui_with("/media/clip.mp4", s);
    ui.state().invoke_export();
    settle();
    assert!(ui.last().write_log);
}

fn encoder_requests(ui: &Ui) -> usize {
    ui.sent
        .lock()
        .unwrap()
        .iter()
        .filter(|c| matches!(c, UiCommand::Tools(ToolCommand::DetectEncoders)))
        .count()
}

#[test]
fn toggle_hides_cut_mode_and_consent() {
    let ui = open();
    ui.state().set_export_cut_mode(1);
    ui.changed();
    ui.plan_with(needs_consent);
    ui.click("Re-encode start");
    debounce();
    for label in ["Cut mode", "Keyframe snap"] {
        assert!(!ui.visible(label).is_empty(), "{label}");
    }
    assert!(ui.visible("Video codec").is_empty());
    assert!(ui.last().reencode.is_none());
    assert_eq!(encoder_requests(&ui), 0);

    ui.click("Re-encode");
    debounce();
    for label in ["Cut mode", "Keyframe snap", "Re-encode start"] {
        assert!(ui.visible(label).is_empty(), "{label}");
    }
    assert!(!ui.visible("Video codec").is_empty());
    assert_eq!(ui.state().get_export_consent().row_count(), 0);
    assert_eq!(encoder_requests(&ui), 1);
    let req = ui.last();
    assert!(req.consent.is_empty());
    let options = req.reencode.expect("re-encode options");
    assert_eq!(options.container, req.container);
    assert_eq!(req.container, Container::Mp4);
    assert!(matches!(options.audio, AudioTarget::Copy));

    ui.click("Re-encode");
    debounce();
    assert!(!ui.visible("Cut mode").is_empty());
    assert!(ui.visible("Video codec").is_empty());
    assert!(ui.last().reencode.is_none());
}

#[test]
fn reencode_is_off_again_in_a_new_dialog() {
    let ui = open();
    ui.click("Re-encode");
    debounce();
    ui.state().invoke_export_close();
    ui.state().invoke_export();
    settle();
    assert!(!ui.state().get_export_reencode());
    assert!(ui.last().reencode.is_none());
}

#[test]
fn a_reencode_plan_shows_the_estimate() {
    let ui = open();
    ui.click("Re-encode");
    debounce();
    let options = ui.last().reencode;
    ui.plan_with(|p| {
        p.reencode = options;
        p.est_total_bytes = 5_000_000;
    });
    let shown = ui.win.global::<OptionsState>().get_estimate();
    assert_eq!(shown, "~5.0 MB");
    assert_eq!(ui.visible("Estimated size: ~5.0 MB").len(), 1);
}

/// What the options panel holds, read back through Save preset.
fn panel(ui: &Ui) -> String {
    let o = ui.win.global::<OptionsState>();
    o.set_preset_name("probe".into());
    o.invoke_save_preset();
    let sent = ui.sent.lock().unwrap();
    let saved = sent.iter().rev().find_map(|c| match c {
        UiCommand::Tools(ToolCommand::SavePreset(_, o)) => Some(format!("{o:?}")),
        _ => None,
    });
    saved.expect("a saved preset")
}

#[test]
fn reencode_in_export_leaves_the_transcode_choices_alone() {
    let ui = ui_with("/media/clip.mp4", Settings::default());
    let options = ui.win.global::<OptionsState>();
    options.set_size(4);
    options.invoke_changed("size".into());
    options.set_speed(2);
    options.invoke_changed("speed".into());
    let before = panel(&ui);

    ui.state().invoke_export();
    settle();
    ui.click("Re-encode");
    debounce();
    assert_ne!(panel(&ui), before);
    options.set_speed(0);
    options.invoke_changed("speed".into());
    ui.state().invoke_export_close();
    assert_eq!(panel(&ui), before);
}

#[test]
fn after_finishing_starts_from_the_remembered_choice_and_travels_with_the_start() {
    use sharpcut_engine::settings::AfterMode;
    let mut settings = Settings::default();
    settings.after.export = AfterMode::SaveList;
    let ui = ui_with("/media/clip.mp4", settings);
    ui.state().invoke_export();
    settle();
    assert_eq!(ui.state().get_export_after(), 1);
    assert!(!ui.visible("After finishing").is_empty());
    ui.state().set_export_after(2);
    ui.changed();
    ui.plan_with(|_| {});
    ui.click("Export");
    assert_eq!(ui.starts().pop().unwrap().after, AfterMode::Delete);
}

#[test]
fn same_as_source_is_the_default_and_a_pick_is_remembered() {
    let ui = open();
    assert_eq!(ui.state().get_export_container(), 0);
    assert!(ui.last().same_as_source);

    ui.state().set_export_container(3);
    ui.changed();
    let r = ui.last();
    assert!(!r.same_as_source);
    assert_eq!(r.container, Container::Mkv);

    ui.plan_with(|_| {});
    ui.click("Export");
    let saved: Vec<_> = ui
        .sent
        .lock()
        .unwrap()
        .iter()
        .filter_map(|c| match c {
            UiCommand::UpdateSettings(s) => Some(s.export.container),
            _ => None,
        })
        .collect();
    assert_eq!(saved, [Some(Container::Mkv)]);
}

#[test]
fn a_stored_container_preselects_its_entry() {
    let mut s = Settings::default();
    s.export.container = Some(Container::WebM);
    let ui = ui_with("/media/clip.avi", s);
    ui.state().invoke_export();
    assert_eq!(ui.state().get_export_container(), 4);
    assert!(!ui.last().same_as_source);
    assert_eq!(ui.last().container, Container::WebM);
}

#[test]
fn a_container_that_had_to_change_is_named_before_export() {
    let ui = open();
    ui.plan_with(|p| {
        p.container = Container::Mkv;
        p.warnings.push(MessageKey::ExportContainerChanged {
            wanted: "AVI".into(),
            used: "MKV".into(),
        });
    });
    let warnings = ui.state().get_export_warnings();
    let texts: Vec<String> = warnings.iter().map(|w| w.to_string()).collect();
    assert_eq!(texts, ["AVI cannot hold these streams, using MKV"]);
}
