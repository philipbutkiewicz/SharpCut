//! Rotate, Crop and Resize: the requests they send, the crop rectangle and the picture.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use i_slint_backend_testing::{ElementHandle, mock_elapsed_time};
use i_slint_core::input::TouchPhase;
use i_slint_core::lengths::LogicalPoint;
use i_slint_core::platform::InternalEvent;
use sharpcut_app::app::{AppDirs, AppHandle};
use sharpcut_app::bind::{bind_all, on_event, tools};
use sharpcut_app::{AppState, DialogId, InputsState, JobsState, MainWindow, TransformState};
use sharpcut_engine::MessageKey;
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::export::types::OnExists;
use sharpcut_engine::jobs::JobId;
use sharpcut_engine::player::{PresentedFrame, VideoSink};
use sharpcut_engine::session::{SessionEvent, UiCommand};
use sharpcut_engine::tools::transform::plan_input;
use sharpcut_engine::tools::{
    Change, Destination, InputInfo, InspectError, Method, Resize, ToolCommand, ToolEvent,
    ToolIssue, ToolPreview, ToolRequest, ToolSpec, TransformPlan,
};
use sharpcut_media::transcode::Rotate;
use sharpcut_media::{Rational, Timestamp};
use sharpcut_testmedia::{ffmpeg_bin, x264_or_skip};
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{
    ComponentHandle, LogicalPosition, Model, ModelRc, PhysicalSize, SharedString, VecModel,
};

struct NullSink;
impl VideoSink for NullSink {
    fn present(&self, _frame: PresentedFrame) {}
}

struct Rig {
    win: MainWindow,
    app: AppHandle,
    sent: Arc<Mutex<Vec<ToolCommand>>>,
    events: Receiver<SessionEvent>,
    dir: tempfile::TempDir,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.app.shutdown();
    }
}

fn rig(width: u32, height: u32) -> Rig {
    thread_local!(static INIT: std::sync::Once = const { std::sync::Once::new() });
    INIT.with(|o| o.call_once(i_slint_backend_testing::init_no_event_loop));
    let win = MainWindow::new().unwrap();
    win.window().set_size(PhysicalSize::new(width, height));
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
    let sent: Arc<Mutex<Vec<ToolCommand>>> = Arc::default();
    let log = sent.clone();
    app.set_tap(move |c| {
        if let UiCommand::Tools(c) = c {
            log.lock().unwrap().push(c.clone());
        }
    });
    bind_all(&win, &app);
    Rig {
        win,
        app,
        sent,
        events,
        dir,
    }
}

fn settle() {
    slint::platform::update_timers_and_animations();
}

fn ffmpeg(args: &[&str], out: &Path) {
    let done = Command::new(ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .args(["-c:v", "libx264", "-pix_fmt", "yuv420p"])
        .arg(out)
        .status()
        .unwrap();
    assert!(done.success());
}

fn colour(name: &str, size: &str, seconds: u32) -> String {
    format!("color=c={name}:s={size}:r=25:d={seconds}")
}

impl Rig {
    fn state(&self) -> TransformState<'_> {
        self.win.global::<TransformState>()
    }

    fn inputs(&self) -> InputsState<'_> {
        self.win.global::<InputsState>()
    }

    fn open(&self, id: DialogId) {
        self.win.invoke_choose(id);
        settle();
        assert!(self.state().get_shown());
    }

    fn event(&self, event: ToolEvent) {
        tools::on_event(&self.win, &event);
        settle();
    }

    /// Two seconds of one colour.
    fn clip(&self, name: &str, fill: &str, size: &str) -> PathBuf {
        let out = self.dir.path().join(name);
        ffmpeg(&["-f", "lavfi", "-i", &colour(fill, size, 2)], &out);
        out
    }

    fn list(&self, path: &Path) -> u64 {
        let paths: Vec<SharedString> = vec![path.to_str().unwrap().into()];
        self.inputs()
            .invoke_add_paths(ModelRc::new(VecModel::from(paths)));
        self.inputs().get_rows().iter().last().unwrap().id as u64
    }

    /// Lists the file as the engine reads it.
    fn add(&self, path: &Path) -> InputInfo {
        let id = self.list(path);
        let info = sharpcut_engine::tools::inspect::inspect(id, path, None).unwrap();
        self.event(ToolEvent::Inspected(id, Ok(Box::new(info.clone()))));
        info
    }

    fn requests(&self) -> Vec<ToolRequest> {
        std::mem::take(&mut *self.sent.lock().unwrap())
            .into_iter()
            .filter_map(|c| match c {
                ToolCommand::Preview(r) => Some(r),
                _ => None,
            })
            .collect()
    }

    fn request(&self) -> ToolRequest {
        self.requests().pop().expect("no preview request")
    }

    /// Answers as the planner would.
    fn answer(&self, r: &ToolRequest, infos: &[&InputInfo]) -> Vec<TransformPlan> {
        let ToolSpec::Transform { change, method, .. } = r.spec else {
            panic!("{:?}", r.spec);
        };
        let transforms: Vec<TransformPlan> = infos
            .iter()
            .map(|i| plan_input(i, &change, method))
            .collect();
        self.preview(r, transforms.clone());
        transforms
    }

    fn preview(&self, r: &ToolRequest, transforms: Vec<TransformPlan>) {
        self.event(ToolEvent::Preview(ToolPreview {
            request_id: r.request_id,
            outputs: vec!["/v/a-out.mp4".into()],
            transforms,
            ..Default::default()
        }));
    }

    fn find(&self, label: &str) -> Option<ElementHandle> {
        ElementHandle::find_by_accessible_label(&self.win, label)
            .filter(|e| e.size().width > 0.0 && e.size().height > 0.0)
            .last()
    }

    fn one(&self, label: &str) -> ElementHandle {
        self.find(label)
            .unwrap_or_else(|| panic!("no element {label:?}"))
    }

    fn start_enabled(&self) -> bool {
        self.one("Start").accessible_enabled() == Some(true)
    }

    fn cut(&self) -> [i32; 4] {
        let s = self.state();
        [
            s.get_cut_left(),
            s.get_cut_right(),
            s.get_cut_top(),
            s.get_cut_bottom(),
        ]
    }

    fn fields(&self) -> [String; 4] {
        let s = self.state();
        [
            s.get_left_text(),
            s.get_right_text(),
            s.get_top_text(),
            s.get_bottom_text(),
        ]
        .map(Into::into)
    }

    /// Left, top, width and height of the picture on screen.
    fn canvas(&self) -> [f32; 4] {
        let e = self.one("Crop area");
        let (p, s) = (e.absolute_position(), e.size());
        [p.x, p.y, s.width, s.height]
    }

    /// The position of a fraction of the picture.
    fn at(&self, x: f32, y: f32) -> LogicalPosition {
        let [left, top, w, h] = self.canvas();
        LogicalPosition::new(left + x * w, top + y * h)
    }

    fn pointer(&self, event: WindowEvent) {
        self.win.window().dispatch_event(event);
        settle();
    }

    fn press(&self, position: LogicalPosition) {
        self.pointer(WindowEvent::PointerMoved { position });
        self.pointer(WindowEvent::PointerPressed {
            position,
            button: PointerEventButton::Left,
        });
    }

    fn move_to(&self, position: LogicalPosition) {
        self.pointer(WindowEvent::PointerMoved { position });
    }

    fn release(&self, position: LogicalPosition) {
        self.pointer(WindowEvent::PointerReleased {
            position,
            button: PointerEventButton::Left,
        });
    }

    fn touch(&self, at: LogicalPosition, phase: TouchPhase) {
        self.pointer(WindowEvent::internal(InternalEvent::Touch {
            id: 1,
            position: LogicalPoint::new(at.x, at.y),
            phase,
            event_time: None,
            history: Default::default(),
        }));
    }

    fn key(&self, text: impl Into<SharedString>) {
        let text = text.into();
        self.pointer(WindowEvent::KeyPressed { text: text.clone() });
        self.pointer(WindowEvent::KeyReleased { text });
    }

    fn click(&self, element: &ElementHandle) {
        let (p, s) = (element.absolute_position(), element.size());
        let at = LogicalPosition::new(p.x + s.width / 2.0, p.y + s.height / 2.0);
        self.press(at);
        self.release(at);
    }

    /// Opens the dropdown and moves this many entries down, or up below zero.
    fn pick(&self, dropdown: &str, by: i32) {
        self.click(&self.one(dropdown));
        for _ in 0..by.abs() {
            self.key(if by > 0 { Key::DownArrow } else { Key::UpArrow });
        }
        self.key(Key::Return);
    }

    fn type_into(&self, label: &str, text: &str) {
        let field = self.one(label);
        let p = field.absolute_position();
        let at = LogicalPosition::new(p.x + 5.0, p.y + 5.0);
        self.press(at);
        self.release(at);
        for _ in 0..8 {
            self.key(Key::Backspace);
            self.key(Key::Delete);
        }
        for c in text.chars() {
            self.key(c);
        }
    }

    /// Hands events to the window until `done`.
    fn until(&self, what: &str, done: impl Fn(&Rig) -> bool) {
        let end = Instant::now() + Duration::from_secs(60);
        while !done(self) {
            assert!(Instant::now() < end, "timed out: {what}");
            if let Ok(e) = self.events.recv_timeout(Duration::from_millis(10)) {
                on_event(&self.win, &e);
            }
            mock_elapsed_time(Duration::from_millis(40));
        }
    }

    /// The colour in the middle of the picture, and its size.
    fn picture(&self) -> ([u8; 3], (u32, u32)) {
        let p = self.state().get_picture().to_rgba8().unwrap();
        let (w, h) = (p.width(), p.height());
        let c = p.as_slice()[(h / 2 * w + w / 2) as usize];
        ([c.r, c.g, c.b], (w, h))
    }
}

fn change(r: &ToolRequest) -> Change {
    match r.spec {
        ToolSpec::Transform { change, .. } => change,
        _ => panic!("{:?}", r.spec),
    }
}

fn is(colour: [u8; 3], channel: usize) -> bool {
    (0..3).all(|i| (colour[i] > 150) == (i == channel))
}

#[test]
fn the_menu_opens_each_with_its_name_and_title() {
    let b = rig(1200, 800);
    for (id, title, template) in [
        (DialogId::Rotate, "Rotate", "${FILENAME}-rotated${EXT}"),
        (DialogId::Crop, "Crop", "${FILENAME}-cropped${EXT}"),
        (DialogId::Resize, "Resize", "${FILENAME}-resized${EXT}"),
    ] {
        b.open(id);
        b.one(title);
        assert_eq!(b.state().get_template(), template);
        assert!(!b.start_enabled());
        b.key(Key::Escape);
        assert!(!b.state().get_shown());
        assert!(!b.win.global::<AppState>().get_modal_open());
    }
}

#[test]
fn rotate_asks_for_the_turn_and_starts() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(1200, 800);
    let path = b.clip("a.mp4", "red", "320x180");
    b.open(DialogId::Rotate);
    let info = b.add(&path);
    let r = b.request();
    assert_eq!(r.inputs, [info.id]);
    assert_eq!(change(&r), Change::Rotate(Rotate::Quarter));
    assert!(matches!(
        r.spec,
        ToolSpec::Transform {
            method: Method::Lossless,
            quality: 70,
            ..
        }
    ));
    assert_eq!(r.dest, Destination::NextToSource);
    assert_eq!(r.on_exists, OnExists::AutoNumber);
    assert!(!b.start_enabled(), "no answer yet");
    b.answer(&r, &[&info]);
    assert!(b.start_enabled());
    b.one("320x180 → 180x320");
    for (label, turn) in [("90° left", Rotate::ThreeQuarters), ("180°", Rotate::Half)] {
        b.one(label).invoke_accessible_default_action();
        settle();
        assert_eq!(b.one(label).accessible_checked(), Some(true));
        assert_eq!(b.one("90° right").accessible_checked(), Some(false));
        let r = b.request();
        assert_eq!(change(&r), Change::Rotate(turn));
        assert!(!b.start_enabled(), "{label}: the answer to the last turn");
        b.answer(&r, &[&info]);
        assert!(b.start_enabled());
    }

    b.one("Start").invoke_accessible_default_action();
    let sent = std::mem::take(&mut *b.sent.lock().unwrap());
    assert!(sent.iter().any(|c| matches!(c, ToolCommand::Enqueue(_))));
    assert!(!b.start_enabled(), "one click, one job");
    b.event(ToolEvent::Enqueued(vec![JobId(1)]));
    assert!(!b.state().get_shown());
    assert!(b.win.global::<JobsState>().get_shown());
}

#[test]
fn a_file_that_will_be_reencoded_is_named_before_start() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(1200, 800);
    let mp4 = b.clip("a.mp4", "red", "320x180");
    let ts = b.clip("b.ts", "red", "320x180");
    b.open(DialogId::Rotate);
    let infos = [b.add(&mp4), b.add(&ts)];
    let infos = [&infos[0], &infos[1]];
    b.answer(&b.request(), &infos);
    let warning = "Will be re-encoded: b.ts. This takes longer and loses some quality.";
    b.one(warning);
    b.one("Quality");
    assert!(b.start_enabled());

    b.state().set_method(1);
    b.state().invoke_changed("method".into());
    settle();
    b.one("Will be re-encoded: a.mp4, b.ts. This takes longer and loses some quality.");

    b.state().set_method(0);
    b.state().invoke_changed("method".into());
    b.inputs().invoke_remove(infos[1].id as i32);
    settle();
    b.answer(&b.request(), &infos[..1]);
    assert!(b.find(warning).is_none());
    assert!(b.find("Quality").is_none());
}

#[test]
fn a_method_that_no_file_allows_is_off_with_the_reason() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(1200, 800);
    let ts = b.clip("b.ts", "red", "320x180");
    let mp4 = b.clip("a.mp4", "red", "320x180");
    b.open(DialogId::Rotate);
    b.add(&ts);
    let reason = "Only MP4, MOV and MKV can be rotated without re-encoding.";
    b.one(reason);
    let method = b.one("Method");
    assert_eq!(method.accessible_enabled(), Some(false));
    assert_eq!(method.accessible_value().unwrap(), "Re-encode");
    // The choice comes back with a file that allows it.
    b.add(&mp4);
    let method = b.one("Method");
    assert_eq!(method.accessible_enabled(), Some(true));
    assert_eq!(method.accessible_value().unwrap(), "Without re-encoding");
    assert!(b.find(reason).is_none());
}

#[test]
fn dragging_shows_and_asks_for_what_will_be_cut() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(1200, 800);
    let path = b.clip("a.mp4", "red", "1280x720");
    b.open(DialogId::Crop);
    let info = b.add(&path);
    b.answer(&b.request(), &[&info]);
    assert!(!b.start_enabled(), "nothing is cut yet");
    // The hint of the edges that stay is there from the start: nothing moves in a drag.
    b.one("The hidden edges stay in the file and can be recovered.");

    b.press(b.at(1.0, 0.5));
    b.move_to(b.at(0.8, 0.3));
    assert!(b.requests().is_empty(), "only once the pointer rests");
    let [_, right, ..] = b.cut();
    assert!((right - 256).abs() <= 4 && right % 2 == 0, "{right}");
    assert_eq!(b.cut(), [0, right, 0, 0]);
    assert_eq!(b.fields(), ["0", &right.to_string(), "0", "0"]);
    b.release(b.at(0.8, 0.3));
    let r = b.request();
    let plan = b.answer(&r, &[&info])[0];
    assert_eq!(plan.crop.right as i32, right);
    assert_eq!(plan.result, (1280 - right as u32, 720));
    assert_eq!(b.cut(), [0, right, 0, 0]);
    assert!(b.start_enabled());

    b.press(b.at(0.0, 0.0));
    b.move_to(b.at(0.1, 0.2));
    b.release(b.at(0.1, 0.2));
    let [left, _, top, _] = b.cut();
    assert!((left - 128).abs() <= 4 && (top - 144).abs() <= 4);
    let size = (b.state().get_result_width(), b.state().get_result_height());

    // Moved, it keeps its size and stays in the picture.
    b.press(b.at(0.4, 0.5));
    for x in 0..40 {
        b.move_to(b.at(0.4 + x as f32 * 0.01, 0.5));
        let s = b.state();
        assert_eq!((s.get_result_width(), s.get_result_height()), size, "{x}");
    }
    b.release(b.at(0.79, 0.5));
    assert_eq!(b.cut()[1], 0);
    let r = b.request();
    let plan = b.answer(&r, &[&info])[0];
    assert_eq!(plan.crop.left as i32, b.cut()[0]);
}

#[test]
fn outside_the_rectangle_nothing_is_dragged() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(1200, 800);
    let path = b.clip("a.mp4", "red", "1280x720");
    b.open(DialogId::Crop);
    b.add(&path);
    b.type_into("Left", "640");
    b.key(Key::Return);
    b.press(b.at(0.2, 0.5));
    b.move_to(b.at(0.4, 0.5));
    b.release(b.at(0.4, 0.5));
    assert_eq!(b.cut(), [640, 0, 0, 0]);
}

#[test]
fn a_typed_number_becomes_what_is_really_cut() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(1200, 800);
    let path = b.clip("a.mp4", "red", "1280x720");
    b.open(DialogId::Crop);
    let info = b.add(&path);
    b.type_into("Left", "101");
    assert_eq!(b.cut(), [100, 0, 0, 0]);
    assert_eq!(b.fields()[0], "101", "not while typing");
    let plan = b.answer(&b.request(), &[&info])[0];
    assert_eq!(plan.crop.left, 100);
    assert_eq!(b.fields()[0], "101");
    b.key(Key::Return);
    assert_eq!(b.fields()[0], "100");

    // Too much, or no number: the last good crop stays, and leaving the field says so.
    for bad in ["1279", "x"] {
        b.type_into("Left", bad);
        assert_eq!(b.state().get_bad_side(), 0, "{bad}");
        assert!(b.cut()[0] < 1279);
        b.key(Key::Tab);
        assert_eq!(b.state().get_bad_side(), -1);
        assert_eq!(b.fields()[0], b.cut()[0].to_string());
    }

    // A drag while the field has the focus.
    b.type_into("Right", "33");
    b.press(b.at(1.0 - 32.0 / 1280.0, 0.5));
    b.move_to(b.at(0.5, 0.5));
    b.release(b.at(0.5, 0.5));
    assert!(b.cut()[1] > 600);
    assert_eq!(b.fields()[1], b.cut()[1].to_string());
}

#[test]
fn a_shape_is_kept_until_a_number_is_typed() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(1200, 800);
    let path = b.clip("a.mp4", "red", "1280x720");
    b.open(DialogId::Crop);
    b.add(&path);
    b.state().set_shape(4);
    b.state().invoke_changed("shape".into());
    assert_eq!(b.cut(), [280, 280, 0, 0]);
    b.press(b.at(1.0 - 280.0 / 1280.0, 1.0));
    b.move_to(b.at(0.6, 0.7));
    b.release(b.at(0.6, 0.7));
    let s = b.state();
    let (w, h) = (s.get_result_width(), s.get_result_height());
    assert!((w - h).abs() <= 2 && w < 700, "{w}x{h}");
    assert_eq!(s.get_shape(), 4);
    b.type_into("Top", "50");
    assert_eq!(s.get_shape(), 0);
}

#[test]
fn the_crop_is_kept_in_proportion_for_the_other_files() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(1200, 800);
    let wide = b.clip("a.mp4", "red", "1280x720");
    let tall = b.clip("b.mp4", "red", "720x1280");
    b.open(DialogId::Crop);
    let infos = [b.add(&wide), b.add(&tall)];
    b.state().set_shape(4);
    b.state().invoke_changed("shape".into());
    assert_eq!(b.cut(), [280, 280, 0, 0]);
    b.inputs().invoke_select(infos[1].id as i32);
    settle();
    assert_eq!(b.state().get_shown_width(), 720);
    let own = (720.0_f64 * 280.0 / 1280.0).round() as i32 / 2 * 2;
    assert_eq!(b.cut(), [own, own, 0, 0]);
    assert_eq!(b.state().get_shape(), 0, "no longer 1:1 here");
    let plans = b.answer(&b.request(), &[&infos[0], &infos[1]]);
    assert_eq!(plans[1].crop.left as i32, own);
}

/// TS keeps a crop of the right and bottom only.
#[test]
fn a_method_that_changes_in_a_drag_moves_nothing_and_comes_back() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(960, 540);
    let path = b.clip("a.ts", "red", "1280x720");
    b.open(DialogId::Crop);
    let info = b.add(&path);
    b.requests();
    let canvas = b.canvas();
    assert_eq!(b.one("Method").accessible_enabled(), Some(true));
    let grabbed = b.at(0.0, 0.5);
    b.press(grabbed);
    b.move_to(LogicalPosition::new(grabbed.x + 20.0, grabbed.y));
    let warning = "Will be re-encoded: a.ts. This takes longer and loses some quality.";
    let off = |b: &Rig| {
        b.one(warning);
        b.one("Quality");
        b.one("Without re-encoding, only the right and bottom can be cropped here.");
        assert_eq!(b.one("Method").accessible_enabled(), Some(false));
        assert_eq!(b.canvas(), canvas);
    };
    off(&b);
    // The preview follows while the button is still down.
    mock_elapsed_time(Duration::from_millis(250));
    let cut = b.cut()[0];
    assert!(cut > 0);
    let plan = b.answer(&b.request(), &[&info])[0];
    assert!(plan.reencoded && !plan.lossless);
    off(&b);

    // The same drag goes on.
    b.move_to(LogicalPosition::new(grabbed.x + 40.0, grabbed.y));
    assert!((b.cut()[0] - 2 * cut).abs() <= 2);
    off(&b);
    b.move_to(grabbed);
    b.release(grabbed);
    b.answer(&b.request(), &[&info]);
    assert_eq!(b.cut(), [0; 4]);
    let method = b.one("Method");
    assert_eq!(method.accessible_enabled(), Some(true));
    assert_eq!(method.accessible_value().unwrap(), "Without re-encoding");
    assert!(b.find(warning).is_none());
    assert_eq!(b.canvas(), canvas);
}

#[test]
fn an_answer_to_an_older_crop_does_not_allow_start() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(1200, 800);
    let path = b.clip("a.mp4", "red", "1280x720");
    b.open(DialogId::Crop);
    let info = b.add(&path);
    b.type_into("Left", "10");
    let old = b.request();
    b.type_into("Top", "20");
    let new = b.request();
    b.answer(&old, &[&info]);
    assert!(!b.start_enabled());
    assert_eq!(b.cut(), [10, 0, 20, 0]);
    b.answer(&new, &[&info]);
    assert!(b.start_enabled());
}

#[test]
fn messages_of_the_preview_are_shown() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(1200, 800);
    let path = b.clip("a.mp4", "red", "1280x720");
    b.open(DialogId::Rotate);
    let info = b.add(&path);
    let r = b.request();
    let issue = |input, message, blocks| ToolIssue {
        input,
        message,
        blocks,
    };
    b.event(ToolEvent::Preview(ToolPreview {
        request_id: r.request_id,
        transforms: vec![plan_input(&info, &change(&r), Method::Lossless)],
        issues: vec![
            issue(None, MessageKey::ToolNeedsFolder, true),
            issue(
                Some(info.id),
                MessageKey::ToolCropShows {
                    name: "a.mp4".into(),
                    container: "MPEG-TS".into(),
                },
                false,
            ),
        ],
        ..Default::default()
    }));
    b.one("Choose an output folder for addresses");
    b.one("a.mp4: cropped edges will show in MPEG-TS");
    assert!(!b.start_enabled());
}

#[test]
fn touch_drags_the_crop_and_does_not_scroll_the_dialog() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(960, 460);
    let path = b.clip("a.mp4", "red", "1280x720");
    b.open(DialogId::Crop);
    b.add(&path);
    let canvas = b.canvas();
    let from = b.at(0.5, 0.0);
    b.touch(from, TouchPhase::Started);
    for i in 1..=6 {
        let to = LogicalPosition::new(from.x, from.y + 10.0 * i as f32);
        b.touch(to, TouchPhase::Moved);
        mock_elapsed_time(Duration::from_millis(10));
    }
    assert_eq!(b.canvas(), canvas);
    let expected = (60.0 / canvas[3] * 720.0) as i32;
    assert!((b.cut()[2] - expected).abs() <= 4, "{:?}", b.cut());
    // Upwards is where the dialog has something to scroll to.
    for i in (0..6).rev() {
        let to = LogicalPosition::new(from.x, from.y + 10.0 * i as f32);
        b.touch(to, TouchPhase::Moved);
        mock_elapsed_time(Duration::from_millis(10));
    }
    b.touch(from, TouchPhase::Ended);
    assert_eq!(b.canvas(), canvas);
    assert_eq!(b.cut(), [0; 4]);
}

#[test]
fn the_warning_is_on_screen_in_a_short_window() {
    if !x264_or_skip() {
        return;
    }
    for height in [540, 460] {
        let b = rig(960, height);
        let path = b.clip("a.mp4", "red", "1280x720");
        b.open(DialogId::Resize);
        b.add(&path);
        let note = b.one("Will be re-encoded: a.mp4. This takes longer and loses some quality.");
        let end = note.absolute_position().y + note.size().height;
        assert!(end <= b.one("Start").absolute_position().y, "{height}");
    }
}

#[test]
fn the_note_about_hidden_edges_is_on_screen_in_a_short_window() {
    if !x264_or_skip() {
        return;
    }
    let hidden = "The hidden edges stay in the file and can be recovered.";
    for height in [460, 500, 540] {
        let b = rig(960, height);
        let path = b.clip("a.mp4", "red", "1280x720");
        b.open(DialogId::Crop);
        b.add(&path);
        let above_the_buttons = |text: &str| {
            let note = b.one(text);
            let (at, size) = (note.absolute_position(), note.size());
            // Two lines of it have their place, so nothing moves.
            assert!(size.height <= 32.0, "{height}: {}", size.height);
            assert!(at.y > height as f32 / 2.0, "{height}: {}", at.y);
            assert!(at.y + size.height <= b.one("Start").absolute_position().y);
        };
        above_the_buttons(hidden);

        // With files that are re-encoded and as many names as are listed.
        let s = b.state();
        s.set_reencodes(true);
        s.set_reencoded_names(
            "wedding-ceremony-camera-two-final.mkv, wedding-ceremony-camera-three-final.webm"
                .into(),
        );
        s.set_reencoded_more(12);
        settle();
        above_the_buttons(&format!(
            "{hidden} Will be re-encoded: {} and 12 more. This takes longer and loses some quality.",
            s.get_reencoded_names()
        ));
    }
}

#[test]
fn resize_takes_a_height_a_percentage_or_a_size() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(1200, 800);
    let path = b.clip("a.mp4", "red", "1280x720");
    b.open(DialogId::Resize);
    let info = b.add(&path);
    let s = b.state();
    let set = |size| {
        s.set_size(size);
        s.invoke_changed("size".into());
        settle();
    };
    set(3);
    let r = b.request();
    assert_eq!(change(&r), Change::Resize(Resize::ShortSide(720)));
    b.answer(&r, &[&info]);
    assert!(!b.start_enabled(), "it is 720p already");
    set(4);
    let r = b.request();
    assert_eq!(change(&r), Change::Resize(Resize::ShortSide(480)));
    b.answer(&r, &[&info]);
    assert!(b.start_enabled());
    set(5);
    assert_eq!(change(&b.request()), Change::Resize(Resize::Percent(50)));
    b.one("1280x720 → 640x360");
    for bad in ["0", "", "x", "2000"] {
        b.type_into("Percent", bad);
        assert!(s.get_percent_invalid(), "{bad:?}");
        assert!(!b.start_enabled());
        b.requests();
    }

    b.type_into("Percent", "50");
    set(6);
    assert_eq!(
        (s.get_width_text(), s.get_height_text()),
        ("640".into(), "360".into())
    );
    b.type_into("Width", "1000");
    assert_eq!(s.get_height_text(), "562");
    let size = |width, height| Change::Resize(Resize::Size { width, height });
    assert_eq!(change(&b.request()), size(1000, 562));
    b.type_into("Height", "360");
    assert_eq!(change(&b.request()), size(640, 360));
    b.one("Keep aspect ratio")
        .invoke_accessible_default_action();
    b.type_into("Height", "640");
    assert_eq!(change(&b.request()), size(640, 640));
    b.one("1280x720 → 640x640");
    b.type_into("Height", "");
    assert!(s.get_height_invalid() && !b.start_enabled());
}

#[test]
fn a_custom_size_taken_from_a_percentage_is_the_result() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(1200, 800);
    let path = b.clip("a.mp4", "red", "854x480");
    b.open(DialogId::Resize);
    b.add(&path);
    b.pick("Resolution", 3);
    b.type_into("Percent", "6");
    b.one("854x480 → 52x28");
    b.pick("Resolution", 1);
    let size = Resize::Size {
        width: 52,
        height: 30,
    };
    let fields = ("52".into(), "30".into(), Change::Resize(size));
    assert_eq!(typed_size(&b), fields);
    b.one("854x480 → 52x30");
}

#[test]
fn a_locked_size_does_not_distort_files_of_another_shape() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(1200, 800);
    let wide = b.clip("a.mp4", "red", "1280x720");
    let square = b.clip("b.mp4", "red", "720x720");
    b.open(DialogId::Resize);
    b.add(&wide);
    let square = b.add(&square);
    b.state().set_size(6);
    b.state().invoke_changed("size".into());
    b.type_into("Width", "640");
    assert_eq!(change(&b.request()), Change::Resize(Resize::ShortSide(360)));
    b.inputs().invoke_select(square.id as i32);
    settle();
    b.one("720x720 → 360x360");
}

/// The width and height that are typed, and what is asked for.
fn typed_size(b: &Rig) -> (String, String, Change) {
    let s = b.state();
    let change = change(&b.request());
    (
        s.get_width_text().into(),
        s.get_height_text().into(),
        change,
    )
}

#[test]
fn a_locked_size_follows_the_files_that_are_left() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(1200, 800);
    let wide = b.clip("a.mp4", "red", "1280x720");
    let tall = b.clip("b.mp4", "red", "720x1280");
    b.open(DialogId::Resize);
    b.add(&wide);
    b.add(&tall);
    b.pick("Resolution", 4);
    b.type_into("Width", "640");
    let short = Change::Resize(Resize::ShortSide(360));
    assert_eq!(typed_size(&b), ("640".into(), "360".into(), short));

    b.click(&b.one("Remove a.mp4"));
    let portrait = Change::Resize(Resize::Size {
        width: 360,
        height: 640,
    });
    assert_eq!(typed_size(&b), ("360".into(), "640".into(), portrait));
    b.one("720x1280 → 360x640");

    // Typed, it is taken as it is for one shape again.
    b.type_into("Width", "180");
    assert_eq!(b.state().get_height_text(), "320");
}

#[test]
fn a_locked_size_of_the_last_time_fits_the_new_file() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(1200, 800);
    let wide = b.clip("a.mp4", "red", "1280x720");
    let tall = b.clip("b.mp4", "red", "720x1280");
    b.open(DialogId::Resize);
    b.add(&wide);
    b.pick("Resolution", 4);
    b.type_into("Width", "640");
    b.key(Key::Escape);
    b.open(DialogId::Resize);
    b.requests();
    let info = b.add(&tall);
    let r = b.request();
    let size = Resize::Size {
        width: 360,
        height: 640,
    };
    assert_eq!(change(&r), Change::Resize(size));
    let plan = b.answer(&r, &[&info])[0];
    assert_eq!(plan.result, (360, 640));

    // Without the lock the size is the user's own.
    b.click(&b.one("Keep aspect ratio"));
    b.type_into("Width", "640");
    assert_eq!(b.state().get_height_text(), "640");
}

#[test]
fn the_method_shown_is_the_one_that_happens() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(1200, 800);
    let path = b.clip("a.ts", "red", "1280x720");
    b.open(DialogId::Crop);
    b.add(&path);
    let shown = |b: &Rig| b.one("Method").accessible_value().unwrap();
    b.pick("Method", 1);
    assert_eq!(
        (shown(&b).as_str(), b.state().get_method()),
        ("Re-encode", 1)
    );
    b.pick("Method", -1);
    assert_eq!(b.state().get_method(), 0);
    assert_eq!(shown(&b), "Without re-encoding");

    b.press(b.at(0.0, 0.5));
    b.move_to(b.at(0.2, 0.5));
    assert!(b.state().get_reencodes());
    assert_eq!(shown(&b), "Re-encode");
    b.move_to(b.at(0.0, 0.5));
    b.release(b.at(0.0, 0.5));
    assert_eq!(shown(&b), "Without re-encoding");
}

#[test]
fn a_wrong_number_holds_start_back() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(1200, 800);
    let path = b.clip("a.mp4", "red", "1280x720");
    b.open(DialogId::Crop);
    let info = b.add(&path);
    b.type_into("Left", "1279");
    assert_eq!(b.state().get_bad_side(), 0);
    b.answer(&b.request(), &[&info]);
    assert!(
        !b.start_enabled(),
        "the field says 1279, {:?} is cut",
        b.cut()
    );
    // Left, the field says what is cut.
    b.key(Key::Tab);
    assert_eq!(b.fields()[0], "126");
    assert_eq!(b.cut(), [126, 0, 0, 0]);
    assert!(b.start_enabled());
}

#[test]
fn a_shape_chosen_early_is_applied_to_the_first_file() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(1200, 800);
    let path = b.clip("a.mp4", "red", "1280x720");
    b.open(DialogId::Crop);
    b.pick("Shape", 4);
    assert_eq!(b.state().get_shape(), 4);
    b.add(&path);
    assert_eq!(b.state().get_shape(), 4);
    assert_eq!(b.cut(), [280, 280, 0, 0]);
    let Change::Crop(share) = change(&b.request()) else {
        panic!()
    };
    assert!(share.left > 0.2);
}

#[test]
fn a_shape_is_not_claimed_for_a_file_chosen_after_an_unreadable_one() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(1200, 800);
    let wide = b.clip("a.mp4", "red", "1280x720");
    let tall = b.clip("b.mp4", "red", "720x1280");
    b.open(DialogId::Crop);
    b.add(&wide);
    b.pick("Shape", 4);
    let bad = b.list(&b.dir.path().join("none.mp4"));
    b.event(ToolEvent::Inspected(
        bad,
        Err(InspectError::Failed(MessageKey::ExportUnsupportedMedia)),
    ));
    let tall = b.add(&tall);
    b.inputs().invoke_select(bad as i32);
    settle();
    assert_eq!(b.state().get_shown_width(), 0);
    b.inputs().invoke_select(tall.id as i32);
    settle();
    assert_eq!(b.state().get_shape(), 0);
}

#[test]
fn a_shape_is_met_exactly_where_the_grid_allows_it() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(1200, 800);
    let path = b.clip("a.mp4", "red", "1366x768");
    b.open(DialogId::Crop);
    let info = b.add(&path);
    b.pick("Shape", 4);
    b.one("1366x768 → 768x768");
    let plan = b.answer(&b.request(), &[&info])[0];
    assert_eq!(plan.result, (768, 768));
    // Dragged by the left top corner, the far one stays where it is.
    let right = b.cut()[1];
    b.press(b.at(b.cut()[0] as f32 / 1366.0, 0.0));
    for i in 1..30 {
        b.move_to(b.at(b.cut()[0] as f32 / 1366.0 + 0.003, i as f32 * 0.01));
        let s = b.state();
        assert_eq!(s.get_result_width(), s.get_result_height(), "{i}");
        assert_eq!((b.cut()[1], b.cut()[3]), (right, 0));
    }
    b.release(b.at(0.5, 0.3));
}

#[test]
fn the_reason_does_not_deny_what_the_file_is() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(1200, 800);
    let flat = b.clip("a.mp4", "red", "320x180");
    let odd = b.dir.path().join("odd.mp4");
    let done = Command::new(ffmpeg_bin())
        .args(["-loglevel", "error", "-y", "-display_rotation", "30", "-i"])
        .arg(&flat)
        .args(["-c", "copy"])
        .arg(&odd)
        .status()
        .unwrap();
    assert!(done.success());
    b.open(DialogId::Crop);
    b.add(&odd);
    assert_eq!(b.one("Method").accessible_enabled(), Some(false));
    b.one("These files cannot be cropped without re-encoding.");
    assert!(
        b.find("Only H.264 and HEVC can be cropped without re-encoding.")
            .is_none()
    );
}

#[test]
fn a_cancelled_drag_ends() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(1200, 800);
    let path = b.clip("a.mp4", "red", "1280x720");
    b.open(DialogId::Crop);
    b.add(&path);
    b.requests();
    b.press(b.at(1.0, 0.5));
    b.move_to(b.at(0.8, 0.5));
    let cut = b.cut();
    assert!(cut[1] > 0);
    b.pointer(WindowEvent::PointerExited);
    assert_eq!(b.requests().len(), 1, "asked when the drag ends");
    b.move_to(b.at(0.5, 0.5));
    assert_eq!(b.cut(), cut);
}

#[test]
fn rows_offer_a_choice_only_where_there_is_one() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(1200, 800);
    let path = b.clip("a.mp4", "red", "320x180");
    for (id, choice) in [
        (DialogId::Merge, None),
        (DialogId::Transcode, None),
        (DialogId::Rotate, Some(true)),
    ] {
        b.win.invoke_choose(id);
        settle();
        b.add(&path);
        assert_eq!(b.one("a.mp4").accessible_item_selected(), choice, "{id:?}");
        b.key(Key::Escape);
    }
}

#[test]
fn rows_are_chosen_with_the_keyboard() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(1200, 800);
    let red = b.clip("a.mp4", "red", "320x180");
    let blue = b.clip("b.mp4", "blue", "180x320");
    b.open(DialogId::Crop);
    b.add(&red);
    let second = b.add(&blue).id as i32;
    assert_ne!(b.inputs().get_selected(), second);
    // Close, Add files, Add URL, the first row and its Remove, the second row.
    for _ in 0..6 {
        b.key(Key::Tab);
    }
    b.key(" ");
    assert_eq!(b.inputs().get_selected(), second);
    assert_eq!(b.one("b.mp4").accessible_item_selected(), Some(true));
}

#[test]
fn the_picture_is_that_of_the_chosen_file() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(1200, 800);
    let red = b.clip("a.mp4", "red", "320x180");
    let blue = b.clip("b.mp4", "blue", "180x320");
    b.open(DialogId::Rotate);
    let red = b.add(&red);
    let blue = b.add(&blue);
    // Chosen while the first one is still being read.
    b.inputs().invoke_select(blue.id as i32);
    assert!(!b.state().get_has_picture());
    b.until("picture", |b| b.state().get_has_picture());
    for _ in 0..20 {
        std::thread::sleep(Duration::from_millis(10));
        mock_elapsed_time(Duration::from_millis(40));
        let (colour, size) = b.picture();
        assert!(is(colour, 2), "{colour:?}");
        assert_eq!(size, (320, 180), "turned to the right");
    }
    b.inputs().invoke_select(red.id as i32);
    assert!(!b.state().get_has_picture(), "not the other file's");
    b.until("picture", |b| b.state().get_has_picture());
    assert!(is(b.picture().0, 0));
    b.one("180°").invoke_accessible_default_action();
    assert_eq!(b.picture().1, (320, 180));

    // Closed while one is on its way.
    b.inputs().invoke_select(blue.id as i32);
    b.state().invoke_close();
    std::thread::sleep(Duration::from_millis(300));
    mock_elapsed_time(Duration::from_millis(100));
    assert!(!b.state().get_has_picture());
}

#[test]
fn the_open_video_shows_the_frame_at_the_playhead() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(1200, 800);
    let path = b.dir.path().join("a.mp4");
    let (red, blue) = (colour("red", "320x180", 2), colour("blue", "320x180", 2));
    let join = "[0:v][1:v]concat=n=2:v=1[v]";
    ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            &red,
            "-f",
            "lavfi",
            "-i",
            &blue,
            "-filter_complex",
            join,
            "-map",
            "[v]",
        ],
        &path,
    );
    b.app.send(UiCommand::OpenMedia(vec![path.clone()]));
    b.until("project", |b| {
        let s = b.win.global::<AppState>();
        !s.get_project_title().is_empty() && s.get_media_open()
    });
    b.open(DialogId::Crop);
    b.until("picture", |b| b.state().get_has_picture());
    assert!(is(b.picture().0, 0), "the first frame");
    b.state().invoke_close();

    let three = Timestamp::new(3, Rational::new(1, 1));
    on_event(
        &b.win,
        &SessionEvent::Player(sharpcut_engine::player::Event::Clock {
            position: three,
            playing: false,
        }),
    );
    b.open(DialogId::Crop);
    b.until("picture", |b| b.state().get_has_picture());
    assert!(is(b.picture().0, 2), "{:?}", b.picture());
}

#[test]
fn a_file_without_a_name_is_warned_about_too() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(1200, 800);
    let path = b.clip("a.mp4", "red", "320x180");
    b.open(DialogId::Resize);
    let id = b.list(&path);
    let mut info = sharpcut_engine::tools::inspect::inspect(id, &path, None).unwrap();
    info.name = String::new();
    b.event(ToolEvent::Inspected(id, Ok(Box::new(info))));
    b.one("Will be re-encoded: a.mp4. This takes longer and loses some quality.");
}

#[test]
fn a_file_added_while_a_field_is_wrong_is_still_shown() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(1200, 800);
    let path = b.clip("a.mp4", "red", "320x180");
    b.open(DialogId::Resize);
    b.state().set_size(5);
    b.state().set_percent_text("x".into());
    b.state().invoke_changed("percent".into());
    let info = b.add(&path);
    assert!(b.state().get_percent_invalid());
    b.one("320x180 → 320x180");
    assert!(b.requests().is_empty());
    b.type_into("Percent", "50");
    b.answer(&b.request(), &[&info]);
    b.one("320x180 → 160x90");
    assert!(b.start_enabled());
}

#[test]
fn the_picture_has_the_shape_the_crop_is_planned_on() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(1200, 800);
    let plain = b.dir.path().join("plain.mp4");
    let halves = [colour("red", "160x180", 1), colour("blue", "160x180", 1)];
    let graph = "[0:v][1:v]hstack,setsar=4/3[v]";
    let mut args = vec![
        "-f", "lavfi", "-i", &halves[0], "-f", "lavfi", "-i", &halves[1],
    ];
    args.extend(["-filter_complex", graph, "-map", "[v]"]);
    ffmpeg(&args, &plain);
    let turned = b.dir.path().join("turned.mp4");
    let done = Command::new(ffmpeg_bin())
        .args(["-loglevel", "error", "-y", "-display_rotation", "-90", "-i"])
        .arg(&plain)
        .args(["-c", "copy"])
        .arg(&turned)
        .status()
        .unwrap();
    assert!(done.success());

    b.open(DialogId::Crop);
    b.add(&plain);
    b.until("picture", |b| b.state().get_has_picture());
    assert_eq!(b.picture().1, (427, 180), "square pixels");
    let shown = |b: &Rig| (b.state().get_shown_width(), b.state().get_shown_height());
    assert_eq!(shown(&b), (427, 180));

    let turned = b.add(&turned);
    b.inputs().invoke_select(turned.id as i32);
    b.until("picture", |b| b.state().get_has_picture());
    assert_eq!(b.picture().1, (180, 427));
    assert_eq!(shown(&b), (180, 427));
    let [_, _, w, h] = b.canvas();
    assert!((w / h - 180.0 / 427.0).abs() < 0.01);
    // Its left side is up now.
    let p = b.state().get_picture().to_rgba8().unwrap();
    let at = |y: usize| {
        let c = p.as_slice()[y * 180 + 90];
        [c.r, c.g, c.b]
    };
    assert!(is(at(20), 0) && is(at(400), 2));
}

#[test]
fn a_scaled_screen_cuts_the_same() {
    if !x264_or_skip() {
        return;
    }
    let mut cuts = Vec::new();
    for factor in [1.0_f32, 2.0] {
        let b = rig(1200, 800);
        b.pointer(WindowEvent::ScaleFactorChanged {
            scale_factor: factor,
        });
        let size = PhysicalSize::new((1200.0 * factor) as u32, (800.0 * factor) as u32);
        b.win.window().set_size(size);
        let path = b.clip("a.mp4", "red", "1280x720");
        b.open(DialogId::Crop);
        b.add(&path);
        b.press(b.at(1.0, 1.0));
        b.move_to(b.at(0.75, 0.5));
        b.release(b.at(0.75, 0.5));
        let [_, right, _, bottom] = b.cut();
        assert!((right - 320).abs() <= 4 && (bottom - 360).abs() <= 4);
        cuts.push(b.cut());
    }
    assert_eq!(cuts[0], cuts[1]);
}

#[test]
fn a_mirrored_file_is_shown_as_it_is_cropped() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(1200, 800);
    let plain = b.dir.path().join("plain.mp4");
    // Red, green, blue and black corners, clockwise from the top left.
    let c = |name| colour(name, "160x90", 1);
    let parts = [c("red"), c("lime"), c("black"), c("blue")];
    let mut args = Vec::new();
    for p in &parts {
        args.extend(["-f", "lavfi", "-i", p]);
    }
    let graph = "[0:v][1:v]hstack[t];[2:v][3:v]hstack[b];[t][b]vstack[v]";
    args.extend(["-filter_complex", graph, "-map", "[v]"]);
    ffmpeg(&args, &plain);
    b.open(DialogId::Crop);
    for angle in ["0", "90", "180", "270"] {
        for flip in ["-display_hflip", "-display_vflip"] {
            let out = b.dir.path().join(format!("m{angle}{flip}.mp4"));
            let done = Command::new(ffmpeg_bin())
                .args(["-loglevel", "error", "-y", "-display_rotation", angle])
                .args([flip, "-i"])
                .arg(&plain)
                .args(["-c", "copy"])
                .arg(&out)
                .status()
                .unwrap();
            assert!(done.success());
            // FFmpeg turns and mirrors it by the display matrix.
            let expected = by_ffmpeg(&out);
            let info = b.add(&out);
            b.inputs().invoke_select(info.id as i32);
            b.until("picture", |b| b.state().get_has_picture());
            let p = b.state().get_picture().to_rgba8().unwrap();
            let (w, h) = (p.width() as usize, p.height() as usize);
            assert_eq!(expected.len(), w * h * 3);
            for (x, y) in [(20, 20), (w - 20, 20), (w - 20, h - 20), (20, h - 20)] {
                let shown = p.as_slice()[y * w + x];
                let shown = [shown.r, shown.g, shown.b];
                let at = (y * w + x) * 3;
                for i in 0..3 {
                    let far = shown[i].abs_diff(expected[at + i]);
                    assert!(far < 30, "{angle} {flip} {x},{y}: {shown:?}");
                }
            }
        }
    }
}

#[test]
fn quality_is_only_there_where_it_counts() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(1200, 800);
    let mov = b.dir.path().join("a.mov");
    let source = colour("red", "320x180", 1);
    let done = Command::new(ffmpeg_bin())
        .args(["-loglevel", "error", "-y", "-f", "lavfi", "-i", &source])
        .args(["-c:v", "prores_ks"])
        .arg(&mov)
        .status()
        .unwrap();
    assert!(done.success());
    let mp4 = b.clip("b.mp4", "red", "320x180");
    b.open(DialogId::Resize);
    b.add(&mov);
    b.one("Will be re-encoded: a.mov. This takes longer and loses some quality.");
    assert!(b.find("Quality").is_none());
    b.add(&mp4);
    b.one("Quality");
}

/// Opens the tool on a real file, changes it with `edit`, starts it and waits for the job.
fn run(b: &Rig, id: DialogId, path: &Path, edit: impl Fn(&Rig)) -> sharpcut_media::Capture {
    b.open(id);
    b.list(path);
    b.until("inspected", |b| b.state().get_shown_width() > 0);
    edit(b);
    b.until("plan", |b| b.state().get_can_start());
    let out = path.with_file_name(b.state().get_first_output().as_str());
    let before = b.win.global::<JobsState>().get_rows().row_count();
    b.one("Start").invoke_accessible_default_action();
    b.until("started", |b| !b.state().get_shown());
    b.until("job", |b| {
        let rows = b.win.global::<JobsState>().get_rows();
        rows.row_count() > before && rows.iter().all(|r| r.state >= 2)
    });
    for row in b.win.global::<JobsState>().get_rows().iter() {
        assert_eq!(row.state, 2, "{}: {}", row.title, row.error);
    }
    sharpcut_media::capture_at(&out, Timestamp::new(0, Rational::new(1, 1))).unwrap()
}

/// The first frame as FFmpeg shows it, flips included.
fn by_ffmpeg(path: &Path) -> Vec<u8> {
    let out = Command::new(ffmpeg_bin())
        .args(["-loglevel", "error", "-i"])
        .arg(path)
        .args(["-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgb24", "-"])
        .output()
        .unwrap();
    assert!(out.status.success());
    out.stdout
}

#[test]
fn a_band_cropped_off_a_mirrored_file_is_gone() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(1200, 800);
    // The band is on the left or top of the stored picture, so on the right or bottom as shown.
    for (flip, band, grab, to, size) in [
        (
            "-display_hflip",
            "80:360",
            (1.0, 0.5),
            (0.85, 0.5),
            (0, 360),
        ),
        (
            "-display_vflip",
            "640:48",
            (0.5, 1.0),
            (0.5, 0.84),
            (640, 0),
        ),
    ] {
        for method in [0, 1] {
            let flat = b.dir.path().join("flat.mp4");
            let draw = format!("drawbox=0:0:{band}:red:fill");
            let base = colour("blue", "640x360", 1);
            ffmpeg(&["-f", "lavfi", "-i", &base, "-vf", &draw], &flat);
            let src = b.dir.path().join(format!("m{method}{flip}.mp4"));
            let done = Command::new(ffmpeg_bin())
                .args(["-loglevel", "error", "-y", flip, "-i"])
                .arg(&flat)
                .args(["-c", "copy"])
                .arg(&src)
                .status()
                .unwrap();
            assert!(done.success());

            run(&b, DialogId::Crop, &src, |b| {
                b.until("picture", |b| b.state().get_has_picture());
                let p = b.state().get_picture().to_rgba8().unwrap();
                let red = |(x, y): (f32, f32)| {
                    let at = |v: f32, of: u32| ((v * of as f32) as u32).clamp(8, of - 8);
                    let at = at(y, p.height()) * p.width() + at(x, p.width());
                    let c = p.as_slice()[at as usize];
                    is([c.r, c.g, c.b], 0)
                };
                assert!(red(grab), "{flip}: the band is where it is dragged off");
                assert!(!red((1.0 - grab.0, 1.0 - grab.1)), "{flip}");
                b.state().set_method(method);
                b.state().invoke_changed("method".into());
                b.press(b.at(grab.0, grab.1));
                b.move_to(b.at(to.0, to.1));
                b.release(b.at(to.0, to.1));
            });
            let s = b.state();
            let (w, h) = (s.get_result_width(), s.get_result_height());
            assert!(w == size.0 || h == size.1, "{flip}: {w}x{h}");
            assert!((w, h) != (640, 360));
            let name = src.file_stem().unwrap().to_string_lossy();
            let shown = by_ffmpeg(&src.with_file_name(format!("{name}-cropped.mp4")));
            assert_eq!(shown.len() as i32, w * h * 3, "{flip} {method}");
            for c in shown.as_chunks::<3>().0 {
                assert!(c[0] < 100, "{flip} {method}: red is left");
            }
        }
    }
}

#[test]
fn each_tool_makes_the_file_it_shows() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(1200, 800);
    let pixel = |c: &sharpcut_media::Capture, x: u32, y: u32| {
        let at = ((y * c.width + x) * 3) as usize;
        [c.rgb[at], c.rgb[at + 1], c.rgb[at + 2]]
    };
    for name in ["a.mp4", "a.mkv", "a.ts"] {
        // Red on the left, blue on the right.
        let path = b.dir.path().join(name);
        let halves = [colour("red", "320x360", 2), colour("blue", "320x360", 2)];
        let mut args = vec![
            "-f", "lavfi", "-i", &halves[0], "-f", "lavfi", "-i", &halves[1],
        ];
        args.extend(["-filter_complex", "[0:v][1:v]hstack[v]", "-map", "[v]"]);
        ffmpeg(&args, &path);

        let c = run(&b, DialogId::Rotate, &path, |_| {});
        assert_eq!((c.width, c.height), (360, 640), "{name}");
        assert!(
            is(pixel(&c, 180, 20), 0) && is(pixel(&c, 180, 620), 2),
            "{name}"
        );

        // Dragged from the left, just past the red half.
        let c = run(&b, DialogId::Crop, &path, |b| {
            b.press(b.at(0.0, 0.5));
            b.move_to(b.at(0.51, 0.5));
            b.release(b.at(0.51, 0.5));
        });
        let s = b.state();
        assert_eq!(
            (c.width as i32, c.height as i32),
            (s.get_result_width(), 360),
            "{name}"
        );
        assert!((c.width as i32 - 314).abs() <= 4, "{name}: {}", c.width);
        for x in [2, c.width / 2, c.width - 3] {
            assert!(is(pixel(&c, x, 180), 2), "{name}: {x}");
        }

        let c = run(&b, DialogId::Resize, &path, |b| {
            b.state().set_size(5);
            b.state().invoke_changed("size".into());
            settle();
        });
        assert_eq!((c.width, c.height), (320, 180), "{name}");
        assert!(
            is(pixel(&c, 20, 90), 0) && is(pixel(&c, 300, 90), 2),
            "{name}"
        );
    }
}

/// Nothing here is made up: list, plan and answer come from the engine.
#[test]
fn the_engine_answers_the_dialog() {
    if !x264_or_skip() {
        return;
    }
    let b = rig(1200, 800);
    let path = b.clip("a.mkv", "red", "1280x720");
    b.open(DialogId::Crop);
    b.list(&path);
    b.until("inspected", |b| b.state().get_shown_width() == 1280);
    b.type_into("Left", "101");
    b.key(Key::Return);
    b.until("plan", |b| b.state().get_can_start());
    assert_eq!(b.cut(), [100, 0, 0, 0]);
    assert_eq!(b.state().get_first_output(), "a-cropped.mkv");
    b.state().invoke_close();

    b.open(DialogId::Resize);
    b.list(&path);
    b.state().set_size(4);
    b.state().invoke_changed("size".into());
    b.until("plan", |b| b.state().get_can_start());
    assert_eq!(b.state().get_first_output(), "a-resized.mkv");
    b.one("Will be re-encoded: a.mkv. This takes longer and loses some quality.");
}
