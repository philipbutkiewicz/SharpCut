use std::cell::RefCell;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use sharpcut_engine::audio::{AudioBackend, AudioFeed, AudioSettings, CpalBackend, DeviceInfo};
use sharpcut_engine::cache;
use sharpcut_engine::player::Event;
use sharpcut_engine::session::{ProjectInfo, SessionEvent, UiCommand};
use sharpcut_engine::settings::{
    AdvancedViews, Appearance, ColorScheme, Renderer, Settings, VideoFiltering, VideoScaling,
};
use sharpcut_engine::tools::ToolCommand;
use sharpcut_engine::{MessageKey, PlaybackClock};
use sharpcut_media::{Rational, Timestamp};
use slint::{ComponentHandle, ModelRc, SharedString, Timer, VecModel};

use crate::app::AppHandle;
use crate::language;
use crate::message_text::message_text;
use crate::settings_model::{DialogModel, Texts, VideoTexts, tone};
use crate::{AppState, MainWindow, ObjectsState, Theme, ViewsState};

const TEST_TONE_MILLIS: u32 = 600;
const TEST_CHUNK_FRAMES: usize = 1024;
const TEST_RING: usize = 128;
/// A device the player holds is given up asynchronously.
const TEST_RELEASE: Duration = Duration::from_millis(300);
const TEST_ATTEMPTS: u32 = 20;
const TEST_RETRY: Duration = Duration::from_millis(100);

#[derive(Default)]
struct Ctx {
    app: Option<AppHandle>,
    latest: Settings,
    model: Option<DialogModel>,
    reload: Option<UiCommand>,
    clips: Vec<PathBuf>,
    flow: ReloadFlow,
    generation: u64,
    language_applied: bool,
    running_renderer: Option<Renderer>,
    appending: bool,
    asking_server: bool,
    hold: Option<Hold>,
}

#[derive(Clone)]
struct Hold {
    first: Option<PathBuf>,
    /// A later open or close, failed ones too, means another project.
    replaced: u64,
    /// `None` while a file was arriving: it may have either setting, so switching back cancels nothing.
    from: Option<bool>,
    /// A Reload click waits for appended files; it never waits for a save.
    manual: bool,
    /// An open was in flight, so its project is the one to reopen.
    arriving: bool,
}

fn hold_now(c: &Ctx, manual: bool, arriving: bool) -> Option<Hold> {
    // The first file of a session may still be on its way.
    if !arriving {
        c.reload.as_ref()?;
    }
    Some(Hold {
        first: c.clips.first().cloned(),
        replaced: c.app.as_ref()?.replaced(),
        from: (!arriving).then_some(c.latest.hardware_decode),
        manual,
        arriving,
    })
}

thread_local! {
    static CTX: RefCell<Ctx> = RefCell::new(Ctx::default());
}

fn with<R>(f: impl FnOnce(&mut Ctx) -> R) -> R {
    CTX.with(|c| f(&mut c.borrow_mut()))
}

/// Reopening the clips is the only way the Session offers to apply a decoder setting.
pub fn reload_command(info: &ProjectInfo) -> Option<UiCommand> {
    if let Some(path) = &info.explicit_path {
        return Some(UiCommand::OpenProject(path.clone()));
    }
    let paths: Vec<PathBuf> = info.clips.iter().map(|c| c.path.clone()).collect();
    (!paths.is_empty()).then_some(UiCommand::OpenMedia(paths))
}

pub enum Observed {
    Clock {
        position: Timestamp,
        playing: bool,
    },
    Started,
    Opened,
    OpenFailed,
    /// Sent before the project's `Opened`.
    Project(Vec<PathBuf>),
}

struct Pending {
    at: Option<Timestamp>,
    resume: bool,
    expected: Vec<PathBuf>,
    confirmed: bool,
}

/// The player accepts a Seek once `Opened` arrives, so the GoTo goes out then.
#[derive(Default)]
pub struct ReloadFlow {
    position: Option<Timestamp>,
    playing: bool,
    pending: Option<Pending>,
}

impl ReloadFlow {
    pub fn begin(&mut self, expected: Vec<PathBuf>) {
        self.pending = Some(Pending {
            at: self.position,
            resume: self.playing,
            expected,
            confirmed: false,
        });
    }

    /// Not sent, so a later open of the same clips is not its answer.
    pub fn cancel(&mut self) {
        self.pending = None;
    }

    pub fn observe(&mut self, what: Observed) -> Vec<UiCommand> {
        match what {
            Observed::Clock { position, playing } => {
                if self.pending.is_none() {
                    self.position = Some(position);
                    self.playing = playing;
                }
                Vec::new()
            }
            Observed::Started => {
                // A reload has its position already; any other file starts without one.
                if self.pending.is_none() {
                    self.position = None;
                    self.playing = false;
                }
                Vec::new()
            }
            Observed::OpenFailed => {
                self.pending = None;
                Vec::new()
            }
            Observed::Project(paths) => {
                if let Some(p) = &mut self.pending {
                    if p.expected == paths {
                        p.confirmed = true;
                    } else {
                        self.pending = None;
                    }
                }
                Vec::new()
            }
            Observed::Opened => {
                let Some(p) = self.pending.take().filter(|p| p.confirmed) else {
                    return Vec::new();
                };
                self.position = None;
                self.playing = false;
                let mut cmds = Vec::new();
                if let Some(at) = p.at {
                    cmds.push(UiCommand::GoTo(at));
                    if p.resume {
                        cmds.push(UiCommand::Play);
                    }
                }
                cmds
            }
        }
    }
}

struct TestGuard {
    weak: slint::Weak<MainWindow>,
    result: Option<Result<(), MessageKey>>,
}

impl Drop for TestGuard {
    fn drop(&mut self) {
        let weak = self.weak.clone();
        let result = self.result.take();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(win) = weak.upgrade() else { return };
            win.global::<AppState>().set_settings_test_busy(false);
            with(|c| {
                if let Some(app) = &c.app {
                    app.send(UiCommand::ResumeAudio);
                }
            });
            if let Some(Err(key)) = result {
                super::status::toast(&win, move |_| message_text(&key), true);
            }
        });
    }
}

fn texts(win: &MainWindow) -> Texts {
    let s = win.global::<AppState>();
    Texts {
        system_default: s.get_settings_system_default_text().into(),
        not_connected: s.get_settings_not_connected_text().into(),
        float_depth: s.get_settings_float_depth_text().into(),
    }
}

fn video_texts(win: &MainWindow) -> VideoTexts {
    let s = win.global::<AppState>();
    VideoTexts {
        fit: s.get_settings_fit_text().into(),
        fill: s.get_settings_fill_text().into(),
        original: s.get_settings_original_text().into(),
        stretch: s.get_settings_stretch_text().into(),
        linear: s.get_settings_linear_text().into(),
        nearest: s.get_settings_nearest_text().into(),
        automatic: s.get_settings_automatic_text().into(),
    }
}

fn apply_video(win: &MainWindow, settings: &Settings) {
    let s = win.global::<AppState>();
    s.set_video_fit(match settings.video_scaling {
        VideoScaling::Fit => 0,
        VideoScaling::Fill => 1,
        VideoScaling::Original => 2,
        VideoScaling::Stretch => 3,
    });
    s.set_video_smooth(settings.video_filtering == VideoFiltering::Linear);
}

fn strings(v: Vec<String>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(
        v.into_iter().map(SharedString::from).collect::<Vec<_>>(),
    ))
}

fn refresh(win: &MainWindow) {
    let t = texts(win);
    let vt = video_texts(win);
    let s = win.global::<AppState>();
    with(|c| {
        let Some(m) = &c.model else { return };
        s.set_settings_devices(strings(m.device_labels(&t)));
        s.set_settings_rates(strings(m.rate_labels(&t)));
        s.set_settings_depths(strings(m.depth_labels(&t)));
        s.set_settings_device_index(m.device_index() as i32);
        s.set_settings_rate_index(m.rate_index() as i32);
        s.set_settings_depth_index(m.depth_index() as i32);
        s.set_settings_exclusive_visible(sharpcut_engine::audio::exclusive_supported());
        s.set_settings_exclusive(m.exclusive);
        s.set_settings_hardware_decode(m.hardware_decode);
        s.set_settings_hardware_encode(m.hardware_encode);
        s.set_settings_autosave(m.autosave_project);
        s.set_settings_follow_playhead(m.follow_playhead);
        s.set_settings_check_updates(m.check_updates);
        s.set_settings_wheel_options(strings(m.wheel_step_labels()));
        s.set_settings_wheel_index(m.wheel_step_index() as i32);
        s.set_settings_wheel_reverse(m.wheel_reverse);
        s.set_settings_cache_options(strings(
            m.cache_choices()
                .into_iter()
                .map(|(p, size, held)| s.invoke_cache_label(p as i32, size.into(), held).into())
                .collect(),
        ));
        let folder = m.cache_folder.as_ref().map(|f| f.display().to_string());
        s.set_settings_cache_folder(folder.unwrap_or_default().into());
        s.set_settings_cache_folder_missing(
            m.cache_folder == c.latest.cache_folder && cache::folder_missing(),
        );
        s.set_settings_cache_used(m.cache_used().into());
        s.set_settings_cache_index(m.cache_index() as i32);
        s.set_settings_history_options(strings(DialogModel::history_labels()));
        s.set_settings_history_index(m.history_index() as i32);
        s.set_settings_scaling_options(strings(DialogModel::scaling_labels(&vt)));
        s.set_settings_filter_options(strings(DialogModel::filtering_labels(&vt)));
        s.set_settings_renderer_options(strings(DialogModel::renderer_labels(&vt)));
        s.set_settings_scaling_index(m.scaling_index() as i32);
        s.set_settings_filter_index(m.filtering_index() as i32);
        s.set_settings_renderer_index(m.renderer_index() as i32);
        s.set_settings_restart_needed(c.running_renderer.is_some_and(|r| {
            crate::settings_model::resolved_renderer(m.renderer)
                != crate::settings_model::resolved_renderer(r)
        }));
        s.set_settings_renderer_visible(crate::settings_model::renderer_choice_matters());
        s.set_settings_language_options(strings(DialogModel::language_labels(&t)));
        s.set_settings_language_index(m.language_index() as i32);
        s.set_settings_scheme_index(m.color_scheme_index() as i32);
        s.set_settings_appearance_index(m.appearance_index() as i32);
        s.set_settings_can_reload(c.reload.is_some());
    });
}

fn open_with(win: &MainWindow, devices: Vec<DeviceInfo>) {
    with(|c| {
        let disk = c.model.as_ref().map(|m| m.disk).unwrap_or_default();
        c.model = Some(DialogModel::new(devices, &c.latest).with_disk(disk));
    });
    win.global::<AppState>().set_settings_busy(false);
    refresh(win);
}

fn show(win: &MainWindow) {
    let s = win.global::<AppState>();
    let generation = with(|c| {
        c.generation += 1;
        c.model = Some(DialogModel::new(Vec::new(), &c.latest).with_disk(cache::measure()));
        c.generation
    });
    super::shortcuts_settings::open(win);
    super::settings_export::open(win);
    s.set_settings_tab(0);
    s.set_settings_open(true);
    s.set_settings_busy(true);
    refresh(win);
    let weak = win.as_weak();
    // Device enumeration can be slow or hang on a broken driver.
    thread::spawn(move || {
        let devices = sharpcut_engine::audio::list_devices();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(win) = weak.upgrade() else { return };
            let current = with(|c| c.generation) == generation;
            if current && win.global::<AppState>().get_settings_open() {
                open_with(&win, devices);
            }
        });
    });
}

fn edit(win: &MainWindow, f: impl FnOnce(&mut DialogModel)) {
    with(|c| {
        if let Some(m) = &mut c.model {
            f(m);
        }
    });
    refresh(win);
}

pub fn set_cache_folder(win: &MainWindow, folder: Option<PathBuf>) {
    edit(win, |m| {
        m.disk = cache::measure_for(folder.as_deref());
        m.cache_folder = folder;
    });
}

fn toggle(win: &slint::Weak<MainWindow>, change: impl FnOnce(&mut Settings)) {
    let Some(win) = win.upgrade() else { return };
    with(|c| {
        // So that a second toggle need not wait for the Session's answer.
        change(&mut c.latest);
        apply_panels(&win, &c.latest);
        if let Some(app) = &c.app {
            app.send(UiCommand::UpdateSettings(c.latest.clone()));
        }
    });
}

pub fn set_download_first(win: &slint::Weak<MainWindow>, on: bool) {
    toggle(win, |s| s.download_first = on);
}

fn apply_panels(win: &MainWindow, settings: &Settings) {
    let s = win.global::<AppState>();
    s.set_url_download_first(settings.download_first);
    s.set_segments_collapsed(settings.segments_collapsed);
    s.set_timeline_collapsed(settings.timeline_collapsed);
    s.set_jobs_collapsed(settings.jobs_collapsed);
    let v = win.global::<ViewsState>();
    v.set_detect(settings.advanced.detect);
    v.set_objects(settings.advanced.objects);
    v.set_models(settings.advanced.models);
    v.set_training(settings.advanced.training);
    let o = win.global::<ObjectsState>();
    if o.get_show_boxes() != settings.show_detection_boxes {
        o.set_show_boxes(settings.show_detection_boxes);
        o.invoke_boxes_toggled();
    }
}

fn edits() -> Option<Settings> {
    let keymap = super::shortcuts_settings::edited_overrides();
    let export = super::settings_export::edited();
    with(|c| {
        let mut next = c.model.as_ref()?.apply_to(&c.latest);
        if let Some(keymap) = keymap {
            next.keymap = keymap;
        }
        if let Some(export) = export {
            next.export = export;
        }
        Some(next)
    })
}

fn edited() -> bool {
    edits().is_some_and(|next| with(|c| next != c.latest))
}

fn may_reopen(win: &MainWindow) -> bool {
    let s = win.global::<AppState>();
    !s.get_opening_waiting()
        && !s.get_opening()
        && !super::open_url::server_prompt_open(win)
        && with(|c| {
            !c.appending
                && !c.asking_server
                && !c.app.as_ref().is_some_and(|a| a.unsaved() || a.answering())
        })
}

/// The waiting open was not a held reopen's project, and it uses the setting in force.
pub(super) fn prompt_answered() {
    with(|c| {
        if let Some(h) = &mut c.hold {
            h.arriving = false;
        }
    });
}

pub(super) fn reload_dropped() {
    with(|c| c.flow.cancel());
}

/// True if the project was reopened too, which a new decoder setting needs.
fn apply(win: &MainWindow) -> bool {
    let may_reopen = may_reopen(win);
    let opening = win.global::<AppState>().get_opening_waiting();
    let Some(next) = edits() else { return false };
    let want = next.hardware_decode;
    let redecode = with(|c| {
        let app = c.app.as_ref().filter(|_| next != c.latest)?;
        let redetect = next.hardware_encode != c.latest.hardware_encode;
        let redecode = next.hardware_decode != c.latest.hardware_decode;
        app.send(UiCommand::UpdateSettings(next));
        if redetect {
            app.send(UiCommand::Tools(ToolCommand::DetectEncoders));
        }
        Some(redecode)
    });
    let back = with(|c| {
        let back = c
            .hold
            .as_ref()
            .is_some_and(|h| !h.manual && h.from == Some(want));
        if back {
            c.hold = None;
        }
        back
    });
    if redecode != Some(true) || back {
        return false;
    }
    if may_reopen {
        return reload();
    }
    with(|c| {
        if c.hold.is_none() {
            c.hold = hold_now(c, false, opening || c.asking_server);
        }
    });
    false
}

fn manual_reload() {
    let waits = with(|c| {
        let waits = c.appending && !c.app.as_ref().is_some_and(AppHandle::unsaved);
        if waits && c.hold.is_none() {
            c.hold = hold_now(c, true, false);
        }
        waits
    });
    if !waits {
        reload();
    }
}

pub(super) fn resume_held(win: &MainWindow) {
    let Some(h) = with(|c| c.hold.clone()) else {
        return;
    };
    let current = with(|c| {
        if c.app.as_ref().map(AppHandle::replaced) != Some(h.replaced) {
            return false;
        }
        let first = c.clips.first().cloned();
        if first == h.first {
            return c.reload.is_some() || h.arriving;
        }
        let arrived = h.arriving && c.reload.is_some();
        if arrived {
            c.hold = Some(Hold {
                first,
                arriving: false,
                ..h.clone()
            });
            // The position and play state seen so far were the other file's.
            c.flow = ReloadFlow::default();
        }
        arrived
    });
    if !current {
        return with(|c| c.hold = None);
    }
    if h.manual && with(|c| c.appending) {
        return;
    }
    if may_reopen(win) {
        reload();
    } else if h.manual && with(|c| c.app.as_ref().is_some_and(AppHandle::unsaved)) {
        with(|c| c.hold = None);
    }
}

fn reload() -> bool {
    with(|c| {
        c.hold = None;
        let (Some(app), Some(cmd)) = (&c.app, c.reload.clone()) else {
            return false;
        };
        c.flow.begin(c.clips.clone());
        app.send(cmd);
        true
    })
}

fn close(win: &MainWindow) {
    win.global::<AppState>().set_settings_open(false);
    super::shortcuts_settings::close(win);
    super::settings_export::close();
    with(|c| {
        c.generation += 1;
        c.model = None;
    });
}

fn play_test_tone(settings: AudioSettings, released: bool) -> Result<(), MessageKey> {
    if released {
        // Until the player lets go, the system may name another default device.
        thread::sleep(TEST_RELEASE);
    }
    let mut backend = CpalBackend::new();
    let mut attempt = 1;
    let (mut writer, opened) = loop {
        let (writer, feed) = AudioFeed::new(PlaybackClock::new(), TEST_RING, Box::new(|| {}));
        let opened = backend.open(&settings, feed)?;
        if opened.fallback != Some(MessageKey::AudioExclusiveBusy) || attempt == TEST_ATTEMPTS {
            break (writer, opened);
        }
        attempt += 1;
        backend.close();
        thread::sleep(TEST_RETRY);
    };
    let samples = tone(
        opened.format.sample_rate,
        opened.format.channels,
        TEST_TONE_MILLIS,
    );
    let frames = samples.len() / opened.format.channels.max(1) as usize;
    let step =
        TEST_CHUNK_FRAMES.max(frames.div_ceil(TEST_RING)) * opened.format.channels.max(1) as usize;
    let base = Rational::new(1, 1_000_000);
    for chunk in samples.chunks(step) {
        let _ = writer.push(Timestamp::new(0, base), 0, chunk.to_vec());
    }
    thread::sleep(Duration::from_millis(TEST_TONE_MILLIS as u64 + 250));
    backend.close();
    opened.fallback.map_or(Ok(()), Err)
}

fn test(win: &MainWindow) {
    let Some(settings) = with(|c| c.model.as_ref().map(DialogModel::audio_settings)) else {
        return;
    };
    let s = win.global::<AppState>();
    s.set_settings_test_busy(true);
    // The player may hold the device, under these settings or the stored ones.
    let release = with(|c| {
        let release = settings.exclusive || c.latest.audio.exclusive;
        if let Some(app) = c.app.as_ref().filter(|_| release) {
            app.send(UiCommand::SuspendAudio);
        }
        release
    });
    let weak = win.as_weak();
    thread::spawn(move || {
        let mut guard = TestGuard { weak, result: None };
        guard.result = Some(play_test_tone(settings, release));
    });
}

pub fn bind_settings(win: &MainWindow, app: &AppHandle) {
    with(|c| c.app = Some(app.clone()));

    let s = win.global::<AppState>();
    let w = win.as_weak();
    win.global::<AppState>().on_show_settings(move || {
        if let Some(win) = w.upgrade() {
            show(&win);
        }
    });
    let w = win.as_weak();
    s.on_settings_device_selected(move |i| {
        if let Some(win) = w.upgrade() {
            edit(&win, |m| m.select_device(i.max(0) as usize));
        }
    });
    let w = win.as_weak();
    s.on_settings_rate_selected(move |i| {
        if let Some(win) = w.upgrade() {
            edit(&win, |m| m.select_rate(i.max(0) as usize));
        }
    });
    let w = win.as_weak();
    s.on_settings_depth_selected(move |i| {
        if let Some(win) = w.upgrade() {
            edit(&win, |m| m.select_depth(i.max(0) as usize));
        }
    });
    let w = win.as_weak();
    s.on_settings_exclusive_toggled(move |on| {
        if let Some(win) = w.upgrade() {
            edit(&win, |m| m.set_exclusive(on));
        }
    });
    let w = win.as_weak();
    s.on_settings_language_selected(move |i| {
        if let Some(win) = w.upgrade() {
            edit(&win, |m| m.select_language(i.max(0) as usize));
        }
    });
    let w = win.as_weak();
    s.on_settings_scheme_selected(move |i| {
        if let Some(win) = w.upgrade() {
            edit(&win, |m| m.select_color_scheme(i.max(0) as usize));
        }
    });
    let w = win.as_weak();
    s.on_settings_wheel_selected(move |i| {
        if let Some(win) = w.upgrade() {
            edit(&win, |m| m.select_wheel_step(i.max(0) as usize));
        }
    });
    let w = win.as_weak();
    s.on_settings_appearance_selected(move |i| {
        if let Some(win) = w.upgrade() {
            edit(&win, |m| m.select_appearance(i.max(0) as usize));
        }
    });
    let w = win.as_weak();
    s.on_settings_cache_selected(move |i| {
        if let Some(win) = w.upgrade() {
            edit(&win, |m| m.select_cache(i.max(0) as usize));
        }
    });
    let w = win.as_weak();
    s.on_settings_history_selected(move |i| {
        if let Some(win) = w.upgrade() {
            edit(&win, |m| m.select_history(i.max(0) as usize));
        }
    });
    let w = win.as_weak();
    s.on_settings_cache_pick_folder(move || {
        let w = w.clone();
        let _ = slint::spawn_local(async move {
            let picked = rfd::AsyncFileDialog::new().pick_folder().await;
            if let (Some(win), Some(picked)) = (w.upgrade(), picked) {
                set_cache_folder(&win, Some(picked.path().to_path_buf()));
            }
        });
    });
    let w = win.as_weak();
    s.on_settings_cache_default_folder(move || {
        if let Some(win) = w.upgrade() {
            set_cache_folder(&win, None);
        }
    });
    let w = win.as_weak();
    s.on_settings_clear_cache(move || {
        cache::cleared();
        super::previews::clear_cache();
        with(|c| {
            if let Some(app) = &c.app {
                app.send(UiCommand::ClearCache);
            }
        });
        let w = w.clone();
        Timer::single_shot(Duration::from_millis(500), move || {
            if let Some(win) = w.upgrade() {
                edit(&win, |m| {
                    m.disk = cache::measure_for(m.cache_folder.as_deref())
                });
            }
        });
    });
    let w = win.as_weak();
    s.on_settings_hardware_toggled(move |on| {
        if let Some(win) = w.upgrade() {
            edit(&win, |m| m.hardware_decode = on);
        }
    });
    let w = win.as_weak();
    s.on_settings_hardware_encode_toggled(move |on| {
        if let Some(win) = w.upgrade() {
            edit(&win, |m| m.hardware_encode = on);
        }
    });
    let w = win.as_weak();
    s.on_settings_autosave_toggled(move |on| {
        if let Some(win) = w.upgrade() {
            edit(&win, |m| m.autosave_project = on);
        }
    });
    let w = win.as_weak();
    s.on_settings_wheel_reverse_toggled(move |on| {
        if let Some(win) = w.upgrade() {
            edit(&win, |m| m.wheel_reverse = on);
        }
    });
    let w = win.as_weak();
    s.on_settings_follow_toggled(move |on| {
        if let Some(win) = w.upgrade() {
            edit(&win, |m| m.follow_playhead = on);
        }
    });
    let w = win.as_weak();
    s.on_settings_check_updates_toggled(move |on| {
        if let Some(win) = w.upgrade() {
            edit(&win, |m| m.check_updates = on);
        }
    });
    let w = win.as_weak();
    s.on_settings_scaling_selected(move |i| {
        if let Some(win) = w.upgrade() {
            edit(&win, |m| m.select_scaling(i.max(0) as usize));
        }
    });
    let w = win.as_weak();
    s.on_settings_filter_selected(move |i| {
        if let Some(win) = w.upgrade() {
            edit(&win, |m| m.select_filtering(i.max(0) as usize));
        }
    });
    let w = win.as_weak();
    s.on_settings_renderer_selected(move |i| {
        if let Some(win) = w.upgrade() {
            edit(&win, |m| m.select_renderer(i.max(0) as usize));
        }
    });
    let w = win.as_weak();
    s.on_toggle_segments(move || toggle(&w, |s| s.segments_collapsed ^= true));
    let w = win.as_weak();
    s.on_toggle_timeline(move || toggle(&w, |s| s.timeline_collapsed ^= true));
    let w = win.as_weak();
    s.on_toggle_jobs(move || toggle(&w, |s| s.jobs_collapsed ^= true));
    let w = win.as_weak();
    win.global::<ViewsState>().on_changed(move || {
        let Some(win) = w.upgrade() else { return };
        let v = win.global::<ViewsState>();
        let advanced = AdvancedViews {
            detect: v.get_detect(),
            objects: v.get_objects(),
            models: v.get_models(),
            training: v.get_training(),
        };
        toggle(&w, |s| s.advanced = advanced);
    });
    let w = win.as_weak();
    s.on_toggle_thumbnails(move || toggle(&w, |s| s.show_thumbnails ^= true));
    let w = win.as_weak();
    s.on_toggle_waveform(move || toggle(&w, |s| s.show_waveform ^= true));
    let w = win.as_weak();
    s.on_toggle_boxes(move || toggle(&w, |s| s.show_detection_boxes ^= true));
    let w = win.as_weak();
    s.on_settings_apply(move || {
        if let Some(win) = w.upgrade() {
            apply(&win);
        }
    });
    s.on_settings_edited(edited);
    let w = win.as_weak();
    s.on_settings_ok(move || {
        if let Some(win) = w.upgrade() {
            apply(&win);
            close(&win);
        }
    });
    let w = win.as_weak();
    s.on_settings_cancel(move || {
        if let Some(win) = w.upgrade() {
            close(&win);
        }
    });
    let w = win.as_weak();
    s.on_settings_test(move || {
        if let Some(win) = w.upgrade() {
            test(&win);
        }
    });
    let w = win.as_weak();
    s.on_settings_reload(move || {
        if let Some(win) = w.upgrade()
            && !apply(&win)
        {
            manual_reload();
        }
    });
}

fn apply_language(win: &MainWindow, settings: &Settings) {
    let next = language::effective(settings);
    if next != crate::message_text::language() || !with(|c| c.language_applied) {
        language::apply(next);
        with(|c| c.language_applied = true);
        refresh(win);
        super::retranslate(win);
    }
    win.global::<AppState>()
        .set_ui_font_family(next.ui_font_family().into());
}

/// Only open and relink keys: other rejections say nothing about a reload.
fn opens_rejected(key: &sharpcut_engine::MessageKey) -> bool {
    use sharpcut_engine::MessageKey as K;
    matches!(
        key,
        K::PlayerOpenFailed
            | K::PlayerNoVideo
            | K::SessionProjectUnreadable
            | K::SessionProjectNewer { save: false }
            | K::MediaOpen
            | K::MediaNotFound
            | K::MediaNoPermission
            | K::MediaUnrecognized
    )
}

pub fn on_event(win: &MainWindow, event: &SessionEvent) {
    observe(win, event);
    if !matches!(event, SessionEvent::Player(Event::Clock { .. })) {
        resume_held(win);
    }
}

fn observe(win: &MainWindow, event: &SessionEvent) {
    if matches!(
        event,
        SessionEvent::RemoteOpening(_)
            | SessionEvent::Opening(true)
            | SessionEvent::Rejected(_)
            | SessionEvent::SaveAsNeeded(_)
    ) && let Some(app) = with(|c| c.app.clone())
    {
        app.answer_heard();
    }
    let observed = match event {
        SessionEvent::SettingsChanged(s) => {
            with(|c| {
                c.latest = s.clone();
                c.running_renderer
                    .get_or_insert(crate::settings_model::effective_renderer(s.renderer));
            });
            apply_video(win, s);
            apply_panels(win, s);
            win.global::<AppState>()
                .set_hardware_decode(s.hardware_decode);
            apply_language(win, s);
            win.global::<Theme>().set_scheme(match s.color_scheme {
                ColorScheme::Red => 0,
                ColorScheme::BlueGreen => 1,
            });
            win.global::<Theme>().set_appearance(match s.appearance {
                Appearance::System => 0,
                Appearance::Light => 1,
                Appearance::Dark => 2,
            });
            crate::appearance::sync(win);
            // Keep the dialog's edits; only the base they merge onto moved.
            return;
        }
        SessionEvent::Appending(on) => return with(|c| c.appending = *on),
        SessionEvent::RemoteOpening(on) => return with(|c| c.asking_server = *on),
        SessionEvent::ProjectState(info) => {
            let cmd = reload_command(info);
            win.global::<AppState>()
                .set_settings_can_reload(cmd.is_some());
            let paths = info.clips.iter().map(|c| c.path.clone()).collect();
            with(|c| {
                c.reload = cmd;
                c.clips = info.clips.iter().map(|c| c.path.clone()).collect();
            });
            Observed::Project(paths)
        }
        SessionEvent::Player(Event::Clock { position, playing }) => Observed::Clock {
            position: *position,
            playing: *playing,
        },
        SessionEvent::Player(Event::OpenStarted) => Observed::Started,
        SessionEvent::Player(Event::Opened(_)) => Observed::Opened,
        SessionEvent::Player(Event::Error(_)) => Observed::OpenFailed,
        SessionEvent::Rejected(key) if opens_rejected(key) => Observed::OpenFailed,
        _ => return,
    };
    with(|c| {
        let cmds = c.flow.observe(observed);
        if let Some(app) = &c.app {
            for cmd in cmds {
                app.send(cmd);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use sharpcut_engine::ClipId;
    use sharpcut_engine::audio::{BitDepth, DeviceFormat, NullBackend};
    use sharpcut_engine::player::{PresentedFrame, VideoSink};
    use sharpcut_engine::project::MediaRef;
    use slint::Model;

    use super::*;
    use crate::app::AppDirs;

    struct NoSink;
    impl VideoSink for NoSink {
        fn present(&self, _frame: PresentedFrame) {}
    }

    fn dev(name: &str, rates: &[u32], depths: &[BitDepth]) -> DeviceInfo {
        DeviceInfo {
            name: name.into(),
            is_default: name == "Speakers",
            current: None,
            formats: rates
                .iter()
                .flat_map(|&rate| {
                    depths
                        .iter()
                        .map(move |&depth| DeviceFormat { rate, depth })
                })
                .collect(),
        }
    }

    fn media(path: &str) -> MediaRef {
        MediaRef {
            id: ClipId(0),
            path: path.into(),
            size: 0,
            mtime_unix_ms: 0,
            duration: None,
        }
    }

    #[test]
    fn reload_reopens_the_project_or_the_clips() {
        let mut info = ProjectInfo {
            explicit_path: None,
            clips: vec![media("/a.mp4"), media("/b.mp4")],
            needs_relink: false,
            audio_track: None,
            working_folder: None,
        };
        match reload_command(&info) {
            Some(UiCommand::OpenMedia(p)) => assert_eq!(p.len(), 2),
            other => panic!("{other:?}"),
        }
        info.explicit_path = Some("/p.sharpcut".into());
        assert!(matches!(
            reload_command(&info),
            Some(UiCommand::OpenProject(_))
        ));
        info.explicit_path = None;
        info.clips.clear();
        assert!(reload_command(&info).is_none());
    }

    #[test]
    fn a_refused_newer_project_ends_the_wait_for_it() {
        use sharpcut_engine::MessageKey;
        assert!(opens_rejected(&MessageKey::SessionProjectNewer {
            save: false
        }));
    }

    #[test]
    fn apply_sends_the_edited_settings_through_the_session() {
        i_slint_backend_testing::init_no_event_loop();
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let app = AppHandle::start(
            AppDirs {
                config: dir.path().join("config"),
                data: dir.path().join("data"),
            },
            Arc::new(NoSink),
            Box::new(NullBackend::new()),
            Box::new(move |e| {
                if let SessionEvent::SettingsChanged(s) = e {
                    let _ = tx.lock().unwrap().send(s);
                }
            }),
        );
        let first = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let win = MainWindow::new().unwrap();
        bind_settings(&win, &app);
        on_event(&win, &SessionEvent::SettingsChanged(first));

        win.global::<AppState>().invoke_show_settings();
        assert!(win.global::<AppState>().get_settings_open());
        assert!(win.global::<AppState>().get_settings_busy());
        open_with(
            &win,
            vec![
                dev("Speakers", &[44_100, 48_000], &[BitDepth::I16]),
                dev("DAC", &[48_000, 96_000], &[BitDepth::I24]),
            ],
        );
        let s = win.global::<AppState>();
        assert!(!s.get_settings_busy());
        assert_eq!(s.get_settings_devices().row_count(), 3);
        assert_eq!(
            s.get_settings_devices().row_data(0).unwrap(),
            "System default"
        );

        s.invoke_settings_hardware_toggled(false);
        s.invoke_settings_device_selected(2);
        assert!(!s.get_settings_exclusive());
        assert_eq!(s.get_settings_rates().row_count(), 1);
        s.invoke_settings_exclusive_toggled(true);
        s.invoke_settings_rate_selected(2);
        s.invoke_settings_ok();
        assert!(!s.get_settings_open());

        let got = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(!got.hardware_decode);
        assert_eq!(
            got.audio,
            AudioSettings {
                device: Some("DAC".into()),
                sample_rate: Some(96_000),
                bit_depth: None,
                exclusive: true,
            }
        );
        app.shutdown();
    }

    #[test]
    fn cancel_sends_nothing() {
        i_slint_backend_testing::init_no_event_loop();
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let app = AppHandle::start(
            AppDirs {
                config: dir.path().join("config"),
                data: dir.path().join("data"),
            },
            Arc::new(NoSink),
            Box::new(NullBackend::new()),
            Box::new(move |e| {
                if let SessionEvent::SettingsChanged(s) = e {
                    let _ = tx.lock().unwrap().send(s);
                }
            }),
        );
        let first = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let win = MainWindow::new().unwrap();
        bind_settings(&win, &app);
        on_event(&win, &SessionEvent::SettingsChanged(first));
        win.global::<AppState>().invoke_show_settings();
        open_with(&win, vec![dev("DAC", &[48_000], &[BitDepth::I24])]);
        let s = win.global::<AppState>();
        s.invoke_settings_device_selected(1);
        s.invoke_settings_hardware_toggled(false);
        s.invoke_settings_cancel();
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
        app.shutdown();
    }

    /// Nothing is applied here: that would move the user's own cache.
    #[test]
    fn the_cache_folder_is_an_edit_like_any_other() {
        let f = fixture();
        f.win.global::<AppState>().invoke_show_settings();
        open_with(&f.win, Vec::new());
        let s = f.win.global::<AppState>();
        assert!(!edited() && s.get_settings_cache_folder().is_empty());
        set_cache_folder(&f.win, Some(f._dir.path().to_path_buf()));
        assert_eq!(
            s.get_settings_cache_folder(),
            f._dir.path().display().to_string()
        );
        assert!(edited() && !s.get_settings_cache_folder_missing());
        s.invoke_settings_cache_default_folder();
        assert!(!edited() && s.get_settings_cache_folder().is_empty());
        s.invoke_settings_cancel();
        f.app.shutdown();
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        rx: mpsc::Receiver<Settings>,
        app: AppHandle,
        win: MainWindow,
    }

    fn fixture() -> Fixture {
        i_slint_backend_testing::init_no_event_loop();
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let app = AppHandle::start(
            AppDirs {
                config: dir.path().join("config"),
                data: dir.path().join("data"),
            },
            Arc::new(NoSink),
            Box::new(NullBackend::new()),
            Box::new(move |e| {
                if let SessionEvent::SettingsChanged(s) = e {
                    let _ = tx.lock().unwrap().send(s);
                }
            }),
        );
        let first = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let win = MainWindow::new().unwrap();
        bind_settings(&win, &app);
        on_event(&win, &SessionEvent::SettingsChanged(first));
        Fixture {
            _dir: dir,
            rx,
            app,
            win,
        }
    }

    fn press(win: &MainWindow, key: &str) {
        let text: SharedString = key.into();
        win.window()
            .dispatch_event(slint::platform::WindowEvent::KeyPressed { text: text.clone() });
        win.window()
            .dispatch_event(slint::platform::WindowEvent::KeyReleased { text });
    }

    fn open_dialog(f: &Fixture) {
        f.win.show().unwrap();
        f.win.global::<AppState>().invoke_show_settings();
        slint::platform::update_timers_and_animations();
        open_with(&f.win, vec![dev("DAC", &[48_000], &[BitDepth::I24])]);
    }

    #[test]
    fn a_remapped_shortcut_is_listed_and_stored_on_ok() {
        use crate::shortcuts::action_index;
        let f = fixture();
        super::super::shortcuts_settings::bind(&f.win);
        open_dialog(&f);
        let k = f.win.global::<crate::ShortcutsState>();
        assert!(k.get_rows().row_count() > 10);
        k.invoke_change(action_index("insert-cut").unwrap() as i32);
        k.invoke_captured("k".into(), false, false, false, false);
        f.win.global::<AppState>().invoke_settings_ok();
        let got = f.rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(got.keymap.get("insert-cut").map(String::as_str), Some("K"));
        f.app.shutdown();
    }

    #[test]
    fn a_settings_event_mid_edit_keeps_the_edit_and_merges_the_new_base() {
        let f = fixture();
        open_dialog(&f);
        let a = f.win.global::<AppState>();
        a.invoke_settings_hardware_toggled(false);
        let changed = Settings {
            window: Some((1000, 700)),
            ..Settings::default()
        };
        on_event(&f.win, &SessionEvent::SettingsChanged(changed));
        assert!(!a.get_settings_hardware_decode());
        a.invoke_settings_apply();
        let got = f.rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(!got.hardware_decode);
        assert_eq!(got.window, Some((1000, 700)));
        f.app.shutdown();
    }

    #[test]
    fn ok_and_apply_without_edits_send_nothing() {
        let f = fixture();
        open_dialog(&f);
        let a = f.win.global::<AppState>();
        a.invoke_settings_apply();
        a.invoke_settings_ok();
        assert!(f.rx.recv_timeout(Duration::from_millis(300)).is_err());
        f.app.shutdown();
    }

    #[test]
    fn modal_flag_follows_the_dialog() {
        let f = fixture();
        let a = f.win.global::<AppState>();
        assert!(!a.get_modal_open());
        open_dialog(&f);
        assert!(a.get_modal_open());
        a.invoke_settings_cancel();
        assert!(!a.get_modal_open());
        f.app.shutdown();
    }

    fn pass() {
        for _ in 0..3 {
            i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(110));
        }
    }

    fn apply_enabled(win: &MainWindow) -> bool {
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(win, "Apply")
            .next()
            .and_then(|b| b.accessible_enabled())
            .unwrap()
    }

    #[test]
    fn escape_asks_before_discarding_edits() {
        let f = fixture();
        open_dialog(&f);
        let a = f.win.global::<AppState>();
        pass();
        assert!(!apply_enabled(&f.win));
        a.invoke_settings_hardware_toggled(false);
        pass();
        assert!(apply_enabled(&f.win));
        press(&f.win, "\u{1b}");
        pass();
        assert!(a.get_discard_question());
        assert!(a.get_settings_open());
        press(&f.win, "\u{1b}");
        pass();
        assert!(!a.get_discard_question());
        assert!(a.get_settings_open());
        press(&f.win, "\u{1b}");
        pass();
        let discard =
            i_slint_backend_testing::ElementHandle::find_by_accessible_label(&f.win, "Discard")
                .next()
                .unwrap();
        discard.invoke_accessible_default_action();
        pass();
        assert!(!a.get_settings_open());
        assert!(f.rx.recv_timeout(Duration::from_millis(300)).is_err());
        f.app.shutdown();
    }

    #[test]
    fn escape_closes_unedited_settings_at_once() {
        let f = fixture();
        open_dialog(&f);
        press(&f.win, "\u{1b}");
        assert!(!f.win.global::<AppState>().get_settings_open());
        f.app.shutdown();
    }

    #[test]
    fn switching_hardware_encoding_redetects_encoders() {
        let f = fixture();
        let sent: Arc<Mutex<Vec<UiCommand>>> = Arc::default();
        let log = sent.clone();
        f.app.set_tap(move |c| log.lock().unwrap().push(c.clone()));
        open_dialog(&f);
        let a = f.win.global::<AppState>();
        assert!(a.get_settings_hardware_encode());
        a.invoke_settings_hardware_encode_toggled(false);
        a.invoke_settings_ok();
        let sent = sent.lock().unwrap();
        let at = sent
            .iter()
            .position(|c| matches!(c, UiCommand::UpdateSettings(s) if !s.hardware_encode))
            .expect("no settings sent");
        assert!(matches!(
            sent.get(at + 1),
            Some(UiCommand::Tools(ToolCommand::DetectEncoders))
        ));
        f.app.shutdown();
    }

    #[test]
    fn other_edits_do_not_redetect_encoders() {
        let f = fixture();
        let sent: Arc<Mutex<Vec<UiCommand>>> = Arc::default();
        let log = sent.clone();
        f.app.set_tap(move |c| log.lock().unwrap().push(c.clone()));
        open_dialog(&f);
        let a = f.win.global::<AppState>();
        a.invoke_settings_hardware_toggled(false);
        a.invoke_settings_ok();
        assert!(
            !sent
                .lock()
                .unwrap()
                .iter()
                .any(|c| matches!(c, UiCommand::Tools(_)))
        );
        f.app.shutdown();
    }

    #[test]
    fn a_new_decoder_setting_reopens_the_open_media_once() {
        let f = fixture();
        let sent: Arc<Mutex<Vec<UiCommand>>> = Arc::default();
        let log = sent.clone();
        f.app.set_tap(move |c| log.lock().unwrap().push(c.clone()));
        on_event(
            &f.win,
            &SessionEvent::ProjectState(ProjectInfo {
                explicit_path: None,
                clips: vec![media("/v/a.mp4")],
                needs_relink: false,
                audio_track: None,
                working_folder: None,
            }),
        );
        let reopens = || {
            let sent = sent.lock().unwrap();
            sent.iter()
                .filter(|c| matches!(c, UiCommand::OpenMedia(_)))
                .count()
        };
        let a = f.win.global::<AppState>();

        open_dialog(&f);
        a.invoke_settings_hardware_encode_toggled(false);
        a.invoke_settings_ok();
        assert_eq!(reopens(), 0, "encoding needs no reopen");

        open_dialog(&f);
        a.invoke_settings_hardware_toggled(false);
        a.invoke_settings_reload();
        assert_eq!(reopens(), 1);
        f.app.shutdown();
    }

    fn with_one_clip(f: &Fixture) -> Arc<Mutex<Vec<UiCommand>>> {
        let sent: Arc<Mutex<Vec<UiCommand>>> = Arc::default();
        let log = sent.clone();
        f.app.set_tap(move |c| log.lock().unwrap().push(c.clone()));
        on_event(
            &f.win,
            &SessionEvent::ProjectState(ProjectInfo {
                explicit_path: None,
                clips: vec![media("/v/a.mp4")],
                needs_relink: false,
                audio_track: None,
                working_folder: None,
            }),
        );
        sent
    }

    fn opened_again(sent: &Mutex<Vec<UiCommand>>) -> bool {
        sent.lock()
            .unwrap()
            .iter()
            .any(|c| matches!(c, UiCommand::OpenMedia(_)))
    }

    fn switch_decoder_and_ok(f: &Fixture) {
        open_dialog(f);
        let a = f.win.global::<AppState>();
        a.invoke_settings_hardware_toggled(!a.get_settings_hardware_decode());
        a.invoke_settings_ok();
    }

    #[test]
    fn ok_does_not_reopen_a_project_with_unsaved_changes() {
        let f = fixture();
        let sent = with_one_clip(&f);
        f.app.set_unsaved(true);
        switch_decoder_and_ok(&f);
        assert!(!opened_again(&sent));
        f.app.shutdown();
    }

    #[test]
    fn ok_does_not_reopen_while_files_are_being_opened_or_appended() {
        let f = fixture();
        let sent = with_one_clip(&f);
        let a = f.win.global::<AppState>();

        on_event(&f.win, &SessionEvent::Appending(true));
        switch_decoder_and_ok(&f);
        assert_eq!(reopens(&sent), 0, "appending");
        on_event(&f.win, &SessionEvent::Appending(false));
        assert_eq!(reopens(&sent), 1);

        on_event(&f.win, &SessionEvent::RemoteOpening(true));
        switch_decoder_and_ok(&f);
        assert_eq!(reopens(&sent), 1, "asking a server");
        on_event(&f.win, &SessionEvent::RemoteOpening(false));
        assert_eq!(reopens(&sent), 2);

        open_dialog(&f);
        a.set_opening_waiting(true);
        a.invoke_settings_hardware_toggled(!a.get_settings_hardware_decode());
        a.invoke_settings_apply();
        assert_eq!(reopens(&sent), 2, "opening");
        a.set_opening_waiting(false);
        on_event(
            &f.win,
            &SessionEvent::Player(Event::Error(MessageKey::PlayerOpenFailed)),
        );
        assert_eq!(reopens(&sent), 3);

        switch_decoder_and_ok(&f);
        assert_eq!(reopens(&sent), 4);
        f.app.shutdown();
    }

    fn reopens(sent: &Mutex<Vec<UiCommand>>) -> usize {
        sent.lock()
            .unwrap()
            .iter()
            .filter(|c| matches!(c, UiCommand::OpenMedia(_)))
            .count()
    }

    #[test]
    fn a_blocked_decoder_reopen_runs_when_files_stop_arriving() {
        let f = fixture();
        let sent = with_one_clip(&f);
        on_event(&f.win, &SessionEvent::Appending(true));
        switch_decoder_and_ok(&f);
        assert_eq!(reopens(&sent), 0);
        on_event(&f.win, &SessionEvent::Appending(false));
        assert_eq!(reopens(&sent), 1);
        on_event(&f.win, &SessionEvent::Appending(false));
        assert_eq!(reopens(&sent), 1, "only once");
        f.app.shutdown();
    }

    #[test]
    fn a_blocked_decoder_reopen_runs_when_the_server_answers() {
        let f = fixture();
        let sent = with_one_clip(&f);
        on_event(&f.win, &SessionEvent::RemoteOpening(true));
        switch_decoder_and_ok(&f);
        assert_eq!(reopens(&sent), 0);
        on_event(&f.win, &SessionEvent::RemoteOpening(false));
        assert_eq!(reopens(&sent), 1);
        f.app.shutdown();
    }

    #[test]
    fn a_blocked_decoder_reopen_runs_when_the_opening_ends() {
        let f = fixture();
        let sent = with_one_clip(&f);
        let a = f.win.global::<AppState>();
        a.set_opening_waiting(true);
        switch_decoder_and_ok(&f);
        assert_eq!(reopens(&sent), 0);
        a.set_opening_waiting(false);
        on_event(
            &f.win,
            &SessionEvent::Player(Event::Error(MessageKey::PlayerOpenFailed)),
        );
        assert_eq!(reopens(&sent), 1);
        f.app.shutdown();
    }

    #[test]
    fn unsaved_changes_are_never_discarded_by_the_held_reopen() {
        let f = fixture();
        let sent = with_one_clip(&f);
        f.app.set_unsaved(true);
        switch_decoder_and_ok(&f);
        on_event(&f.win, &SessionEvent::Appending(false));
        assert_eq!(reopens(&sent), 0, "still unsaved");
        f.app.set_unsaved(false);
        on_event(&f.win, &SessionEvent::Unsaved(false));
        assert_eq!(reopens(&sent), 1, "saved");
        f.app.shutdown();
    }

    #[test]
    fn a_closed_project_drops_the_held_reopen() {
        let f = fixture();
        let sent = with_one_clip(&f);
        on_event(&f.win, &SessionEvent::Appending(true));
        switch_decoder_and_ok(&f);
        on_event(
            &f.win,
            &SessionEvent::ProjectState(ProjectInfo {
                explicit_path: None,
                clips: Vec::new(),
                needs_relink: false,
                audio_track: None,
                working_folder: None,
            }),
        );
        on_event(&f.win, &SessionEvent::Appending(false));
        assert_eq!(reopens(&sent), 0);
        f.app.shutdown();
    }

    #[test]
    fn reload_waits_for_files_still_being_appended() {
        let f = fixture();
        let sent = with_one_clip(&f);
        on_event(&f.win, &SessionEvent::Appending(true));
        open_dialog(&f);
        f.win.global::<AppState>().invoke_settings_reload();
        assert_eq!(reopens(&sent), 0);
        on_event(&f.win, &SessionEvent::Appending(false));
        assert_eq!(reopens(&sent), 1);
        f.app.shutdown();
    }

    fn project_state(path: Option<&str>) -> SessionEvent {
        SessionEvent::ProjectState(ProjectInfo {
            explicit_path: None,
            clips: path.map(media).into_iter().collect(),
            needs_relink: false,
            audio_track: None,
            working_folder: None,
        })
    }

    #[test]
    fn an_open_sent_after_the_hold_wins_even_when_unsaved_clears_first() {
        let f = fixture();
        let sent = with_one_clip(&f);
        f.app.set_unsaved(true);
        switch_decoder_and_ok(&f);
        f.app
            .deliver(UiCommand::OpenMedia(vec!["/v/b.mp4".into()]), true);
        let before = reopens(&sent);
        f.app.set_unsaved(false);
        on_event(&f.win, &SessionEvent::Unsaved(false));
        assert_eq!(reopens(&sent), before, "the old project is not reopened");
        f.app.shutdown();
    }

    #[test]
    fn a_closed_project_is_not_reopened_after_save() {
        let f = fixture();
        let sent = with_one_clip(&f);
        f.app.set_unsaved(true);
        switch_decoder_and_ok(&f);
        f.app.deliver(UiCommand::Close, true);
        f.app.set_unsaved(false);
        on_event(&f.win, &SessionEvent::Unsaved(false));
        assert_eq!(reopens(&sent), 0);
        f.app.shutdown();
    }

    #[test]
    fn opening_another_file_during_the_hold_does_not_reopen_it() {
        let f = fixture();
        let sent = with_one_clip(&f);
        on_event(&f.win, &SessionEvent::Appending(true));
        switch_decoder_and_ok(&f);
        on_event(&f.win, &project_state(Some("/v/b.mp4")));
        on_event(&f.win, &SessionEvent::Appending(false));
        assert_eq!(reopens(&sent), 0);
        f.app.shutdown();
    }

    fn delivered(win: &MainWindow, event: SessionEvent) {
        super::super::open_url::on_event(win, &event);
        on_event(win, &event);
    }

    fn server_asked(f: &Fixture) -> Arc<Mutex<Vec<UiCommand>>> {
        super::super::open_url::bind_open_url(&f.win, &f.app);
        let sent = with_one_clip(f);
        f.app.deliver(
            UiCommand::OpenUrl {
                url: "http://host/b.mp4".into(),
                credentials: None,
                add: false,
                download: false,
            },
            false,
        );
        delivered(&f.win, SessionEvent::RemoteOpening(true));
        sent
    }

    fn login_wanted(win: &MainWindow) {
        delivered(
            win,
            SessionEvent::RemoteLogin {
                url: "http://host/b.mp4".into(),
                failed: false,
            },
        );
        delivered(win, SessionEvent::RemoteOpening(false));
    }

    fn answer_login(f: &Fixture, sent: &Mutex<Vec<UiCommand>>) {
        let a = f.win.global::<AppState>();
        a.set_url_user("u".into());
        a.invoke_url_submit(false);
        assert!(matches!(
            sent.lock().unwrap().last(),
            Some(UiCommand::OpenUrl {
                credentials: Some(_),
                ..
            })
        ));
        delivered(&f.win, SessionEvent::RemoteOpening(true));
        delivered(&f.win, project_state(Some("http://host/b.mp4")));
        delivered(&f.win, SessionEvent::RemoteOpening(false));
        delivered(&f.win, SessionEvent::Player(Event::Opened(Vec::new())));
    }

    #[test]
    fn a_decoder_change_before_the_server_wants_a_login_keeps_the_prompt() {
        let f = fixture();
        let sent = server_asked(&f);
        switch_decoder_and_ok(&f);
        login_wanted(&f.win);
        assert_eq!(reopens(&sent), 0, "the old project is not reopened");
        assert!(f.win.global::<AppState>().get_url_dialog_open());
        answer_login(&f, &sent);
        assert_eq!(reopens(&sent), 0, "the file opened with the new setting");
        f.app.shutdown();
    }

    #[test]
    fn a_decoder_change_at_the_login_prompt_keeps_the_prompt() {
        let f = fixture();
        let sent = server_asked(&f);
        login_wanted(&f.win);
        switch_decoder_and_ok(&f);
        delivered(&f.win, SessionEvent::Unsaved(false));
        assert_eq!(reopens(&sent), 0, "the old project is not reopened");
        assert!(f.win.global::<AppState>().get_url_dialog_open());
        answer_login(&f, &sent);
        assert_eq!(reopens(&sent), 0, "the file opened with the new setting");
        f.app.shutdown();
    }

    fn login_answered(add: bool, download: bool) -> (Fixture, Arc<Mutex<Vec<UiCommand>>>) {
        let f = fixture();
        let sent = server_asked(&f);
        login_wanted(&f.win);
        switch_decoder_and_ok(&f);
        let a = f.win.global::<AppState>();
        a.set_url_user("u".into());
        a.set_url_download_first(download);
        a.invoke_url_submit(add);
        (f, sent)
    }

    fn wrong_again(win: &MainWindow) {
        delivered(win, SessionEvent::RemoteOpening(true));
        delivered(
            win,
            SessionEvent::RemoteLogin {
                url: "http://host/b.mp4".into(),
                failed: true,
            },
        );
        delivered(win, SessionEvent::RemoteOpening(false));
    }

    #[test]
    fn a_decoder_change_survives_a_wrong_password_and_a_cancel() {
        let (f, sent) = login_answered(false, false);
        wrong_again(&f.win);
        assert_eq!(reopens(&sent), 0);
        assert!(f.win.global::<AppState>().get_url_dialog_open());
        f.win.global::<AppState>().invoke_url_cancel();
        assert_eq!(opened_media(&sent), [PathBuf::from("/v/a.mp4")]);
        f.app.shutdown();
    }

    #[test]
    fn a_decoder_change_survives_an_answered_login_that_opens_nothing() {
        let (f, sent) = login_answered(false, false);
        delivered(&f.win, SessionEvent::RemoteOpening(true));
        delivered(
            &f.win,
            SessionEvent::Rejected(MessageKey::RemoteUnreachable),
        );
        assert_eq!(reopens(&sent), 0, "still asking");
        delivered(&f.win, SessionEvent::RemoteOpening(false));
        assert_eq!(opened_media(&sent), [PathBuf::from("/v/a.mp4")]);
        f.app.shutdown();
    }

    #[test]
    fn a_decoder_change_survives_a_cancel_on_the_connecting_card() {
        let (f, sent) = login_answered(false, false);
        delivered(&f.win, SessionEvent::RemoteOpening(true));
        f.win.global::<AppState>().invoke_url_cancel();
        assert_eq!(reopens(&sent), 0);
        delivered(&f.win, SessionEvent::RemoteOpening(false));
        assert_eq!(opened_media(&sent), [PathBuf::from("/v/a.mp4")]);
        f.app.shutdown();
    }

    fn login_that_adds(add: bool) {
        let (f, sent) = login_answered(add, false);
        delivered(&f.win, SessionEvent::RemoteOpening(true));
        delivered(
            &f.win,
            SessionEvent::ProjectState(ProjectInfo {
                explicit_path: None,
                clips: vec![media("/v/a.mp4"), media("http://host/b.mp4")],
                needs_relink: false,
                audio_track: None,
                working_folder: None,
            }),
        );
        delivered(&f.win, SessionEvent::RemoteOpening(false));
        assert_eq!(opened_media(&sent), [PathBuf::from("/v/a.mp4")]);
        f.app.shutdown();
    }

    #[test]
    fn a_decoder_change_survives_a_login_that_adds_with_the_add_button() {
        login_that_adds(true);
    }

    #[test]
    fn a_decoder_change_survives_a_login_that_adds_with_the_open_button() {
        login_that_adds(false);
    }

    #[test]
    fn a_decoder_change_survives_a_login_answered_with_a_download() {
        let (f, sent) = login_answered(false, true);
        assert_eq!(reopens(&sent), 0);
        delivered(&f.win, SessionEvent::RemoteOpening(false));
        assert_eq!(opened_media(&sent), [PathBuf::from("/v/a.mp4")]);
        f.app.shutdown();
    }

    #[test]
    fn nothing_is_reopened_before_the_session_has_the_login() {
        let (f, sent) = login_answered(false, false);
        delivered(&f.win, SessionEvent::Unsaved(false));
        delivered(&f.win, SessionEvent::Appending(false));
        assert_eq!(reopens(&sent), 0);
        f.app.shutdown();
    }

    #[test]
    fn a_login_sent_after_saving_keeps_the_decoder_change() {
        let f = fixture();
        let sent = server_asked(&f);
        login_wanted(&f.win);
        switch_decoder_and_ok(&f);
        f.app.set_ask(|| {});
        f.app.set_unsaved(true);
        let a = f.win.global::<AppState>();
        a.set_url_user("u".into());
        a.invoke_url_submit(false);
        let answer = f.app.take_held().expect("asked about unsaved changes");
        f.app.deliver(answer, true);
        f.app.set_unsaved(false);
        delivered(&f.win, SessionEvent::Unsaved(false));
        assert_eq!(reopens(&sent), 0, "the login is on its way");
        delivered(&f.win, SessionEvent::RemoteOpening(true));
        delivered(
            &f.win,
            SessionEvent::Rejected(MessageKey::RemoteUnreachable),
        );
        delivered(&f.win, SessionEvent::RemoteOpening(false));
        assert_eq!(opened_media(&sent), [PathBuf::from("/v/a.mp4")]);
        f.app.shutdown();
    }

    fn cancelled_login_reopens(at_prompt: bool) {
        let f = fixture();
        let sent = server_asked(&f);
        if at_prompt {
            login_wanted(&f.win);
            switch_decoder_and_ok(&f);
        } else {
            switch_decoder_and_ok(&f);
            login_wanted(&f.win);
        }
        assert_eq!(reopens(&sent), 0);
        f.win.global::<AppState>().invoke_url_cancel();
        assert_eq!(opened_media(&sent), [PathBuf::from("/v/a.mp4")]);
        f.app.shutdown();
    }

    #[test]
    fn a_login_cancelled_after_a_change_at_the_prompt_reopens_the_project() {
        cancelled_login_reopens(true);
    }

    #[test]
    fn a_login_cancelled_after_a_change_before_the_prompt_reopens_the_project() {
        cancelled_login_reopens(false);
    }

    #[test]
    fn the_url_dialog_opened_by_hand_does_not_hold_a_reopen() {
        let f = fixture();
        let sent = server_asked(&f);
        login_wanted(&f.win);
        let a = f.win.global::<AppState>();
        a.invoke_url_cancel();
        a.invoke_open_url();
        switch_decoder_and_ok(&f);
        assert_eq!(reopens(&sent), 1);
        f.app.shutdown();
    }

    fn opened_media(sent: &Mutex<Vec<UiCommand>>) -> Vec<PathBuf> {
        sent.lock()
            .unwrap()
            .iter()
            .filter_map(|c| match c {
                UiCommand::OpenMedia(p) => p.first().cloned(),
                _ => None,
            })
            .collect()
    }

    fn player_opened(win: &MainWindow) {
        on_event(win, &SessionEvent::Player(Event::Opened(Vec::new())));
    }

    #[test]
    fn a_decoder_change_during_another_open_reopens_the_project_that_arrives() {
        let f = fixture();
        let sent = with_one_clip(&f);
        let a = f.win.global::<AppState>();
        on_event(
            &f.win,
            &SessionEvent::Player(Event::Clock {
                position: Timestamp::new(5_000_000, Rational::new(1, 1_000_000)),
                playing: false,
            }),
        );
        f.app
            .deliver(UiCommand::OpenMedia(vec!["/v/b.mp4".into()]), false);
        a.set_opening_waiting(true);
        switch_decoder_and_ok(&f);
        on_event(&f.win, &project_state(Some("/v/b.mp4")));
        started(&f.win);
        assert_eq!(reopens(&sent), 1, "only the user's own open so far");
        a.set_opening_waiting(false);
        player_opened(&f.win);
        assert_eq!(
            opened_media(&sent),
            [PathBuf::from("/v/b.mp4"), PathBuf::from("/v/b.mp4")]
        );
        on_event(&f.win, &project_state(Some("/v/b.mp4")));
        player_opened(&f.win);
        assert_eq!(reopens(&sent), 2, "only once");
        assert!(
            !sent
                .lock()
                .unwrap()
                .iter()
                .any(|c| matches!(c, UiCommand::GoTo(_))),
            "the position belonged to the other file"
        );
        f.app.shutdown();
    }

    #[test]
    fn a_decoder_change_while_a_server_is_asked_reopens_what_it_answers_with() {
        let f = fixture();
        let sent = with_one_clip(&f);
        let a = f.win.global::<AppState>();
        f.app.deliver(
            UiCommand::OpenUrl {
                url: "http://host/b.mp4".into(),
                credentials: None,
                add: false,
                download: false,
            },
            false,
        );
        on_event(&f.win, &SessionEvent::RemoteOpening(true));
        switch_decoder_and_ok(&f);
        a.set_opening_waiting(true);
        on_event(&f.win, &project_state(Some("http://host/b.mp4")));
        on_event(&f.win, &SessionEvent::RemoteOpening(false));
        assert_eq!(reopens(&sent), 0, "still opening");
        a.set_opening_waiting(false);
        player_opened(&f.win);
        assert_eq!(opened_media(&sent), [PathBuf::from("http://host/b.mp4")]);
        f.app.shutdown();
    }

    #[test]
    fn a_decoder_change_while_the_first_file_opens_reopens_it() {
        let f = fixture();
        let sent: Arc<Mutex<Vec<UiCommand>>> = Arc::default();
        let log = sent.clone();
        f.app.set_tap(move |c| log.lock().unwrap().push(c.clone()));
        let a = f.win.global::<AppState>();
        f.app
            .deliver(UiCommand::OpenMedia(vec!["/v/b.mp4".into()]), false);
        a.set_opening_waiting(true);
        switch_decoder_and_ok(&f);
        on_event(&f.win, &project_state(Some("/v/b.mp4")));
        a.set_opening_waiting(false);
        player_opened(&f.win);
        assert_eq!(reopens(&sent), 2);
        f.app.shutdown();
    }

    fn started(win: &MainWindow) {
        on_event(win, &SessionEvent::Player(Event::OpenStarted));
    }

    fn playing_at_five(win: &MainWindow) {
        on_event(
            win,
            &SessionEvent::Player(Event::Clock {
                position: Timestamp::new(5_000_000, Rational::new(1, 1_000_000)),
                playing: true,
            }),
        );
    }

    fn reopened(win: &MainWindow, path: &str) {
        on_event(win, &project_state(Some(path)));
        started(win);
        player_opened(win);
    }

    fn restored(sent: &Mutex<Vec<UiCommand>>) -> Vec<String> {
        sent.lock()
            .unwrap()
            .iter()
            .filter(|c| matches!(c, UiCommand::GoTo(_) | UiCommand::Play))
            .map(|c| format!("{c:?}"))
            .collect()
    }

    #[test]
    fn an_arriving_project_with_the_same_first_clip_starts_at_its_own_beginning() {
        let f = fixture();
        let sent = with_one_clip(&f);
        let a = f.win.global::<AppState>();
        playing_at_five(&f.win);
        f.app
            .deliver(UiCommand::OpenMedia(vec!["/v/a.mp4".into()]), false);
        a.set_opening_waiting(true);
        switch_decoder_and_ok(&f);
        on_event(&f.win, &project_state(Some("/v/a.mp4")));
        started(&f.win);
        a.set_opening_waiting(false);
        player_opened(&f.win);
        assert_eq!(reopens(&sent), 2);
        reopened(&f.win, "/v/a.mp4");
        assert_eq!(restored(&sent), Vec::<String>::new());
        f.app.shutdown();
    }

    #[test]
    fn a_project_that_arrived_before_the_change_does_not_get_the_old_position() {
        let f = fixture();
        let sent = with_one_clip(&f);
        let a = f.win.global::<AppState>();
        playing_at_five(&f.win);
        f.app
            .deliver(UiCommand::OpenMedia(vec!["/v/b.mp4".into()]), false);
        a.set_opening_waiting(true);
        on_event(&f.win, &project_state(Some("/v/b.mp4")));
        started(&f.win);
        switch_decoder_and_ok(&f);
        a.set_opening_waiting(false);
        player_opened(&f.win);
        assert_eq!(reopens(&sent), 2);
        reopened(&f.win, "/v/b.mp4");
        assert_eq!(restored(&sent), Vec::<String>::new());
        f.app.shutdown();
    }

    #[test]
    fn a_failed_open_reopens_the_old_file_where_it_was() {
        let f = fixture();
        let sent = with_one_clip(&f);
        let a = f.win.global::<AppState>();
        playing_at_five(&f.win);
        f.app
            .deliver(UiCommand::OpenMedia(vec!["/v/b.mp4".into()]), false);
        a.set_opening_waiting(true);
        switch_decoder_and_ok(&f);
        on_event(
            &f.win,
            &SessionEvent::Rejected(MessageKey::MediaUnrecognized),
        );
        a.set_opening_waiting(false);
        on_event(&f.win, &SessionEvent::Opening(false));
        assert_eq!(opened_media(&sent)[1..], [PathBuf::from("/v/a.mp4")]);
        reopened(&f.win, "/v/a.mp4");
        let restored = restored(&sent);
        assert!(restored[0].starts_with("GoTo") && restored[1] == "Play");
        f.app.shutdown();
    }

    #[test]
    fn switching_back_while_the_new_file_opens_still_applies_the_setting() {
        let f = fixture();
        let sent = with_one_clip(&f);
        let a = f.win.global::<AppState>();
        f.app
            .deliver(UiCommand::OpenMedia(vec!["/v/b.mp4".into()]), false);
        on_event(&f.win, &SessionEvent::RemoteOpening(true));
        switch_decoder_and_ok(&f);
        a.set_opening_waiting(true);
        on_event(&f.win, &project_state(Some("/v/b.mp4")));
        on_event(&f.win, &SessionEvent::RemoteOpening(false));
        started(&f.win);
        let mut now = with(|c| c.latest.clone());
        now.hardware_decode = !now.hardware_decode;
        on_event(&f.win, &SessionEvent::SettingsChanged(now));
        switch_decoder_and_ok(&f);
        a.set_opening_waiting(false);
        player_opened(&f.win);
        assert_eq!(opened_media(&sent)[1..], [PathBuf::from("/v/b.mp4")]);
        f.app.shutdown();
    }

    #[test]
    fn files_added_to_the_project_during_the_hold_keep_it() {
        let f = fixture();
        let sent = with_one_clip(&f);
        on_event(&f.win, &SessionEvent::Appending(true));
        switch_decoder_and_ok(&f);
        on_event(
            &f.win,
            &SessionEvent::ProjectState(ProjectInfo {
                explicit_path: None,
                clips: vec![media("/v/a.mp4"), media("/v/b.mp4")],
                needs_relink: false,
                audio_track: None,
                working_folder: None,
            }),
        );
        on_event(&f.win, &SessionEvent::Appending(false));
        assert_eq!(reopens(&sent), 1);
        f.app.shutdown();
    }

    #[test]
    fn reload_with_unsaved_changes_while_appending_asks_and_holds_nothing() {
        let f = fixture();
        let sent = with_one_clip(&f);
        f.app.set_unsaved(true);
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let a = asked.clone();
        f.app.set_ask(move || {
            a.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        });
        on_event(&f.win, &SessionEvent::Appending(true));
        open_dialog(&f);
        f.win.global::<AppState>().invoke_settings_reload();
        assert_eq!(
            asked.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the question is shown"
        );
        assert!(!with(|c| c.hold.is_some()));
        f.app.set_unsaved(false);
        on_event(&f.win, &SessionEvent::Appending(false));
        on_event(&f.win, &SessionEvent::Unsaved(false));
        assert_eq!(reopens(&sent), 0);
        f.app.shutdown();
    }

    #[test]
    fn a_manual_reload_hold_is_dropped_when_changes_appear_meanwhile() {
        let f = fixture();
        let sent = with_one_clip(&f);
        on_event(&f.win, &SessionEvent::Appending(true));
        open_dialog(&f);
        f.win.global::<AppState>().invoke_settings_reload();
        f.app.set_unsaved(true);
        on_event(&f.win, &SessionEvent::Appending(false));
        on_event(&f.win, &SessionEvent::Unsaved(false));
        assert_eq!(reopens(&sent), 0);
        assert!(!with(|c| c.hold.is_some()));
        f.app.shutdown();
    }

    #[test]
    fn a_cancelled_unrelated_question_keeps_the_decoder_hold() {
        let f = fixture();
        let sent = with_one_clip(&f);
        f.app.set_unsaved(true);
        switch_decoder_and_ok(&f);
        reload_dropped();
        assert!(with(|c| c.hold.is_some()));
        f.app.set_unsaved(false);
        on_event(&f.win, &SessionEvent::Unsaved(false));
        assert_eq!(reopens(&sent), 1);
        f.app.shutdown();
    }

    #[test]
    fn a_manual_hold_outlives_an_opening_that_ends_after_the_append() {
        let f = fixture();
        let sent = with_one_clip(&f);
        let a = f.win.global::<AppState>();
        on_event(&f.win, &SessionEvent::Appending(true));
        open_dialog(&f);
        a.invoke_settings_reload();
        a.set_opening_waiting(true);
        on_event(&f.win, &SessionEvent::Appending(false));
        assert_eq!(reopens(&sent), 0);
        assert!(with(|c| c.hold.is_some()));
        a.set_opening_waiting(false);
        on_event(
            &f.win,
            &SessionEvent::Player(Event::Error(MessageKey::PlayerOpenFailed)),
        );
        assert_eq!(reopens(&sent), 1);
        f.app.shutdown();
    }

    #[test]
    fn switching_the_decoder_back_cancels_the_hold() {
        let f = fixture();
        let sent = with_one_clip(&f);
        on_event(&f.win, &SessionEvent::Appending(true));
        switch_decoder_and_ok(&f);
        assert!(with(|c| c.hold.is_some()));
        let mut now = with(|c| c.latest.clone());
        now.hardware_decode = !now.hardware_decode;
        on_event(&f.win, &SessionEvent::SettingsChanged(now));
        switch_decoder_and_ok(&f);
        assert!(with(|c| c.hold.is_none()));
        on_event(&f.win, &SessionEvent::Appending(false));
        assert_eq!(reopens(&sent), 0);
        f.app.shutdown();
    }

    #[test]
    fn a_cancelled_reload_leaves_nothing_pending() {
        let f = fixture();
        crate::bind::project::bind_project(&f.win, &f.app);
        let sent = with_one_clip(&f);
        f.app.set_unsaved(true);
        f.app.set_ask(|| {});
        open_dialog(&f);
        let a = f.win.global::<AppState>();
        a.invoke_settings_reload();
        assert!(with(|c| c.flow.pending.is_some()));
        a.invoke_save_answer(0);
        assert!(!opened_again(&sent));
        assert!(with(|c| c.flow.pending.is_none()));
        f.app.shutdown();
    }

    #[test]
    fn enter_confirms_and_sends_the_edit() {
        let f = fixture();
        open_dialog(&f);
        let a = f.win.global::<AppState>();
        a.invoke_settings_hardware_toggled(false);
        press(&f.win, "\n");
        assert!(!a.get_settings_open());
        let got = f.rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(!got.hardware_decode);
        f.app.shutdown();
    }

    #[test]
    fn keys_do_not_reach_the_app_shortcuts_while_open() {
        let f = fixture();
        let plays = Rc::new(Cell::new(0));
        let p = plays.clone();
        let a = f.win.global::<AppState>();
        a.on_play_pause(move || p.set(p.get() + 1));
        open_dialog(&f);
        press(&f.win, " ");
        press(&f.win, "p");
        assert_eq!(plays.get(), 0);
        assert!(a.get_settings_open());
        f.app.shutdown();
    }

    #[test]
    fn every_new_setting_reaches_the_session_on_ok() {
        let f = fixture();
        open_dialog(&f);
        let a = f.win.global::<AppState>();
        assert!(a.get_settings_autosave());
        assert_eq!(a.get_settings_scaling_options().row_count(), 4);
        assert_eq!(a.get_settings_filter_options().row_count(), 2);
        a.invoke_settings_autosave_toggled(false);
        assert!(!a.get_settings_follow_playhead());
        a.invoke_settings_follow_toggled(true);
        assert!(a.get_settings_check_updates());
        a.invoke_settings_check_updates_toggled(false);
        a.invoke_settings_scaling_selected(1);
        a.invoke_settings_filter_selected(1);
        // A platform may offer Automatic only.
        let renderers = crate::settings_model::renderers();
        a.invoke_settings_renderer_selected(renderers.len() as i32 - 1);
        assert_eq!(a.get_settings_scaling_index(), 1);
        a.invoke_settings_ok();
        let got = f.rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(!got.autosave_project);
        assert!(got.select_cut_under_playhead);
        assert!(!got.check_for_updates);
        assert_eq!(got.video_scaling, VideoScaling::Fill);
        assert_eq!(got.video_filtering, VideoFiltering::Nearest);
        assert_eq!(got.renderer, renderers[renderers.len() - 1]);
        f.app.shutdown();
    }

    #[test]
    fn view_toggles_are_stored_without_the_dialog() {
        let f = fixture();
        let a = f.win.global::<AppState>();
        assert!(a.get_jobs_collapsed());
        a.invoke_toggle_segments();
        a.invoke_toggle_timeline();
        a.invoke_toggle_jobs();
        assert!(a.get_segments_collapsed() && a.get_timeline_collapsed());
        assert!(!a.get_jobs_collapsed());
        a.invoke_toggle_thumbnails();
        a.invoke_toggle_waveform();
        a.invoke_toggle_segments();
        assert!(!a.get_segments_collapsed());
        let next = || f.rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let mut got = next();
        for _ in 1..6 {
            got = next();
        }
        assert!(!got.segments_collapsed && got.timeline_collapsed && !got.jobs_collapsed);
        assert!(!got.show_thumbnails && !got.show_waveform);
        f.app.shutdown();
    }

    #[test]
    fn detection_boxes_are_toggled_and_stored() {
        let f = fixture();
        let a = f.win.global::<AppState>();
        let boxes = f.win.global::<crate::ObjectsState>();
        assert!(boxes.get_show_boxes());
        a.invoke_toggle_boxes();
        assert!(!boxes.get_show_boxes());
        let got = f.rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(!got.show_detection_boxes);
        a.invoke_toggle_boxes();
        assert!(boxes.get_show_boxes());
        f.app.shutdown();
    }

    #[test]
    fn the_color_scheme_applies_live_to_the_theme_and_cancel_keeps_it() {
        let f = fixture();
        let t = f.win.global::<Theme>();
        let a = f.win.global::<AppState>();
        assert_eq!(t.get_scheme(), 0);
        let red = t.get_accent();
        let blue_green = || Settings {
            color_scheme: ColorScheme::BlueGreen,
            ..Settings::default()
        };
        on_event(&f.win, &SessionEvent::SettingsChanged(blue_green()));
        assert_eq!(t.get_scheme(), 1);
        assert_ne!(t.get_accent(), red);
        open_dialog(&f);
        assert_eq!(a.get_settings_scheme_index(), 1);
        a.invoke_settings_scheme_selected(0);
        a.invoke_settings_cancel();
        assert_eq!(t.get_scheme(), 1);
        on_event(&f.win, &SessionEvent::SettingsChanged(Settings::default()));
        assert_eq!(t.get_accent(), red);
        f.app.shutdown();
    }

    #[test]
    fn appearance_applies_live_follows_the_system_and_cancel_keeps_it() {
        let f = fixture();
        let t = f.win.global::<Theme>();
        let a = f.win.global::<AppState>();
        let set = |appearance| {
            let s = Settings {
                appearance,
                ..Settings::default()
            };
            on_event(&f.win, &SessionEvent::SettingsChanged(s));
        };
        t.set_os(1);
        assert!(!t.get_dark());
        let light_bg = t.get_bg_1();
        t.set_os(2);
        assert!(t.get_dark());
        assert_ne!(t.get_bg_1(), light_bg);

        set(Appearance::Light);
        assert!(!t.get_dark());
        assert_eq!(t.get_bg_1(), light_bg);
        assert!(t.get_os_dark());

        open_dialog(&f);
        assert_eq!(a.get_settings_appearance_index(), 1);
        a.invoke_settings_appearance_selected(2);
        a.invoke_settings_cancel();
        assert!(!t.get_dark());
        assert!(f.rx.recv_timeout(Duration::from_millis(300)).is_err());

        open_dialog(&f);
        assert_eq!(a.get_settings_appearance_index(), 1);
        a.invoke_settings_appearance_selected(2);
        a.invoke_settings_apply();
        let got = f.rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(got.appearance, Appearance::Dark);
        on_event(&f.win, &SessionEvent::SettingsChanged(got));
        t.set_os(1);
        assert!(t.get_dark());
        set(Appearance::System);
        assert!(!t.get_dark());
        f.app.shutdown();
    }

    #[test]
    fn video_settings_drive_the_player_area_live() {
        let f = fixture();
        let a = f.win.global::<AppState>();
        for (scaling, fit) in [
            (VideoScaling::Fit, 0),
            (VideoScaling::Fill, 1),
            (VideoScaling::Original, 2),
            (VideoScaling::Stretch, 3),
        ] {
            let s = Settings {
                video_scaling: scaling,
                video_filtering: VideoFiltering::Nearest,
                ..Settings::default()
            };
            on_event(&f.win, &SessionEvent::SettingsChanged(s));
            assert_eq!(a.get_video_fit(), fit);
            assert!(!a.get_video_smooth());
        }
        f.app.shutdown();
    }

    #[test]
    fn restart_hint_shows_only_when_the_resolved_backend_differs_and_the_row_is_hidden_when_it_cannot()
     {
        let f = fixture();
        open_dialog(&f);
        let a = f.win.global::<AppState>();
        assert!(!a.get_settings_restart_needed());
        if crate::settings_model::renderers().len() > 1 {
            a.invoke_settings_renderer_selected(1);
            assert!(!a.get_settings_restart_needed());
            a.invoke_settings_renderer_selected(0);
            assert!(!a.get_settings_restart_needed());
        }
        assert!(!a.get_settings_renderer_visible());
        f.app.shutdown();
    }

    #[test]
    fn exclusive_mode_and_its_formats_are_offered_only_where_a_driver_exists() {
        let f = fixture();
        open_dialog(&f);
        assert_eq!(
            f.win.global::<AppState>().get_settings_exclusive_visible(),
            cfg!(any(target_os = "macos", windows))
        );
        f.app.shutdown();
    }

    fn rebind_insert_cut_to_k(f: &Fixture) {
        crate::bind::shortcuts_settings::bind(&f.win);
        use crate::shortcuts::action_index;
        let k = f.win.global::<crate::ShortcutsState>();
        k.invoke_change(action_index("insert-cut").unwrap() as i32);
        k.invoke_captured("k".into(), false, false, false, false);
    }

    fn cut_presses(f: &Fixture) -> Rc<Cell<u32>> {
        let n = Rc::new(Cell::new(0));
        let h = n.clone();
        f.win
            .global::<AppState>()
            .on_insert_cut(move || h.set(h.get() + 1));
        n
    }

    #[test]
    fn the_shortcuts_tab_has_rows_and_apply_persists_a_remap_that_dispatches() {
        let f = fixture();
        crate::bind::bind_keys(&f.win);
        let cuts = cut_presses(&f);
        open_dialog(&f);
        let k = f.win.global::<crate::ShortcutsState>();
        assert_eq!(k.get_rows().row_count(), crate::shortcuts::ACTIONS.len());
        rebind_insert_cut_to_k(&f);
        f.win.global::<AppState>().invoke_settings_apply();
        let got = f.rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(got.keymap.get("insert-cut").map(String::as_str), Some("K"));
        crate::bind::menu::on_event(&f.win, &SessionEvent::SettingsChanged(got));
        f.win.global::<AppState>().invoke_settings_cancel();
        press(&f.win, "i");
        assert_eq!(cuts.get(), 0);
        press(&f.win, "k");
        assert_eq!(cuts.get(), 1);
        f.app.shutdown();
    }

    #[test]
    fn cancel_discards_a_shortcut_edit() {
        let f = fixture();
        crate::bind::bind_keys(&f.win);
        let cuts = cut_presses(&f);
        open_dialog(&f);
        rebind_insert_cut_to_k(&f);
        f.win.global::<AppState>().invoke_settings_cancel();
        assert!(f.rx.recv_timeout(Duration::from_millis(300)).is_err());
        press(&f.win, "i");
        assert_eq!(cuts.get(), 1);
        open_dialog(&f);
        let rows = f.win.global::<crate::ShortcutsState>().get_rows();
        let row = rows.iter().find(|r| r.action == "insert-cut").unwrap();
        assert_eq!(row.keys, "I");
        f.app.shutdown();
    }

    fn export_tab(f: &Fixture) {
        use crate::bind::settings_export;
        settings_export::bind_settings_export(&f.win);
        let stored = SessionEvent::SettingsChanged(Settings::default());
        settings_export::on_event(&f.win, &stored);
        open_dialog(f);
        let a = f.win.global::<AppState>();
        a.set_settings_export_cut_mode(1);
        a.invoke_settings_export_changed();
    }

    fn export_edit_is_stored_by(button: fn(&AppState<'_>)) {
        let f = fixture();
        export_tab(&f);
        assert!(f.rx.recv_timeout(Duration::from_millis(300)).is_err());
        button(&f.win.global::<AppState>());
        let got = f.rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(got.export.cut_mode, sharpcut_media::export::CutMode::Exact);
        f.app.shutdown();
    }

    #[test]
    fn export_edits_are_stored_on_apply() {
        export_edit_is_stored_by(|a| a.invoke_settings_apply());
    }

    #[test]
    fn export_edits_are_stored_on_ok() {
        export_edit_is_stored_by(|a| a.invoke_settings_ok());
    }

    #[test]
    fn cancel_discards_an_export_edit() {
        let f = fixture();
        export_tab(&f);
        let a = f.win.global::<AppState>();
        a.invoke_settings_cancel();
        open_dialog(&f);
        assert_eq!(a.get_settings_export_cut_mode(), 0);
        a.invoke_settings_ok();
        assert!(f.rx.recv_timeout(Duration::from_millis(300)).is_err());
        f.app.shutdown();
    }

    fn tab_label_click(f: &Fixture, label: &str) {
        use i_slint_backend_testing::ElementHandle;
        let hit = ElementHandle::find_by_accessible_label(&f.win, label)
            .find(|e| e.size().width > 0.0)
            .unwrap_or_else(|| panic!("no tab {label}"));
        hit.invoke_accessible_default_action();
    }

    #[test]
    fn tabs_switch_by_click_and_ctrl_tab() {
        let f = fixture();
        open_dialog(&f);
        let a = f.win.global::<AppState>();
        assert_eq!(a.get_settings_tab(), 0);
        tab_label_click(&f, "Audio");
        assert_eq!(a.get_settings_tab(), 2);
        tab_label_click(&f, "Video");
        assert_eq!(a.get_settings_tab(), 1);
        f.win
            .window()
            .dispatch_event(slint::platform::WindowEvent::KeyPressed {
                text: slint::platform::Key::Control.into(),
            });
        press(&f.win, "\t");
        assert_eq!(a.get_settings_tab(), 2);
        f.win
            .window()
            .dispatch_event(slint::platform::WindowEvent::KeyReleased {
                text: slint::platform::Key::Control.into(),
            });
        f.app.shutdown();
    }

    #[test]
    fn reopening_starts_on_the_first_tab_and_cancel_discards_every_tab() {
        let f = fixture();
        open_dialog(&f);
        let a = f.win.global::<AppState>();
        a.set_settings_tab(3);
        a.invoke_settings_autosave_toggled(false);
        a.invoke_settings_scaling_selected(3);
        a.invoke_settings_filter_selected(1);
        a.invoke_settings_renderer_selected(0);
        a.invoke_settings_device_selected(1);
        a.invoke_settings_language_selected(2);
        a.invoke_settings_cancel();
        assert!(f.rx.recv_timeout(Duration::from_millis(300)).is_err());
        open_dialog(&f);
        assert_eq!(a.get_settings_tab(), 0);
        assert!(a.get_settings_autosave());
        assert_eq!(a.get_settings_scaling_index(), 0);
        assert_eq!(a.get_settings_filter_index(), 0);
        assert_eq!(a.get_settings_language_index(), 0);
        assert_eq!(a.get_settings_device_index(), 0);
        f.app.shutdown();
    }

    fn project(p: &str) -> Observed {
        Observed::Project(vec![p.into()])
    }

    #[test]
    fn reload_then_a_different_file_opens_does_nothing() {
        let mut f = ReloadFlow::default();
        f.observe(clock(5, true));
        f.begin(vec!["/a.mp4".into()]);
        f.observe(project("/other.mp4"));
        assert!(f.observe(Observed::Opened).is_empty());
        f.observe(project("/a.mp4"));
        assert!(f.observe(Observed::Opened).is_empty());
    }

    #[test]
    fn a_different_file_after_the_reload_project_is_dropped() {
        let mut f = ReloadFlow::default();
        f.observe(clock(5, true));
        f.begin(vec!["/a.mp4".into()]);
        f.observe(project("/a.mp4"));
        f.observe(project("/other.mp4"));
        assert!(f.observe(Observed::Opened).is_empty());
    }

    #[test]
    fn a_refused_reopen_of_the_media_ends_the_pending_reload() {
        use sharpcut_engine::MessageKey as K;
        for key in [
            K::MediaOpen,
            K::MediaNotFound,
            K::MediaNoPermission,
            K::MediaUnrecognized,
        ] {
            assert!(opens_rejected(&key), "{key:?}");
        }
    }

    #[test]
    fn an_unrelated_rejection_keeps_the_pending_reload() {
        use sharpcut_engine::MessageKey as K;
        assert!(!opens_rejected(&K::EditNoVideo));
        assert!(!opens_rejected(&K::SessionSaveFailed));
        assert!(opens_rejected(&K::PlayerOpenFailed));
        let mut f = ReloadFlow::default();
        f.observe(clock(5, false));
        f.begin(vec!["/a.mp4".into()]);
        f.observe(project("/a.mp4"));
        let cmds = f.observe(Observed::Opened);
        assert!(matches!(&cmds[..], [UiCommand::GoTo(_)]));
    }

    #[test]
    fn every_close_path_clears_modal_open() {
        let f = fixture();
        let a = f.win.global::<AppState>();
        for path in [
            "cancel",
            "ok",
            "apply_then_cancel",
            "esc",
            "enter",
            "edit_then_ok",
        ] {
            open_dialog(&f);
            assert!(a.get_modal_open(), "{path}");
            match path {
                "cancel" => a.invoke_settings_cancel(),
                "ok" => a.invoke_settings_ok(),
                "apply_then_cancel" => {
                    a.invoke_settings_hardware_toggled(false);
                    a.invoke_settings_apply();
                    a.invoke_settings_cancel();
                }
                "esc" => press(&f.win, "\u{1b}"),
                "enter" => press(&f.win, "\n"),
                _ => {
                    a.invoke_settings_hardware_toggled(true);
                    a.invoke_settings_ok();
                }
            }
            assert!(!a.get_modal_open(), "{path}");
            assert!(!a.get_settings_open(), "{path}");
        }
        f.app.shutdown();
    }

    fn clock(us: i64, playing: bool) -> Observed {
        Observed::Clock {
            position: Timestamp::new(us, Rational::new(1, 1_000_000)),
            playing,
        }
    }

    #[test]
    fn reload_returns_to_the_position_and_resumes_playing() {
        let mut f = ReloadFlow::default();
        f.observe(clock(5, true));
        f.begin(vec!["/a.mp4".into()]);
        f.observe(project("/a.mp4"));
        assert!(f.observe(clock(99, false)).is_empty());
        let cmds = f.observe(Observed::Opened);
        assert!(matches!(&cmds[..], [UiCommand::GoTo(t), UiCommand::Play] if t.pts == 5));
        assert!(f.observe(Observed::Opened).is_empty());
    }

    #[test]
    fn reload_while_paused_does_not_play() {
        let mut f = ReloadFlow::default();
        f.observe(clock(7, false));
        f.begin(vec!["/a.mp4".into()]);
        f.observe(project("/a.mp4"));
        let cmds = f.observe(Observed::Opened);
        assert!(matches!(&cmds[..], [UiCommand::GoTo(_)]));
    }

    #[test]
    fn reload_without_a_known_position_sends_no_seek() {
        let mut f = ReloadFlow::default();
        f.begin(vec!["/a.mp4".into()]);
        assert!(f.observe(Observed::Opened).is_empty());
    }

    #[test]
    fn a_failed_reopen_leaves_nothing_for_a_later_open() {
        let mut f = ReloadFlow::default();
        f.observe(clock(5, true));
        f.begin(vec!["/a.mp4".into()]);
        f.observe(Observed::OpenFailed);
        assert!(f.observe(Observed::Opened).is_empty());
    }
}
