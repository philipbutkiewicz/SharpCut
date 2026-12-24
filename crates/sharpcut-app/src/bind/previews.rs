//! Feeds the preview service from Session events and draws what it has made.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use sharpcut_engine::TIMELINE_BASE;
use sharpcut_engine::cache;
use sharpcut_engine::jobs::JobState;
use sharpcut_engine::player::{ClipSpan, Event};
use sharpcut_engine::previews::{PreviewConfig, PreviewService};
use sharpcut_engine::session::{RecoveryAnswer, SessionEvent, UiCommand};
use sharpcut_engine::settings::Settings;
use sharpcut_engine::tools::ToolEvent;
use sharpcut_media::Timestamp;
use sharpcut_media::thumb::decode_jpeg;
use slint::{
    ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, Timer, TimerMode, VecModel,
};

use super::state;
use super::timeline::{Shown, shown};
use crate::ui_bridge::format_time;
use crate::{FilmTile, MainWindow};

const REDRAW: Duration = Duration::from_millis(100);
const FILM_HEIGHT: f64 = 38.0;
const WAVE_HEIGHT: u32 = 60;
const MAX_WAVE_WIDTH: u32 = 4096;
const MAX_PICTURES: usize = 600;

/// Decoded pictures, keyed by the address of the JPEG they came from, which is kept alive.
type Pictures = HashMap<usize, (Arc<Vec<u8>>, Image)>;

struct Previews {
    service: PreviewService,
    dir: PathBuf,
    limit: u64,
    paths: Vec<PathBuf>,
    track: Option<usize>,
    thumbnails: bool,
    waveform: bool,
    pictures: Pictures,
    aspect: f64,
    hover: Option<f32>,
    drawn: u64,
    /// The player is reading a whole file, or an export is writing.
    indexing: bool,
    exporting: bool,
    /// A queued job is running; it outlives the project.
    job_running: bool,
    /// An open was sent; the session is still looking at the new files.
    opening: bool,
}

thread_local! {
    // UI thread only.
    static PREVIEWS: RefCell<Option<Previews>> = const { RefCell::new(None) };
    static TIMER: Timer = Timer::default();
}

fn with<R>(f: impl FnOnce(&mut Previews) -> R) -> Option<R> {
    PREVIEWS.with(|p| p.borrow_mut().as_mut().map(f))
}

fn config(s: &Settings) -> PreviewConfig {
    let limit = cache::limit_bytes(s.cache_limit_percent, &cache::measure());
    PreviewConfig {
        thumbnails: s.show_thumbnails,
        waveform: s.show_waveform,
        cache_limit: cache::split(limit).1,
    }
}

/// Without this call there are no previews.
pub fn start(win: &MainWindow, dir: PathBuf) {
    let defaults = config(&Settings::default());
    PREVIEWS.with(|p| {
        *p.borrow_mut() = Some(Previews {
            service: PreviewService::new(dir.clone(), defaults),
            dir,
            limit: defaults.cache_limit,
            paths: Vec::new(),
            track: None,
            thumbnails: defaults.thumbnails,
            waveform: defaults.waveform,
            pictures: Pictures::new(),
            aspect: 16.0 / 9.0,
            hover: None,
            drawn: 0,
            indexing: false,
            exporting: false,
            job_running: false,
            opening: false,
        });
    });
    state(win).set_thumbnails_on(defaults.thumbnails);
    state(win).set_waveform_on(defaults.waveform);
    let weak = win.as_weak();
    TIMER.with(|t| {
        t.start(TimerMode::Repeated, REDRAW, move || {
            if let Some(win) = weak.upgrade() {
                refresh(&win);
            }
        });
    });
}

/// Draws if anything new was made since the last drawing.
pub fn refresh(win: &MainWindow) {
    if with(|p| p.service.revision() != p.drawn) == Some(true) {
        draw(win);
    }
}

pub fn stop() {
    TIMER.with(Timer::stop);
    PREVIEWS.with(|p| p.borrow_mut().take());
}

pub(super) fn bind_previews(win: &MainWindow) {
    let weak = win.as_weak();
    state(win).on_timeline_hover(move |fraction, over| {
        let Some(win) = weak.upgrade() else { return };
        with(|p| p.hover = over.then_some(fraction.clamp(0.0, 1.0)));
        draw_hover(&win);
    });
}

pub(super) fn activity() {
    with(|p| p.service.activity());
}

pub(super) fn audio_track(track: usize) {
    with(|p| {
        p.track = Some(track);
        let paths = p.paths.clone();
        p.service.set_files(&paths, p.track);
    });
}

pub(super) fn close() {
    with(|p| {
        p.service.close();
        p.pictures.clear();
        p.hover = None;
        p.indexing = false;
        p.exporting = false;
        p.opening = false;
        p.service.set_hold(p.job_running);
    });
}

fn moves_playhead(cmd: &UiCommand) -> bool {
    use UiCommand::*;
    matches!(
        cmd,
        Seek { .. }
            | Step { .. }
            | PrevCut
            | NextCut
            | GoToStart
            | GoToEnd
            | GoToSegmentStart
            | GoToSegmentEnd
            | GoTo(_)
            | SelectAt(_)
            | SelectSegment(_)
    )
}

fn opens(cmd: &UiCommand) -> bool {
    matches!(
        cmd,
        UiCommand::OpenMedia(_)
            | UiCommand::OpenProject(_)
            | UiCommand::OpenFolder { add: false, .. }
            | UiCommand::Recover(RecoveryAnswer::Restore)
    )
}

/// Makes way before the session starts on a command.
pub(crate) fn sending(cmd: &UiCommand) {
    if moves_playhead(cmd) {
        activity();
    } else if opens(cmd) {
        hold(|p| p.opening = true);
    }
}

/// Where previews go and how much room they have; `None` when there are none.
pub(super) fn cache() -> Option<(PathBuf, u64)> {
    with(|p| (p.dir.clone(), p.limit))
}

pub(super) fn clear_cache() {
    with(|p| p.service.clear_cache());
}

fn hold(change: impl FnOnce(&mut Previews)) {
    with(|p| {
        change(p);
        p.service
            .set_hold(p.indexing || p.exporting || p.job_running || p.opening);
    });
}

fn set_files(spans: &[ClipSpan]) {
    with(|p| {
        // Lets the first frame and any first seek go ahead of the background work.
        p.service.activity();
        let n = spans.len().min(p.paths.len());
        let paths = p.paths[..n].to_vec();
        p.service.set_files(&paths, p.track);
    });
}

pub(super) fn on_event(win: &MainWindow, event: &SessionEvent) {
    match event {
        SessionEvent::SettingsChanged(s) => {
            let c = config(s);
            with(|p| {
                p.limit = c.cache_limit;
                p.thumbnails = c.thumbnails;
                p.waveform = c.waveform;
                p.service.set_config(c);
                state(win).set_thumbnails_on(c.thumbnails);
                state(win).set_waveform_on(c.waveform);
            });
            draw(win);
        }
        SessionEvent::ProjectState(info) => {
            let paths: Vec<PathBuf> = info.clips.iter().map(|c| c.path.clone()).collect();
            // Another timeline, not an added or removed clip: its work stops now.
            let other = with(|p| {
                let n = p.paths.len().min(paths.len());
                let other = p.paths[..n] != paths[..n];
                p.paths = paths;
                p.track = info.audio_track;
                other
            });
            hold(|p| p.opening = false);
            if info.needs_relink || other == Some(true) || info.clips.is_empty() {
                close();
                draw(win);
            }
        }
        SessionEvent::Rejected(_) => hold(|p| p.opening = false),
        SessionEvent::Player(Event::OpenStarted) => {
            close();
            draw(win);
        }
        SessionEvent::Player(Event::Opened(spans) | Event::PlaylistChanged(spans)) => {
            set_files(spans);
            draw(win);
        }
        SessionEvent::Player(Event::Indexing { percent, .. }) => {
            hold(|p| p.indexing = percent.is_some());
        }
        SessionEvent::ExportScanning | SessionEvent::ExportProgress(..) => {
            hold(|p| p.exporting = true);
        }
        SessionEvent::ExportPlan(_) | SessionEvent::ExportDone(..) => {
            hold(|p| p.exporting = false);
        }
        SessionEvent::Tools(ToolEvent::Jobs(jobs)) => {
            let running = jobs.iter().any(|j| j.state == JobState::Running);
            hold(|p| p.job_running = running);
        }
        SessionEvent::Player(Event::Clock { playing, .. }) => {
            with(|p| {
                p.service.set_playing(*playing);
                // Paused and moving means a seek or a step.
                if !*playing {
                    p.service.activity();
                }
            });
            focus();
        }
        SessionEvent::Player(Event::Ended) => {
            with(|p| p.service.set_playing(false));
        }
        _ => {}
    }
}

/// Clip and clip-local time of a timeline time.
fn locate(clips: &[(i64, i64)], at_us: i64) -> Option<(usize, i64)> {
    let i = clips
        .partition_point(|&(offset, _)| offset <= at_us)
        .checked_sub(1)?;
    Some((i, (at_us - clips[i].0).clamp(0, clips[i].1)))
}

fn focus() {
    let shown = shown();
    with(|p| {
        let (from, to) = (shown.start_us, shown.start_us + shown.span_us);
        let view = shown
            .clips
            .iter()
            .enumerate()
            .filter_map(|(i, &(offset, duration))| {
                let a = (from as i64 - offset).max(0);
                let b = (to as i64 - offset).min(duration);
                (a < b).then_some((i, a, b))
            })
            .collect();
        let playhead = locate(&shown.clips, shown.playhead_us).unwrap_or_default();
        p.service.set_focus(view, playhead);
    });
}

pub(super) fn view_changed(win: &MainWindow) {
    focus();
    draw(win);
}

fn picture(pictures: &mut Pictures, jpeg: Arc<Vec<u8>>) -> Option<Image> {
    let key = Arc::as_ptr(&jpeg) as usize;
    if let Some((_, image)) = pictures.get(&key) {
        return Some(image.clone());
    }
    let (w, h, rgba) = decode_jpeg(&jpeg).ok()?;
    let buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba, w, h);
    let image = Image::from_rgba8(buffer);
    if pictures.len() >= MAX_PICTURES {
        pictures.clear();
    }
    pictures.insert(key, (jpeg, image.clone()));
    Some(image)
}

fn film(p: &mut Previews, shown: &Shown) -> (Vec<FilmTile>, f32) {
    if !p.thumbnails || shown.span_us <= 0.0 || shown.width_px <= 0.0 {
        return (Vec::new(), 0.0);
    }
    let tile = FILM_HEIGHT * p.aspect / shown.width_px;
    let count = (1.0 / tile).ceil().min(200.0) as usize;
    let mut tiles = Vec::with_capacity(count);
    for k in 0..count {
        let x = k as f64 * tile;
        let at = shown.start_us + (x + tile / 2.0).min(1.0) * shown.span_us;
        let Some((clip, local)) = locate(&shown.clips, at as i64) else {
            continue;
        };
        let Some(jpeg) = p.service.thumbnail(clip, local) else {
            continue;
        };
        if let Some(image) = picture(&mut p.pictures, jpeg) {
            let size = image.size();
            if size.height > 0 {
                p.aspect = (f64::from(size.width) / f64::from(size.height)).clamp(0.4, 3.0);
            }
            tiles.push(FilmTile {
                x: x as f32,
                picture: image,
            });
        }
    }
    (tiles, tile as f32)
}

/// A white mask of the envelope, one column per physical pixel; the UI colours it.
fn wave(p: &Previews, shown: &Shown, scale: f32) -> Image {
    let width = (shown.width_px * f64::from(scale)).round().max(0.0) as u32;
    let width = width.min(MAX_WAVE_WIDTH);
    if !p.waveform || width == 0 || shown.span_us <= 0.0 {
        return Image::default();
    }
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(width, WAVE_HEIGHT);
    let pixels = buffer.make_mut_slice();
    pixels.fill(Rgba8Pixel::default());
    let column = shown.span_us / f64::from(width);
    let mid = f64::from(WAVE_HEIGHT) / 2.0;
    for x in 0..width {
        let at = (shown.start_us + f64::from(x) * column) as i64;
        let Some((clip, local)) = locate(&shown.clips, at) else {
            continue;
        };
        let Some(peak) = p.service.peak(clip, local, local + column as i64) else {
            continue;
        };
        let top = (mid - f64::from(peak.max) / 127.0 * (mid - 1.0))
            .floor()
            .max(0.0) as u32;
        let bottom = (mid - f64::from(peak.min) / 127.0 * (mid - 1.0)).ceil() as u32;
        for y in top..bottom.max(top + 1).min(WAVE_HEIGHT) {
            pixels[(y * width + x) as usize] = Rgba8Pixel::new(255, 255, 255, 255);
        }
    }
    Image::from_rgba8(buffer)
}

fn draw(win: &MainWindow) {
    let shown = shown();
    let scale = win.window().scale_factor();
    let drawn = with(|p| {
        p.drawn = p.service.revision();
        let (tiles, tile) = film(p, &shown);
        (tiles, tile, wave(p, &shown, scale))
    });
    let Some((tiles, tile, waveform)) = drawn else {
        return;
    };
    let s = state(win);
    s.set_film_tiles(ModelRc::new(VecModel::from(tiles)));
    s.set_film_tile_width(tile);
    s.set_waveform_image(waveform);
    draw_hover(win);
}

fn draw_hover(win: &MainWindow) {
    let shown = shown();
    let hover = with(|p| {
        let fraction = p.hover.filter(|_| p.thumbnails && shown.span_us > 0.0)?;
        let at = (shown.start_us + f64::from(fraction) * shown.span_us) as i64;
        let (clip, local) = locate(&shown.clips, at)?;
        let image = p
            .service
            .thumbnail(clip, local)
            .and_then(|j| picture(&mut p.pictures, j));
        Some((fraction, at, image))
    });
    let Some(hover) = hover else { return };
    let s = state(win);
    s.set_hover_visible(hover.is_some());
    if let Some((fraction, at, image)) = hover {
        s.set_hover_fraction(fraction);
        s.set_hover_time(format_time(Timestamp::new(at, TIMELINE_BASE)).into());
        s.set_hover_has_image(image.is_some());
        s.set_hover_image(image.unwrap_or_default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeks_and_opens_make_way() {
        assert!(moves_playhead(&UiCommand::NextCut));
        assert!(moves_playhead(&UiCommand::Step { forward: true }));
        assert!(!moves_playhead(&UiCommand::TogglePause));
        assert!(opens(&UiCommand::OpenMedia(Vec::new())));
        assert!(!opens(&UiCommand::AddMedia(Vec::new())));
    }
}
