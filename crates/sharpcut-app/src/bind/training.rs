//! The Train Model window: labelling, the Python environment and training runs.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sharpcut_engine::ml::{MlError, ModelStore};
use sharpcut_engine::player::Event as PlayerEvent;
use sharpcut_engine::session::SessionEvent;
use sharpcut_media::{MediaInfo, Rational, Timestamp, decode_frame_at, probe, remote};
use sharpcut_train::dataset::{BBox, Dataset, DatasetError, NotReady};
use sharpcut_train::frame::upright;
use sharpcut_train::run::{self, Config, ModelSize, TrainError};
use sharpcut_train::setup::{self, Env, Platform, SetupError, SetupLock, Step, Torch};
use slint::{
    ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, Timer, TimerMode,
    VecModel,
};

use crate::app::AppDirs;
use crate::bind::export_progress::reveal;
use crate::bind::state;
use crate::{JobRow, JobsState, MainWindow, TrainBox, TrainPart, TrainingState, ViewsState};

const MAX_SIDE: u32 = 1920;
const SPREAD: u32 = 20;
const POLL: Duration = Duration::from_millis(50);
const SCRATCH_LICENCE: &str = "Apache-2.0";
const COCO_LICENCE: &str = "LicenseRef-YOLOX-COCO-unstated";

struct Picture {
    rgba: Vec<u8>,
    width: u32,
    height: u32,
}

/// The run folder of a finished model, and what the model manager said to it.
type Trained = Result<(PathBuf, Result<String, MlError>), TrainError>;

enum Msg {
    Video {
        path: PathBuf,
        info: Option<Box<MediaInfo>>,
    },
    Preview {
        number: u64,
        picture: Option<Picture>,
    },
    Spread(Option<Picture>),
    SpreadDone,
    Nvidia(bool),
    Step(Step, u64),
    SetupDone(Result<(), SetupError>),
    Train(run::Event),
    TrainDone(Trained),
}

struct Task {
    cancel: Arc<AtomicBool>,
    pause: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

struct View {
    data: PathBuf,
    dataset: Option<Dataset>,
    /// Of the open project: paths, then start and length in microseconds.
    clips: Vec<PathBuf>,
    spans: Vec<(i64, i64)>,
    position: i64,
    video: Option<(PathBuf, MediaInfo)>,
    /// Chosen by hand, so it no longer follows the playhead.
    picked: bool,
    seconds: f64,
    preview: Option<Picture>,
    previews: Arc<AtomicU64>,
    nvidia: bool,
    setup: Option<Task>,
    run: Option<Task>,
    model: Option<PathBuf>,
    send: Sender<Msg>,
    recv: Rc<Receiver<Msg>>,
    quit_confirmed: bool,
}

thread_local! {
    static VIEW: RefCell<Option<View>> = const { RefCell::new(None) };
    static TICK: Timer = Timer::default();
}

fn with<R>(f: impl FnOnce(&mut View) -> R) -> Option<R> {
    VIEW.with_borrow_mut(|v| v.as_mut().map(f))
}

fn new_view(data: PathBuf) -> View {
    let (send, recv) = mpsc::channel();
    View {
        data,
        dataset: None,
        clips: Vec::new(),
        spans: Vec::new(),
        position: 0,
        video: None,
        picked: false,
        seconds: 0.0,
        preview: None,
        previews: Arc::default(),
        nvidia: false,
        setup: None,
        run: None,
        model: None,
        send,
        recv: Rc::new(recv),
        quit_confirmed: false,
    }
}

impl View {
    fn root(&self) -> PathBuf {
        self.data.join("training")
    }

    fn env(&self) -> Env {
        Env::new(self.root().join("env"))
    }
}

/// Tests point this away from the user's data.
#[doc(hidden)]
pub fn set_data_dir(dir: PathBuf) {
    with(|v| v.data = dir);
}

pub fn bind(win: &MainWindow) {
    VIEW.with_borrow_mut(|v| *v = Some(new_view(AppDirs::from_environment().data)));
    let s = win.global::<TrainingState>();
    on!(win, s, on_open, |w| open(&w));
    on!(win, s, on_close, |w| close(&w));
    on!(win, s, on_pick_dataset, |w| pick(&w, true));
    on!(win, s, on_pick_video, |w| pick(&w, false));
    on!(win, s, on_seek, |w, at| seek(&w, at));
    on!(win, s, on_step_video, |w, frames| step(&w, frames));
    on!(win, s, on_add_frame, |w| add_frame(&w));
    on!(win, s, on_add_spread, |w| add_spread(&w));
    on!(win, s, on_show_frame, |w, i| show_frame(&w, i));
    on!(win, s, on_remove_frame, |w| remove_frame(&w));
    on!(win, s, on_draw_box, |w, x0, y0, x1, y1| draw_box(
        &w,
        (x0, y0),
        (x1, y1)
    ));
    on!(win, s, on_remove_box, |w, i| remove_box(&w, i));
    on!(win, s, on_add_class, |w, name| add_class(&w, &name));
    on!(win, s, on_remove_class, |w| remove_class(&w));
    on!(win, s, on_weights_changed, |w| show_setup(&w));
    on!(win, s, on_install, |w| install(&w));
    on!(win, s, on_cancel_setup, |_w| cancel_setup());
    on!(win, s, on_remove_env, |w| remove_env(&w));
    on!(win, s, on_reinstall, |w| reinstall(&w));
    on!(win, s, on_start, |w| start(&w));
    on!(win, s, on_cancel_training, |w| {
        cancel_training();
        show_job(&w);
    });
    on!(win, s, on_show_model, |_w| show_model());
    on!(win, s, on_quit_dismissed, |w| dismiss_quit(&w));
    on!(win, s, on_quit_confirmed, |w| {
        dismiss_quit(&w);
        with(|v| v.quit_confirmed = true);
        state(&w).invoke_quit();
    });
    let jobs = win.global::<JobsState>();
    let weak = win.as_weak();
    jobs.on_pause_training(move |pause| {
        if let Some(win) = weak.upgrade() {
            pause_training(&win, pause);
        }
    });
    let weak = win.as_weak();
    jobs.on_abort_training(move || {
        if let Some(win) = weak.upgrade() {
            cancel_training();
            show_job(&win);
        }
    });
}

/// UI thread only.
pub fn on_session(event: &SessionEvent) {
    with(|v| match event {
        SessionEvent::ProjectState(info) => {
            v.clips = info.clips.iter().map(|c| c.path.clone()).collect();
        }
        SessionEvent::Player(PlayerEvent::Opened(spans) | PlayerEvent::PlaylistChanged(spans)) => {
            v.spans = spans
                .iter()
                .map(|c| (c.offset.pts, c.duration.pts))
                .collect();
        }
        SessionEvent::Player(PlayerEvent::Clock { position, .. }) => {
            v.position = position.rescale(Rational::new(1, 1_000_000)).pts;
        }
        _ => {}
    });
}

/// False keeps the app open: setup or training would be lost.
pub fn may_quit(win: &MainWindow) -> bool {
    let busy = with(|v| {
        let busy = (v.setup.is_some() || v.run.is_some()) && !v.quit_confirmed;
        v.quit_confirmed = false;
        busy
    })
    .unwrap_or(false);
    if busy {
        win.global::<TrainingState>().set_quit_question(true);
        state(win).set_training_open(true);
    }
    !busy
}

fn dismiss_quit(win: &MainWindow) {
    let s = win.global::<TrainingState>();
    s.set_quit_question(false);
    state(win).set_training_open(s.get_shown());
}

/// Ends the child processes. Call once the window is gone.
pub fn shutdown() {
    let tasks = with(|v| [v.setup.take(), v.run.take()]);
    let tasks: Vec<Task> = tasks.into_iter().flatten().flatten().collect();
    for task in &tasks {
        task.cancel.store(true, Ordering::SeqCst);
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    // Not joined: a stalled download must not hold up the exit.
    while tasks.iter().any(|t| !t.thread.is_finished()) && Instant::now() < deadline {
        std::thread::sleep(POLL);
    }
}

fn open(win: &MainWindow) {
    let s = win.global::<TrainingState>();
    s.set_shown(true);
    state(win).set_training_open(true);
    s.set_error(0);
    s.set_asked(0);
    // The other window may have finished since.
    s.set_start_refused(false);
    if matches!(s.get_setup_error(), 9 | 10) {
        s.set_setup_error(0);
    }
    let opened = with(|v| {
        if v.dataset.is_none() {
            let dir = v.root().join("datasets").join("default");
            v.dataset = Dataset::open(&dir).ok();
            return v.dataset.is_some();
        }
        true
    });
    if opened == Some(false) {
        s.set_error(1);
    }
    let first = s.get_name().is_empty();
    if first {
        s.set_name("My model".into());
        s.set_version("1".into());
        s.set_epochs("100".into());
        s.set_batch("8".into());
        let weights = with(|v| v.env().has_weights()).unwrap_or(false);
        s.set_pretrained(weights);
    }
    show_dataset(win);
    show_setup(win);
    follow_playhead(win);
    if cfg!(not(target_os = "macos")) {
        let send = with(|v| v.send.clone());
        if let Some(send) = send {
            std::thread::spawn(move || {
                let _ = send.send(Msg::Nvidia(setup::has_nvidia()));
            });
        }
    }
    let weak = win.as_weak();
    TICK.with(|t| {
        t.start(TimerMode::Repeated, POLL, move || {
            if let Some(win) = weak.upgrade() {
                drain(&win);
            }
        })
    });
}

fn close(win: &MainWindow) {
    win.global::<TrainingState>().set_shown(false);
    state(win).set_training_open(false);
}

fn drain(win: &MainWindow) {
    let Some(recv) = with(|v| v.recv.clone()) else {
        return;
    };
    for msg in recv.try_iter() {
        on_msg(win, msg);
    }
    let idle = !win.global::<TrainingState>().get_shown()
        && with(|v| v.setup.is_none() && v.run.is_none()) == Some(true);
    if idle {
        TICK.with(Timer::stop);
    }
}

fn on_msg(win: &MainWindow, msg: Msg) {
    let s = win.global::<TrainingState>();
    match msg {
        Msg::Video { path, info } => video_probed(win, path, info.map(|i| *i)),
        Msg::Preview { number, picture } => {
            if with(|v| v.previews.load(Ordering::SeqCst) == number) != Some(true) {
                return;
            }
            s.set_reading(false);
            match picture {
                Some(p) => {
                    s.set_error(0);
                    show_picture(win, &p.rgba, p.width, p.height);
                    s.set_previewing(true);
                    s.set_boxes(ModelRc::default());
                    with(|v| v.preview = Some(p));
                }
                None => s.set_error(3),
            }
        }
        Msg::Spread(Some(p)) => store(win, &p),
        Msg::Spread(None) => s.set_error(3),
        Msg::SpreadDone => {
            s.set_reading(false);
            let last = s.get_frame_count() - 1;
            show_frame(win, last);
        }
        Msg::Nvidia(found) => {
            with(|v| v.nvidia = found);
            show_setup(win);
        }
        Msg::Step(step, bytes) => {
            s.set_setup_step(match step {
                Step::Uv => 0,
                Step::Python => 1,
                Step::Packages => 2,
                Step::Yolox => 3,
                Step::Weights => 4,
            });
            s.set_setup_bytes(if bytes == 0 {
                SharedString::default()
            } else {
                size(bytes).into()
            });
        }
        Msg::SetupDone(result) => setup_done(win, result),
        Msg::Train(event) => train_event(win, event),
        Msg::TrainDone(result) => train_done(win, result),
    }
}

fn size(bytes: u64) -> String {
    if bytes >= 1_000_000_000 {
        format!("{:.1} GB", bytes as f64 / 1e9)
    } else {
        format!("{} MB", bytes.div_ceil(1_000_000))
    }
}

fn image(rgba: &[u8], width: u32, height: u32) -> Image {
    Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        rgba, width, height,
    ))
}

fn show_picture(win: &MainWindow, rgba: &[u8], width: u32, height: u32) {
    let s = win.global::<TrainingState>();
    s.set_picture(image(rgba, width, height));
    s.set_picture_width(width as i32);
    s.set_picture_height(height as i32);
}

fn clear_picture(win: &MainWindow) {
    let s = win.global::<TrainingState>();
    s.set_picture(Image::default());
    s.set_picture_width(0);
    s.set_picture_height(0);
    s.set_boxes(ModelRc::default());
    s.set_previewing(false);
}

/// Classes, the frame count and the boxes of the frame on screen.
fn show_dataset(win: &MainWindow) {
    let s = win.global::<TrainingState>();
    let frame = usize::try_from(s.get_frame_index()).ok();
    let shown = with(|v| {
        let d = v.dataset.as_ref()?;
        let classes: Vec<SharedString> = d.classes().iter().map(Into::into).collect();
        let boxes: Vec<TrainBox> = frame
            .and_then(|i| d.frames().get(i))
            .map(|f| {
                f.boxes
                    .iter()
                    .map(|b| TrainBox {
                        x: b.x / f.width.max(1) as f32,
                        y: b.y / f.height.max(1) as f32,
                        w: b.w / f.width.max(1) as f32,
                        h: b.h / f.height.max(1) as f32,
                        label: d.classes()[b.class].as_str().into(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some((
            d.dir().display().to_string(),
            classes,
            boxes,
            d.frames().len(),
        ))
    })
    .flatten();
    let Some((dir, classes, boxes, frames)) = shown else {
        s.set_dataset("".into());
        s.set_classes(ModelRc::default());
        s.set_class_index(-1);
        s.set_frame_count(0);
        s.set_frame_index(-1);
        clear_picture(win);
        show_blocked(win);
        return;
    };
    s.set_dataset(dir.into());
    let count = classes.len() as i32;
    s.set_classes(ModelRc::new(VecModel::from(classes)));
    let class = s.get_class_index().clamp(0, (count - 1).max(0));
    s.set_class_index(if count == 0 { -1 } else { class });
    s.set_frame_count(frames as i32);
    if s.get_frame_index() >= frames as i32 {
        s.set_frame_index(frames as i32 - 1);
    }
    s.set_boxes(if s.get_previewing() {
        ModelRc::default()
    } else {
        ModelRc::new(VecModel::from(boxes))
    });
    show_blocked(win);
}

fn show_blocked(win: &MainWindow) {
    let blocked = with(|v| {
        if !v.env().ready() {
            return 1;
        }
        match v.dataset.as_ref().map(Dataset::ready) {
            None => 2,
            Some(Err(NotReady::NoClasses)) => 3,
            Some(Err(NotReady::NoBoxes)) => 4,
            Some(Ok(())) => 0,
        }
    });
    win.global::<TrainingState>()
        .set_blocked(blocked.unwrap_or(1));
}

/// Runs a dataset change and shows its outcome.
fn change(win: &MainWindow, f: impl FnOnce(&mut Dataset) -> Result<(), DatasetError>) -> bool {
    let result = with(|v| v.dataset.as_mut().map(f)).flatten();
    let code = match result {
        None => return false,
        Some(Ok(())) => 0,
        // A click or a tiny drag, not worth a message.
        Some(Err(DatasetError::BadBox)) => 0,
        Some(Err(DatasetError::BadName)) => 2,
        Some(Err(DatasetError::Unreadable)) => 1,
        Some(Err(DatasetError::Io(_))) => 4,
    };
    win.global::<TrainingState>().set_error(code);
    show_dataset(win);
    code == 0
}

fn add_class(win: &MainWindow, name: &str) {
    if change(win, |d| d.add_class(name).map(drop)) {
        let s = win.global::<TrainingState>();
        let count = with(|v| v.dataset.as_ref().map(|d| d.classes().len())).flatten();
        s.set_class_index(count.unwrap_or(0) as i32 - 1);
    }
}

fn remove_class(win: &MainWindow) {
    let class = win.global::<TrainingState>().get_class_index();
    if let Ok(class) = usize::try_from(class) {
        change(win, |d| d.remove_class(class));
    }
}

fn draw_box(win: &MainWindow, from: (f32, f32), to: (f32, f32)) {
    let s = win.global::<TrainingState>();
    let (Ok(frame), Ok(class)) = (
        usize::try_from(s.get_frame_index()),
        usize::try_from(s.get_class_index()),
    ) else {
        return;
    };
    if s.get_previewing() {
        return;
    }
    change(win, |d| {
        let Some(f) = d.frames().get(frame) else {
            return Err(DatasetError::BadBox);
        };
        let (w, h) = (f.width as f32, f.height as f32);
        let inside = |v: f32| v.clamp(0.0, 1.0);
        let (x0, x1) = (inside(from.0.min(to.0)) * w, inside(from.0.max(to.0)) * w);
        let (y0, y1) = (inside(from.1.min(to.1)) * h, inside(from.1.max(to.1)) * h);
        d.add_box(
            frame,
            BBox {
                class,
                x: x0,
                y: y0,
                w: x1 - x0,
                h: y1 - y0,
            },
        )
    });
}

fn remove_box(win: &MainWindow, at: i32) {
    let frame = win.global::<TrainingState>().get_frame_index();
    if let (Ok(frame), Ok(at)) = (usize::try_from(frame), usize::try_from(at)) {
        change(win, |d| d.remove_box(frame, at));
    }
}

fn show_frame(win: &MainWindow, index: i32) {
    let s = win.global::<TrainingState>();
    let count = s.get_frame_count();
    if count == 0 {
        s.set_frame_index(-1);
        clear_picture(win);
        return;
    }
    let index = index.rem_euclid(count);
    s.set_frame_index(index);
    s.set_previewing(false);
    let picture = with(|v| {
        let d = v.dataset.as_ref()?;
        if let Some((rgba, w, h)) = d.read_frame(index as usize) {
            return Some((image(&rgba, w, h), w, h));
        }
        // A dataset made elsewhere may hold other formats.
        let loaded = Image::load_from_path(&d.frame_path(index as usize)?).ok()?;
        let size = loaded.size();
        Some((loaded, size.width, size.height))
    })
    .flatten();
    match picture {
        Some((picture, w, h)) => {
            s.set_picture(picture);
            s.set_picture_width(w as i32);
            s.set_picture_height(h as i32);
        }
        None => {
            clear_picture(win);
            s.set_error(1);
        }
    }
    show_dataset(win);
}

fn remove_frame(win: &MainWindow) {
    let s = win.global::<TrainingState>();
    let Ok(frame) = usize::try_from(s.get_frame_index()) else {
        return;
    };
    if change(win, |d| d.remove_frame(frame)) {
        show_frame(win, (frame as i32).min(s.get_frame_count() - 1));
    }
}

fn store(win: &MainWindow, picture: &Picture) {
    if change(win, |d| {
        d.add_frame(&picture.rgba, picture.width, picture.height)
            .map(drop)
    }) {
        let s = win.global::<TrainingState>();
        s.set_frame_index(s.get_frame_count() - 1);
    }
}

fn add_frame(win: &MainWindow) {
    let s = win.global::<TrainingState>();
    if !s.get_previewing() {
        return;
    }
    let Some(picture) = with(|v| v.preview.take()).flatten() else {
        return;
    };
    store(win, &picture);
    show_frame(win, s.get_frame_count() - 1);
}

fn pick(win: &MainWindow, folder: bool) {
    if win.global::<TrainingState>().get_reading() {
        return;
    }
    let weak = win.as_weak();
    let _ = slint::spawn_local(async move {
        let dialog = rfd::AsyncFileDialog::new();
        let picked = if folder {
            dialog.pick_folder().await
        } else {
            dialog.pick_file().await
        };
        if let (Some(picked), Some(win)) = (picked, weak.upgrade()) {
            if folder {
                use_dataset(&win, picked.path());
            } else {
                with(|v| v.picked = true);
                use_video(&win, picked.path().to_owned(), 0.0);
            }
        }
    });
}

#[doc(hidden)]
pub fn use_dataset(win: &MainWindow, dir: &Path) {
    let s = win.global::<TrainingState>();
    match Dataset::open(dir) {
        Ok(d) => {
            with(|v| v.dataset = Some(d));
            s.set_error(0);
            s.set_frame_index(-1);
            s.set_class_index(0);
            clear_picture(win);
            show_dataset(win);
            if s.get_frame_count() > 0 {
                show_frame(win, 0);
            }
        }
        Err(_) => s.set_error(1),
    }
}

fn follow_playhead(win: &MainWindow) {
    let target = with(|v| {
        if v.picked {
            return None;
        }
        let at = v.position;
        let i = v
            .spans
            .iter()
            .position(|(start, len)| at < start + len)
            .unwrap_or(v.spans.len().saturating_sub(1));
        let path = v.clips.get(i)?.clone();
        let start = v.spans.get(i).map_or(0, |s| s.0);
        Some((path, (at - start).max(0) as f64 / 1e6))
    })
    .flatten();
    if let Some((path, seconds)) = target {
        use_video(win, path, seconds);
    }
}

#[doc(hidden)]
pub fn use_video(win: &MainWindow, path: PathBuf, seconds: f64) {
    let Some(send) = with(|v| {
        v.video = None;
        v.seconds = seconds;
        v.send.clone()
    }) else {
        return;
    };
    let s = win.global::<TrainingState>();
    s.set_video("".into());
    s.set_video_time("".into());
    s.set_reading(true);
    std::thread::spawn(move || {
        let info = probe(&path).ok().filter(|i| i.video.is_some());
        let _ = send.send(Msg::Video {
            path,
            info: info.map(Box::new),
        });
    });
}

fn duration(info: &MediaInfo) -> f64 {
    info.duration.map_or(0.0, |d| d.to_seconds())
}

fn video_probed(win: &MainWindow, path: PathBuf, info: Option<MediaInfo>) {
    let s = win.global::<TrainingState>();
    let Some(info) = info else {
        s.set_reading(false);
        s.set_error(3);
        return;
    };
    let name = if remote::is_remote(&path) {
        remote::display_url(&path)
    } else {
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    s.set_video(name.into());
    with(|v| {
        v.seconds = v.seconds.clamp(0.0, duration(&info));
        v.video = Some((path, info));
    });
    preview(win);
}

fn clock(seconds: f64) -> String {
    let ms = (seconds * 1000.0).round() as u64;
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

/// The picture `seconds` into the file, upright with square pixels.
fn grab(path: &Path, info: &MediaInfo, seconds: f64) -> Option<Picture> {
    let start = info.start.to_seconds();
    let micros = ((start + seconds) * 1e6).round() as i64;
    let f = decode_frame_at(path, Timestamp::new(micros, Rational::new(1, 1_000_000))).ok()?;
    let rotation = info.video.as_ref().map_or(0, |v| v.rotation);
    let (rgba, width, height) = upright(&f.rgba, f.width, f.height, f.sar, rotation, MAX_SIDE);
    Some(Picture {
        rgba,
        width,
        height,
    })
}

fn preview(win: &MainWindow) {
    let s = win.global::<TrainingState>();
    let job = with(|v| {
        let (path, info) = v.video.clone()?;
        let number = v.previews.fetch_add(1, Ordering::SeqCst) + 1;
        Some((
            path,
            info,
            v.seconds,
            number,
            v.previews.clone(),
            v.send.clone(),
        ))
    })
    .flatten();
    let Some((path, info, seconds, number, latest, send)) = job else {
        return;
    };
    let whole = duration(&info);
    s.set_video_position(if whole > 0.0 {
        (seconds / whole) as f32
    } else {
        0.0
    });
    s.set_video_time(clock(seconds).into());
    s.set_reading(true);
    std::thread::spawn(move || {
        // A drag asks faster than frames decode: only the last one matters.
        std::thread::sleep(Duration::from_millis(30));
        if latest.load(Ordering::SeqCst) != number {
            return;
        }
        let picture = grab(&path, &info, seconds);
        let _ = send.send(Msg::Preview { number, picture });
    });
}

fn seek(win: &MainWindow, fraction: f32) {
    with(|v| {
        if let Some((_, info)) = &v.video {
            v.seconds = f64::from(fraction) * duration(info);
        }
    });
    preview(win);
}

fn step(win: &MainWindow, frames: i32) {
    with(|v| {
        if let Some((_, info)) = &v.video {
            let rate = info.video.as_ref().map(|s| s.avg_frame_rate);
            let rate = rate
                .filter(|r| r.num > 0 && r.den > 0)
                .map_or(25.0, |r| r.num as f64 / r.den as f64);
            v.seconds = (v.seconds + f64::from(frames) / rate).clamp(0.0, duration(info));
        }
    });
    preview(win);
}

fn add_spread(win: &MainWindow) {
    let s = win.global::<TrainingState>();
    let job = with(|v| {
        let (path, info) = v.video.clone()?;
        v.dataset.as_ref()?;
        v.previews.fetch_add(1, Ordering::SeqCst);
        Some((path, info, v.send.clone()))
    })
    .flatten();
    let Some((path, info, send)) = job else {
        return;
    };
    s.set_reading(true);
    std::thread::spawn(move || {
        let whole = duration(&info);
        for n in 0..SPREAD {
            let at = whole * (f64::from(n) + 0.5) / f64::from(SPREAD);
            let picture = grab(&path, &info, at);
            let failed = picture.is_none();
            if send.send(Msg::Spread(picture)).is_err() || failed {
                break;
            }
        }
        let _ = send.send(Msg::SpreadDone);
    });
}

fn torch(nvidia: bool) -> Torch {
    Torch::pick(Platform::current(), nvidia)
}

fn show_setup(win: &MainWindow) {
    let s = win.global::<TrainingState>();
    let Some((env, nvidia)) = with(|v| (v.env(), v.nvidia)) else {
        return;
    };
    let platform = Platform::current();
    let has_weights = env.has_weights();
    if has_weights {
        s.set_with_weights(true);
    }
    let parts = setup::plan(platform, torch(nvidia), s.get_with_weights());
    let total = |f: fn(&setup::Part) -> u64| size(parts.iter().map(f).sum());
    s.set_download_total(total(|p| p.download).into());
    s.set_disk_total(total(|p| p.disk).into());
    let rows: Vec<TrainPart> = parts
        .iter()
        .map(|p| TrainPart {
            name: p.name.into(),
            download: size(p.download).into(),
            disk: size(p.disk).into(),
        })
        .collect();
    s.set_parts(ModelRc::new(VecModel::from(rows)));
    s.set_location(env.root().display().to_string().into());
    s.set_supported(!matches!(
        platform,
        Platform::OldMac | Platform::Unsupported
    ));
    s.set_old_macos(platform == Platform::OldMac);
    s.set_installed(env.ready());
    s.set_has_weights(has_weights);
    s.set_cuda(torch(nvidia) == Torch::Cuda);
    if !has_weights && s.get_pretrained() {
        s.set_pretrained(false);
    }
    show_blocked(win);
}

/// The environment and its lock. None while this window uses it, or with a
/// message while another one does.
fn lock_env(win: &MainWindow) -> Option<(Env, SetupLock)> {
    let env = with(|v| (v.setup.is_none() && v.run.is_none()).then(|| v.env())).flatten()?;
    match env.lock() {
        Ok(lock) => {
            // Nobody else sets up any more.
            win.global::<TrainingState>().set_start_refused(false);
            Some((env, lock))
        }
        Err(e) => {
            show_setup_result(win, Err(e));
            None
        }
    }
}

fn install(win: &MainWindow) {
    if let Some((env, lock)) = lock_env(win) {
        run_setup(win, env, lock);
    }
}

fn run_setup(win: &MainWindow, env: Env, lock: SetupLock) {
    let s = win.global::<TrainingState>();
    let weights = s.get_with_weights();
    with(|v| {
        let (send, nvidia) = (v.send.clone(), v.nvidia);
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let thread = std::thread::spawn(move || {
            let platform = Platform::current();
            let mut log = std::fs::create_dir_all(env.root())
                .and_then(|()| std::fs::File::create(env.root().join("setup.log")))
                .ok();
            let mut told = (None, 0);
            let result = env.install(
                platform,
                Torch::pick(platform, nvidia),
                weights,
                &stop,
                &mut |step, bytes| {
                    // A message per block would flood the UI thread.
                    if told.0 != Some(step) || bytes >= told.1 + 1_000_000 {
                        told = (Some(step), bytes);
                        let _ = send.send(Msg::Step(step, bytes));
                    }
                },
                &mut |line| {
                    if let Some(log) = &mut log {
                        let _ = std::io::Write::write_all(log, format!("{line}\n").as_bytes());
                    }
                },
            );
            drop(lock);
            let _ = send.send(Msg::SetupDone(result));
        });
        let pause = Arc::default();
        v.setup = Some(Task {
            cancel,
            pause,
            thread,
        });
    });
    s.set_setting_up(with(|v| v.setup.is_some()) == Some(true));
    s.set_setup_error(0);
    s.set_setup_step(0);
    s.set_setup_bytes("".into());
}

fn cancel_setup() {
    with(|v| {
        if let Some(task) = &v.setup {
            task.cancel.store(true, Ordering::SeqCst);
        }
    });
}

fn setup_done(win: &MainWindow, result: Result<(), SetupError>) {
    let s = win.global::<TrainingState>();
    if let Some(task) = with(|v| v.setup.take()).flatten() {
        let _ = task.thread.join();
    }
    s.set_setting_up(false);
    if result.is_ok() && s.get_with_weights() && !s.get_pretrained() {
        s.set_pretrained(true);
    }
    show_setup_result(win, result);
    show_setup(win);
}

fn show_setup_result(win: &MainWindow, result: Result<(), SetupError>) {
    let (code, detail) = match result {
        Ok(()) | Err(SetupError::Cancelled) => (0, String::new()),
        Err(SetupError::Busy) => (9, String::new()),
        Err(SetupError::Training) => (10, String::new()),
        Err(SetupError::Download(e)) => (1, e),
        Err(SetupError::Checksum) => (2, String::new()),
        Err(SetupError::Offline) => (5, String::new()),
        Err(SetupError::Timeout) => (6, String::new()),
        Err(SetupError::Status(c)) => (7, c.to_string()),
        Err(SetupError::DiskFull) => (8, String::new()),
        Err(SetupError::Tool(e)) => (3, e),
        Err(SetupError::Unsupported) => (3, String::new()),
        Err(SetupError::Io(e)) => (4, e.to_string()),
    };
    let s = win.global::<TrainingState>();
    s.set_setup_error(code);
    s.set_setup_detail(detail.into());
}

fn remove_env(win: &MainWindow) {
    if let Some((env, _lock)) = lock_env(win) {
        uninstall(win, &env);
    }
}

fn uninstall(win: &MainWindow, env: &Env) {
    let result = env.remove().map_err(SetupError::Io);
    show_setup_result(win, result);
    win.global::<TrainingState>().set_with_weights(false);
    show_setup(win);
}

fn reinstall(win: &MainWindow) {
    let s = win.global::<TrainingState>();
    let weights = s.get_has_weights();
    if let Some((env, lock)) = lock_env(win) {
        uninstall(win, &env);
        if s.get_setup_error() == 0 {
            s.set_with_weights(weights);
            run_setup(win, env, lock);
        }
    }
}

/// A folder name from the model name, unique by the second.
fn run_name(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .take(40)
        .collect();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    format!("{now}-{clean}")
}

fn config(win: &MainWindow) -> Config {
    let s = win.global::<TrainingState>();
    let number =
        |text: SharedString, or: u32, most: u32| text.trim().parse().unwrap_or(or).clamp(1, most);
    let (size, epochs, batch) = if win.global::<ViewsState>().get_training() {
        (
            s.get_size(),
            number(s.get_epochs(), 100, 10_000),
            number(s.get_batch(), 8, 256),
        )
    } else {
        let (size, epochs) = [(0, 50), (1, 100), (2, 200)][s.get_quality().clamp(0, 2) as usize];
        (size, epochs, 8)
    };
    // The simple view has no tick for it: the weights are used when there.
    let pretrained = if win.global::<ViewsState>().get_training() {
        s.get_pretrained()
    } else {
        with(|v| v.env().has_weights()) == Some(true)
    };
    Config {
        name: s.get_name().trim().into(),
        version: s.get_version().trim().into(),
        licence: if pretrained {
            COCO_LICENCE
        } else {
            SCRATCH_LICENCE
        }
        .into(),
        size: match size {
            1 => ModelSize::Tiny,
            2 => ModelSize::Small,
            _ => ModelSize::Nano,
        },
        epochs,
        batch,
        pretrained,
    }
}

fn start(win: &MainWindow) {
    let s = win.global::<TrainingState>();
    let Some(env) = with(|v| (v.setup.is_none() && v.run.is_none()).then(|| v.env())).flatten()
    else {
        return;
    };
    // Before the look at the environment: another window may have half removed it.
    let lock = env.lock_shared();
    s.set_start_refused(lock.is_err());
    let Ok(lock) = lock else {
        return;
    };
    show_blocked(win);
    if s.get_blocked() != 0 {
        return;
    }
    let config = config(win);
    with(|v| {
        let Some(dataset) = v.dataset.as_ref().map(|d| d.dir().to_owned()) else {
            return;
        };
        let (send, models) = (v.send.clone(), v.data.join("models"));
        let dir = v.root().join("runs").join(run_name(&config.name));
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let pause = Arc::new(AtomicBool::new(false));
        let held = pause.clone();
        let thread = std::thread::spawn(move || {
            let result = run::train(&env, &dataset, &dir, &config, &stop, &held, &mut |event| {
                let _ = send.send(Msg::Train(event));
            });
            // Python has ended.
            drop(lock);
            let result = result.map(|model| {
                let added = ModelStore::new(models).import(&model);
                (model, added)
            });
            let _ = send.send(Msg::TrainDone(result));
        });
        v.run = Some(Task {
            cancel,
            pause,
            thread,
        });
        v.model = None;
    });
    if with(|v| v.run.is_some()) == Some(true) {
        s.set_run_state(1);
        s.set_epoch(0);
        s.set_progress(0.0);
        s.set_loss("".into());
        s.set_device("".into());
        s.set_ap50("".into());
        s.set_exporting(false);
        s.set_message("".into());
        s.set_model_folder("".into());
        show_job(win);
    }
}

/// The run's row in the Jobs panel; its id is no queued job's.
fn show_job(win: &MainWindow) {
    let s = win.global::<TrainingState>();
    let row = with(|v| {
        let task = v.run.as_ref()?;
        Some(JobRow {
            id: 0,
            title: s.get_name(),
            state: if task.pause.load(Ordering::SeqCst) {
                5
            } else {
                1
            },
            stage: 6,
            progress: s.get_progress(),
            cancelling: task.cancel.load(Ordering::SeqCst),
            ..Default::default()
        })
    })
    .flatten();
    s.set_paused(row.as_ref().is_some_and(|r| r.state == 5));
    let rows: Vec<JobRow> = row.into_iter().collect();
    win.global::<JobsState>()
        .set_training(ModelRc::new(VecModel::from(rows)));
}

fn pause_training(win: &MainWindow, pause: bool) {
    with(|v| {
        if let Some(task) = &v.run {
            task.pause.store(pause, Ordering::SeqCst);
        }
    });
    show_job(win);
}

fn cancel_training() {
    with(|v| {
        if let Some(task) = &v.run {
            task.cancel.store(true, Ordering::SeqCst);
        }
    });
}

fn train_event(win: &MainWindow, event: run::Event) {
    let s = win.global::<TrainingState>();
    match event {
        run::Event::Device(name) => s.set_device(
            match name.as_str() {
                "cuda" => "CUDA",
                "mps" => "Metal",
                _ => "CPU",
            }
            .into(),
        ),
        run::Event::Progress {
            epoch,
            epochs,
            iter,
            iters,
            loss,
        } => {
            s.set_epoch(epoch as i32);
            s.set_epoch_count(epochs as i32);
            s.set_loss(format!("{loss:.2}").into());
            let done = (epoch.saturating_sub(1)) as f32 + iter as f32 / iters.max(1) as f32;
            s.set_progress(done / epochs.max(1) as f32);
            show_job(win);
        }
        run::Event::Ap50 { value, heldout } => {
            s.set_ap50(format!("{value:.2}").into());
            s.set_accuracy((value * 100.0).round() as i32);
            s.set_heldout(heldout);
        }
        run::Event::Exporting => s.set_exporting(true),
        run::Event::Error(_) => {}
    }
}

fn train_done(win: &MainWindow, result: Trained) {
    let s = win.global::<TrainingState>();
    if let Some(task) = with(|v| v.run.take()).flatten() {
        let _ = task.thread.join();
    }
    let (state, message) = match result {
        Ok((model, added)) => {
            // As in training.slint.
            s.set_import(match added {
                Ok(_) => 0,
                Err(MlError::Exists) => 1,
                Err(_) => 2,
            });
            s.set_model_folder(model.display().to_string().into());
            with(|v| v.model = Some(model));
            (2, String::new())
        }
        Err(TrainError::Cancelled) => (4, String::new()),
        Err(TrainError::Failed(message)) => (3, message),
        Err(TrainError::Io(e)) => (3, e.to_string()),
        Err(TrainError::NotReady(_) | TrainError::Dataset(_)) => (0, String::new()),
    };
    s.set_message(message.into());
    s.set_run_state(state);
    show_job(win);
    show_blocked(win);
}

fn show_model() {
    let model = with(|v| v.model.clone()).flatten();
    if let Some(model) = model {
        reveal(&model.join("manifest.toml"));
    }
}
