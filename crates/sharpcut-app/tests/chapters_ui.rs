use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use i_slint_backend_testing::{ElementHandle, mock_elapsed_time};
use sharpcut_app::app::{AppDirs, AppHandle};
use sharpcut_app::bind::{bind_all, on_event};
use sharpcut_app::{AppState, ChaptersState, MainWindow};
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::player::{PresentedFrame, VideoSink};
use sharpcut_engine::project::MediaRef;
use sharpcut_engine::session::{ProjectInfo, SessionEvent};
use sharpcut_engine::settings::Settings;
use sharpcut_engine::tools::{ChapterResult, TimeBasis, ToolEvent};
use sharpcut_engine::{ClipId, MessageKey};
use slint::{ComponentHandle, Model, PhysicalSize};

struct NullSink;
impl VideoSink for NullSink {
    fn present(&self, _frame: PresentedFrame) {}
}

struct Bound {
    win: MainWindow,
    app: AppHandle,
    sent: Arc<Mutex<Vec<String>>>,
    dir: tempfile::TempDir,
}

impl Drop for Bound {
    fn drop(&mut self) {
        self.app.shutdown();
    }
}

impl Bound {
    fn state(&self) -> ChaptersState<'_> {
        self.win.global::<ChaptersState>()
    }

    fn result(&self, text: &str, basis: TimeBasis, warnings: Vec<MessageKey>, leading: bool) {
        let result = ChapterResult {
            text: text.into(),
            basis,
            warnings,
            needs_leading: leading,
        };
        on_event(&self.win, &SessionEvent::Tools(ToolEvent::Chapters(result)));
    }

    fn project(&self, source: &Path) {
        let info = ProjectInfo {
            explicit_path: None,
            clips: vec![MediaRef {
                id: ClipId(1),
                path: source.into(),
                size: 0,
                mtime_unix_ms: 0,
                duration: None,
            }],
            needs_relink: false,
            audio_track: None,
            working_folder: None,
        };
        on_event(&self.win, &SessionEvent::ProjectState(info));
    }

    fn all(&self, label: &str) -> Vec<ElementHandle> {
        ElementHandle::find_by_accessible_label(&self.win, label)
            .filter(|e| e.size().width > 0.0)
            .collect()
    }

    fn one(&self, label: &str) -> ElementHandle {
        self.all(label)
            .into_iter()
            .next()
            .unwrap_or_else(|| panic!("no element {label:?}"))
    }

    fn click(&self, label: &str) {
        self.one(label).invoke_accessible_default_action();
    }

    fn sent(&self) -> Vec<String> {
        self.sent.lock().unwrap().clone()
    }

    fn requests(&self) -> Vec<String> {
        let mut sent = self.sent();
        sent.retain(|c| c.starts_with("Tools(Chapters"));
        sent
    }

    fn settle(&self) {
        for _ in 0..500 {
            mock_elapsed_time(Duration::from_millis(100));
            if self.state().get_status() != 0 {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("save did not finish");
    }
}

fn bound() -> Bound {
    thread_local!(static INIT: std::sync::Once = const { std::sync::Once::new() });
    INIT.with(|o| o.call_once(i_slint_backend_testing::init_no_event_loop));
    let win = MainWindow::new().unwrap();
    win.window().set_size(PhysicalSize::new(1000, 700));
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
    let sent: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = sent.clone();
    app.set_tap(move |c| log.lock().unwrap().push(format!("{c:?}")));
    bind_all(&win, &app);
    Bound {
        win,
        app,
        sent,
        dir,
    }
}

#[test]
fn warnings_shown_before_copy() {
    let b = bound();
    b.state().invoke_open(0);
    assert!(b.win.global::<AppState>().get_tool_dialog_open());
    assert_eq!(b.one("Copy").accessible_enabled(), Some(false));
    assert_eq!(b.one("Save…").accessible_enabled(), Some(false));

    let warning = MessageKey::ChaptersTooFew;
    b.result("0:00 A\n0:30 B", TimeBasis::Source, vec![warning], false);
    let shown = b.one("YouTube needs at least 3 chapters");
    let copy = b.one("Copy");
    assert!(shown.absolute_position().y < copy.absolute_position().y);
    assert_eq!(copy.accessible_enabled(), Some(true));
    assert_eq!(b.all("Source timeline").len(), 1);
    b.click("Copy");
    assert_eq!(b.state().get_status(), 1);
    assert_eq!(b.all("Copied").len(), 1);

    b.click("Close");
    assert!(!b.win.global::<AppState>().get_tool_dialog_open());
    assert_eq!(b.all("Copy").len(), 0);
}

#[test]
fn leading_checkbox_resends_request() {
    let b = bound();
    on_event(&b.win, &SessionEvent::SettingsChanged(Settings::default()));
    b.state().invoke_open(0);
    b.result("0:05 A", TimeBasis::Source, Vec::new(), true);
    assert_eq!(b.requests().len(), 1);
    assert!(b.requests()[0].contains("leading: None"));

    b.click("Add a chapter at 0:00");
    assert!(b.requests()[1].contains("leading: Some(\"Start\")"));

    b.state().set_leading_name(" Intro ".into());
    b.state().invoke_changed();
    assert!(b.requests()[2].contains("leading: Some(\"Intro\")"));
    b.result("0:00 Intro\n0:05 A", TimeBasis::Source, Vec::new(), true);
    assert_eq!(b.all("Add a chapter at 0:00").len(), 1);

    b.click("Close");
    let stored: Vec<String> = b
        .sent()
        .into_iter()
        .filter(|c| c.starts_with("UpdateSettings"))
        .collect();
    assert_eq!(stored.len(), 1);
    assert!(stored[0].contains("chapters_start_name: \"Intro\""));
}

#[test]
fn save_writes_bom_for_csv() {
    let b = bound();
    b.state().invoke_open(1);
    b.result(
        "\u{feff}index,start\r\n1,00:00:00.000\r\n",
        TimeBasis::Source,
        Vec::new(),
        false,
    );
    assert_eq!(
        b.state().get_clip_text(),
        "index,start\r\n1,00:00:00.000\r\n"
    );
    let out = b.dir.path().join("out.csv");
    b.state().invoke_save_to(out.to_str().unwrap().into());
    b.settle();
    assert_eq!(b.state().get_status(), 2);
    let bytes = std::fs::read(&out).unwrap();
    assert!(bytes.starts_with(&[0xef, 0xbb, 0xbf]));
    assert!(bytes.ends_with(b"00:00:00.000\r\n"));
}

#[test]
fn save_onto_source_is_refused() {
    let b = bound();
    let source = b.dir.path().join("video.mp4");
    std::fs::write(&source, b"video").unwrap();
    b.project(&source);
    b.state().invoke_open(1);
    b.result("a", TimeBasis::Source, Vec::new(), false);
    b.state().invoke_save_to(source.to_str().unwrap().into());
    b.settle();
    assert_eq!(b.state().get_status(), 3);
    assert!(b.state().get_error().contains("video.mp4"));
    assert_eq!(std::fs::read(&source).unwrap(), b"video");
}

#[test]
fn forced_merged_basis_hides_the_choice() {
    let b = bound();
    b.state().invoke_open(1);
    b.result("a", TimeBasis::Source, Vec::new(), false);
    assert_eq!(b.all("Times").len(), 1);
    b.state().set_basis(1);
    b.state().invoke_changed();
    assert!(b.requests()[1].contains("basis: Merged"));
    let merged = vec![MessageKey::ChaptersMergedTimes];
    b.result("a", TimeBasis::Merged, merged.clone(), false);
    assert_eq!(b.all("Times").len(), 1);

    b.click("Close");
    b.state().invoke_open(1);
    b.result("a", TimeBasis::Merged, merged, false);
    assert_eq!(b.all("Times").len(), 0);
    assert_eq!(b.all("Times are for the merged output").len(), 1);
}

#[test]
fn menu_item_opens_matching_format() {
    let menu = include_str!("../ui/main.slint");
    for (title, call) in [
        ("YouTube…", "root.choose(DialogId.chapters-youtube)"),
        ("CSV…", "root.choose(DialogId.chapters-csv)"),
    ] {
        let item = &menu[menu.find(&format!("@tr(\"{title}\")")).unwrap()..];
        let item = &item[..item.find("MenuItem").unwrap_or(item.len())];
        assert!(item.contains(call), "{title}: {item}");
    }

    let b = bound();
    b.state().invoke_open(0);
    assert!(b.requests()[0].contains("format: YouTube"));
    assert!(!b.all("YouTube chapters").is_empty());
    b.click("Close");
    b.state().invoke_open(1);
    assert!(b.requests()[1].contains("format: Csv"));
    assert!(!b.all("CSV chapters").is_empty());
    assert_eq!(b.state().get_warnings().row_count(), 0);
}
