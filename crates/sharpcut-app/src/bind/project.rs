use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sharpcut_engine::ClipId;
use sharpcut_engine::MessageKey;
use sharpcut_engine::folder::{FolderListing, MediaFilter, list_videos, media_filters};
use sharpcut_engine::import::ImportNotice;
use sharpcut_engine::player::Event;
use sharpcut_engine::project::MediaRef;
use sharpcut_engine::session::{ProjectInfo, RecoveryAnswer, SessionEvent, UiCommand};
use sharpcut_engine::settings::{AfterSettings, ExportSettings};
use sharpcut_engine::store::{RecentEntry, Staleness};
use sharpcut_media::remote;
use slint::winit_030::{EventResult, WinitWindowAccessor, winit};
use slint::{ComponentHandle, ModelRc, VecModel, Weak};

use super::state;
use crate::app::AppHandle;
use crate::bind::opening;
use crate::open_prompt::{
    ChoiceKind, DropBurst, ModalQueue, PromptSpec, Pushed, next_enabled, open_prompt,
};
use crate::{
    BannerRow, BatchState, InputsState, MainWindow, MergeState, NoticeRow, PromptChoiceRow,
    SplitState,
};

const FOLDER_CONFIRM: usize = 200;
const PROJECT_EXTENSIONS: &[&str] = &["sharpcut", "json", "llc"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BannerKind {
    Changed,
    Missing,
    Unreadable,
}

impl BannerKind {
    pub fn code(self) -> i32 {
        match self {
            BannerKind::Changed => 0,
            BannerKind::Missing => 1,
            BannerKind::Unreadable => 2,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BannerVm {
    pub clip: ClipId,
    pub kind: BannerKind,
    pub name: String,
}

pub fn banner_kind(s: Staleness) -> Option<BannerKind> {
    match s {
        Staleness::Fresh => None,
        Staleness::MediaChanged => Some(BannerKind::Changed),
        Staleness::MediaMissing => Some(BannerKind::Missing),
        Staleness::MediaUnreadable => Some(BannerKind::Unreadable),
    }
}

fn file_name(path: &Path) -> String {
    let path = remote::name(path);
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

pub fn banners(
    stale: &[(ClipId, Staleness)],
    clips: &[MediaRef],
    dismissed: &[ClipId],
) -> Vec<BannerVm> {
    stale
        .iter()
        .filter(|(id, _)| !dismissed.contains(id))
        .filter_map(|(id, s)| {
            let kind = banner_kind(*s)?;
            let name = clips
                .iter()
                .find(|c| c.id == *id)
                .map(|c| file_name(&c.path))
                .unwrap_or_default();
            Some(BannerVm {
                clip: *id,
                kind,
                name,
            })
        })
        .collect()
}

/// `number` is one-based; 0 when the notice names no segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoticeVm {
    pub kind: i32,
    pub number: i32,
}

pub fn notice_vm(n: &ImportNotice) -> NoticeVm {
    match *n {
        ImportNotice::SegmentDropped { index } => NoticeVm {
            kind: 0,
            number: index as i32 + 1,
        },
        ImportNotice::EndClamped { index } => NoticeVm {
            kind: 1,
            number: index as i32 + 1,
        },
        ImportNotice::MediaMissing => NoticeVm { kind: 2, number: 0 },
    }
}

pub fn recent_names(entries: &[RecentEntry]) -> Vec<String> {
    let base: Vec<String> = entries
        .iter()
        .map(|e| {
            if e.title.trim().is_empty() {
                e.path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| file_name(&e.path))
            } else {
                e.title.clone()
            }
        })
        .collect();
    base.iter()
        .zip(entries)
        .map(|(name, e)| {
            if base.iter().filter(|n| *n == name).count() > 1 {
                let dir = e
                    .path
                    .parent()
                    .and_then(|p| p.file_name())
                    .map(|d| d.to_string_lossy().into_owned())
                    .unwrap_or_default();
                format!("{name} ({dir})")
            } else {
                name.clone()
            }
        })
        .collect()
}

pub fn project_name(info: &ProjectInfo) -> String {
    let file = |p: &Path| {
        p.file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    match (&info.explicit_path, info.clips.as_slice()) {
        (_, [only]) => file(&remote::name(&only.path)),
        (Some(p), _) => file(p),
        (None, [first, ..]) => file(&remote::name(&first.path)),
        (None, []) => String::new(),
    }
}

pub fn claims_autosave(implicit: bool, autosave_on: bool, name: &str) -> bool {
    implicit && autosave_on && !name.is_empty()
}

pub(super) fn refresh_title(win: &MainWindow) {
    let (name, implicit, autosave_off) =
        FLOW.with_borrow(|f| (f.name.clone(), f.implicit, f.autosave_off));
    let s = state(win);
    let autosaved = !autosave_off && !app().is_some_and(|a| a.unsaved());
    let title = if claims_autosave(implicit, autosaved, &name) {
        s.invoke_implicit_title(name.into())
    } else {
        name.into()
    };
    s.set_project_title(title);
}

fn has_project_extension(path: &Path) -> bool {
    path.extension().is_some_and(|e| {
        let e = e.to_string_lossy().to_lowercase();
        PROJECT_EXTENSIONS.contains(&e.as_str())
    })
}

pub const NOTE_PROJECTS_IGNORED: i32 = 1;
pub const NOTE_NOTHING_USABLE: i32 = 2;

#[derive(Debug, PartialEq, Eq)]
pub struct DropPlan {
    pub media: Vec<PathBuf>,
    pub project: Option<PathBuf>,
    pub folder: Option<PathBuf>,
    pub note: Option<i32>,
}

pub fn plan_drop(files: Vec<PathBuf>, is_dir: impl Fn(&Path) -> bool) -> DropPlan {
    if files.len() == 1 && is_dir(&files[0]) {
        return DropPlan {
            media: vec![],
            project: None,
            folder: files.into_iter().next(),
            note: None,
        };
    }
    let mut seen: Vec<PathBuf> = Vec::new();
    for f in files {
        if !is_dir(&f) && !seen.contains(&f) {
            seen.push(f);
        }
    }
    if seen.len() == 1 && has_project_extension(&seen[0]) {
        return DropPlan {
            media: vec![],
            project: seen.pop(),
            folder: None,
            note: None,
        };
    }
    let (projects, media): (Vec<PathBuf>, Vec<PathBuf>) =
        seen.into_iter().partition(|f| has_project_extension(f));
    let note = if media.is_empty() {
        Some(NOTE_NOTHING_USABLE)
    } else if !projects.is_empty() {
        Some(NOTE_PROJECTS_IGNORED)
    } else {
        None
    };
    DropPlan {
        media,
        project: None,
        folder: None,
        note,
    }
}

#[allow(clippy::large_enum_variant)]
pub enum Routed {
    Nothing,
    Send(UiCommand),
    Ask(PromptSpec),
}

pub fn route_files(has_project: bool, merge_available: bool, files: Vec<PathBuf>) -> Routed {
    let spec = open_prompt(has_project, files.len()).with_merge_available(merge_available);
    if spec.direct {
        Routed::Send(UiCommand::OpenMedia(files))
    } else if spec.choices.is_empty() {
        Routed::Nothing
    } else {
        Routed::Ask(spec)
    }
}

#[derive(Clone, Debug)]
enum Modal {
    Prompt {
        files: Vec<PathBuf>,
        spec: PromptSpec,
        selected: usize,
        /// Set for a folder's videos: the number of its other files.
        folder: Option<usize>,
    },
    Notices {
        rows: Vec<NoticeVm>,
        path: String,
    },
}

#[derive(Default)]
struct Flow {
    app: Option<AppHandle>,
    win: Option<Weak<MainWindow>>,
    has_project: bool,
    merge_tool_available: bool,
    export: ExportSettings,
    after: AfterSettings,
    name: String,
    implicit: bool,
    autosave_off: bool,
    clips: Vec<MediaRef>,
    stale: Vec<(ClipId, Staleness)>,
    dismissed: Vec<ClipId>,
    pending_notices: Option<Vec<ImportNotice>>,
    modals: ModalQueue<Modal>,
    recents: Vec<PathBuf>,
    #[cfg(test)]
    sent: Vec<UiCommand>,
    #[cfg(test)]
    test_pick: Option<PathBuf>,
    /// Clip starts and playhead, in microseconds.
    offsets: Vec<i64>,
    playhead: i64,
    #[cfg(test)]
    relink_named: String,
    /// Banners to put back if the save before an open fails.
    unsaved_banners: (Vec<(ClipId, Staleness)>, Vec<ClipId>),
    relink_asked: Option<(ClipId, PathBuf)>,
    asking_to_quit: bool,
    quit_after_save: bool,
    /// Told to the session only once nothing else can stop the quit.
    discard_on_quit: bool,
    restores: u64,
    #[cfg(test)]
    quits: usize,
}

thread_local! {
    static FLOW: RefCell<Flow> = RefCell::new(Flow::default());
    static BURST: RefCell<Option<(DropBurst, Instant)>> = const { RefCell::new(None) };
    static BURST_TIMER: slint::Timer = slint::Timer::default();
    static DEFERRED: RefCell<VecDeque<Vec<PathBuf>>> = const { RefCell::new(VecDeque::new()) };
    static DEFERRED_TIMER: slint::Timer = slint::Timer::default();
}

fn clears_stale(cmd: &UiCommand) -> bool {
    match cmd {
        UiCommand::OpenMedia(_)
        | UiCommand::OpenProject(_)
        | UiCommand::Recover(RecoveryAnswer::Restore)
        | UiCommand::Close => true,
        UiCommand::OpenFolder { files, add, .. } => !add && !files.is_empty(),
        _ => false,
    }
}

fn app() -> Option<AppHandle> {
    FLOW.with_borrow(|f| f.app.clone())
}

fn send(cmd: UiCommand) {
    // Held for the unsaved changes question: the open project must stay untouched.
    if let Some(app) = app().filter(|a| a.would_hold(&cmd)) {
        return app.send(cmd);
    }
    if matches!(
        cmd,
        UiCommand::OpenMedia(_)
            | UiCommand::AddMedia(_)
            | UiCommand::OpenFolder { .. }
            | UiCommand::OpenProject(_)
            | UiCommand::Recover(RecoveryAnswer::Restore)
    ) {
        set_waiting(true);
    }
    match &cmd {
        UiCommand::OpenFolder { add: false, .. } => opening::set_folder_opening(true),
        UiCommand::OpenMedia(_)
        | UiCommand::OpenProject(_)
        | UiCommand::AddMedia(_)
        | UiCommand::Recover(RecoveryAnswer::Restore) => opening::set_folder_opening(false),
        _ => {}
    }
    FLOW.with_borrow_mut(|f| {
        if clears_stale(&cmd) {
            forget_project(f);
        }
        #[cfg(test)]
        f.sent.push(cmd.clone());
        if let Some(app) = &f.app {
            app.send(cmd);
        }
    });
    refresh_banners();
}

fn forget_project(f: &mut Flow) {
    f.stale.clear();
    f.dismissed.clear();
}

pub fn may_quit(win: &MainWindow) -> bool {
    // An earlier Discard was for a quit that did not happen.
    FLOW.with_borrow_mut(|f| f.discard_on_quit = false);
    let Some(app) = app().filter(AppHandle::unsaved) else {
        return true;
    };
    app.take_held();
    super::settings::reload_dropped();
    FLOW.with_borrow_mut(|f| {
        f.asking_to_quit = true;
        f.quit_after_save = false;
    });
    state(win).set_save_question(true);
    false
}

/// `answer` as in `AppState.save-answer`.
fn answer_save(answer: i32) {
    with_state(|s| s.set_save_question(false));
    let Some(app) = app() else {
        return;
    };
    let quitting = FLOW.with_borrow_mut(|f| std::mem::take(&mut f.asking_to_quit));
    if quitting {
        match answer {
            1 => save_and_quit(&app, UiCommand::Save),
            2 => {
                FLOW.with_borrow_mut(|f| f.discard_on_quit = true);
                quit();
            }
            _ => {}
        }
        return;
    }
    let Some(cmd) = app.take_held() else {
        return;
    };
    if answer == 0 {
        super::settings::reload_dropped();
        return;
    }
    if clears_stale(&cmd) {
        FLOW.with_borrow_mut(|f| {
            f.unsaved_banners = (f.stale.clone(), f.dismissed.clone());
            forget_project(f);
        });
        refresh_banners();
    }
    #[cfg(test)]
    FLOW.with_borrow_mut(|f| f.sent.push(cmd.clone()));
    if answer == 2 {
        app.deliver_discarding(cmd);
    } else {
        app.deliver(cmd, answer == 1);
    }
}

fn save_and_quit(app: &AppHandle, save: UiCommand) {
    let unsaved = app.unsaved();
    FLOW.with_borrow_mut(|f| f.quit_after_save = unsaved);
    app.send(save);
    // Autosave got there first, so nothing will report the change.
    if !unsaved {
        quit();
    }
}

/// `next` and a quit that waited go on once the project is in the chosen file.
fn save_elsewhere(next: Option<UiCommand>) {
    let quitting = FLOW.with_borrow_mut(|f| std::mem::take(&mut f.quit_after_save));
    pick_project_file(move |path| {
        let (Some(path), Some(app)) = (path, app()) else {
            return save_dropped();
        };
        match next {
            Some(next) if reopens(&next) => {
                app.deliver_saving_as(path.clone(), UiCommand::OpenProject(path));
            }
            Some(next) => app.deliver_saving_as(path, next),
            None if quitting => save_and_quit(&app, UiCommand::SaveAs(path)),
            None => send(UiCommand::SaveAs(path)),
        }
    });
}

/// The video alone would open without the project just saved elsewhere.
fn reopens(cmd: &UiCommand) -> bool {
    FLOW.with_borrow(|f| {
        matches!(cmd, UiCommand::OpenMedia(paths) if paths.iter().eq(f.clips.iter().map(|c| &c.path)))
    })
}

fn save_dropped() {
    super::settings::reload_dropped();
    FLOW.with_borrow_mut(|f| {
        f.quit_after_save = false;
        let (stale, dismissed) = std::mem::take(&mut f.unsaved_banners);
        if !stale.is_empty() {
            (f.stale, f.dismissed) = (stale, dismissed);
        }
    });
    refresh_banners();
}

fn quit() {
    let win = FLOW.with_borrow(|f| f.win.as_ref().and_then(|w| w.upgrade()));
    if win.is_none_or(|w| super::tools::jobs_may_quit(&w) && super::training::may_quit(&w)) {
        #[cfg(test)]
        FLOW.with_borrow_mut(|f| f.quits += 1);
        leave();
    }
}

pub(crate) fn leave() {
    if FLOW.with_borrow_mut(|f| std::mem::take(&mut f.discard_on_quit))
        && let Some(app) = app()
    {
        app.send(UiCommand::DiscardChanges);
    }
    slint::quit_event_loop().unwrap_or(());
}

/// `answer` as in `AppState.recovery-answer`.
fn answer_recovery(answer: i32) {
    with_state(|s| s.set_recovery_question(false));
    // A file that waited for this answer must not replace the restored project.
    if answer == 1 {
        DEFERRED.with_borrow_mut(VecDeque::clear);
        FLOW.with_borrow_mut(|f| f.restores += 1);
    }
    send(UiCommand::Recover(match answer {
        1 => RecoveryAnswer::Restore,
        2 => RecoveryAnswer::Discard,
        _ => RecoveryAnswer::Keep,
    }));
}

fn local_time(unix_ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(unix_ms)
        .map(|t| {
            let local = t.with_timezone(&chrono::Local);
            local.format("%Y-%m-%d %H:%M").to_string()
        })
        .unwrap_or_default()
}

fn answer_relink(anyway: bool) {
    with_state(|s| s.set_relink_question(0));
    if let Some((clip, path)) = FLOW.with_borrow_mut(|f| f.relink_asked.take())
        && anyway
    {
        send(UiCommand::RelinkAnyway { clip, path });
    }
}

fn with_state(f: impl FnOnce(&crate::AppState<'_>)) {
    let win = FLOW.with_borrow(|f| f.win.as_ref().and_then(|w| w.upgrade()));
    if let Some(win) = win {
        f(&state(&win));
    }
}

fn refresh_banners() {
    let rows: Vec<BannerRow> = FLOW.with_borrow(|f| {
        banners(&f.stale, &f.clips, &f.dismissed)
            .into_iter()
            .map(|b| BannerRow {
                kind: b.kind.code(),
                name: b.name.into(),
            })
            .collect()
    });
    with_state(|s| s.set_banners(ModelRc::new(VecModel::from(rows))));
}

fn present() {
    let active = FLOW.with_borrow(|f| f.modals.active().cloned());
    with_state(|s| {
        s.set_prompt_visible(matches!(active, Some(Modal::Prompt { .. })));
        s.set_notices_visible(matches!(active, Some(Modal::Notices { .. })));
        match &active {
            Some(Modal::Prompt {
                files,
                spec,
                selected,
                ..
            }) => {
                let rows: Vec<PromptChoiceRow> = spec
                    .choices
                    .iter()
                    .map(|c| PromptChoiceRow {
                        kind: c.kind.code(),
                        enabled: c.enabled,
                    })
                    .collect();
                s.set_prompt_count(files.len() as i32);
                s.set_prompt_choices(ModelRc::new(VecModel::from(rows)));
                s.set_prompt_selected(*selected as i32);
            }
            Some(Modal::Notices { rows, path }) => {
                let rows: Vec<NoticeRow> = rows
                    .iter()
                    .map(|n| NoticeRow {
                        kind: n.kind,
                        number: n.number,
                    })
                    .collect();
                s.set_converted_path(path.clone().into());
                s.set_notices(ModelRc::new(VecModel::from(rows)));
            }
            None => {}
        }
    });
}

fn push_modal(m: Modal) {
    let pushed = FLOW.with_borrow_mut(|f| f.modals.push(m));
    if pushed == Pushed::Shown {
        present();
    }
}

fn set_note(kind: i32) {
    if let Some(win) = FLOW.with_borrow(|f| f.win.as_ref().and_then(|w| w.upgrade())) {
        super::status::toast(&win, move |win| state(win).invoke_drop_note(kind), false);
    }
}

fn open_files(files: Vec<PathBuf>) {
    let routed =
        FLOW.with_borrow(|f| route_files(f.has_project, f.merge_tool_available, files.clone()));
    match routed {
        Routed::Nothing => {}
        Routed::Send(cmd) => send(cmd),
        Routed::Ask(spec) => {
            let selected = spec.choices.iter().position(|c| c.enabled).unwrap_or(0);
            push_modal(Modal::Prompt {
                files,
                spec,
                selected,
                folder: None,
            });
        }
    }
}

fn read_folder(dir: PathBuf) {
    set_waiting(true);
    off_ui_thread(
        move || list_videos(&dir).unwrap_or_default(),
        |listing| {
            set_waiting(false);
            open_folder(listing);
        },
    );
}

fn open_folder(listing: FolderListing) {
    let FolderListing { videos, skipped } = listing;
    let has_project = FLOW.with_borrow(|f| f.has_project);
    // An empty folder goes straight through, so that the session reports it.
    if videos.is_empty() || (!has_project && videos.len() <= FOLDER_CONFIRM) {
        return send(UiCommand::OpenFolder {
            files: videos,
            skipped,
            add: false,
        });
    }
    let merge = FLOW.with_borrow(|f| f.merge_tool_available);
    let spec = open_prompt(has_project, videos.len()).with_merge_available(merge);
    let selected = spec.choices.iter().position(|c| c.enabled).unwrap_or(0);
    push_modal(Modal::Prompt {
        files: videos,
        spec,
        selected,
        folder: Some(skipped),
    });
}

fn folder_command(cmd: UiCommand, skipped: usize) -> Option<UiCommand> {
    let (files, add) = match cmd {
        UiCommand::OpenMedia(files) => (files, false),
        UiCommand::AddMedia(files) => (files, true),
        _ => return None,
    };
    Some(UiCommand::OpenFolder {
        files,
        skipped,
        add,
    })
}

pub fn open_clips() -> Vec<PathBuf> {
    FLOW.with_borrow(|f| f.clips.iter().map(|c| c.path.clone()).collect())
}

pub fn after_settings() -> AfterSettings {
    FLOW.with_borrow(|f| f.after)
}

pub fn export_settings() -> ExportSettings {
    FLOW.with_borrow(|f| f.export.clone())
}

fn path_model(files: &[PathBuf]) -> ModelRc<slint::SharedString> {
    let paths: Vec<slint::SharedString> = files
        .iter()
        .map(|p| p.to_string_lossy().as_ref().into())
        .collect();
    ModelRc::new(VecModel::from(paths))
}

fn drop_on_tool(files: &[PathBuf]) -> bool {
    FLOW.with_borrow(|f| f.win.as_ref().and_then(|w| w.upgrade()))
        .is_some_and(|w| {
            w.global::<InputsState>()
                .invoke_drop_files(path_model(files))
        })
}

fn drop_on_batch(files: &[PathBuf]) -> bool {
    FLOW.with_borrow(|f| f.win.as_ref().and_then(|w| w.upgrade()))
        .is_some_and(|w| {
            w.global::<BatchState>()
                .invoke_drop_files(path_model(files))
        })
}

fn drop_on_split(files: &[PathBuf]) -> bool {
    FLOW.with_borrow(|f| f.win.as_ref().and_then(|w| w.upgrade()))
        .is_some_and(|w| {
            w.global::<SplitState>()
                .invoke_drop_files(path_model(files))
        })
}

pub fn drop_files(files: Vec<PathBuf>) {
    if drop_on_tool(&files) || drop_on_batch(&files) || drop_on_split(&files) {
        return;
    }
    // More files can arrive while earlier ones are read or the recovery question is up.
    if opening_waits() || recovery_asked() {
        return defer(files);
    }
    if modal_blocks() {
        return;
    }
    set_waiting(true);
    let restores = FLOW.with_borrow(|f| f.restores);
    off_ui_thread(
        move || {
            let plan = plan_drop(files.clone(), |p| p.is_dir());
            let listing = plan.folder.as_deref().map(list_videos);
            (files, plan, listing)
        },
        move |(files, plan, listing)| {
            set_waiting(false);
            // Restore was chosen while the disk was answering: the file stays shut.
            if FLOW.with_borrow(|f| f.restores) == restores {
                drop_checked(files, plan, listing);
            }
        },
    );
}

fn drop_checked(
    files: Vec<PathBuf>,
    plan: DropPlan,
    listing: Option<std::io::Result<FolderListing>>,
) {
    if modal_blocks() {
        return defer(files);
    }
    if let Some(n) = plan.note {
        set_note(n);
    }
    if let Some(listing) = listing {
        open_folder(listing.unwrap_or_default());
    } else if let Some(p) = plan.project {
        send(UiCommand::OpenProject(p));
    } else if !plan.media.is_empty() {
        open_files(plan.media);
    }
}

fn opening_waits() -> bool {
    FLOW.with_borrow(|f| {
        f.win
            .as_ref()
            .and_then(|w| w.upgrade())
            .is_some_and(|w| state(&w).get_opening_waiting())
    })
}

fn recovery_asked() -> bool {
    FLOW.with_borrow(|f| {
        f.win
            .as_ref()
            .and_then(|w| w.upgrade())
            .is_some_and(|w| state(&w).get_recovery_question())
    })
}

fn defer(files: Vec<PathBuf>) {
    DEFERRED.with_borrow_mut(|d| d.push_back(files));
    DEFERRED_TIMER.with(|t| {
        t.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(100),
            || {
                if !modal_blocks()
                    && let Some(files) = DEFERRED.with_borrow_mut(VecDeque::pop_front)
                {
                    drop_files(files);
                }
                if DEFERRED.with_borrow(VecDeque::is_empty) {
                    DEFERRED_TIMER.with(|t| t.stop());
                }
            },
        );
    });
}

fn set_waiting(on: bool) {
    if let Some(w) = FLOW.with_borrow(|f| f.win.as_ref().and_then(|w| w.upgrade())) {
        opening::set_waiting(&w, on);
    }
}

/// Even looking at a file blocks while its disk spins up.
#[cfg(not(test))]
fn off_ui_thread<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    then: impl FnOnce(T) + Send + 'static,
) {
    std::thread::spawn(move || {
        let out = work();
        let _ = slint::invoke_from_event_loop(move || then(out));
    });
}

#[cfg(test)]
fn off_ui_thread<T>(work: impl FnOnce() -> T, then: impl FnOnce(T)) {
    then(work());
}

fn finish_prompt() -> Option<(Vec<PathBuf>, PromptSpec, Option<usize>)> {
    let finished = FLOW.with_borrow_mut(|f| {
        if matches!(f.modals.active(), Some(Modal::Prompt { .. })) {
            f.modals.finish()
        } else {
            None
        }
    });
    present();
    match finished {
        Some(Modal::Prompt {
            files,
            spec,
            folder,
            ..
        }) => Some((files, spec, folder)),
        _ => None,
    }
}

fn choose(index: usize) {
    let Some((files, spec, folder)) = finish_prompt() else {
        return;
    };
    let Some(choice) = spec.choices.get(index).copied() else {
        return;
    };
    if choice.kind == ChoiceKind::MergeFiles {
        let win = FLOW.with_borrow(|f| f.win.as_ref().and_then(|w| w.upgrade()));
        if let Some(win) = win.filter(|_| choice.enabled) {
            win.global::<MergeState>()
                .invoke_open_with(path_model(&files));
        }
        return;
    }
    if choice.enabled
        && let Some(cmd) = choice.kind.command(files)
        && let Some(cmd) = match folder {
            Some(skipped) => folder_command(cmd, skipped),
            None => Some(cmd),
        }
    {
        send(cmd);
    }
}

fn cancel_prompt() {
    finish_prompt();
}

fn move_selection(delta: i32) {
    FLOW.with_borrow_mut(|f| {
        if let Some(Modal::Prompt { spec, selected, .. }) = f.modals.active_mut() {
            *selected = next_enabled(&spec.choices, *selected, delta);
        }
    });
    present();
}

fn close_notices() {
    FLOW.with_borrow_mut(|f| {
        if matches!(f.modals.active(), Some(Modal::Notices { .. })) {
            f.modals.finish();
        }
    });
    present();
}

struct DialogTexts {
    open_media: String,
    #[cfg_attr(test, allow(dead_code))]
    relink_media: String,
    open_folder: String,
    open_project: String,
    #[cfg_attr(test, allow(dead_code))]
    save_project: String,
    video: String,
    projects: String,
    #[cfg_attr(test, allow(dead_code))]
    project: String,
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    all: String,
}

fn dialog_texts() -> DialogTexts {
    let mut t = DialogTexts {
        open_media: String::new(),
        relink_media: String::new(),
        open_folder: String::new(),
        open_project: String::new(),
        save_project: String::new(),
        video: String::new(),
        projects: String::new(),
        project: String::new(),
        all: String::new(),
    };
    with_state(|s| {
        t = DialogTexts {
            open_media: s.get_file_dialog_open_media().into(),
            relink_media: s.get_file_dialog_relink_media().into(),
            open_folder: s.get_file_dialog_open_folder().into(),
            open_project: s.get_file_dialog_open_project().into(),
            save_project: s.get_file_dialog_save_project().into(),
            video: s.get_file_filter_video().into(),
            projects: s.get_file_filter_projects().into(),
            project: s.get_file_filter_project().into(),
            all: s.get_file_filter_all().into(),
        };
    });
    t
}

pub(super) fn media_dialog(title: &str, video: &str, all: &str) -> rfd::AsyncFileDialog {
    let mut dialog = rfd::AsyncFileDialog::new().set_title(title);
    for filter in media_filters(cfg!(target_os = "macos")) {
        dialog = match filter {
            MediaFilter::Video(extensions) => {
                dialog.add_filter(video, &super::filter_extensions(extensions))
            }
            MediaFilter::All => dialog.add_filter(all, &["*"]),
        };
    }
    dialog
}

fn video_dialog(title: &str, texts: &DialogTexts) -> rfd::AsyncFileDialog {
    media_dialog(title, &texts.video, &texts.all)
}

fn spawn_dialog<F>(task: F)
where
    F: std::future::Future<Output = ()> + 'static,
{
    let _ = slint::spawn_local(task);
}

fn pick_media(then: fn(Vec<PathBuf>)) {
    spawn_dialog(async move {
        let t = dialog_texts();
        let picked = video_dialog(&t.open_media, &t).pick_files().await;
        if let Some(files) = picked {
            let files: Vec<PathBuf> = files.iter().map(|f| f.path().to_path_buf()).collect();
            if !files.is_empty() {
                then(files);
            }
        }
    });
}

fn pick_folder() {
    spawn_dialog(async {
        let t = dialog_texts();
        let picked = rfd::AsyncFileDialog::new()
            .set_title(&t.open_folder)
            .pick_folder()
            .await;
        if let Some(dir) = picked {
            read_folder(dir.path().to_path_buf());
        }
    });
}

fn add_media(files: Vec<PathBuf>) {
    if FLOW.with_borrow(|f| f.has_project) {
        send(UiCommand::AddMedia(files));
    } else {
        drop_files(files);
    }
}

fn open_project() {
    spawn_dialog(async {
        let t = dialog_texts();
        let picked = rfd::AsyncFileDialog::new()
            .set_title(&t.open_project)
            .add_filter(&t.projects, &super::filter_extensions(PROJECT_EXTENSIONS))
            .pick_file()
            .await;
        if let Some(f) = picked {
            send(UiCommand::OpenProject(f.path().to_path_buf()));
        }
    });
}

fn save_name(shown: &str) -> String {
    Path::new(shown)
        .file_stem()
        .map_or_else(|| "project".into(), |s| s.to_string_lossy().into_owned())
}

fn save_as() {
    pick_project_file(|path| {
        if let Some(path) = path {
            send(UiCommand::SaveAs(path));
        }
    });
}

#[cfg(test)]
fn pick_project_file(then: impl FnOnce(Option<PathBuf>) + 'static) {
    then(FLOW.with_borrow(|f| f.test_pick.clone()));
}

#[cfg(not(test))]
fn pick_project_file(then: impl FnOnce(Option<PathBuf>) + 'static) {
    let name = FLOW.with_borrow(|f| save_name(&f.name));
    spawn_dialog(async move {
        let t = dialog_texts();
        let picked = rfd::AsyncFileDialog::new()
            .set_title(&t.save_project)
            .set_file_name(format!("{name}.sharpcut"))
            .add_filter(&t.project, &["sharpcut"])
            .save_file()
            .await;
        then(picked.map(|f| {
            let mut path = f.path().to_path_buf();
            if path.extension().is_none() {
                path.set_extension("sharpcut");
            }
            path
        }));
    });
}

fn save_project() {
    if FLOW.with_borrow(|f| f.implicit) {
        save_as();
    } else {
        send(UiCommand::Save);
    }
}

/// Missing media first: the project cannot play until it is relinked.
pub fn first_stale(stale: &[(ClipId, Staleness)]) -> Option<ClipId> {
    stale
        .iter()
        .find(|(_, s)| s.blocks_playback())
        .or_else(|| stale.iter().find(|(_, s)| *s != Staleness::Fresh))
        .map(|(id, _)| *id)
}

pub fn relink_target(hint: Option<ClipId>, stale: &[(ClipId, Staleness)]) -> Option<ClipId> {
    hint.or_else(|| first_stale(stale))
}

pub fn relink_command(clip: ClipId, picked: Option<PathBuf>) -> Option<UiCommand> {
    picked.map(|path| UiCommand::Relink { clip, path })
}

fn banner_clip(index: usize) -> Option<ClipId> {
    FLOW.with_borrow(|f| {
        banners(&f.stale, &f.clips, &f.dismissed)
            .get(index)
            .map(|b| b.clip)
    })
}

fn clip_at_playhead(f: &Flow) -> Option<ClipId> {
    let at = f
        .offsets
        .iter()
        .rposition(|o| *o <= f.playhead)
        .unwrap_or(0);
    f.clips.get(at).or_else(|| f.clips.first()).map(|c| c.id)
}

fn request_relink(hint: Option<ClipId>) {
    // With nothing flagged, a wrong pick can still be put right.
    let Some((clip, name)) = FLOW.with_borrow(|f| {
        let clip = relink_target(hint, &f.stale).or_else(|| clip_at_playhead(f))?;
        let found = f.clips.iter().find(|c| c.id == clip);
        Some((
            clip,
            found.map_or_else(String::new, |c| {
                let name = remote::name(&c.path);
                let name = name.file_name().unwrap_or(name.as_os_str());
                name.to_string_lossy().into_owned()
            }),
        ))
    }) else {
        return;
    };
    #[cfg(test)]
    FLOW.with_borrow_mut(|f| f.relink_named = name.clone());
    #[cfg(test)]
    {
        let picked = FLOW.with_borrow(|f| f.test_pick.clone());
        if let Some(cmd) = relink_command(clip, picked) {
            send(cmd);
        }
    }
    #[cfg(not(test))]
    spawn_dialog(async move {
        let t = dialog_texts();
        let title = format!("{}: {name}", t.relink_media);
        let picked = video_dialog(&title, &t).pick_file().await;
        if let Some(cmd) = relink_command(clip, picked.map(|f| f.path().to_path_buf())) {
            send(cmd);
        }
    });
}

fn winit_drop(event: &winit::event::WindowEvent) {
    let winit::event::WindowEvent::DroppedFile(path) = event else {
        return;
    };
    BURST.with_borrow_mut(|b| {
        let (burst, origin) =
            b.get_or_insert_with(|| (DropBurst::new(DropBurst::QUIET), Instant::now()));
        burst.push(path.clone(), origin.elapsed());
    });
    BURST_TIMER.with(|t| {
        t.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(50),
            || {
                let ready = BURST.with_borrow_mut(|b| {
                    let (burst, origin) = b.as_mut()?;
                    burst.take_ready(origin.elapsed())
                });
                if let Some(files) = ready {
                    drop_files(files);
                }
                let pending =
                    BURST.with_borrow(|b| b.as_ref().is_some_and(|(b, _)| b.is_pending()));
                if !pending {
                    BURST_TIMER.with(|t| t.stop());
                }
            },
        );
    });
}

/// Menu file actions must not swap the project under an open dialog.
fn modal_blocks() -> bool {
    FLOW.with_borrow(|f| {
        f.win
            .as_ref()
            .and_then(|w| w.upgrade())
            .is_some_and(|w| state(&w).get_modal_open())
    })
}

fn wire(win: &MainWindow) {
    let s = state(win);
    s.on_open_media(|| {
        if !modal_blocks() {
            pick_media(drop_files);
        }
    });
    s.on_open_folder(|| {
        if !modal_blocks() {
            pick_folder();
        }
    });
    s.on_add_media(|| {
        if !modal_blocks() {
            pick_media(add_media);
        }
    });
    s.on_open_project(|| {
        if !modal_blocks() {
            open_project();
        }
    });
    s.on_close_file(|| {
        if !modal_blocks() {
            send(UiCommand::Close);
        }
    });
    s.on_save_project(|| {
        if !modal_blocks() {
            save_project();
        }
    });
    s.on_save_as(|| {
        if !modal_blocks() {
            save_as();
        }
    });
    s.on_relink(|| {
        if !modal_blocks() {
            request_relink(None);
        }
    });
    s.on_open_recent(|i| {
        if modal_blocks() {
            return;
        }
        let path = FLOW.with_borrow(|f| f.recents.get(i.max(0) as usize).cloned());
        if let Some(path) = path {
            send(UiCommand::OpenProject(path));
        }
    });
    s.on_prompt_choose(|i| choose(i.max(0) as usize));
    s.on_prompt_cancel(cancel_prompt);
    s.on_prompt_move(move_selection);
    s.on_banner_relink(|i| {
        if modal_blocks() {
            return;
        }
        if let Some(clip) = banner_clip(i.max(0) as usize) {
            request_relink(Some(clip));
        }
    });
    s.on_banner_continue(|i| {
        if let Some(clip) = banner_clip(i.max(0) as usize) {
            FLOW.with_borrow_mut(|f| f.dismissed.push(clip));
            refresh_banners();
        }
    });
    s.on_notices_close(close_notices);
    s.on_save_answer(answer_save);
    s.on_relink_answer(answer_relink);
    s.on_recovery_answer(answer_recovery);
}

type WindowHook = Box<dyn FnMut(&slint::Window) -> bool>;

thread_local!(static WINDOW_HOOKS: RefCell<Vec<WindowHook>> = RefCell::default());

/// Slint keeps one winit event callback (in `bind_project`); a hook here runs until false.
pub fn add_window_hook(hook: impl FnMut(&slint::Window) -> bool + 'static) {
    WINDOW_HOOKS.with_borrow_mut(|h| h.push(Box::new(hook)));
}

pub fn bind_project(win: &MainWindow, app: &AppHandle) {
    FLOW.with_borrow_mut(|f| {
        f.app = Some(app.clone());
        f.win = Some(win.as_weak());
        f.merge_tool_available = true;
    });
    let weak = win.as_weak();
    app.set_ask(move || {
        if let Some(win) = weak.upgrade() {
            state(&win).set_save_question(true);
        }
    });
    wire(win);
    win.window().on_winit_window_event(|window, event| {
        #[cfg(target_os = "linux")]
        if matches!(event, winit::event::WindowEvent::RedrawRequested) {
            crate::appearance::title_bar_redrawn(window);
        }
        winit_drop(event);
        super::timeline::winit_wheel(event);
        // Taken out because a hook may add another.
        let mut hooks = WINDOW_HOOKS.take();
        hooks.retain_mut(|hook| hook(window));
        WINDOW_HOOKS.with_borrow_mut(|added| {
            hooks.append(added);
            *added = hooks;
        });
        EventResult::Propagate
    });
}

pub fn on_event(win: &MainWindow, event: &SessionEvent) {
    let s = state(win);
    match event {
        SessionEvent::Unsaved(unsaved) => {
            if let Some(app) = app() {
                app.set_unsaved(*unsaved);
            }
            s.set_project_unsaved(*unsaved);
            refresh_title(win);
            if !unsaved && FLOW.with_borrow_mut(|f| std::mem::take(&mut f.quit_after_save)) {
                quit();
            }
        }
        SessionEvent::Rejected(
            MessageKey::SessionSaveFailed | MessageKey::SessionProjectNewer { save: true },
        ) => save_dropped(),
        SessionEvent::SaveAsNeeded(next) => save_elsewhere(next.as_deref().cloned()),
        SessionEvent::Recovery(offer) => {
            if let Some(offer) = offer {
                s.set_recovery_name(offer.name.as_str().into());
                s.set_recovery_time(local_time(offer.saved_unix_ms).into());
            }
            s.set_recovery_question(offer.is_some());
        }
        SessionEvent::RelinkConfirm {
            clip,
            path,
            dropped,
        } => {
            FLOW.with_borrow_mut(|f| f.relink_asked = Some((*clip, path.clone())));
            s.set_relink_question(*dropped as i32);
        }
        SessionEvent::Player(Event::Opened(spans) | Event::PlaylistChanged(spans)) => {
            FLOW.with_borrow_mut(|f| {
                f.offsets = spans.iter().map(|c| c.offset.pts).collect();
            });
        }
        SessionEvent::Player(Event::Clock { position, .. }) => {
            FLOW.with_borrow_mut(|f| f.playhead = position.pts);
        }
        SessionEvent::SettingsChanged(st) => {
            FLOW.with_borrow_mut(|f| {
                f.autosave_off = !st.autosave_project;
                f.export = st.export.clone();
                f.after = st.after;
            });
            refresh_title(win);
        }
        SessionEvent::ProjectState(info) => {
            let notices = FLOW.with_borrow_mut(|f| {
                f.has_project = !info.clips.is_empty();
                if info.clips.is_empty() {
                    f.stale.clear();
                    f.dismissed.clear();
                }
                f.name = project_name(info);
                f.implicit = info.explicit_path.is_none();
                f.clips = info.clips.clone();
                f.pending_notices.take()
            });
            refresh_title(win);
            if let Some(list) = notices {
                let path = info
                    .explicit_path
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                push_modal(Modal::Notices {
                    rows: list.iter().map(notice_vm).collect(),
                    path,
                });
            }
            refresh_banners();
        }
        SessionEvent::Stale(list) => {
            FLOW.with_borrow_mut(|f| {
                f.stale = list
                    .iter()
                    .filter(|(_, st)| *st != Staleness::Fresh)
                    .copied()
                    .collect();
                f.dismissed.clear();
            });
            refresh_banners();
        }
        SessionEvent::ImportNotices(list) => {
            FLOW.with_borrow_mut(|f| f.pending_notices = Some(list.clone()));
        }
        SessionEvent::Recents(list) => {
            let names: Vec<slint::SharedString> =
                recent_names(list).into_iter().map(Into::into).collect();
            FLOW.with_borrow_mut(|f| f.recents = list.iter().map(|e| e.path.clone()).collect());
            s.set_recent_projects(ModelRc::new(VecModel::from(names)));
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::Model;

    fn clip(id: u64, path: &str) -> MediaRef {
        MediaRef {
            id: ClipId(id),
            path: PathBuf::from(path),
            size: 1,
            mtime_unix_ms: 1,
            duration: None,
        }
    }

    fn entry(path: &str, title: &str) -> RecentEntry {
        RecentEntry {
            path: PathBuf::from(path),
            title: title.into(),
            opened_unix_ms: 0,
        }
    }

    #[test]
    fn every_staleness_maps_to_a_banner_or_none() {
        for s in [
            Staleness::Fresh,
            Staleness::MediaChanged,
            Staleness::MediaMissing,
            Staleness::MediaUnreadable,
        ] {
            match (s, banner_kind(s)) {
                (Staleness::Fresh, None) => {}
                (Staleness::MediaChanged, Some(BannerKind::Changed)) => {}
                (Staleness::MediaMissing, Some(BannerKind::Missing)) => {}
                (Staleness::MediaUnreadable, Some(BannerKind::Unreadable)) => {}
                other => panic!("unexpected mapping {other:?}"),
            }
        }
        assert_ne!(BannerKind::Changed.code(), BannerKind::Missing.code());
    }

    #[test]
    fn banners_name_clips_and_skip_fresh_and_dismissed() {
        let clips = [
            clip(1, "/v/a.mp4"),
            clip(2, "/v/b.mp4"),
            clip(3, "/v/c.mp4"),
        ];
        let stale = [
            (ClipId(1), Staleness::MediaChanged),
            (ClipId(2), Staleness::MediaMissing),
            (ClipId(3), Staleness::Fresh),
        ];
        let all = banners(&stale, &clips, &[]);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].name, "a.mp4");
        assert_eq!(all[1].kind, BannerKind::Missing);
        let rest = banners(&stale, &clips, &[ClipId(1)]);
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0].clip, ClipId(2));
    }

    #[test]
    fn every_import_notice_maps_to_a_distinct_kind() {
        let all = [
            ImportNotice::SegmentDropped { index: 0 },
            ImportNotice::EndClamped { index: 4 },
            ImportNotice::MediaMissing,
        ];
        let vms: Vec<NoticeVm> = all.iter().map(notice_vm).collect();
        assert_eq!(vms[0], NoticeVm { kind: 0, number: 1 });
        assert_eq!(vms[1], NoticeVm { kind: 1, number: 5 });
        assert_eq!(vms[2].kind, 2);
        let mut kinds: Vec<i32> = vms.iter().map(|v| v.kind).collect();
        kinds.dedup();
        assert_eq!(kinds.len(), 3);
    }

    #[test]
    fn recent_names_use_title_then_file_stem() {
        let names = recent_names(&[
            entry("/p/one.sharpcut", "Holiday"),
            entry("/p/two.sharpcut", " "),
        ]);
        assert_eq!(names, ["Holiday", "two"]);
    }

    #[test]
    fn recent_names_disambiguate_duplicates() {
        let names = recent_names(&[
            entry("/a/proj/x.sharpcut", "x"),
            entry("/b/other/x.sharpcut", "x"),
            entry("/c/y.sharpcut", "y"),
        ]);
        assert_eq!(names, ["x (proj)", "x (other)", "y"]);
    }

    #[test]
    fn autosave_claim_needs_implicit_project_and_autosave_on() {
        assert!(claims_autosave(true, true, "movie"));
        assert!(!claims_autosave(true, false, "movie"));
        assert!(!claims_autosave(false, true, "trip"));
        assert!(!claims_autosave(true, true, ""));
    }

    #[test]
    fn title_follows_project_kind_and_autosave_setting() {
        use sharpcut_engine::settings::Settings;
        i_slint_backend_testing::init_no_event_loop();
        let win = MainWindow::new().unwrap();
        reset(true);
        FLOW.with_borrow_mut(|f| f.win = Some(win.as_weak()));
        let info = |explicit: Option<&str>| {
            SessionEvent::ProjectState(ProjectInfo {
                explicit_path: explicit.map(PathBuf::from),
                clips: vec![clip(1, "/v/movie.mp4")],
                needs_relink: false,
                audio_track: None,
                working_folder: None,
            })
        };
        let settings = |on: bool| {
            SessionEvent::SettingsChanged(Settings {
                autosave_project: on,
                ..Settings::default()
            })
        };
        let title = || state(&win).get_project_title().to_string();
        on_event(&win, &settings(true));
        on_event(&win, &info(None));
        assert_eq!(title(), "movie.mp4 (auto-saved)");
        on_event(&win, &settings(false));
        assert_eq!(title(), "movie.mp4");
        on_event(&win, &info(Some("/p/trip.sharpcut")));
        assert_eq!(title(), "movie.mp4");
        on_event(&win, &settings(true));
        assert_eq!(title(), "movie.mp4");
        on_event(&win, &info(None));
        assert_eq!(title(), "movie.mp4 (auto-saved)");
    }

    #[test]
    fn save_as_drops_the_extension() {
        assert_eq!(save_name("movie.mp4"), "movie");
        assert_eq!(save_name("a.b.sharpcut"), "a.b");
        assert_eq!(save_name(""), "project");
    }

    #[test]
    fn first_stale_prefers_missing() {
        let stale = [
            (ClipId(1), Staleness::MediaChanged),
            (ClipId(2), Staleness::MediaMissing),
        ];
        assert_eq!(first_stale(&stale), Some(ClipId(2)));
        assert_eq!(first_stale(&[]), None);
    }

    fn files(n: usize) -> Vec<PathBuf> {
        (0..n)
            .map(|i| PathBuf::from(format!("/v/{i}.mp4")))
            .collect()
    }

    #[test]
    fn route_files_cases() {
        assert!(
            matches!(route_files(false, false, files(1)), Routed::Send(UiCommand::OpenMedia(v)) if v.len() == 1)
        );
        assert!(matches!(route_files(true, false, files(1)), Routed::Ask(_)));
        assert!(matches!(
            route_files(false, false, files(3)),
            Routed::Ask(_)
        ));
        assert!(matches!(route_files(true, false, vec![]), Routed::Nothing));
    }

    fn reset(has_project: bool) {
        FLOW.with_borrow_mut(|f| {
            *f = Flow::default();
            f.has_project = has_project;
        });
    }

    fn sent() -> Vec<UiCommand> {
        FLOW.with_borrow(|f| f.sent.clone())
    }

    fn active_is_prompt() -> bool {
        FLOW.with_borrow(|f| matches!(f.modals.active(), Some(Modal::Prompt { .. })))
    }

    #[test]
    fn drop_files_opens_directly_without_a_project() {
        reset(false);
        drop_files(files(1));
        assert!(matches!(sent().as_slice(), [UiCommand::OpenMedia(v)] if v.len() == 1));
    }

    #[test]
    fn drop_files_asks_with_a_project_and_choosing_sends() {
        reset(true);
        drop_files(files(2));
        assert!(sent().is_empty() && active_is_prompt());
        choose(1);
        assert!(matches!(sent().as_slice(), [UiCommand::AddMedia(v)] if v.len() == 2));
        assert!(FLOW.with_borrow(|f| f.modals.active().is_none()));
    }

    #[test]
    fn disabled_merge_choice_sends_nothing() {
        reset(true);
        drop_files(files(2));
        choose(2);
        assert!(sent().is_empty());
    }

    #[test]
    fn drop_prompt_merge_opens_dialog_with_files() {
        i_slint_backend_testing::init_no_event_loop();
        let win = MainWindow::new().unwrap();
        let opened: std::rc::Rc<RefCell<Vec<String>>> = Default::default();
        let log = opened.clone();
        win.global::<MergeState>().on_open_with(move |files| {
            log.borrow_mut()
                .extend(slint::Model::iter(&files).map(String::from));
        });
        reset(true);
        FLOW.with_borrow_mut(|f| {
            f.win = Some(win.as_weak());
            f.merge_tool_available = true;
        });
        drop_files(files(2));
        choose(2);
        assert_eq!(opened.borrow().len(), 2);
        assert!(sent().is_empty());
        assert!(!state(&win).get_prompt_visible());
    }

    #[test]
    fn cancel_sends_nothing() {
        reset(true);
        drop_files(files(1));
        cancel_prompt();
        assert!(sent().is_empty());
        assert!(FLOW.with_borrow(|f| f.modals.active().is_none()));
    }

    #[test]
    fn second_drop_is_queued_not_lost_and_cancel_advances() {
        reset(true);
        drop_files(vec!["/v/a.mp4".into()]);
        drop_files(vec!["/v/b.mp4".into()]);
        FLOW.with_borrow(|f| {
            let Some(Modal::Prompt { files, .. }) = f.modals.active() else {
                panic!("no prompt")
            };
            assert_eq!(files, &vec![PathBuf::from("/v/a.mp4")]);
        });
        cancel_prompt();
        FLOW.with_borrow(|f| {
            let Some(Modal::Prompt { files, .. }) = f.modals.active() else {
                panic!("second prompt lost")
            };
            assert_eq!(files, &vec![PathBuf::from("/v/b.mp4")]);
        });
        choose(0);
        assert!(
            matches!(sent().as_slice(), [UiCommand::OpenMedia(v)] if v[0] == Path::new("/v/b.mp4"))
        );
    }

    #[test]
    fn notices_and_prompt_are_never_active_together() {
        reset(true);
        push_modal(Modal::Notices {
            rows: vec![],
            path: "/p/x.sharpcut".into(),
        });
        drop_files(files(1));
        assert!(!active_is_prompt());
        // A stale prompt callback must not dismiss the notices dialog.
        choose(0);
        cancel_prompt();
        assert!(FLOW.with_borrow(|f| matches!(f.modals.active(), Some(Modal::Notices { .. }))));
        close_notices();
        assert!(active_is_prompt());
    }

    #[test]
    fn file_actions_do_nothing_while_a_dialog_is_open() {
        i_slint_backend_testing::init_no_event_loop();
        let win = MainWindow::new().unwrap();
        reset(true);
        FLOW.with_borrow_mut(|f| {
            f.win = Some(win.as_weak());
            f.recents = vec![PathBuf::from("/p/x.sharpcut")];
        });
        wire(&win);
        let s = state(&win);
        push_modal(Modal::Notices {
            rows: vec![],
            path: "/p/x.sharpcut".into(),
        });
        assert!(s.get_modal_open());
        s.invoke_open_recent(0);
        s.invoke_relink();
        s.invoke_open_project();
        s.invoke_save_as();
        s.invoke_add_media();
        s.invoke_open_media();
        s.invoke_open_folder();
        assert!(sent().is_empty());
        close_notices();
        s.invoke_open_recent(0);
        assert!(matches!(sent().as_slice(), [UiCommand::OpenProject(_)]));
    }

    #[test]
    fn dropped_files_are_ignored_while_a_dialog_is_open() {
        i_slint_backend_testing::init_no_event_loop();
        let win = MainWindow::new().unwrap();
        for has_project in [false, true] {
            reset(has_project);
            FLOW.with_borrow_mut(|f| f.win = Some(win.as_weak()));
            let s = state(&win);
            for set in [
                crate::AppState::set_export_open,
                crate::AppState::set_export_progress_open,
                crate::AppState::set_settings_open,
            ] {
                set(&s, true);
                drop_files(files(1));
                drop_files(vec!["/p/x.sharpcut".into()]);
                set(&s, false);
                assert!(sent().is_empty());
                assert!(FLOW.with_borrow(|f| f.modals.active().is_none()));
            }
        }
        drop_files(vec!["/p/x.sharpcut".into()]);
        assert!(matches!(sent().as_slice(), [UiCommand::OpenProject(_)]));
    }

    #[test]
    fn files_opened_during_the_drop_check_are_handled_after_it() {
        i_slint_backend_testing::init_no_event_loop();
        let win = MainWindow::new().unwrap();
        reset(false);
        FLOW.with_borrow_mut(|f| f.win = Some(win.as_weak()));
        let s = state(&win);
        s.set_opening_waiting(true);
        drop_files(files(1));
        assert!(sent().is_empty());
        s.set_opening_waiting(false);
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(200));
        assert!(matches!(sent().as_slice(), [UiCommand::OpenMedia(_)]));
    }

    #[test]
    fn a_drop_check_does_not_replace_the_project_under_a_dialog() {
        i_slint_backend_testing::init_no_event_loop();
        let win = MainWindow::new().unwrap();
        reset(false);
        FLOW.with_borrow_mut(|f| f.win = Some(win.as_weak()));
        let s = state(&win);
        s.set_settings_open(true);
        let plan = plan_drop(files(1), |_| false);
        drop_checked(files(1), plan, None);
        assert!(sent().is_empty());
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(200));
        assert!(sent().is_empty());
        s.set_settings_open(false);
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(200));
        assert!(matches!(sent().as_slice(), [UiCommand::OpenMedia(_)]));
    }

    #[test]
    fn modal_open_stays_true_while_the_queue_advances() {
        i_slint_backend_testing::init_no_event_loop();
        let win = MainWindow::new().unwrap();
        reset(true);
        FLOW.with_borrow_mut(|f| f.win = Some(win.as_weak()));
        let s = state(&win);
        assert!(!s.get_modal_open());
        drop_files(files(2));
        push_modal(Modal::Notices {
            rows: vec![],
            path: "/p/x.sharpcut".into(),
        });
        assert!(s.get_prompt_visible() && !s.get_notices_visible() && s.get_modal_open());
        cancel_prompt();
        assert!(!s.get_prompt_visible() && s.get_notices_visible() && s.get_modal_open());
        close_notices();
        assert!(!s.get_modal_open());
    }

    #[test]
    fn move_selection_skips_disabled_merge() {
        reset(true);
        drop_files(files(2));
        move_selection(1);
        move_selection(1);
        let sel = FLOW.with_borrow(|f| match f.modals.active() {
            Some(Modal::Prompt { selected, .. }) => *selected,
            _ => 99,
        });
        assert_eq!(sel, 0);
    }

    #[test]
    fn open_clears_stale_but_add_media_keeps_it() {
        let stale = vec![(ClipId(1), Staleness::MediaMissing)];
        reset(true);
        FLOW.with_borrow_mut(|f| f.stale = stale.clone());
        send(UiCommand::AddMedia(files(1)));
        assert_eq!(FLOW.with_borrow(|f| f.stale.clone()), stale);
        send(UiCommand::OpenMedia(files(1)));
        assert!(FLOW.with_borrow(|f| f.stale.is_empty()));
        FLOW.with_borrow_mut(|f| f.stale = stale.clone());
        send(UiCommand::OpenProject(PathBuf::from("/p/x.sharpcut")));
        assert!(FLOW.with_borrow(|f| f.stale.is_empty()));
    }

    #[test]
    fn plan_drop_rules() {
        let none = |_: &Path| false;
        let p = |s: &str| PathBuf::from(s);
        let one = plan_drop(vec![p("/a/x.SHARPCUT")], none);
        assert_eq!(one.project, Some(p("/a/x.SHARPCUT")));
        assert!(one.media.is_empty() && one.note.is_none());

        let mixed = plan_drop(vec![p("/a/x.llc"), p("/a/v.mp4")], none);
        assert_eq!(mixed.project, None);
        assert_eq!(mixed.media, vec![p("/a/v.mp4")]);
        assert_eq!(mixed.note, Some(NOTE_PROJECTS_IGNORED));

        let two_projects = plan_drop(vec![p("/a/x.json"), p("/a/y.llc")], none);
        assert!(two_projects.media.is_empty() && two_projects.project.is_none());
        assert_eq!(two_projects.note, Some(NOTE_NOTHING_USABLE));

        let dup = plan_drop(vec![p("/a/v.mp4"), p("/a/v.mp4"), p("/a/w.mp4")], none);
        assert_eq!(dup.media, vec![p("/a/v.mp4"), p("/a/w.mp4")]);

        let dirs = plan_drop(vec![p("/a/folder"), p("/a/v.mp4")], |d| {
            d == Path::new("/a/folder")
        });
        assert_eq!(dirs.media, vec![p("/a/v.mp4")]);
        let only_dir = plan_drop(vec![p("/a/folder")], |_| true);
        assert_eq!(only_dir.folder, Some(p("/a/folder")));
        assert!(only_dir.media.is_empty() && only_dir.note.is_none());
        let two_dirs = plan_drop(vec![p("/a/f"), p("/a/g")], |_| true);
        assert_eq!(two_dirs.folder, None);
        assert_eq!(two_dirs.note, Some(NOTE_NOTHING_USABLE));
    }

    fn folder_of(n: usize) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..n {
            std::fs::write(dir.path().join(format!("{i}.mp4")), b"x").unwrap();
        }
        dir
    }

    #[test]
    fn a_dropped_folder_opens_directly_without_a_project() {
        let dir = folder_of(3);
        reset(false);
        drop_files(vec![dir.path().to_path_buf()]);
        assert!(matches!(
            sent().as_slice(),
            [UiCommand::OpenFolder { files, skipped: 0, add: false }] if files.len() == 3
        ));
    }

    #[test]
    fn a_folder_over_an_open_project_asks_to_replace_or_add() {
        for (choice, add) in [(0, false), (1, true)] {
            let dir = folder_of(2);
            reset(true);
            drop_files(vec![dir.path().to_path_buf()]);
            assert!(sent().is_empty() && active_is_prompt());
            choose(choice);
            assert!(matches!(
                sent().as_slice(),
                [UiCommand::OpenFolder { files, add: a, .. }] if files.len() == 2 && *a == add
            ));
        }
    }

    #[test]
    fn a_very_large_folder_is_confirmed_first() {
        let dir = folder_of(FOLDER_CONFIRM + 1);
        reset(false);
        read_folder(dir.path().to_path_buf());
        assert!(sent().is_empty() && active_is_prompt());
        choose(0);
        assert!(matches!(
            sent().as_slice(),
            [UiCommand::OpenFolder { files, add: false, .. }] if files.len() == FOLDER_CONFIRM + 1
        ));
        let dir = folder_of(FOLDER_CONFIRM);
        reset(false);
        read_folder(dir.path().to_path_buf());
        assert_eq!(sent().len(), 1);
    }

    #[test]
    fn drop_files_routes_a_single_project_file_to_open_project() {
        reset(true);
        drop_files(vec!["/p/trip.sharpcut".into()]);
        assert!(
            matches!(sent().as_slice(), [UiCommand::OpenProject(p)] if p == Path::new("/p/trip.sharpcut"))
        );
        assert!(!active_is_prompt());
    }

    #[test]
    fn drop_files_ignores_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        reset(false);
        let f = dir.path().join("v.mp4");
        drop_files(vec![f.clone(), f.clone()]);
        assert!(matches!(sent().as_slice(), [UiCommand::OpenMedia(v)] if v == &vec![f]));
    }

    #[test]
    fn relink_target_prefers_hint_then_missing() {
        let stale = [
            (ClipId(1), Staleness::MediaChanged),
            (ClipId(2), Staleness::MediaMissing),
        ];
        assert_eq!(relink_target(Some(ClipId(1)), &stale), Some(ClipId(1)));
        assert_eq!(relink_target(None, &stale), Some(ClipId(2)));
        assert_eq!(relink_target(None, &[]), None);
    }

    #[test]
    fn relink_command_needs_a_picked_file() {
        assert!(relink_command(ClipId(1), None).is_none());
        assert!(matches!(
            relink_command(ClipId(7), Some("/v/new.mp4".into())),
            Some(UiCommand::Relink { clip: ClipId(7), path }) if path == Path::new("/v/new.mp4")
        ));
    }

    #[test]
    fn request_relink_sends_only_with_a_stale_clip_and_a_pick() {
        reset(true);
        FLOW.with_borrow_mut(|f| f.test_pick = Some("/v/new.mp4".into()));
        request_relink(None);
        assert!(sent().is_empty());
        FLOW.with_borrow_mut(|f| {
            f.stale = vec![(ClipId(5), Staleness::MediaMissing)];
            f.test_pick = None;
        });
        request_relink(None);
        assert!(sent().is_empty());
        FLOW.with_borrow_mut(|f| f.test_pick = Some("/v/new.mp4".into()));
        request_relink(None);
        assert!(matches!(
            sent().as_slice(),
            [UiCommand::Relink {
                clip: ClipId(5),
                ..
            }]
        ));
    }

    #[test]
    fn menu_callback_and_banner_button_reach_the_same_relink() {
        i_slint_backend_testing::init_no_event_loop();
        let win = MainWindow::new().unwrap();
        reset(true);
        FLOW.with_borrow_mut(|f| {
            f.win = Some(win.as_weak());
            f.clips = vec![clip(5, "/v/a.mp4")];
            f.stale = vec![(ClipId(5), Staleness::MediaMissing)];
            f.test_pick = Some("/v/new.mp4".into());
        });
        wire(&win);
        refresh_banners();
        let s = state(&win);
        assert_eq!(s.get_banners().row_count(), 1);
        s.invoke_relink();
        s.invoke_banner_relink(0);
        let cmds = sent();
        assert_eq!(cmds.len(), 2);
        for c in cmds {
            assert!(
                matches!(c, UiCommand::Relink { clip: ClipId(5), path } if path == Path::new("/v/new.mp4"))
            );
        }
    }

    fn bound() -> (
        MainWindow,
        AppHandle,
        std::sync::Arc<std::sync::Mutex<Vec<UiCommand>>>,
    ) {
        i_slint_backend_testing::init_no_event_loop();
        let win = MainWindow::new().unwrap();
        let tmp = sharpcut_testmedia::process_dir("bound");
        let app = AppHandle::start(
            crate::app::AppDirs {
                config: tmp.join("cfg"),
                data: tmp.join("data"),
            },
            std::sync::Arc::new(NoVideo),
            Box::new(sharpcut_engine::audio::NullBackend::new()),
            Box::new(|_| {}),
        );
        let tapped = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let t = tapped.clone();
        app.set_tap(move |c| t.lock().unwrap().push(c.clone()));
        reset(true);
        bind_project(&win, &app);
        (win, app, tapped)
    }

    struct NoVideo;

    impl sharpcut_engine::player::VideoSink for NoVideo {
        fn present(&self, _: sharpcut_engine::player::PresentedFrame) {}
    }

    #[test]
    fn unsaved_changes_are_asked_about_before_a_project_is_replaced() {
        let (win, app, tapped) = bound();
        on_event(&win, &SessionEvent::Unsaved(true));
        let s = state(&win);
        for answer in [0, 2, 1] {
            tapped.lock().unwrap().clear();
            FLOW.with_borrow_mut(|f| f.stale = vec![(ClipId(1), Staleness::MediaChanged)]);
            send(UiCommand::OpenMedia(files(1)));
            assert!(s.get_save_question() && s.get_modal_open());
            assert!(tapped.lock().unwrap().is_empty());
            assert_eq!(FLOW.with_borrow(|f| f.stale.len()), 1);
            s.invoke_save_answer(answer);
            assert!(!s.get_save_question());
            let tapped = tapped.lock().unwrap().clone();
            match answer {
                0 => assert!(tapped.is_empty()),
                2 => assert!(matches!(tapped.as_slice(), [UiCommand::DiscardThen { .. }])),
                _ => assert!(matches!(tapped.as_slice(), [UiCommand::OpenMedia(_)])),
            }
            assert_eq!(
                FLOW.with_borrow(|f| f.stale.len()),
                usize::from(answer == 0)
            );
        }
        tapped.lock().unwrap().clear();
        app.send(UiCommand::OpenProject("/p/x.sharpcut".into()));
        assert!(s.get_save_question() && tapped.lock().unwrap().is_empty());
        s.invoke_save_answer(0);
        app.send(UiCommand::AddMedia(files(1)));
        assert_eq!(tapped.lock().unwrap().len(), 1);
        app.shutdown();
    }

    #[test]
    fn close_file_sends_close_and_asks_about_unsaved_changes_first() {
        let (win, app, tapped) = bound();
        let s = state(&win);
        s.set_media_open(true);
        s.invoke_close_file();
        assert!(matches!(
            tapped.lock().unwrap().as_slice(),
            [UiCommand::Close]
        ));

        tapped.lock().unwrap().clear();
        on_event(&win, &SessionEvent::Unsaved(true));
        s.invoke_close_file();
        assert!(s.get_save_question() && tapped.lock().unwrap().is_empty());
        s.invoke_save_answer(0);
        assert!(tapped.lock().unwrap().is_empty(), "cancel keeps the file");
        s.invoke_close_file();
        s.invoke_save_answer(1);
        assert!(matches!(
            tapped.lock().unwrap().as_slice(),
            [UiCommand::Save, UiCommand::Close] | [UiCommand::Close]
        ));
        app.shutdown();
    }

    #[test]
    fn the_empty_state_returns_when_the_session_reports_no_clips() {
        let (win, app, _) = bound();
        let s = state(&win);
        s.set_media_open(true);
        crate::bind::on_event(
            &win,
            &SessionEvent::ProjectState(ProjectInfo {
                explicit_path: None,
                clips: vec![MediaRef {
                    id: ClipId(0),
                    path: "/v/a.mp4".into(),
                    size: 1,
                    mtime_unix_ms: 0,
                    duration: None,
                }],
                needs_relink: false,
                audio_track: None,
                working_folder: None,
            }),
        );
        assert!(s.get_project_title().starts_with("a.mp4"));
        crate::bind::on_event(
            &win,
            &SessionEvent::ProjectState(ProjectInfo {
                explicit_path: None,
                clips: Vec::new(),
                needs_relink: false,
                audio_track: None,
                working_folder: None,
            }),
        );
        assert!(!s.get_media_open());
        assert_eq!(s.get_project_title(), "");
        assert!(!FLOW.with_borrow(|f| f.has_project));
        app.shutdown();
    }

    #[test]
    fn quitting_with_unsaved_changes_asks_first() {
        let (win, app, tapped) = bound();
        assert!(crate::bind::tools::may_quit(&win));
        on_event(&win, &SessionEvent::Unsaved(true));
        let s = state(&win);
        assert!(!crate::bind::tools::may_quit(&win));
        assert!(s.get_save_question());
        s.invoke_save_answer(0);
        assert_eq!(FLOW.with_borrow(|f| f.quits), 0);
        assert!(!crate::bind::tools::may_quit(&win));
        s.invoke_save_answer(2);
        assert_eq!(FLOW.with_borrow(|f| f.quits), 1);
        assert!(!crate::bind::tools::may_quit(&win));
        s.invoke_save_answer(1);
        assert!(matches!(
            tapped.lock().unwrap().as_slice(),
            [UiCommand::DiscardChanges, UiCommand::Save]
        ));
        assert_eq!(FLOW.with_borrow(|f| f.quits), 1, "not before it is saved");
        on_event(&win, &SessionEvent::Unsaved(false));
        assert_eq!(FLOW.with_borrow(|f| f.quits), 2);
        app.shutdown();
    }

    #[test]
    fn a_save_as_without_a_file_brings_the_banners_back() {
        let (win, app, tapped) = bound();
        on_event(&win, &SessionEvent::Unsaved(true));
        FLOW.with_borrow_mut(|f| f.stale = vec![(ClipId(1), Staleness::MediaChanged)]);
        send(UiCommand::Close);
        state(&win).invoke_save_answer(1);
        assert!(FLOW.with_borrow(|f| f.stale.is_empty()));
        tapped.lock().unwrap().clear();
        let next = Some(Box::new(UiCommand::Close));
        on_event(&win, &SessionEvent::SaveAsNeeded(next));
        assert_eq!(FLOW.with_borrow(|f| f.stale.len()), 1);
        assert!(tapped.lock().unwrap().is_empty());
        app.shutdown();
    }

    #[test]
    fn a_save_refused_for_a_newer_project_does_not_quit_later() {
        let (win, app, _) = bound();
        on_event(&win, &SessionEvent::Unsaved(true));
        assert!(!crate::bind::tools::may_quit(&win));
        state(&win).invoke_save_answer(1);
        let refused = MessageKey::SessionProjectNewer { save: true };
        on_event(&win, &SessionEvent::Rejected(refused));
        on_event(&win, &SessionEvent::Unsaved(false));
        assert_eq!(FLOW.with_borrow(|f| f.quits), 0);
        app.shutdown();
    }

    /// A real session whose cut could not be saved: a file is where the folder should be.
    struct Failing {
        win: MainWindow,
        app: AppHandle,
        events: std::sync::Arc<std::sync::Mutex<Vec<SessionEvent>>>,
        dir: tempfile::TempDir,
        segments: usize,
        open: PathBuf,
        explicit: Option<PathBuf>,
        refused: usize,
    }

    impl Failing {
        fn new() -> Failing {
            Failing::with(false, |f, _| {
                std::fs::write(f.implicit(), "in the way").unwrap();
            })
        }

        /// `spoil` gets the video and leaves autosave no place.
        fn with(autosave: bool, spoil: impl FnOnce(&Failing, &Path)) -> Failing {
            let win = MainWindow::new().unwrap();
            let dir = tempfile::tempdir().unwrap();
            let config = dir.path().join("cfg");
            std::fs::create_dir_all(&config).unwrap();
            std::fs::create_dir_all(dir.path().join("data")).unwrap();
            let settings = sharpcut_engine::settings::Settings {
                autosave_project: autosave,
                ..Default::default()
            };
            settings
                .save(&sharpcut_engine::settings::settings_path(&config))
                .unwrap();
            let events: std::sync::Arc<std::sync::Mutex<Vec<SessionEvent>>> = Default::default();
            let seen = events.clone();
            let app = AppHandle::start(
                crate::app::AppDirs {
                    config,
                    data: dir.path().join("data"),
                },
                std::sync::Arc::new(NoVideo),
                Box::new(sharpcut_engine::audio::NullBackend::new()),
                Box::new(move |e| seen.lock().unwrap().push(e)),
            );
            reset(false);
            bind_project(&win, &app);
            let mut f = Failing {
                win,
                app,
                events,
                dir,
                segments: 0,
                open: PathBuf::new(),
                explicit: None,
                refused: 0,
            };
            let media = f.video("a.mp4");
            spoil(&f, &media);
            f.app.send(UiCommand::OpenMedia(vec![media.clone()]));
            f.until("the video", |f| f.open == media);
            f.app.send(UiCommand::InsertCut);
            f.until("unsaved", |f| f.app.unsaved());
            f
        }

        fn video(&self, name: &str) -> PathBuf {
            use sharpcut_testmedia::{Cont, Kind, generate};
            let path = std::fs::canonicalize(self.dir.path()).unwrap().join(name);
            std::fs::copy(&generate(Kind::ClosedGop, Cont::Mp4).path, &path).unwrap();
            path
        }

        fn implicit(&self) -> PathBuf {
            self.dir.path().join("data").join("implicit")
        }

        fn unblock(&self) {
            std::fs::remove_file(self.implicit()).unwrap();
        }

        fn pump(&mut self) {
            let events: Vec<SessionEvent> = self.events.lock().unwrap().drain(..).collect();
            for e in events {
                match &e {
                    SessionEvent::SegmentsChanged(s, _) => {
                        self.segments = s.len();
                        let clip = FLOW.with_borrow(|f| f.clips.first().map(|c| c.path.clone()));
                        self.open = clip.unwrap_or_default();
                    }
                    SessionEvent::ProjectState(i) => {
                        self.explicit = i.explicit_path.clone();
                        if i.clips.is_empty() {
                            self.open = PathBuf::new();
                        }
                    }
                    SessionEvent::Rejected(_) => self.refused += 1,
                    _ => {}
                }
                on_event(&self.win, &e);
            }
        }

        fn until(&mut self, what: &str, is: impl Fn(&Failing) -> bool) {
            let end = Instant::now() + Duration::from_secs(20);
            loop {
                self.pump();
                if is(self) {
                    return;
                }
                assert!(Instant::now() < end, "no {what}");
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        fn asked(&self) -> bool {
            state(&self.win).get_save_question()
        }

        fn answer(&self, answer: i32) {
            assert!(self.asked());
            state(&self.win).invoke_save_answer(answer);
            assert!(!self.asked());
        }

        fn quits(&self) -> usize {
            FLOW.with_borrow(|f| f.quits)
        }

        /// Segments of the only project file in the folder.
        fn saved(&self, folder: &Path) -> Option<usize> {
            let mut files = std::fs::read_dir(folder).ok()?;
            let file = files.find_map(|e| {
                let path = e.unwrap().path();
                has_project_extension(&path).then_some(path)
            })?;
            let project = sharpcut_engine::project::Project::read(&file).unwrap();
            Some(project.segments.len())
        }

        fn pick(&self, name: &str) -> PathBuf {
            let path = self.dir.path().join(name);
            FLOW.with_borrow_mut(|f| f.test_pick = Some(path.clone()));
            path
        }

        fn other_project(&self) -> PathBuf {
            let folder = self.dir.path().join("other");
            std::fs::create_dir_all(&folder).unwrap();
            let path = folder.join("p.sharpcut");
            let text = format!(
                "(format_version: 1, clips: [(id: 0, path: {:?}, size: 1, mtime_unix_ms: 1)], segments: [])",
                self.video("b.mp4").to_string_lossy()
            );
            std::fs::write(&path, text).unwrap();
            path
        }

        fn leave(&self, how: &str) {
            let s = state(&self.win);
            match how {
                "media" => send(UiCommand::OpenMedia(vec![self.video("b.mp4")])),
                "folder" => send(UiCommand::OpenFolder {
                    files: vec![self.video("b.mp4")],
                    skipped: 0,
                    add: false,
                }),
                "project" => send(UiCommand::OpenProject(self.other_project())),
                "recent" => {
                    let project = self.other_project();
                    FLOW.with_borrow_mut(|f| f.recents = vec![project]);
                    s.invoke_open_recent(0);
                }
                "address" => self.app.send(UiCommand::OpenUrl {
                    url: "http://127.0.0.1:1/x.mp4".into(),
                    credentials: None,
                    add: false,
                    download: false,
                }),
                "close" => {
                    s.set_media_open(true);
                    s.invoke_close_file();
                }
                _ => unreachable!("{how}"),
            }
        }

        fn settle(&mut self) {
            std::thread::sleep(Duration::from_millis(200));
            self.pump();
        }
    }

    impl Drop for Failing {
        fn drop(&mut self) {
            self.app.shutdown();
        }
    }

    #[test]
    fn after_a_failed_autosave_everything_that_replaces_the_project_asks() {
        i_slint_backend_testing::init_no_event_loop();
        for how in ["media", "folder", "project", "recent", "address", "close"] {
            for answer in ["cancel", "no file chosen", "discard", "save", "save as"] {
                let what = format!("{how}: {answer}");
                let mut f = Failing::new();
                let own = f.implicit();
                let folder = f.dir.path().to_path_buf();
                f.leave(how);
                assert!(f.asked(), "{what}");
                let refused = f.refused;
                match answer {
                    "cancel" => f.answer(0),
                    "discard" => f.answer(2),
                    "save" => {
                        f.unblock();
                        f.answer(1);
                    }
                    "save as" => {
                        f.pick("mine.sharpcut");
                        f.answer(1);
                    }
                    _ => f.answer(1),
                }
                if ["cancel", "no file chosen"].contains(&answer) {
                    f.settle();
                    assert_eq!(f.open.file_name().unwrap(), "a.mp4", "{what}");
                    assert!(f.segments == 1 && f.app.unsaved(), "{what}");
                    assert_eq!((f.refused, f.app.answering()), (refused, false), "{what}");
                    continue;
                }
                match how {
                    // It cannot be reached.
                    "address" => f.until(&what, |f| f.refused > refused),
                    "close" => f.until(&what, |f| f.open.as_os_str().is_empty()),
                    _ => f.until(&what, |f| f.open.ends_with("b.mp4")),
                }
                assert!(!f.asked(), "{what}: asked twice");
                match answer {
                    "save" => assert_eq!(f.saved(&own), Some(1), "{what}"),
                    "save as" => assert_eq!(f.saved(&folder), Some(1), "{what}"),
                    _ => assert_eq!(f.saved(&folder), None, "{what}"),
                }
            }
        }
    }

    #[test]
    fn after_a_failed_autosave_quitting_asks() {
        i_slint_backend_testing::init_no_event_loop();
        let mut f = Failing::new();
        let quit = |f: &Failing| assert!(!crate::bind::tools::may_quit(&f.win));
        quit(&f);
        f.answer(0);
        quit(&f);
        f.answer(1);
        f.settle();
        assert_eq!(f.quits(), 0, "no file was chosen");
        quit(&f);
        f.answer(2);
        assert_eq!(f.quits(), 1);
    }

    #[test]
    fn quitting_asks_beside_a_newer_implicit_project() {
        use sharpcut_engine::store::{MediaIdentity, ProjectStore};
        i_slint_backend_testing::init_no_event_loop();
        let mut newer = PathBuf::new();
        let mut f = Failing::with(false, |f, video| {
            let id = MediaIdentity::of(video).unwrap();
            newer = ProjectStore::new(f.dir.path().join("data")).implicit_path(&[id]);
            std::fs::create_dir_all(f.implicit()).unwrap();
            std::fs::write(&newer, "(format_version: 2)").unwrap();
        });
        assert!(!crate::bind::tools::may_quit(&f.win));
        f.answer(1);
        f.settle();
        assert_eq!(f.quits(), 0);
        assert!(!crate::bind::tools::may_quit(&f.win));
        f.answer(2);
        assert_eq!(f.quits(), 1);
        f.app.shutdown();
        let text = std::fs::read_to_string(newer).unwrap();
        assert_eq!(text, "(format_version: 2)");
    }

    /// The permission bits mean nothing to root.
    #[cfg(unix)]
    #[test]
    fn quitting_asks_when_both_folders_are_read_only() {
        use std::os::unix::fs::PermissionsExt;
        i_slint_backend_testing::init_no_event_loop();
        let mode = |path: &Path, bits| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(bits)).unwrap();
        };
        let probe = tempfile::tempdir().unwrap();
        mode(probe.path(), 0o555);
        if std::fs::write(probe.path().join("probe"), "").is_ok() {
            return;
        }
        let mut f = Failing::with(true, |f, _| {
            mode(&f.dir.path().join("data"), 0o555);
            mode(f.dir.path(), 0o555);
        });
        let quit = |f: &Failing| assert!(!crate::bind::tools::may_quit(&f.win));
        quit(&f);
        f.answer(1);
        f.settle();
        assert_eq!(f.quits(), 0, "no file was chosen");
        quit(&f);
        mode(f.dir.path(), 0o755);
        mode(&f.dir.path().join("data"), 0o755);
        f.answer(1);
        f.until("quit", |f| f.quits() == 1);
        assert_eq!(f.saved(&f.implicit()), Some(1));
    }

    #[test]
    fn quitting_goes_on_after_a_save_into_a_chosen_file() {
        i_slint_backend_testing::init_no_event_loop();
        let mut f = Failing::new();
        f.pick("mine.sharpcut");
        assert!(!crate::bind::tools::may_quit(&f.win));
        f.answer(1);
        f.until("quit", |f| f.quits() == 1);
        assert_eq!(f.saved(f.dir.path()), Some(1));
    }

    #[test]
    fn quitting_goes_on_after_a_save_that_works_again() {
        i_slint_backend_testing::init_no_event_loop();
        // Before autosave tries again, and after it did.
        for late in [false, true] {
            let mut f = Failing::new();
            assert!(!crate::bind::tools::may_quit(&f.win));
            f.unblock();
            if late {
                f.until("autosave", |f| !f.app.unsaved());
            }
            f.answer(1);
            f.until("quit", |f| f.quits() == 1);
            assert_eq!(f.saved(&f.implicit()), Some(1));
        }
    }

    #[test]
    fn a_save_that_fails_again_stays_and_does_not_quit_later() {
        i_slint_backend_testing::init_no_event_loop();
        let mut f = Failing::new();
        let path = f.dir.path().join("mine.sharpcut");
        f.app.send(UiCommand::SaveAs(path.clone()));
        f.until("saved", |f| !f.app.unsaved());
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir_all(path.join("in the way")).unwrap();
        let autosave = |on| sharpcut_engine::settings::Settings {
            autosave_project: on,
            ..Default::default()
        };
        f.app.send(UiCommand::UpdateSettings(autosave(true)));
        f.app.send(UiCommand::ClearSegments);
        f.until("unsaved", |f| f.app.unsaved());
        assert!(!crate::bind::tools::may_quit(&f.win));
        let refused = f.refused;
        f.answer(1);
        f.until("refusal", |f| f.refused > refused);
        std::fs::remove_dir_all(&path).unwrap();
        f.until("autosave", |f| !f.app.unsaved());
        assert_eq!(f.quits(), 0);
        assert!(crate::bind::tools::may_quit(&f.win));
        assert_eq!(f.saved(f.dir.path()), Some(0));
    }

    #[test]
    fn reopening_the_video_after_save_as_opens_the_file_that_was_chosen() {
        i_slint_backend_testing::init_no_event_loop();
        let mut f = Failing::new();
        let path = f.pick("mine.sharpcut");
        let before = f.app.replaced();
        send(UiCommand::OpenMedia(vec![f.open.clone()]));
        f.answer(1);
        f.until("saved", |f| !f.app.unsaved());
        f.settle();
        f.until("reopened", |f| f.open.ends_with("a.mp4"));
        assert!(f.app.replaced() > before);
        assert_eq!((f.segments, f.explicit.clone()), (1, Some(path)));
    }

    #[test]
    fn the_title_claims_no_autosave_while_it_fails() {
        let (win, app, _) = bound();
        let s = state(&win);
        on_event(
            &win,
            &SessionEvent::ProjectState(ProjectInfo {
                explicit_path: None,
                clips: vec![clip(0, "/v/a.mp4")],
                needs_relink: false,
                audio_track: None,
                working_folder: None,
            }),
        );
        let claimed = s.get_project_title();
        on_event(&win, &SessionEvent::Unsaved(true));
        assert_eq!(s.get_project_title(), "a.mp4");
        on_event(&win, &SessionEvent::Unsaved(false));
        assert_eq!(s.get_project_title(), claimed);
        assert_ne!(claimed, "a.mp4");
        app.shutdown();
    }

    fn offer(name: &str) -> SessionEvent {
        SessionEvent::Recovery(Some(sharpcut_engine::session::RecoveryOffer {
            name: name.into(),
            saved_unix_ms: 1_700_000_000_000,
        }))
    }

    #[test]
    fn a_recovery_copy_is_offered_and_each_answer_is_sent() {
        let (win, app, tapped) = bound();
        let s = state(&win);
        for (answer, want) in [
            (1, RecoveryAnswer::Restore),
            (2, RecoveryAnswer::Discard),
            (0, RecoveryAnswer::Keep),
        ] {
            tapped.lock().unwrap().clear();
            on_event(&win, &offer("trip"));
            assert!(s.get_recovery_question() && s.get_modal_open());
            assert_eq!(s.get_recovery_name(), "trip");
            assert_eq!(s.get_recovery_time().len(), "2023-11-14 22:13".len());
            s.invoke_recovery_answer(answer);
            assert!(!s.get_recovery_question());
            assert!(matches!(
                tapped.lock().unwrap().as_slice(),
                [UiCommand::Recover(a)] if *a == want
            ));
        }
        on_event(&win, &offer("trip"));
        on_event(&win, &SessionEvent::Recovery(None));
        assert!(!s.get_recovery_question());
        app.shutdown();
    }

    #[test]
    fn restoring_over_unsaved_changes_asks_about_them_first() {
        let (win, app, tapped) = bound();
        let s = state(&win);
        on_event(&win, &SessionEvent::Unsaved(true));
        on_event(&win, &offer("trip"));
        s.invoke_recovery_answer(1);
        assert!(s.get_save_question() && tapped.lock().unwrap().is_empty());
        s.invoke_save_answer(1);
        assert!(matches!(
            tapped.lock().unwrap().as_slice(),
            [UiCommand::Recover(RecoveryAnswer::Restore)]
        ));
        app.shutdown();
    }

    #[test]
    fn a_discard_waits_for_the_question_about_running_jobs() {
        let (win, app, tapped) = bound();
        let s = state(&win);
        let jobs = win.global::<crate::JobsState>();
        crate::bind::tools::bind_all_tools(&win, &app);
        jobs.set_active(1);
        on_event(&win, &SessionEvent::Unsaved(true));
        let discards = || {
            let tapped = tapped.lock().unwrap();
            tapped
                .iter()
                .filter(|c| matches!(c, UiCommand::DiscardChanges))
                .count()
        };
        assert!(!crate::bind::tools::may_quit(&win));
        s.invoke_save_answer(2);
        assert!(jobs.get_quit_confirm());
        jobs.invoke_quit_dismissed();
        assert_eq!(discards(), 0, "the app stays");

        assert!(!crate::bind::tools::may_quit(&win));
        s.invoke_save_answer(2);
        jobs.invoke_quit_confirmed();
        assert_eq!(discards(), 1);
        app.shutdown();
    }

    #[test]
    fn a_file_from_outside_waits_for_the_recovery_question() {
        let (win, app, tapped) = bound();
        let s = state(&win);
        let later = || i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(250));
        FLOW.with_borrow_mut(|f| f.has_project = false);
        for (answer, opens) in [(0, true), (2, true), (1, false)] {
            tapped.lock().unwrap().clear();
            on_event(&win, &offer("trip"));
            drop_files(files(1));
            later();
            assert!(tapped.lock().unwrap().is_empty(), "{answer}");
            s.invoke_recovery_answer(answer);
            later();
            let opened = tapped
                .lock()
                .unwrap()
                .iter()
                .any(|c| matches!(c, UiCommand::OpenMedia(_)));
            assert_eq!(opened, opens, "{answer}");
            opening::set_waiting(&win, false);
            later();
        }
        app.shutdown();
    }

    #[test]
    fn a_relink_that_drops_segments_is_confirmed() {
        let (win, app, tapped) = bound();
        let s = state(&win);
        for anyway in [false, true] {
            on_event(
                &win,
                &SessionEvent::RelinkConfirm {
                    clip: ClipId(3),
                    path: "/v/short.mp4".into(),
                    dropped: 2,
                },
            );
            assert_eq!(s.get_relink_question(), 2);
            assert!(s.get_modal_open());
            s.invoke_relink_answer(anyway);
            assert_eq!(s.get_relink_question(), 0);
            assert_eq!(tapped.lock().unwrap().len(), usize::from(anyway));
        }
        assert!(matches!(
            tapped.lock().unwrap()[0],
            UiCommand::RelinkAnyway {
                clip: ClipId(3),
                ..
            }
        ));
        app.shutdown();
    }

    #[test]
    fn relink_stays_available_when_nothing_is_flagged() {
        reset(true);
        FLOW.with_borrow_mut(|f| {
            f.clips = vec![clip(4, "/v/a.mp4"), clip(5, "/v/b.mp4")];
            f.test_pick = Some("/v/new.mp4".into());
        });
        request_relink(None);
        request_relink(Some(ClipId(5)));
        request_relink(None);
        let clips: Vec<u64> = sent()
            .iter()
            .filter_map(|c| match c {
                UiCommand::Relink { clip, .. } => Some(clip.0),
                _ => None,
            })
            .collect();
        assert_eq!(clips, [4, 5, 4]);
    }

    #[test]
    fn save_writes_a_project_file_and_marks_what_is_unsaved() {
        let (win, app, tapped) = bound();
        let s = state(&win);
        on_event(&win, &SessionEvent::Unsaved(true));
        assert!(s.get_project_unsaved());
        FLOW.with_borrow_mut(|f| f.implicit = false);
        s.invoke_save_project();
        assert!(matches!(
            tapped.lock().unwrap().as_slice(),
            [UiCommand::Save]
        ));
        on_event(&win, &SessionEvent::Unsaved(false));
        assert!(!s.get_project_unsaved());
        app.shutdown();
    }

    #[test]
    fn relink_with_nothing_flagged_takes_the_clip_under_the_playhead_and_names_it() {
        reset(true);
        FLOW.with_borrow_mut(|f| {
            f.clips = vec![clip(4, "/v/a.mp4"), clip(5, "/v/b.mp4")];
            f.offsets = vec![0, 10_000_000];
            f.playhead = 12_000_000;
            f.test_pick = Some("/v/new.mp4".into());
        });
        request_relink(None);
        assert!(matches!(
            sent().last(),
            Some(UiCommand::Relink {
                clip: ClipId(5),
                ..
            })
        ));
        assert_eq!(FLOW.with_borrow(|f| f.relink_named.clone()), "b.mp4");
        FLOW.with_borrow_mut(|f| f.playhead = 0);
        request_relink(None);
        assert!(matches!(
            sent().last(),
            Some(UiCommand::Relink {
                clip: ClipId(4),
                ..
            })
        ));
    }
}
