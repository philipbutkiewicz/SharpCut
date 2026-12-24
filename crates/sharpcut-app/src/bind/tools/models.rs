//! The model manager dialog.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use sharpcut_engine::ml::{
    Accel, Background, BoxFormat, CATALOG, Channels, Detector, Draft, Finds, Layout, MANIFEST_FILE,
    MODEL_FILE, Manifest, MlError, ModelInfo, ModelStore, Output, Resize, Scores, TensorInfo,
    describe, download, fallback, has_manifest, inspect,
};
use sharpcut_media::picture_at;
use slint::{
    ComponentHandle, Image, ModelRc, Rgb8Pixel, SharedPixelBuffer, SharedString, Timer, TimerMode,
    VecModel,
};

use crate::app::AppHandle;
use crate::bind::state;
use crate::{BoxRow, DownloadRow, MainWindow, ModelRow, ModelsState, ObjectsState};

const POLL: Duration = Duration::from_millis(50);

enum Msg {
    Progress(f32),
    Checked(String, bool),
    Inspected(PathBuf, Box<Result<Offer, MlError>>),
    Editing(String, Box<(Manifest, Option<ModelInfo>)>),
    Tested(Box<Result<Shot, Failure>>),
    Done(Result<(), MlError>),
}

struct Offer {
    draft: Draft,
    info: Option<ModelInfo>,
    /// The layout is not one the file shows.
    need_layout: bool,
}

/// One frame and what the spec being edited finds in it.
struct Shot {
    rgb: Vec<u8>,
    width: u32,
    height: u32,
    found: Vec<(String, f32, [f32; 4])>,
}

enum Failure {
    Shape,
    Video,
    Model(String),
}

struct Task {
    events: Receiver<Msg>,
    cancel: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

#[derive(Default)]
struct View {
    app: Option<AppHandle>,
    task: Option<Task>,
    /// Models the detect dialog offers, in its order.
    usable: Vec<String>,
    checks: HashMap<String, i32>,
    from_detect: bool,
    /// What the form edits.
    form: Option<Form>,
    /// The running task stores the form: success goes back to the list.
    saving: bool,
}

#[derive(Clone)]
struct Form {
    /// A file to install; `None` edits the installed model of the form's id.
    source: Option<PathBuf>,
    manifest: Manifest,
    /// As first shown: untouched fields keep the manifest's exact values.
    classes: String,
    confidence: String,
    overlap: String,
    mean: String,
    std: String,
    range: i32,
}

/// In the order of the dropdown.
const LAYOUTS: [Layout; 7] = [
    Layout::Yolox,
    Layout::YoloxDecoded,
    Layout::Yolov8,
    Layout::Boxes,
    Layout::Detr,
    Layout::Ssd,
    Layout::Classify,
];

thread_local! {
    static VIEW: RefCell<View> = RefCell::new(View::default());
    static TIMER: Timer = Timer::default();
}

pub(super) fn dir(app: &AppHandle) -> PathBuf {
    app.data_dir().join("models")
}

fn store() -> Option<ModelStore> {
    VIEW.with_borrow(|v| v.app.as_ref().map(|a| ModelStore::new(dir(a))))
}

pub(super) fn id_at(index: i32) -> Option<String> {
    VIEW.with_borrow(|v| v.usable.get(usize::try_from(index).ok()?).cloned())
}

pub fn bind(win: &MainWindow, app: &AppHandle) {
    VIEW.with_borrow_mut(|v| {
        *v = View {
            app: Some(app.clone()),
            ..View::default()
        }
    });
    let s = win.global::<ModelsState>();
    on!(win, s, on_open, |win| open(&win, false));
    on!(win, s, on_close, |win| close(&win));
    on!(win, s, on_back, |win| show_list(&win));
    on!(win, s, on_show_downloads, |win| {
        let s = win.global::<ModelsState>();
        s.set_error(0);
        s.set_view(1);
    });
    on!(win, s, on_edit, |win, id| edit(&win, &id));
    on!(win, s, on_save, |win| save(&win));
    on!(win, s, on_import, |win| pick(&win));
    on!(win, s, on_import_path, |win, path| import(
        &win,
        PathBuf::from(path.as_str())
    ));
    on!(win, s, on_verify, |win, id| verify(&win, id.into()));
    on!(win, s, on_remove, |win, id| remove(&win, &id));
    on!(win, s, on_download, |win, index| fetch(&win, index));
    on!(win, s, on_layout_picked, |win, index| layout_picked(
        &win, index
    ));
    on!(win, s, on_test, |win| test(&win));
    on!(win, s, on_import_spec, |win| pick_spec(&win));
    on!(win, s, on_import_spec_path, |win, path| import_spec(
        &win,
        PathBuf::from(path.as_str())
    ));
    on!(win, s, on_export_spec, |win| save_spec(&win));
    on!(win, s, on_export_spec_path, |win, path| export_spec(
        &win,
        PathBuf::from(path.as_str())
    ));
    on!(win, s, on_cancel, |_win| cancel());
}

pub(super) fn open(win: &MainWindow, from_detect: bool) {
    VIEW.with_borrow_mut(|v| v.from_detect = from_detect);
    let s = win.global::<ModelsState>();
    s.set_error(0);
    s.set_confirm("".into());
    s.set_view(0);
    refresh(win);
    s.set_shown(true);
    state(win).set_tool_dialog_open(true);
}

fn show_list(win: &MainWindow) {
    state(win).set_dialog_edited(false);
    let s = win.global::<ModelsState>();
    s.set_error(0);
    s.set_view(0);
    VIEW.with_borrow_mut(|v| v.form = None);
}

fn close(win: &MainWindow) {
    let s = win.global::<ModelsState>();
    if !s.get_shown() {
        return;
    }
    show_list(win);
    s.set_shown(false);
    state(win).set_tool_dialog_open(false);
    if VIEW.with_borrow_mut(|v| std::mem::take(&mut v.from_detect)) {
        super::objects::open(win);
    }
}

fn megabytes(bytes: u64) -> SharedString {
    format!("{:.1} MB", bytes as f64 / 1e6).into()
}

/// A version of "1" is what a bare file gets: not worth showing.
fn version(m: &Manifest) -> &str {
    if m.version == "1" { "" } else { &m.version }
}

fn title(m: &Manifest) -> String {
    format!("{} {}", m.name, version(m)).trim().to_owned()
}

fn layout_index(layout: Layout) -> i32 {
    LAYOUTS.iter().position(|&l| l == layout).unwrap_or(0) as i32
}

fn details(win: &MainWindow, m: &Manifest) -> String {
    let layout = win
        .global::<ModelsState>()
        .invoke_layout_name(layout_index(m.output.layout));
    let channels = match m.input.channels {
        Channels::Bgr => "BGR",
        Channels::Rgb => "RGB",
    };
    format!(
        "{layout} · {}×{} · {channels}",
        m.input.width, m.input.height
    )
}

/// The detect dialog's model changed or was reread.
pub(super) fn show_info(win: &MainWindow, index: i32) {
    let model = id_at(index).and_then(|id| {
        let store = store()?;
        let m = Manifest::read(&store.path(&id).ok()?.join(MANIFEST_FILE)).ok()?;
        let excluded = store.excluded(&id);
        Some((id, m, excluded))
    });
    let info = model.as_ref().map(|(_, m, _)| details(win, m));
    win.global::<ObjectsState>()
        .set_model_info(info.unwrap_or_default().into());
    super::objects::set_model(win, model);
}

pub(super) fn remember_excluded(id: &str, names: &[String]) {
    if let Some(store) = store() {
        // Not being able to remember is not worth a message.
        let _ = store.set_excluded(id, names);
    }
}

/// Reads the store into both dialogs.
pub(super) fn refresh(win: &MainWindow) {
    let Some(store) = store() else { return };
    let mut entries = store.list();
    entries.sort_by_cached_key(|e| {
        let m = e.manifest.as_ref().ok();
        (
            m.map_or(e.id.as_str(), |m| &m.name).to_lowercase(),
            m.map(version).unwrap_or("").to_owned(),
        )
    });
    let detect = win.global::<ObjectsState>();
    let chosen = id_at(detect.get_model_index());
    let mut usable = Vec::new();
    let mut names: Vec<SharedString> = Vec::new();
    let mut rows = Vec::new();
    for e in &entries {
        let manifest = e.manifest.as_ref().ok();
        if let Some(m) = manifest {
            usable.push(e.id.clone());
            names.push(title(m).into());
        }
        rows.push(ModelRow {
            id: e.id.as_str().into(),
            name: manifest.map_or(e.id.as_str(), |m| &m.name).into(),
            version: manifest.map(version).unwrap_or("").into(),
            readable: manifest.is_some(),
            classes: manifest.map_or(0, |m| m.classes.len() as i32),
            size: megabytes(e.bytes),
            check: VIEW.with_borrow(|v| v.checks.get(&e.id).copied().unwrap_or(0)),
            details: manifest.map(|m| details(win, m)).unwrap_or_default().into(),
            class_names: manifest
                .map(|m| m.classes.join(", "))
                .unwrap_or_default()
                .into(),
            folder: store
                .path(&e.id)
                .map(|p| p.join(MODEL_FILE).display().to_string())
                .unwrap_or_default()
                .into(),
        });
    }
    let downloads: Vec<DownloadRow> = CATALOG
        .iter()
        .map(|m| DownloadRow {
            name: m.name.into(),
            size: megabytes(m.bytes),
            installed: entries.iter().any(|e| e.id == m.id()),
            finds: match m.finds {
                Finds::Objects => 0,
                Finds::Nudity => 1,
                Finds::Faces => 2,
            },
        })
        .collect();
    let index = chosen
        .and_then(|c| usable.iter().position(|u| *u == c))
        .unwrap_or(0);
    VIEW.with_borrow_mut(|v| v.usable = usable);
    detect.set_models(ModelRc::new(VecModel::from(names)));
    detect.set_model_index(index as i32);
    show_info(win, index as i32);
    let s = win.global::<ModelsState>();
    s.set_rows(ModelRc::new(VecModel::from(rows)));
    s.set_downloads(ModelRc::new(VecModel::from(downloads)));
}

fn error_code(e: &MlError) -> i32 {
    match e {
        MlError::Manifest(_) => 1,
        MlError::Io(_) | MlError::NotFound => 2,
        MlError::Model(_) | MlError::Shape => 3,
        MlError::Digest => 4,
        MlError::Exists => 5,
        MlError::Network(_) => 6,
        MlError::Cancelled => 0,
    }
}

/// One task at a time, off the UI thread.
fn run(
    win: &MainWindow,
    measured: bool,
    work: impl FnOnce(ModelStore, &dyn Fn(Msg), &AtomicBool) -> Result<(), MlError> + Send + 'static,
) {
    let Some(store) = store() else { return };
    if VIEW.with_borrow(|v| v.task.is_some()) {
        return;
    }
    let (tx, events) = channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let spawned = thread::Builder::new()
        .name("sharpcut-models".into())
        .spawn(move || {
            let send = |m| {
                let _ = tx.send(m);
            };
            let result = work(store, &send, &flag);
            send(Msg::Done(result));
        });
    let Ok(thread) = spawned else { return };
    VIEW.with_borrow_mut(|v| {
        v.saving = false;
        v.task = Some(Task {
            events,
            cancel,
            thread,
        });
    });
    let s = win.global::<ModelsState>();
    s.set_busy(true);
    s.set_error(0);
    s.set_progress(if measured { 0.0 } else { -1.0 });
    let weak = win.as_weak();
    TIMER.with(|t| {
        t.start(TimerMode::Repeated, POLL, move || {
            if let Some(win) = weak.upgrade() {
                poll(&win);
            }
        });
    });
}

fn poll(win: &MainWindow) {
    let s = win.global::<ModelsState>();
    loop {
        let event = VIEW.with_borrow(|v| v.task.as_ref()?.events.try_recv().ok());
        match event {
            Some(Msg::Progress(p)) => s.set_progress(p),
            Some(Msg::Checked(id, ok)) => {
                VIEW.with_borrow_mut(|v| v.checks.insert(id, if ok { 1 } else { 2 }));
            }
            Some(Msg::Inspected(path, result)) => match *result {
                Ok(found) => offer(win, path, found),
                Err(e) => s.set_error(match e {
                    MlError::Shape | MlError::Model(_) => 8,
                    e => error_code(&e),
                }),
            },
            Some(Msg::Editing(id, found)) => {
                let (manifest, info) = *found;
                s.set_need_size(false);
                s.set_need_classes(false);
                s.set_need_layout(false);
                s.set_form_id(id.into());
                show_tensors(win, info.as_ref());
                fill(win, None, manifest);
            }
            Some(Msg::Tested(result)) => show_test(win, *result),
            Some(Msg::Done(result)) => {
                TIMER.with(Timer::stop);
                if let Some(task) = VIEW.with_borrow_mut(|v| v.task.take()) {
                    let _ = task.thread.join();
                }
                s.set_busy(false);
                if let Err(e) = &result {
                    s.set_error(error_code(e));
                } else if VIEW.with_borrow(|v| v.saving) {
                    show_list(win);
                }
                refresh(win);
                return;
            }
            None => return,
        }
    }
}

/// A model with a manifest is copied as it is; a bare file is looked into first.
fn import(win: &MainWindow, path: PathBuf) {
    if has_manifest(&path) {
        run(win, false, move |store, _, _| {
            store.import(&path).map(|_| ())
        });
    } else {
        run(win, false, move |_, send, _| {
            let found = inspect(&path)
                .map(|draft| (draft, false))
                .or_else(|e| fallback(&path).map(|d| (d, true)).map_err(|_| e))
                .map(|(draft, need_layout)| Offer {
                    draft,
                    info: describe(&path).ok(),
                    need_layout,
                });
            send(Msg::Inspected(path, Box::new(found)));
            Ok(())
        });
    }
}

fn offer(win: &MainWindow, path: PathBuf, found: Offer) {
    let s = win.global::<ModelsState>();
    s.set_need_size(found.draft.need_size);
    s.set_need_classes(found.draft.need_classes);
    s.set_need_layout(found.need_layout);
    s.set_form_id("".into());
    show_tensors(win, found.info.as_ref());
    fill(win, Some(path), found.draft.manifest);
}

fn edit(win: &MainWindow, id: &str) {
    let id = id.to_owned();
    run(win, false, move |store, send, _| {
        let folder = store.path(&id)?;
        let manifest = Manifest::read(&folder.join(MANIFEST_FILE))?;
        let info = describe(&folder.join(MODEL_FILE)).ok();
        send(Msg::Editing(id, Box::new((manifest, info))));
        Ok(())
    });
}

fn tensors(list: &[TensorInfo]) -> String {
    let line = |t: &TensorInfo| {
        let dims: Vec<String> = t
            .dims
            .iter()
            .map(|&d| if d < 0 { "?".into() } else { d.to_string() })
            .collect();
        format!("{} {} {}", t.name, dims.join("×"), t.kind)
    };
    list.iter().map(line).collect::<Vec<_>>().join("\n")
}

fn show_tensors(win: &MainWindow, info: Option<&ModelInfo>) {
    let s = win.global::<ModelsState>();
    let inputs = info.map(|i| tensors(&i.inputs)).unwrap_or_default();
    let outputs = info.map(|i| tensors(&i.outputs)).unwrap_or_default();
    s.set_form_inputs(inputs.into());
    s.set_form_outputs(outputs.into());
}

fn percent(v: f32) -> String {
    format!("{}", (f64::from(v) * 1000.0).round() / 10.0)
}

fn triple(v: [f32; 3]) -> String {
    v.map(|v| v.to_string()).join(", ")
}

fn fill(win: &MainWindow, source: Option<PathBuf>, manifest: Manifest) {
    let s = win.global::<ModelsState>();
    let input = &manifest.input;
    let form = Form {
        source,
        classes: manifest.classes.join(", "),
        confidence: percent(manifest.thresholds.confidence),
        overlap: percent(manifest.thresholds.iou),
        mean: triple(input.mean),
        std: triple(input.std),
        range: i32::from(input.scale < 0.5),
        manifest: manifest.clone(),
    };
    s.set_error(0);
    s.set_form_name(manifest.name.as_str().into());
    s.set_form_version(manifest.version.as_str().into());
    s.set_form_classes(form.classes.as_str().into());
    s.set_form_layout(layout_index(manifest.output.layout));
    s.set_form_width(input.width.to_string().into());
    s.set_form_height(input.height.to_string().into());
    s.set_form_resize(i32::from(input.resize == Resize::Stretch));
    s.set_form_channels(i32::from(input.channels == Channels::Rgb));
    s.set_form_range(form.range);
    s.set_form_mean(form.mean.as_str().into());
    s.set_form_std(form.std.as_str().into());
    s.set_form_pad(input.pad.to_string().into());
    s.set_form_confidence(form.confidence.as_str().into());
    s.set_form_overlap(form.overlap.as_str().into());
    show_output(win, &manifest.output);
    s.set_can_test(super::objects::current_frame().is_some());
    s.set_test_status(0);
    VIEW.with_borrow_mut(|v| v.form = Some(form));
    s.set_view(2);
}

fn show_output(win: &MainWindow, output: &Output) {
    let s = win.global::<ModelsState>();
    s.set_form_scores(match output.scores() {
        Scores::Probability => 0,
        Scores::Sigmoid => 1,
        Scores::Softmax => 2,
    });
    s.set_form_background(match output.background() {
        Background::None => 0,
        Background::First => 1,
        Background::Last => 2,
    });
    s.set_form_boxes(i32::from(output.box_format() == BoxFormat::Xyxy));
    s.set_form_normalized(output.normalized());
}

/// A newly chosen layout starts from its own defaults.
fn layout_picked(win: &MainWindow, index: i32) {
    let Some(&layout) = usize::try_from(index).ok().and_then(|i| LAYOUTS.get(i)) else {
        return;
    };
    show_output(
        win,
        &Output {
            layout,
            ..Output::default()
        },
    );
}

fn numbers(text: &str) -> Option<[f32; 3]> {
    let found: Vec<f32> = text
        .split(',')
        .map(|n| n.trim().parse().ok())
        .collect::<Option<_>>()?;
    found.try_into().ok()
}

fn fraction(text: &str) -> Option<f32> {
    let n: f32 = text.trim().parse().ok()?;
    (0.0..=100.0).contains(&n).then_some(n / 100.0)
}

/// The manifest the form describes, or `None` if a field cannot be read.
fn entered(win: &MainWindow, form: &Form) -> Option<Manifest> {
    let s = win.global::<ModelsState>();
    let mut m = form.manifest.clone();
    m.name = s.get_form_name().trim().into();
    m.version = s.get_form_version().trim().into();
    let classes = s.get_form_classes();
    if classes.as_str() != form.classes {
        m.classes = classes
            .split(',')
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(Into::into)
            .collect();
    }
    m.output.layout = *LAYOUTS.get(usize::try_from(s.get_form_layout()).ok()?)?;
    m.input.width = s.get_form_width().trim().parse().ok()?;
    m.input.height = s.get_form_height().trim().parse().ok()?;
    m.input.resize = if s.get_form_resize() == 1 {
        Resize::Stretch
    } else {
        Resize::Letterbox
    };
    m.input.channels = if s.get_form_channels() == 1 {
        Channels::Rgb
    } else {
        Channels::Bgr
    };
    // Only a change replaces a scale of the manifest's own.
    if s.get_form_range() != form.range {
        m.input.scale = if s.get_form_range() == 1 {
            1.0 / 255.0
        } else {
            1.0
        };
    }
    if s.get_form_mean() != form.mean.as_str() {
        m.input.mean = numbers(&s.get_form_mean())?;
    }
    if s.get_form_std() != form.std.as_str() {
        m.input.std = numbers(&s.get_form_std())?;
    }
    m.input.pad = s.get_form_pad().trim().parse().ok()?;
    if s.get_form_confidence() != form.confidence.as_str() {
        m.thresholds.confidence = fraction(&s.get_form_confidence())?;
    }
    if s.get_form_overlap() != form.overlap.as_str() {
        m.thresholds.iou = fraction(&s.get_form_overlap())?;
    }
    let layout = m.output.layout;
    if matches!(layout, Layout::Detr | Layout::Ssd | Layout::Classify) {
        m.output.scores = Some(match s.get_form_scores() {
            1 => Scores::Sigmoid,
            2 => Scores::Softmax,
            _ => Scores::Probability,
        });
    }
    if matches!(layout, Layout::Detr | Layout::Ssd) {
        m.output.background = Some(match s.get_form_background() {
            1 => Background::First,
            2 => Background::Last,
            _ => Background::None,
        });
        m.output.boxes = Some(if s.get_form_boxes() == 1 {
            BoxFormat::Xyxy
        } else {
            BoxFormat::Cxcywh
        });
        m.output.normalized = Some(s.get_form_normalized());
    }
    // Refused here, so the message is about the form and not a file.
    Manifest::parse(&m.to_toml().ok()?).ok()
}

/// The form and what it says, or a message that it cannot be read.
fn read_form(win: &MainWindow) -> Option<(Form, Manifest)> {
    let form = VIEW.with_borrow(|v| v.form.clone())?;
    let manifest = entered(win, &form);
    let s = win.global::<ModelsState>();
    s.set_error(if manifest.is_some() { 0 } else { 7 });
    Some((form, manifest?))
}

fn test(win: &MainWindow) {
    let Some((form, manifest)) = read_form(win) else {
        return;
    };
    let s = win.global::<ModelsState>();
    let Some((video, at_ms)) = super::objects::current_frame() else {
        return;
    };
    let model = match form.source {
        Some(path) => path,
        None => {
            let id = s.get_form_id();
            let Some(folder) = store().and_then(|store| store.path(&id).ok()) else {
                return;
            };
            folder.join(MODEL_FILE)
        }
    };
    run(win, false, move |_, send, _| {
        send(Msg::Tested(Box::new(try_on(
            &model, manifest, &video, at_ms,
        ))));
        Ok(())
    });
    s.set_test_status(1);
}

fn try_on(
    model: &std::path::Path,
    manifest: Manifest,
    video: &std::path::Path,
    at_ms: i64,
) -> Result<Shot, Failure> {
    let failure = |e| match e {
        MlError::Shape => Failure::Shape,
        e => Failure::Model(e.to_string()),
    };
    let picture = picture_at(video, at_ms).map_err(|_| Failure::Video)?;
    let classes = manifest.classes.clone();
    let confidence = manifest.thresholds.confidence;
    let mut detector = Detector::open(model, manifest, Accel::Cpu).map_err(failure)?;
    let found = detector
        .detect_frame(&picture.rgb, picture.width, picture.height, confidence)
        .map_err(failure)?
        .into_iter()
        .map(|d| (classes[d.class].clone(), d.score, [d.x, d.y, d.w, d.h]))
        .collect();
    Ok(Shot {
        rgb: picture.rgb,
        width: picture.width,
        height: picture.height,
        found,
    })
}

fn show_test(win: &MainWindow, result: Result<Shot, Failure>) {
    let s = win.global::<ModelsState>();
    let (status, error, detail) = match &result {
        Ok(shot) if shot.found.is_empty() => (3, 0, ""),
        Ok(_) => (2, 0, ""),
        Err(Failure::Shape) => (4, 1, ""),
        Err(Failure::Video) => (4, 2, ""),
        Err(Failure::Model(e)) => (4, 3, e.as_str()),
    };
    s.set_test_error(error);
    s.set_test_detail(detail.into());
    let mut boxes = Vec::new();
    if let Ok(shot) = result {
        let pixels =
            SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(&shot.rgb, shot.width, shot.height);
        s.set_test_image(Image::from_rgb8(pixels));
        boxes = shot
            .found
            .into_iter()
            .map(|(label, score, [x, y, w, h])| BoxRow {
                x,
                y,
                w,
                h,
                label: label.into(),
                score: (score * 100.0).round() as i32,
            })
            .collect();
    }
    s.set_test_boxes(ModelRc::new(VecModel::from(boxes)));
    s.set_test_status(status);
}

fn import_spec(win: &MainWindow, path: PathBuf) {
    let Some(form) = VIEW.with_borrow(|v| v.form.clone()) else {
        return;
    };
    match Manifest::read(&path) {
        Ok(mut manifest) => {
            // The checksum belongs to the model, not to the spec brought in.
            manifest.sha256 = form.manifest.sha256;
            fill(win, form.source, manifest);
            win.global::<crate::AppState>().set_dialog_edited(true);
        }
        Err(_) => win.global::<ModelsState>().set_error(1),
    }
}

fn export_spec(win: &MainWindow, path: PathBuf) {
    if let Some((_, manifest)) = read_form(win)
        && manifest.save(&path).is_err()
    {
        win.global::<ModelsState>().set_error(2);
    }
}

fn pick_spec(win: &MainWindow) {
    let s = win.global::<ModelsState>();
    let dialog = rfd::AsyncFileDialog::new()
        .set_title(s.get_spec_title().as_str())
        .add_filter(
            s.get_spec_title().as_str(),
            &crate::bind::filter_extensions(&["toml"]),
        );
    let weak = win.as_weak();
    let _ = slint::spawn_local(async move {
        if let Some(file) = dialog.pick_file().await
            && let Some(win) = weak.upgrade()
        {
            import_spec(&win, file.path().to_path_buf());
        }
    });
}

fn save_spec(win: &MainWindow) {
    let s = win.global::<ModelsState>();
    let dialog = rfd::AsyncFileDialog::new()
        .set_title(s.get_spec_title().as_str())
        .set_file_name(MANIFEST_FILE)
        .add_filter(s.get_spec_title().as_str(), &["toml"]);
    let weak = win.as_weak();
    let _ = slint::spawn_local(async move {
        if let Some(file) = dialog.save_file().await
            && let Some(win) = weak.upgrade()
        {
            export_spec(&win, file.path().to_path_buf());
        }
    });
}

fn save(win: &MainWindow) {
    let s = win.global::<ModelsState>();
    let Some((form, manifest)) = read_form(win) else {
        return;
    };
    match form.source {
        Some(path) => run(win, false, move |store, _, _| {
            store.install(&path, manifest).map(|_| ())
        }),
        None => {
            let id = s.get_form_id().to_string();
            run(win, false, move |store, _, _| store.update(&id, manifest));
        }
    }
    VIEW.with_borrow_mut(|v| v.saving = true);
}

fn pick(win: &MainWindow) {
    let s = win.global::<ModelsState>();
    let dialog = rfd::AsyncFileDialog::new()
        .set_title(s.get_import_title().as_str())
        .add_filter(
            s.get_filter().as_str(),
            &crate::bind::filter_extensions(&["toml", "onnx"]),
        );
    let weak = win.as_weak();
    let _ = slint::spawn_local(async move {
        if let Some(file) = dialog.pick_file().await
            && let Some(win) = weak.upgrade()
        {
            import(&win, file.path().to_path_buf());
        }
    });
}

fn verify(win: &MainWindow, id: String) {
    run(win, false, move |store, send, _| {
        let result = store.verify(&id);
        send(Msg::Checked(id, result.is_ok()));
        result
    });
}

fn remove(win: &MainWindow, id: &str) {
    let s = win.global::<ModelsState>();
    let Some(store) = store() else { return };
    if VIEW.with_borrow(|v| v.task.is_some()) {
        return;
    }
    let result = store.remove(id);
    VIEW.with_borrow_mut(|v| v.checks.remove(id));
    s.set_confirm("".into());
    s.set_error(result.as_ref().err().map_or(0, error_code));
    refresh(win);
}

fn fetch(win: &MainWindow, index: i32) {
    let Some(model) = usize::try_from(index).ok().and_then(|i| CATALOG.get(i)) else {
        return;
    };
    run(win, true, move |store, send, cancel| {
        download(&store, model, &|p| send(Msg::Progress(p)), &|| {
            cancel.load(Ordering::Relaxed)
        })
        .map(|_| ())
    });
}

fn cancel() {
    VIEW.with_borrow(|v| {
        if let Some(task) = &v.task {
            task.cancel.store(true, Ordering::Relaxed);
        }
    });
}

/// Gives a task a moment to clean up before the process ends.
pub fn shutdown() {
    cancel();
    let Some(task) = VIEW.with_borrow_mut(|v| v.task.take()) else {
        return;
    };
    let until = Instant::now() + Duration::from_secs(2);
    while !task.thread.is_finished() && Instant::now() < until {
        thread::sleep(Duration::from_millis(20));
    }
}
