use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use i_slint_backend_testing::{ElementHandle, mock_elapsed_time};
use sharpcut_app::app::{AppDirs, AppHandle};
use sharpcut_app::bind::{bind_all, drop_files, on_event};
use sharpcut_app::{AppState, DialogId, JobsState, MainWindow, SplitRow, SplitState};
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::player::{ClipSpan, Event, PresentedFrame, VideoSink};
use sharpcut_engine::project::MediaRef;
use sharpcut_engine::session::{ProjectInfo, SessionEvent, SplitCommand, SplitEvent, UiCommand};
use sharpcut_engine::settings::{AfterMode, Settings, settings_path};
use sharpcut_engine::split::{SplitItem, SplitOptions, SplitPlan, SplitStatus};
use sharpcut_engine::{ClipId, TIMELINE_BASE};
use sharpcut_media::{Rational, Timestamp, probe};
use sharpcut_testmedia::{Cont, Kind, generate};
use slint::platform::{Key, WindowEvent};
use slint::{ComponentHandle, Model, PhysicalSize, SharedString};

struct NullSink;
impl VideoSink for NullSink {
    fn present(&self, _frame: PresentedFrame) {}
}

struct Bound {
    win: MainWindow,
    app: AppHandle,
    sent: Arc<Mutex<Vec<SplitCommand>>>,
    /// `SplitEvery` and `CancelSplitEvery`.
    every: Arc<Mutex<Vec<UiCommand>>>,
    /// Delivered to the window only by the tests that ask for it.
    events: Receiver<SessionEvent>,
    dir: tempfile::TempDir,
}

impl Drop for Bound {
    fn drop(&mut self) {
        self.app.shutdown();
    }
}

fn bound() -> Bound {
    thread_local!(static INIT: std::sync::Once = const { std::sync::Once::new() });
    INIT.with(|o| o.call_once(i_slint_backend_testing::init_no_event_loop));
    let win = MainWindow::new().unwrap();
    win.window().set_size(PhysicalSize::new(1180, 700));
    win.show().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (tx, events) = channel();
    let tx = Mutex::new(tx);
    let app = AppHandle::start(
        AppDirs {
            config: dir.path().join("cfg"),
            data: dir.path().join("data"),
        },
        Arc::new(NullSink),
        Box::new(NullBackend::new()),
        Box::new(move |e| {
            let _ = tx.lock().unwrap().send(e);
        }),
    );
    let sent = Arc::new(Mutex::new(Vec::new()));
    let every = Arc::new(Mutex::new(Vec::new()));
    let (log, other) = (sent.clone(), every.clone());
    app.set_tap(move |c| match c {
        UiCommand::Split(c) => log.lock().unwrap().push(c.clone()),
        UiCommand::SplitEvery { .. } | UiCommand::CancelSplitEvery => {
            other.lock().unwrap().push(c.clone());
        }
        _ => {}
    });
    bind_all(&win, &app);
    Bound {
        win,
        app,
        sent,
        every,
        events,
        dir,
    }
}

fn item(path: PathBuf, status: SplitStatus) -> SplitItem {
    let known = status != SplitStatus::Unreadable;
    let (seconds, parts) = match status {
        SplitStatus::Unreadable => (0, 0),
        SplitStatus::TooShort => (3000, 1),
        _ => (7325, 2),
    };
    SplitItem {
        path,
        duration: known.then(|| Timestamp::new(seconds, Rational::new(1, 1))),
        parts,
        status,
    }
}

fn settle() {
    slint::platform::update_timers_and_animations();
}

fn after_typing() {
    mock_elapsed_time(Duration::from_millis(250));
    settle();
}

impl Bound {
    fn state(&self) -> SplitState<'_> {
        self.win.global::<SplitState>()
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn take(&self) -> Vec<SplitCommand> {
        std::mem::take(&mut self.sent.lock().unwrap())
    }

    fn check(&self) -> (u64, Vec<PathBuf>, SplitOptions) {
        match self.take().pop() {
            Some(SplitCommand::Check {
                request_id,
                files,
                options,
            }) => (request_id, files, options),
            other => panic!("no check: {other:?}"),
        }
    }

    fn event(&self, event: SplitEvent) {
        on_event(&self.win, &SessionEvent::Split(event));
        settle();
    }

    /// Answers the last check, giving every file the status of its place.
    fn answer(&self, statuses: &[SplitStatus]) -> u64 {
        self.reply(self.check(), statuses)
    }

    fn answer_minutes(&self, statuses: &[SplitStatus]) -> u32 {
        let check = self.check();
        let minutes = check.2.minutes;
        self.reply(check, statuses);
        minutes
    }

    fn reply(&self, check: (u64, Vec<PathBuf>, SplitOptions), statuses: &[SplitStatus]) -> u64 {
        let (request_id, files, options) = check;
        let items = files
            .into_iter()
            .enumerate()
            .map(|(i, f)| item(f, statuses[i.min(statuses.len() - 1)]))
            .collect();
        let plan = Box::new(SplitPlan { items, options });
        self.event(SplitEvent::Checked { request_id, plan });
        request_id
    }

    fn drop_names(&self, names: &[&str]) {
        drop_files(names.iter().map(|n| self.file(n)).collect());
        settle();
    }

    fn open_with(&self, names: &[&str]) {
        self.state().invoke_open();
        self.drop_names(names);
        self.answer(&[SplitStatus::Ready]);
    }

    fn rows(&self) -> Vec<SplitRow> {
        self.state().get_rows().iter().collect()
    }

    fn type_length(&self, text: &str) {
        self.state().set_minutes_text(text.into());
        self.state().invoke_minutes_edited();
        settle();
    }

    fn shown(&self, label: &str) -> Vec<ElementHandle> {
        ElementHandle::find_by_accessible_label(&self.win, label)
            .filter(|e| e.size().width > 0.0)
            .collect()
    }

    fn start_enabled(&self) -> Option<bool> {
        self.shown("Split")
            .last()
            .expect("no Split button")
            .accessible_enabled()
    }

    fn until(&self, what: &str, done: impl Fn(&MainWindow) -> bool) {
        let end = Instant::now() + Duration::from_secs(60);
        while !done(&self.win) {
            assert!(Instant::now() < end, "timed out: {what}");
            if let Ok(e) = self.events.recv_timeout(Duration::from_millis(20)) {
                on_event(&self.win, &e);
            }
        }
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
}

#[test]
fn menu_opens_the_dialog() {
    let ui =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/ui/main.slint")).unwrap();
    let batch = ui.find("title: @tr(\"Batch Export…\")").unwrap();
    let split = ui.find("title: @tr(\"Split Videos…\")").expect("menu item");
    assert!(split > batch);
    let item = &ui[split..];
    let item = &item[..item.find("MenuSeparator").unwrap()];
    assert!(
        item.contains("root.choose(DialogId.split-videos)"),
        "{item}"
    );

    let b = bound();
    b.win.invoke_choose(DialogId::SplitVideos);
    settle();
    assert!(b.state().get_shown());
    assert!(b.win.global::<AppState>().get_modal_open());
    assert_eq!(b.state().get_minutes_text(), "60");
    assert!(b.state().get_rows().iter().next().is_none());
    b.press(Key::Escape);
    assert!(!b.state().get_shown());
    assert!(!b.win.global::<AppState>().get_modal_open());
}

#[test]
fn rows_show_parts_and_reasons() {
    let b = bound();
    b.state().invoke_open();
    b.drop_names(&["a.mp4", "b.mp4", "c.mp4", "d.mp4", "sub/e.mp4"]);
    b.answer(&[
        SplitStatus::Ready,
        SplitStatus::Unreadable,
        SplitStatus::TooShort,
        SplitStatus::PartsExist,
        SplitStatus::SeveralVideoTracks,
    ]);
    let rows: Vec<(String, String, String, i32)> = b
        .rows()
        .into_iter()
        .map(|r| (r.name.into(), r.length.into(), r.parts.into(), r.status))
        .collect();
    let row = |n: &str, l: &str, p: &str, s| (n.to_string(), l.to_string(), p.to_string(), s);
    let sub = PathBuf::from("sub").join("e.mp4");
    assert_eq!(
        rows,
        [
            row("a.mp4", "02:02:05", "2", 0),
            row("b.mp4", "", "", 1),
            row("c.mp4", "00:50:00", "1", 2),
            row("d.mp4", "02:02:05", "2", 3),
            row(&sub.to_string_lossy(), "02:02:05", "2", 4),
        ]
    );
    for text in [
        "Name",
        "Length",
        "Parts",
        "Status",
        "Ready",
        "Unreadable",
        "Too short",
        "Already split",
        "Several video tracks",
        "1 of 5 to split",
    ] {
        assert!(!b.shown(text).is_empty(), "{text} is not shown");
    }
}

#[test]
fn changing_the_length_checks_again() {
    let b = bound();
    b.open_with(&["a.mp4"]);
    assert_eq!(b.start_enabled(), Some(true));

    b.type_length("3");
    b.type_length("30");
    assert_eq!(b.start_enabled(), Some(false));
    assert!(b.take().is_empty(), "not on every key");
    after_typing();
    assert_eq!(b.check().2.minutes, 30);
    b.state().invoke_changed();
    b.answer(&[SplitStatus::Ready]);
    assert_eq!(b.start_enabled(), Some(true));

    for bad in ["", "0", "1.5", "-2", "x"] {
        b.type_length(bad);
        after_typing();
        assert!(b.state().get_minutes_invalid(), "{bad:?}");
        assert!(b.take().is_empty(), "{bad:?}");
        // Whatever else changes, the list follows the last length that was one.
        b.state().invoke_changed();
        assert_eq!(b.answer_minutes(&[SplitStatus::Ready]), 30, "{bad:?}");
        assert_eq!(b.start_enabled(), Some(false), "{bad:?}");
    }
    b.type_length(" 90 ");
    after_typing();
    assert!(!b.state().get_minutes_invalid());
    assert_eq!(b.check().2.minutes, 90);
}

#[test]
fn a_half_erased_length_is_not_checked() {
    let b = bound();
    b.open_with(&["a.mp4"]);
    // "60" rubbed out from the end.
    b.type_length("6");
    b.type_length("");
    after_typing();
    assert!(b.take().is_empty());
    b.state().invoke_changed();
    assert_eq!(b.answer_minutes(&[SplitStatus::Ready]), 60);

    // A number typed just before another change counts.
    b.type_length("45");
    b.state().invoke_changed();
    assert_eq!(b.answer_minutes(&[SplitStatus::Ready]), 45);
}

#[test]
fn a_check_under_way_is_not_lost_to_typing() {
    let b = bound();
    b.state().invoke_open();
    b.drop_names(&["a.mp4"]);
    b.type_length("");
    after_typing();
    let sent = b.take();
    assert!(matches!(sent[..], [SplitCommand::Check { .. }]), "{sent:?}");

    b.state().invoke_clear();
    b.type_length("60");
    after_typing();
    b.drop_names(&["a.mp4"]);
    let running = b.check();
    b.type_length("30");
    b.reply(running, &[SplitStatus::Ready]);
    assert_eq!(b.rows().len(), 1);
    assert_eq!(b.start_enabled(), Some(false), "parts of the old length");
    after_typing();
    assert_eq!(b.answer_minutes(&[SplitStatus::Ready]), 30);
    assert_eq!(b.start_enabled(), Some(true));
}

#[test]
fn sources_are_kept_unless_delete_is_chosen() {
    let started = |b: &Bound| {
        let sent = b.take();
        let Some(SplitCommand::Start(plan)) = sent.last() else {
            panic!("{sent:?}");
        };
        plan.options.after
    };
    let b = bound();
    b.open_with(&["a.mp4"]);
    assert_eq!(b.state().get_after(), 0);
    b.state().invoke_start();
    assert_eq!(started(&b), AfterMode::Keep);

    b.open_with(&["a.mp4"]);
    b.state().set_after(2);
    b.state().invoke_start();
    assert_eq!(started(&b), AfterMode::Delete);
}

#[test]
fn a_second_start_queues_nothing() {
    let b = bound();
    b.open_with(&["a.mp4"]);
    b.state().invoke_start();
    b.state().invoke_start();
    let sent = b.take();
    assert!(matches!(sent[..], [SplitCommand::Start(_)]), "{sent:?}");
}

#[test]
fn start_queues_only_ready_files() {
    let b = bound();
    b.state().invoke_open();
    b.drop_names(&["a.mp4", "b.mp4", "c.mp4"]);
    b.answer(&[
        SplitStatus::TooShort,
        SplitStatus::Ready,
        SplitStatus::PartsExist,
    ]);
    assert_eq!(b.state().get_after(), 0);
    b.state().set_after(1);
    assert!(b.take().is_empty(), "no recheck for this option");
    b.state().invoke_start();
    assert!(!b.state().get_shown());
    let sent = b.take();
    let Some(SplitCommand::Start(plan)) = sent.last() else {
        panic!("{sent:?}");
    };
    assert_eq!(plan.options.after, AfterMode::SaveList);
    assert_eq!(plan.ready(), 1);
    b.until("a job", |w| {
        w.global::<JobsState>().get_rows().row_count() > 0
    });
    let jobs = b.win.global::<JobsState>().get_rows();
    let titles: Vec<String> = jobs.iter().map(|j| j.title.into()).collect();
    assert_eq!(titles, ["b.mp4"]);
}

#[test]
fn start_is_off_without_a_ready_file() {
    let b = bound();
    b.state().invoke_open();
    assert_eq!(b.start_enabled(), Some(false));
    b.drop_names(&["a.mp4"]);
    assert!(b.state().get_busy());
    assert_eq!(b.start_enabled(), Some(false));
    b.answer(&[SplitStatus::TooShort]);
    assert!(!b.state().get_busy());
    assert_eq!(b.start_enabled(), Some(false));
    b.state().invoke_start();
    assert!(b.state().get_shown());
    assert!(b.take().is_empty());

    b.state().invoke_changed();
    b.answer(&[SplitStatus::Ready]);
    assert_eq!(b.start_enabled(), Some(true));

    b.state().set_location(1);
    b.state().invoke_changed();
    b.answer(&[SplitStatus::Ready]);
    assert_eq!(b.start_enabled(), Some(false), "no folder chosen");
    b.state()
        .invoke_set_folder(b.dir.path().to_str().unwrap().into());
    assert_eq!(b.check().2.working_folder.as_deref(), Some(b.dir.path()));
}

#[test]
fn start_waits_for_a_folder_to_be_listed() {
    let b = bound();
    b.open_with(&["a.mp4"]);
    let folder = b.file("in");
    std::fs::create_dir(&folder).unwrap();
    b.state().set_subfolders(true);
    b.drop_names(&["in"]);
    let sent = b.take();
    let token = sent.iter().find_map(|c| match c {
        SplitCommand::ListFolder {
            token,
            dir,
            subfolders: true,
        } if *dir == folder => Some(*token),
        _ => None,
    });
    let token = token.expect("no listing");
    b.state().invoke_changed();
    b.answer(&[SplitStatus::Ready]);
    assert_eq!(b.start_enabled(), Some(false));
    assert!(b.state().get_busy());

    b.event(SplitEvent::Listed {
        token,
        files: vec![folder.join("b.mp4")],
        incomplete: true,
    });
    b.answer(&[SplitStatus::Ready]);
    assert_eq!(b.rows().len(), 2);
    assert_eq!(b.start_enabled(), Some(true));
    assert!(b.state().get_unread());
    assert!(!b.state().get_none_found());

    b.drop_names(&["in"]);
    let Some(SplitCommand::ListFolder { token, .. }) = b.take().into_iter().next() else {
        panic!("no listing");
    };
    b.event(SplitEvent::Listed {
        token,
        files: Vec::new(),
        incomplete: false,
    });
    assert!(b.state().get_none_found());
    b.state().invoke_clear();
    assert!(!b.state().get_unread());
    assert!(!b.state().get_none_found());
    assert!(b.rows().is_empty());
}

#[test]
fn rows_are_removed_and_cleared() {
    let b = bound();
    b.open_with(&["b.mp4", "a.mp4", "a.mp4"]);
    b.take();
    b.shown("Remove b.mp4")
        .last()
        .expect("no remove button")
        .invoke_accessible_default_action();
    settle();
    let rows = b.rows();
    assert_eq!(rows.len(), 1, "a file is listed once");
    assert_eq!(rows[0].name, "a.mp4");
    assert_eq!(b.check().1, [b.file("a.mp4")]);
    b.state().invoke_clear();
    assert!(b.rows().is_empty());
    assert!(!b.state().get_can_start());
    assert!(!b.state().get_busy());
}

#[test]
fn old_answers_are_ignored_and_checks_are_cancelled() {
    let cancelled = |b: &Bound| {
        let sent = b.take();
        sent.iter().any(|c| matches!(c, SplitCommand::CancelCheck))
    };
    let b = bound();
    b.open_with(&["a.mp4"]);
    b.state().invoke_changed();
    let (old, _, options) = b.check();
    b.state().invoke_changed();
    assert!(cancelled(&b), "a change");
    let plan = Box::new(SplitPlan {
        items: Vec::new(),
        options,
    });
    b.event(SplitEvent::Checked {
        request_id: old,
        plan,
    });
    assert_eq!(b.rows().len(), 1);
    assert!(!b.state().get_can_start());
    b.state().invoke_close();
    assert!(cancelled(&b), "close");
    b.drop_names(&["b.mp4"]);
    assert!(b.take().is_empty(), "a drop on the closed dialog");
    b.state().invoke_open();
    assert!(b.rows().is_empty());
}

#[test]
fn the_length_is_remembered() {
    let b = bound();
    let settings = Settings {
        split_minutes: 30,
        ..Settings::default()
    };
    on_event(&b.win, &SessionEvent::SettingsChanged(settings));
    b.state().invoke_open();
    assert_eq!(b.state().get_minutes_text(), "30");
    b.drop_names(&["a.mp4"]);
    assert_eq!(b.check().2.minutes, 30);
    b.state().invoke_changed();
    b.answer(&[SplitStatus::Ready]);
    b.type_length("45");
    after_typing();
    b.answer(&[SplitStatus::Ready]);
    b.state().set_after(1);
    // Start opens the collapsed jobs panel, which saves settings too.
    b.win.global::<AppState>().set_jobs_collapsed(true);
    b.state().invoke_start();
    b.app.shutdown();
    let stored = Settings::load(&settings_path(&b.dir.path().join("cfg")));
    assert_eq!(stored.split_minutes, 45);
    assert_eq!(stored.after.split, AfterMode::SaveList);
    assert!(!stored.jobs_collapsed);
}

#[test]
fn keyboard_and_screen_reader_names() {
    let b = bound();
    b.open_with(&["a.mp4"]);
    for label in [
        "Split videos",
        "Add files…",
        "Add folder…",
        "Include subfolders",
        "Clear",
        "a.mp4",
        "Remove a.mp4",
        "Part length in minutes",
        "Save to",
        "After finishing",
        "Cancel",
        "Split",
    ] {
        assert!(!b.shown(label).is_empty(), "no element labelled {label:?}");
    }

    let editing = || b.win.global::<AppState>().get_text_editing();
    let mut reached = false;
    for _ in 0..12 {
        b.press(Key::Tab);
        if editing() {
            reached = true;
            break;
        }
    }
    assert!(reached, "the length field is not reached by Tab");
    for key in [
        Key::RightArrow,
        Key::RightArrow,
        Key::Backspace,
        Key::Backspace,
    ] {
        b.press(key);
    }
    b.press("7");
    assert_eq!(b.state().get_minutes_text(), "7");
    after_typing();
    b.answer(&[SplitStatus::Ready]);
    b.press(Key::Escape);
    assert!(!b.state().get_shown());
    assert!(!editing());

    b.open_with(&["a.mp4"]);
    b.press(Key::Return);
    assert!(!b.state().get_shown(), "Return starts");
    let sent = b.take();
    assert!(
        matches!(sent.last(), Some(SplitCommand::Start(_))),
        "{sent:?}"
    );
}

fn us(seconds: i64) -> Timestamp {
    Timestamp::new(seconds * 1_000_000, TIMELINE_BASE)
}

impl Bound {
    /// As the session reports files of these lengths.
    fn show_videos(&self, videos: &[(&str, i64)]) {
        let info = probe(&generate(Kind::ClosedGop, Cont::Mp4).path).unwrap();
        let clips = videos.iter().enumerate().map(|(i, (path, _))| MediaRef {
            id: ClipId(i as u64),
            path: PathBuf::from(path),
            size: 1,
            mtime_unix_ms: 0,
            duration: None,
        });
        let project = SessionEvent::ProjectState(ProjectInfo {
            explicit_path: None,
            clips: clips.collect(),
            needs_relink: false,
            audio_track: None,
            working_folder: None,
        });
        on_event(&self.win, &project);
        on_event(&self.win, &SessionEvent::Player(Event::OpenStarted));
        let mut offset = 0;
        let spans = videos.iter().enumerate().map(|(index, &(_, seconds))| {
            offset += seconds;
            ClipSpan {
                index,
                info: info.clone(),
                offset: us(offset - seconds),
                duration: us(seconds),
            }
        });
        let opened = Event::Opened(spans.collect());
        on_event(&self.win, &SessionEvent::Player(opened));
        settle();
    }

    fn playhead_at(&self, seconds: i64) {
        let clock = Event::Clock {
            position: us(seconds),
            playing: false,
        };
        on_event(&self.win, &SessionEvent::Player(clock));
        settle();
    }

    fn split_every(&self) {
        self.win.invoke_choose(DialogId::SplitEvery);
        settle();
    }

    fn dialog(&self) -> i32 {
        self.win.global::<AppState>().get_segment_dialog()
    }

    /// Over whatever the field holds.
    fn retype(&self, text: &str) {
        let field = self.shown("Part length in minutes");
        let old = field
            .iter()
            .find_map(ElementHandle::accessible_value)
            .expect("no field");
        for _ in 0..old.len() {
            self.press(Key::RightArrow);
        }
        for _ in 0..old.len() {
            self.press(Key::Backspace);
        }
        for c in text.chars() {
            self.press(c.to_string());
        }
    }

    fn says(&self, text: &str) -> bool {
        !self.shown(text).is_empty()
    }

    fn take_every(&self) -> Vec<UiCommand> {
        std::mem::take(&mut self.every.lock().unwrap())
    }
}

#[test]
fn split_every_is_below_split_cut() {
    let ui =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/ui/main.slint")).unwrap();
    let cut = ui.find("title: @tr(\"Split Cut\")").unwrap();
    let every = ui.find("title: @tr(\"Split Every…\")").expect("menu item");
    let remove = ui.find("title: @tr(\"Remove Cut\")").unwrap();
    assert!(cut < every && every < remove);
    let item = &ui[every..remove];
    for part in [
        "enabled: AppState.split-every-length > 0ms;",
        "root.choose(DialogId.split-every)",
    ] {
        assert!(item.contains(part), "{item}");
    }
}

#[test]
fn dialog_shows_the_number_of_segments() {
    let b = bound();
    b.show_videos(&[("/videos/long.mp4", 7325), ("/videos/short.mp4", 600)]);
    b.split_every();
    assert_eq!(b.dialog(), 5);
    for text in ["Split every", "Part length in minutes", "Segments: 2"] {
        assert!(b.says(text), "{text} is not shown");
    }
    assert_eq!(b.start_enabled(), Some(true));

    b.retype("30");
    assert!(b.says("Segments: 4"));

    b.retype("200");
    assert!(b.says("Segments: 1"));
    assert_eq!(b.start_enabled(), Some(false));
    b.press(Key::Return);
    assert_eq!(b.dialog(), 5);

    for bad in ["", "0", "x"] {
        b.retype(bad);
        assert!(!b.says("Segments: 1") && !b.says("Segments: 2"), "{bad:?}");
        assert_eq!(b.start_enabled(), Some(false), "{bad:?}");
        b.press(Key::Return);
        assert_eq!(b.dialog(), 5, "{bad:?}");
    }
    assert!(b.take_every().is_empty());

    b.retype("5");
    assert!(b.says("Segments: 24"));
    // The video under the playhead counts.
    b.playhead_at(7400);
    assert!(b.says("Segments: 2"));
}

#[test]
fn split_every_sends_the_length_and_waits_for_the_answer() {
    let b = bound();
    let settings = Settings {
        split_minutes: 30,
        ..Settings::default()
    };
    on_event(&b.win, &SessionEvent::SettingsChanged(settings));
    b.show_videos(&[("/videos/long.mp4", 7325)]);
    b.split_every();
    assert!(b.says("Segments: 4"));
    assert!(!b.says("Preparing…"));

    b.press(Key::Return);
    let sent = b.take_every();
    assert!(
        matches!(sent[..], [UiCommand::SplitEvery { minutes: 30 }]),
        "{sent:?}"
    );
    assert_eq!(b.dialog(), 5);
    assert!(b.says("Preparing…"));
    assert_eq!(b.start_enabled(), Some(false));
    let field = b.shown("Part length in minutes");
    assert!(field.iter().any(|e| e.accessible_enabled() == Some(false)));
    b.press(Key::Return);
    assert!(b.take_every().is_empty());

    on_event(&b.win, &SessionEvent::SplitEveryDone);
    settle();
    assert_eq!(b.dialog(), 0);
    assert!(!b.win.global::<AppState>().get_modal_open());
    assert!(b.take_every().is_empty(), "nothing left to cancel");
    b.split_every();
    assert!(!b.says("Preparing…"));
    assert_eq!(b.start_enabled(), Some(true));
}

#[test]
fn leaving_the_dialog_cancels_the_scan() {
    let cancelled = |b: &Bound| {
        let sent = b.take_every();
        matches!(sent.last(), Some(UiCommand::CancelSplitEvery))
    };
    let b = bound();
    b.show_videos(&[("/videos/long.mp4", 7325)]);
    b.split_every();
    b.press(Key::Return);
    b.press(Key::Escape);
    assert_eq!(b.dialog(), 0);
    assert!(cancelled(&b), "Escape");

    b.split_every();
    b.press(Key::Return);
    b.shown("Cancel")
        .last()
        .expect("no Cancel button")
        .invoke_accessible_default_action();
    settle();
    assert_eq!(b.dialog(), 0);
    assert!(cancelled(&b), "Cancel");

    b.split_every();
    b.press(Key::Return);
    b.win.invoke_choose(DialogId::About);
    settle();
    assert!(cancelled(&b), "another dialog");
    assert_eq!(b.dialog(), 0);
}

#[test]
fn off_for_a_url() {
    let b = bound();
    let length = || b.win.global::<AppState>().get_split_every_length();
    let off = |what: &str| {
        assert_eq!(length(), 0, "{what}");
        b.split_every();
        assert_eq!(b.dialog(), 0, "{what}");
    };
    off("nothing open");
    b.show_videos(&[("https://example.invalid/long.mp4", 7325)]);
    off("a URL");
    b.show_videos(&[
        ("https://example.invalid/long.mp4", 7325),
        ("/videos/long.mp4", 7325),
    ]);
    off("the URL under the playhead");
    b.playhead_at(8000);
    assert_eq!(length(), 7_325_000);
    on_event(
        &b.win,
        &SessionEvent::ProjectState(ProjectInfo {
            explicit_path: None,
            clips: Vec::new(),
            needs_relink: false,
            audio_track: None,
            working_folder: None,
        }),
    );
    off("closed");
}
