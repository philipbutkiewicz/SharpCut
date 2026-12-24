//! The Rotate, Crop and Resize dialogs.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Duration;

use sharpcut_engine::export::types::OnExists;
use sharpcut_engine::naming::{
    DEFAULT_CROP_TEMPLATE, DEFAULT_RESIZE_TEMPLATE, DEFAULT_ROTATE_TEMPLATE,
};
use sharpcut_engine::session::UiCommand;
use sharpcut_engine::tools::transform::{plan_input, takes_quality};
use sharpcut_engine::tools::{
    Change, CropShare, Destination, InputInfo, Method, Resize, ToolCommand, ToolEvent, ToolPreview,
    ToolRequest, ToolSpec, TransformPlan,
};
use sharpcut_media::transcode::{Crop, Rotate};
use sharpcut_media::{Capture, Rational, Timestamp, capture_at, remote};
use slint::{
    ComponentHandle, Image, ModelRc, Rgb8Pixel, SharedPixelBuffer, SharedString, Timer, TimerMode,
    VecModel, Weak,
};

use super::crop::{Grip, drag, keep_size, largest, meet_shape};
use super::{inputs, objects};
use crate::app::AppHandle;
use crate::bind::{project, state};
use crate::{InputsState, JobsState, MainWindow, TransformState};

// Apart from the other tools' ids, whose late previews must not be taken for ours.
const FIRST_ID: u64 = 4 << 32;
const POLL: Duration = Duration::from_millis(30);
const DEBOUNCE: Duration = Duration::from_millis(200);
/// Pictures are made smaller while they stay at least this wide or high.
const LONG_SIDE: u32 = 1280;
const LARGEST: u32 = 16384;
/// The list in transform.slint, then percent and custom.
const HEIGHTS: [u32; 5] = [2160, 1440, 1080, 720, 480];
const PERCENT: i32 = 5;
const CUSTOM: i32 = 6;
const FREE: i32 = 0;
const ORIGINAL: i32 = 1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Kind {
    #[default]
    Rotate,
    Crop,
    Resize,
}

impl Kind {
    fn template(self) -> &'static str {
        match self {
            Kind::Rotate => DEFAULT_ROTATE_TEMPLATE,
            Kind::Crop => DEFAULT_CROP_TEMPLATE,
            Kind::Resize => DEFAULT_RESIZE_TEMPLATE,
        }
    }
}

#[derive(Default)]
struct View {
    app: Option<AppHandle>,
    win: Weak<MainWindow>,
    kind: Kind,
    folder: Option<PathBuf>,
    request_id: u64,
    // The preview of `request_id` arrived and nothing in it blocks.
    ready: bool,
    /// The id of an `Enqueue` not yet answered.
    waiting: Option<u64>,
    // Counts openings, so a late folder dialog does not report into a newer one.
    opening: u32,
    /// As dragged or typed; what is cut of it is in the plans.
    crop: CropShare,
    /// Where the drag started.
    grabbed: CropShare,
    /// A shape was chosen while no file was there to apply it to.
    unshaped: bool,
    /// Of the last selected file that had one.
    last_size: Option<(u32, u32)>,
    /// The side whose field is being typed in: its text is left alone.
    typing: Option<usize>,
    /// One per listed file.
    plans: Vec<TransformPlan>,
    /// The file on the picture, or on its way there.
    pictured: Option<u64>,
    coming: Option<Receiver<Option<Capture>>>,
    picture: Option<Capture>,
}

thread_local! {
    static VIEW: RefCell<View> = RefCell::new(View::default());
    static PICTURE: Timer = Timer::default();
    static ASK: Timer = Timer::default();
}

fn with<R>(f: impl FnOnce(&mut View) -> R) -> R {
    VIEW.with_borrow_mut(f)
}

fn window() -> Option<MainWindow> {
    with(|v| v.win.upgrade())
}

fn shown() -> Option<MainWindow> {
    window().filter(|w| w.global::<TransformState>().get_shown())
}

fn send(cmd: ToolCommand) {
    if let Some(app) = with(|v| v.app.clone()) {
        app.send(UiCommand::Tools(cmd));
    }
}

fn open(win: &MainWindow, kind: i32) {
    let kind = match kind {
        0 => Kind::Rotate,
        1 => Kind::Crop,
        _ => Kind::Resize,
    };
    with(|v| {
        v.opening += 1;
        v.kind = kind;
        v.ready = false;
        v.waiting = None;
        v.crop = CropShare::default();
        v.unshaped = false;
        v.last_size = None;
        v.typing = None;
        v.plans.clear();
    });
    let s = win.global::<TransformState>();
    s.set_kind(kind as i32);
    s.set_turn(2);
    s.set_shape(FREE);
    s.set_bad_side(-1);
    s.set_method(0);
    s.set_template(kind.template().into());
    s.set_template_default(kind.template().into());
    s.set_after(crate::bind::after::index(
        project::after_settings().transform,
    ));
    clear_preview(win);
    s.set_shown(true);
    state(win).set_tool_dialog_open(true);
    inputs::open(inputs::Tool::Transform, project::open_clips());
    if let Some((path, _)) = objects::current_frame() {
        inputs::select_path(&path);
    }
}

fn close(win: &MainWindow) {
    if with(|v| v.waiting.take()).is_some() {
        send(ToolCommand::CancelPending);
    }
    let s = win.global::<TransformState>();
    s.set_shown(false);
    s.set_can_start(false);
    ASK.with(Timer::stop);
    forget_picture(win);
    win.global::<InputsState>().invoke_close();
    let app = state(win);
    app.set_tool_dialog_open(false);
    app.set_text_editing(false);
}

fn clear_preview(win: &MainWindow) {
    let s = win.global::<TransformState>();
    s.set_can_start(false);
    s.set_first_output("".into());
    s.set_last_output("".into());
    s.set_errors(ModelRc::default());
    s.set_warnings(ModelRc::default());
}

fn number(text: &str) -> Option<u32> {
    text.trim().parse().ok().filter(|v| *v <= LARGEST)
}

fn dimension(text: &str) -> Option<u32> {
    number(text).filter(|v| *v >= 2)
}

fn percent(text: &str, infos: &[&InputInfo]) -> Option<u32> {
    let percent = number(text).filter(|p| *p > 0)?;
    let fits =
        |(w, h): (u32, u32)| u64::from(w.max(h)) * u64::from(percent) <= u64::from(LARGEST) * 100;
    sizes(infos).all(fits).then_some(percent)
}

/// None while a field holds no size.
fn change(win: &MainWindow, infos: &[&InputInfo]) -> Option<Change> {
    let s = win.global::<TransformState>();
    let (kind, crop) = with(|v| (v.kind, v.crop));
    Some(match kind {
        Kind::Rotate => Change::Rotate(match s.get_turn() {
            0 => Rotate::ThreeQuarters,
            1 => Rotate::Half,
            _ => Rotate::Quarter,
        }),
        Kind::Crop => Change::Crop(crop),
        Kind::Resize => Change::Resize(match s.get_size() {
            PERCENT => Resize::Percent(percent(&s.get_percent_text(), infos)?),
            CUSTOM => {
                let width = dimension(&s.get_width_text())?;
                let height = dimension(&s.get_height_text())?;
                let fits = || {
                    same_shape(infos)
                        && sizes(infos)
                            .next()
                            .is_none_or(|shown| has_shape((width, height), shown))
                };
                if s.get_aspect_lock() && !fits() {
                    // This size would distort files.
                    Resize::ShortSide(width.min(height))
                } else {
                    Resize::Size { width, height }
                }
            }
            i => Resize::ShortSide(HEIGHTS.get(i as usize).copied()?),
        }),
    })
}

/// The size of each file as shown.
fn sizes(infos: &[&InputInfo]) -> impl Iterator<Item = (u32, u32)> {
    infos
        .iter()
        .map(|i| plan_input(i, &Change::Rotate(Rotate::None), Method::Lossless).shown)
        .filter(|s| s.0 > 0 && s.1 > 0)
}

fn same_shape(infos: &[&InputInfo]) -> bool {
    let mut sizes = sizes(infos);
    let Some(first) = sizes.next() else {
        return true;
    };
    sizes.all(|(w, h)| u64::from(w) * u64::from(first.1) == u64::from(h) * u64::from(first.0))
}

/// The other side of a picture of this shape, even.
fn other_side(typed: u32, of: u32, to: u32) -> u32 {
    let half = f64::from(typed) * f64::from(to) / f64::from(of) / 2.0;
    (half.round() as u32).max(1) * 2
}

/// One side follows from the other.
fn has_shape((w, h): (u32, u32), shown: (u32, u32)) -> bool {
    other_side(w, shown.0, shown.1) == h || other_side(h, shown.1, shown.0) == w
}

fn method(win: &MainWindow) -> Method {
    match win.global::<TransformState>().get_method() {
        0 => Method::Lossless,
        _ => Method::Reencode,
    }
}

fn selected_plan() -> Option<TransformPlan> {
    let id = inputs::selected()?;
    with(|v| v.plans.iter().find(|p| p.input == id).copied()).filter(|p| p.shown.0 > 0)
}

/// None while there is nothing to plan.
fn request(win: &MainWindow) -> Option<ToolRequest> {
    let s = win.global::<TransformState>();
    let inputs = inputs::ids();
    if inputs.is_empty() || !inputs::all_ready() {
        return None;
    }
    let dest = match s.get_destination() {
        0 => Destination::NextToSource,
        _ => Destination::Folder(with(|v| v.folder.clone())?),
    };
    Some(ToolRequest {
        request_id: with(|v| v.request_id),
        inputs,
        spec: ToolSpec::Transform {
            change: inputs::with_infos(|infos| change(win, infos))?,
            method: method(win),
            quality: s.get_quality().round() as u8,
        },
        dest,
        template: s.get_template().into(),
        on_exists: if s.get_on_exists() == 1 {
            OnExists::Overwrite
        } else {
            OnExists::AutoNumber
        },
        write_log: s.get_write_log(),
        after: crate::bind::after::mode(s.get_after()),
    })
}

/// Shows what the change does to every file. Start stays off until the preview agrees.
fn replan(win: &MainWindow) {
    with(|v| {
        v.request_id += 1;
        v.ready = false;
    });
    let method = method(win);
    let old = with(|v| std::mem::take(&mut v.plans));
    let plans = inputs::with_infos(|infos| match change(win, infos) {
        Some(change) => infos
            .iter()
            .map(|i| plan_input(i, &change, method))
            .collect(),
        // The last good sizes stay; a file that has none yet is shown as it is.
        None => {
            let same = Change::Resize(Resize::Percent(100));
            infos
                .iter()
                .map(|i| {
                    let old = old.iter().find(|p| p.input == i.id).copied();
                    old.unwrap_or_else(|| plan_input(i, &same, Method::Reencode))
                })
                .collect()
        }
    });
    with(|v| v.plans = plans);
    let s = win.global::<TransformState>();
    let bad = inputs::with_infos(|infos| percent(&s.get_percent_text(), infos).is_none());
    s.set_percent_invalid(bad);
    s.set_width_invalid(dimension(&s.get_width_text()).is_none());
    s.set_height_invalid(dimension(&s.get_height_text()).is_none());
    show_plans(win);
}

fn ask(win: &MainWindow) {
    ASK.with(Timer::stop);
    match request(win) {
        Some(r) => send(ToolCommand::Preview(r)),
        None => clear_preview(win),
    }
}

/// Something the plan depends on changed.
fn update(win: &MainWindow) {
    replan(win);
    ask(win);
}

fn show_plans(win: &MainWindow) {
    let s = win.global::<TransformState>();
    let (plans, kind, typing) = with(|v| (v.plans.clone(), v.kind, v.typing));
    let plan = selected_plan();
    let (shown, result, cut) = plan.map_or(((0, 0), (0, 0), Crop::default()), |p| {
        (p.shown, p.result, p.crop)
    });
    s.set_shown_width(shown.0 as i32);
    s.set_shown_height(shown.1 as i32);
    s.set_result_width(result.0 as i32);
    s.set_result_height(result.1 as i32);
    s.set_cut_left(cut.left as i32);
    s.set_cut_right(cut.right as i32);
    s.set_cut_top(cut.top as i32);
    s.set_cut_bottom(cut.bottom as i32);
    // The text that is being typed is left alone.
    let text = |side, pixels: u32| (typing != Some(side)).then(|| pixels.to_string().into());
    if let Some(t) = text(0, cut.left) {
        s.set_left_text(t);
    }
    if let Some(t) = text(1, cut.right) {
        s.set_right_text(t);
    }
    if let Some(t) = text(2, cut.top) {
        s.set_top_text(t);
    }
    if let Some(t) = text(3, cut.bottom) {
        s.set_bottom_text(t);
    }
    let video = |p: &&TransformPlan| p.shown.0 > 0;
    let possible = !plans.iter().any(|p| video(&p)) || plans.iter().any(|p| p.lossless);
    s.set_lossless_possible(possible);
    s.set_shown_method(if possible { s.get_method() } else { 1 });
    s.set_hides_edges(kind == Kind::Crop && plans.iter().filter(video).any(|p| !p.reencoded));
    s.set_quality_text(format!("{:.0}", s.get_quality()).into());
    let (names, quality) = inputs::with_infos(|infos| {
        let files: Vec<&InputInfo> = plans
            .iter()
            .filter(|p| p.reencoded)
            .filter_map(|p| infos.iter().find(|i| i.id == p.input).copied())
            .collect();
        let names: Vec<String> = files.iter().map(|i| inputs::name(i)).collect();
        (names, files.iter().any(|i| takes_quality(i)))
    });
    let (listed, more) = few(&names);
    s.set_reencodes(plans.iter().any(|p| p.reencoded));
    s.set_quality_counts(quality);
    s.set_reencoded_names(listed.into());
    s.set_reencoded_more(more as i32);
    show_ready(win);
}

/// Why no file can be cropped without re-encoding, should it come to that. It goes by the files,
/// not by the crop.
fn learn_reason(win: &MainWindow) {
    let (codec, right_bottom) = inputs::with_infos(|infos| {
        // No cut is one of the right and bottom.
        let none = Change::Crop(CropShare::default());
        (
            infos
                .iter()
                .filter_map(|i| i.params.video.as_ref())
                .any(|v| matches!(v.codec.as_str(), "h264" | "hevc")),
            infos
                .iter()
                .any(|i| plan_input(i, &none, Method::Lossless).lossless),
        )
    });
    let s = win.global::<TransformState>();
    s.set_codec_blocks(!codec);
    s.set_right_bottom_possible(right_bottom);
}

fn cuts(p: &TransformPlan) -> bool {
    p.crop != Crop::default()
}

/// Whether any file comes out different.
fn does_something(kind: Kind, plans: &[TransformPlan]) -> bool {
    plans.iter().any(|p| match kind {
        Kind::Rotate => true,
        Kind::Crop => cuts(p),
        Kind::Resize => p.result != p.shown,
    })
}

fn show_ready(win: &MainWindow) {
    let s = win.global::<TransformState>();
    let ready = with(|v| v.ready && v.waiting.is_none() && does_something(v.kind, &v.plans));
    // A number that is not what is cut must not be started with.
    s.set_can_start(ready && s.get_bad_side() < 0);
}

/// In Latin letters; the others are twice as wide.
fn wide(c: char) -> usize {
    1 + usize::from(c >= '\u{1100}')
}

/// The names that fit about one line, at least the first, and how many are left.
fn few<S: AsRef<str>>(names: &[S]) -> (String, usize) {
    const LINE: usize = 90;
    let mut line = 0;
    let fit = names
        .iter()
        .take_while(|n| {
            line += n.as_ref().chars().map(wide).sum::<usize>() + 2;
            line <= LINE
        })
        .count();
    match (fit, names) {
        (0, [first, rest @ ..]) => (shortened(first.as_ref(), LINE), rest.len()),
        _ => {
            let fitting: Vec<&str> = names[..fit].iter().map(S::as_ref).collect();
            (fitting.join(", "), names.len() - fit)
        }
    }
}

/// Without its middle if it is wider than `line`.
fn shortened(name: &str, line: usize) -> String {
    let part = |chars: &mut dyn Iterator<Item = char>| -> Vec<char> {
        let mut used = 0;
        chars
            .take_while(|c| {
                used += wide(*c);
                used <= line / 2
            })
            .collect()
    };
    let head = part(&mut name.chars());
    let tail = part(&mut name.chars().rev());
    if head.len() + tail.len() >= name.chars().count() {
        return name.into();
    }
    head.into_iter()
        .chain(['…'])
        .chain(tail.into_iter().rev())
        .collect()
}

fn edited(win: &MainWindow, field: &str) {
    crate::bind::mark_edited(win);
    let s = win.global::<TransformState>();
    match field {
        "left" => typed(win, 0, &s.get_left_text()),
        "right" => typed(win, 1, &s.get_right_text()),
        "top" => typed(win, 2, &s.get_top_text()),
        "bottom" => typed(win, 3, &s.get_bottom_text()),
        "turn" => draw_picture(win),
        "shape" => {
            with(|v| v.unshaped = true);
            apply_shape(win);
        }
        "size" if s.get_size() == CUSTOM => {
            // Starts from the size chosen before.
            if let Some(p) = selected_plan() {
                s.set_width_text(p.result.0.to_string().into());
                s.set_height_text(p.result.1.to_string().into());
                // Each side of a percentage is rounded by itself.
                follow(win, true);
            }
        }
        "width" | "aspect" => follow(win, true),
        "height" => follow(win, false),
        _ => {}
    }
    update(win);
}

/// With the lock on, the other side follows the one that was typed.
fn follow(win: &MainWindow, width: bool) {
    let s = win.global::<TransformState>();
    let Some((w, h)) = selected_plan().map(|p| p.shown) else {
        return;
    };
    if !s.get_aspect_lock() {
        return;
    }
    let (text, of, to) = if width {
        (s.get_width_text(), w, h)
    } else {
        (s.get_height_text(), h, w)
    };
    let Some(typed) = dimension(&text) else {
        return;
    };
    let other: SharedString = other_side(typed, of, to).to_string().into();
    if width {
        s.set_height_text(other);
    } else {
        s.set_width_text(other);
    }
}

/// Keeps the short side, as files of other shapes do, so that nothing changes for them.
fn follow_selected(win: &MainWindow) {
    let s = win.global::<TransformState>();
    let Some(shown) = selected_plan().map(|p| p.shown) else {
        return;
    };
    if s.get_size() != CUSTOM || !s.get_aspect_lock() {
        return;
    }
    let (Some(w), Some(h)) = (
        dimension(&s.get_width_text()),
        dimension(&s.get_height_text()),
    ) else {
        return;
    };
    if !has_shape((w, h), shown) {
        let short = w.min(h);
        let (w, h) = if shown.0 > shown.1 {
            (other_side(short, shown.1, shown.0), short)
        } else {
            (short, other_side(short, shown.0, shown.1))
        };
        s.set_width_text(w.to_string().into());
        s.set_height_text(h.to_string().into());
    }
}

/// What a crop leaves of the selected picture.
fn left_of(id: u64, method: Method, share: CropShare) -> (u32, u32) {
    inputs::with_infos(|infos| {
        infos.iter().find(|i| i.id == id).map_or((0, 0), |i| {
            plan_input(i, &Change::Crop(share), method).result
        })
    })
}

/// Crops to the chosen shape, once there is a file.
fn apply_shape(win: &MainWindow) {
    let Some(p) = selected_plan() else { return };
    with(|v| v.unshaped = false);
    if let Some(shape) = locked_shape(win) {
        let method = method(win);
        let grip = Grip { x: 0, y: 0 };
        let crop = meet_shape(largest(shape, p.shown), grip, shape, p.shown, |s| {
            left_of(p.input, method, s)
        });
        with(|v| v.crop = crop);
    }
}

/// Width by height in pixels, if a shape is chosen.
fn locked_shape(win: &MainWindow) -> Option<f64> {
    Some(match win.global::<TransformState>().get_shape() {
        FREE => return None,
        ORIGINAL => {
            let (w, h) = selected_plan()?.shown;
            f64::from(w) / f64::from(h)
        }
        2 => 16.0 / 9.0,
        3 => 4.0 / 3.0,
        4 => 1.0,
        _ => 9.0 / 16.0,
    })
}

fn typed(win: &MainWindow, side: usize, text: &str) {
    let s = win.global::<TransformState>();
    with(|v| v.typing = Some(side));
    let Some(p) = selected_plan() else { return };
    let pixels = match text.trim() {
        "" => Some(0),
        text => text.parse::<u32>().ok(),
    };
    let (of, opposite) = match side {
        0 => (p.shown.0, p.crop.right),
        1 => (p.shown.0, p.crop.left),
        2 => (p.shown.1, p.crop.bottom),
        _ => (p.shown.1, p.crop.top),
    };
    let Some(pixels) = pixels.filter(|n| u64::from(*n) + u64::from(opposite) + 2 <= u64::from(of))
    else {
        s.set_bad_side(side as i32);
        return;
    };
    s.set_bad_side(-1);
    s.set_shape(FREE);
    let share = f64::from(pixels) / f64::from(of);
    with(|v| match side {
        0 => v.crop.left = share,
        1 => v.crop.right = share,
        2 => v.crop.top = share,
        _ => v.crop.bottom = share,
    });
}

/// The field shows what is really cut once it is left.
fn side_done(win: &MainWindow) {
    if with(|v| v.typing.take()).is_some() {
        win.global::<TransformState>().set_bad_side(-1);
        show_plans(win);
    }
}

fn dragged(win: &MainWindow, grip: Grip, by: (f64, f64)) {
    let Some(p) = selected_plan() else { return };
    let from = with(|v| v.grabbed);
    let shape = locked_shape(win);
    let mut to = drag(from, grip, by, shape, p.shown);
    let method = method(win);
    let size = |s| left_of(p.input, method, s);
    if (grip.x, grip.y) == (0, 0) {
        to = keep_size(from, to, p.shown, size);
    } else if let Some(shape) = shape {
        to = meet_shape(to, grip, shape, p.shown, size);
    }
    if with(|v| std::mem::replace(&mut v.crop, to)) != to {
        crate::bind::mark_edited(win);
        replan(win);
        let weak = win.as_weak();
        ASK.with(|t| {
            t.start(TimerMode::SingleShot, DEBOUNCE, move || {
                if let Some(win) = weak.upgrade()
                    && win.global::<TransformState>().get_shown()
                {
                    ask(&win);
                }
            });
        });
    }
}

/// The list changed, or another file in it was chosen.
fn listed(win: &MainWindow) {
    let s = win.global::<TransformState>();
    learn_reason(win);
    replan(win);
    if let Some(shown) = selected_plan().map(|p| p.shown) {
        let before = with(|v| v.last_size.replace(shown));
        let same = |(w, h): (u32, u32)| {
            u64::from(w) * u64::from(shown.1) == u64::from(h) * u64::from(shown.0)
        };
        if with(|v| v.unshaped) {
            apply_shape(win);
        } else if !before.is_none_or(same) && s.get_shape() != ORIGINAL {
            // The crop is kept in proportion, so on another shape of picture it is no longer 1:1.
            s.set_shape(FREE);
        }
        follow_selected(win);
        replan(win);
    }
    ask(win);
    show_picture(win);
}

fn forget_picture(win: &MainWindow) {
    PICTURE.with(Timer::stop);
    with(|v| {
        v.pictured = None;
        v.coming = None;
        v.picture = None;
    });
    let s = win.global::<TransformState>();
    s.set_has_picture(false);
    s.set_unreadable(false);
    s.set_picture(Image::default());
}

/// Reads the picture of the selected file: at the playhead if it is the open video, else the first.
fn show_picture(win: &MainWindow) {
    let id = selected_plan().map(|p| p.input);
    if with(|v| v.pictured == id) {
        return;
    }
    forget_picture(win);
    let Some(input) = inputs::infos().into_iter().find(|i| Some(i.id) == id) else {
        return;
    };
    let at = objects::current_frame()
        .filter(|(path, _)| *path == input.path)
        .map_or(0, |(_, ms)| ms);
    let (tx, rx) = channel();
    with(|v| {
        v.pictured = id;
        // Dropping the last one here loses a picture that comes too late.
        v.coming = Some(rx);
    });
    std::thread::spawn(move || {
        let matrix = input.params.video.as_ref().map(|v| v.display.rotation);
        let _ = tx.send(read(&input.path, at, matrix));
    });
    let weak = win.as_weak();
    PICTURE.with(|t| {
        t.start(TimerMode::Repeated, POLL, move || {
            if let Some(win) = weak.upgrade() {
                picture_came(&win);
            }
        });
    });
}

/// Which way a display matrix with a flip needs the picture mirrored once it is turned: by the
/// angle alone, as the reader does it, the rows of the file are upside down.
fn mirror([a, b, c, d]: [i32; 4]) -> Option<bool> {
    let [a, b, c, d] = [a, b, c, d].map(i64::from);
    let sideways = b.abs() > a.abs();
    (a * d < b * c).then_some(sideways)
}

fn read(path: &Path, ms: i64, matrix: Option<[i32; 4]>) -> Option<Capture> {
    let _hold = remote::is_remote(path).then(|| remote::retain(path));
    let picture = capture_at(path, Timestamp::new(ms, Rational::new(1, 1000))).ok()?;
    let picture = smaller(picture);
    Some(match matrix.and_then(mirror) {
        Some(sideways) => picture.mirrored(sideways),
        None => picture,
    })
}

/// By a whole factor, each pixel the mean of those it stands for.
fn smaller(c: Capture) -> Capture {
    let by = (c.width.max(c.height) / LONG_SIDE) as usize;
    let (w, h) = (c.width as usize, c.height as usize);
    if by < 2 || w < by || h < by {
        return c;
    }
    let (to_w, to_h) = (w / by, h / by);
    let mut rgb = Vec::with_capacity(to_w * to_h * 3);
    for y in 0..to_h {
        for x in 0..to_w {
            for channel in 0..3 {
                let sum: usize = (0..by)
                    .flat_map(|dy| (0..by).map(move |dx| (dx, dy)))
                    .map(|(dx, dy)| {
                        usize::from(c.rgb[((y * by + dy) * w + x * by + dx) * 3 + channel])
                    })
                    .sum();
                rgb.push((sum / (by * by)) as u8);
            }
        }
    }
    Capture {
        width: to_w as u32,
        height: to_h as u32,
        rgb,
        ..c
    }
}

fn picture_came(win: &MainWindow) {
    let came = with(|v| v.coming.as_ref().map(Receiver::try_recv));
    let picture = match came {
        Some(Err(TryRecvError::Empty)) => return,
        Some(Ok(picture)) => picture,
        Some(Err(TryRecvError::Disconnected)) | None => None,
    };
    PICTURE.with(Timer::stop);
    win.global::<TransformState>()
        .set_unreadable(picture.is_none());
    with(|v| {
        v.coming = None;
        v.picture = picture;
    });
    draw_picture(win);
}

fn draw_picture(win: &MainWindow) {
    let s = win.global::<TransformState>();
    let degrees = match (s.get_kind(), s.get_turn()) {
        (0, 0) => 270,
        (0, 1) => 180,
        (0, _) => 90,
        _ => 0,
    };
    if let Some(p) = with(|v| v.picture.clone()) {
        let p = p.turned(degrees);
        s.set_picture(Image::from_rgb8(
            SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(&p.rgb, p.width, p.height),
        ));
        s.set_has_picture(true);
    }
}

fn start(win: &MainWindow) {
    if !win.global::<TransformState>().get_can_start() {
        return;
    }
    // Its own id, so that a refusal is told apart from a late preview.
    with(|v| v.request_id += 1);
    let Some(r) = request(win) else { return };
    with(|v| v.waiting = Some(r.request_id));
    show_ready(win);
    send(ToolCommand::Enqueue(r));
}

fn previewed(win: &MainWindow, preview: &ToolPreview) {
    let (current, refused) = with(|v| {
        let refused = v.waiting == Some(preview.request_id);
        if refused {
            v.waiting = None;
        }
        (preview.request_id == v.request_id, refused)
    });
    if !current {
        // Changed while the queue was answering.
        if refused {
            update(win);
        }
        return;
    }
    let s = win.global::<TransformState>();
    let (errors, warnings) = inputs::general_issues(preview);
    s.set_errors(ModelRc::new(VecModel::from(errors)));
    s.set_warnings(ModelRc::new(VecModel::from(warnings)));
    s.set_first_output(inputs::file_name(preview.outputs.first()));
    s.set_last_output(inputs::file_name(preview.outputs.last()));
    with(|v| {
        // What Start does is this, whatever was worked out here.
        v.plans = preview.transforms.clone();
        v.ready = !preview.issues.iter().any(|i| i.blocks);
    });
    show_plans(win);
}

fn set_folder(win: &MainWindow, folder: PathBuf) {
    win.global::<TransformState>()
        .set_folder(folder.display().to_string().into());
    with(|v| v.folder = Some(folder));
    update(win);
}

fn pick_folder() {
    let opening = with(|v| v.opening);
    let _ = slint::spawn_local(async move {
        let Some(picked) = rfd::AsyncFileDialog::new().pick_folder().await else {
            return;
        };
        if let Some(win) = shown()
            && with(|v| v.opening) == opening
        {
            set_folder(&win, picked.path().to_path_buf());
        }
    });
}

pub fn bind(win: &MainWindow, app: &AppHandle) {
    with(|v| {
        *v = View {
            app: Some(app.clone()),
            win: win.as_weak(),
            request_id: FIRST_ID,
            ..View::default()
        }
    });
    let s = win.global::<TransformState>();
    on!(win, s, on_open, |win, kind| open(&win, kind));
    on!(win, s, on_close, |win| close(&win));
    on!(win, s, on_start, |win| start(&win));
    on!(win, s, on_changed, |win, field| edited(&win, &field));
    on!(win, s, on_side_done, |win| side_done(&win));
    on!(win, s, on_grab, |win| {
        // The field that was typed in keeps the focus.
        side_done(&win);
        with(|v| v.grabbed = v.crop);
    });
    on!(win, s, on_drag, |win, x, y, dx, dy| dragged(
        &win,
        Grip { x, y },
        (f64::from(dx), f64::from(dy))
    ));
    on!(win, s, on_drop, |win| ask(&win));
    s.on_pick_folder(pick_folder);
    on!(win, s, on_folder_picked, |win, path| set_folder(
        &win,
        PathBuf::from(path.as_str())
    ));
    inputs::on_change(|| {
        if let Some(win) = shown() {
            listed(&win);
        }
    });
}

pub fn on_event(win: &MainWindow, event: &ToolEvent) {
    if !win.global::<TransformState>().get_shown() {
        return;
    }
    match event {
        ToolEvent::Preview(preview) => previewed(win, preview),
        ToolEvent::Enqueued(_) if with(|v| v.waiting.take()).is_some() => {
            close(win);
            win.global::<JobsState>().invoke_open();
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_that_do_not_fit_are_counted() {
        assert_eq!(few::<&str>(&[]), (String::new(), 0));
        assert_eq!(few(&["a.mp4", "b.mp4"]), ("a.mp4, b.mp4".into(), 0));
        let long = "x".repeat(40);
        assert_eq!(few(&[&long, &long, &long]), (format!("{long}, {long}"), 1));
        let longer = format!("{}.mp4", "x".repeat(200));
        let cut = format!("{}…{}.mp4", "x".repeat(45), "x".repeat(41));
        assert_eq!(few(&[&longer, "b.mp4"]), (cut, 1));
        let wide = "動".repeat(40);
        assert_eq!(few(&[&wide, &wide]), (wide.clone(), 1));
    }

    #[test]
    fn large_pictures_shrink_by_a_whole_factor() {
        let picture = |width: u32, height: u32| Capture {
            pts: Timestamp::new(0, Rational::new(1, 1000)),
            width,
            height,
            rgb: (0..width * height)
                .flat_map(|i| [(i % width / 2 % 200) as u8, 7, 0])
                .collect(),
            tone_mapped: false,
        };
        let c = smaller(picture(2561, 1441));
        assert_eq!((c.width, c.height), (1280, 720));
        assert_eq!(c.rgb.len(), 1280 * 720 * 3);
        assert_eq!(&c.rgb[..6], &[0, 7, 0, 1, 7, 0]);
        let c = smaller(picture(1920, 1080));
        assert_eq!((c.width, c.height), (1920, 1080));
    }
}
