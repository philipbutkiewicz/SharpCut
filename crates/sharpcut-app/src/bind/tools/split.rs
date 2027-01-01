use std::cell::RefCell;
use std::path::PathBuf;
use std::time::Duration;

use sharpcut_engine::export::types::OutputLocation;
use sharpcut_engine::session::{SessionEvent, SplitCommand, SplitEvent, UiCommand};
use sharpcut_engine::settings::Settings;
use sharpcut_engine::split::{SplitOptions, SplitPlan, SplitStatus};
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};

use super::batch::common_folder;
use crate::app::AppHandle;
use crate::bind::state;
use crate::ui_bridge::format_time;
use crate::{JobsState, MainWindow, SplitRow, SplitState};

const DEBOUNCE: Duration = Duration::from_millis(200);

#[derive(Default)]
struct View {
    app: Option<AppHandle>,
    settings: Settings,
    files: Vec<PathBuf>,
    shown: Vec<PathBuf>,
    plan: Option<SplitPlan>,
    pending: bool,
    request_id: u64,
    // Bumped on opening and Clear, so that a late file dialog adds nothing.
    list: u64,
    listing: u32,
    /// The last part length that was a number; the list is checked with it.
    minutes: u32,
}

thread_local! {
    static VIEW: RefCell<View> = RefCell::new(View::default());
    static TYPING: Timer = Timer::default();
}

fn with<R>(f: impl FnOnce(&mut View) -> R) -> R {
    VIEW.with_borrow_mut(f)
}

pub fn bind(win: &MainWindow, app: &AppHandle) {
    with(|v| {
        *v = View {
            app: Some(app.clone()),
            ..View::default()
        };
    });
    let s = win.global::<SplitState>();
    on!(win, s, on_open, |win| open(&win));
    on!(win, s, on_close, |win| close(&win));
    on!(win, s, on_add_files, |win| pick_files(&win));
    on!(win, s, on_add_folder, |win| pick_folder(&win));
    on!(win, s, on_add_paths, |win, paths| {
        add(&win, paths.iter().map(|p| PathBuf::from(p.as_str())))
    });
    on!(win, s, on_remove, |win, row| remove(&win, row as usize));
    on!(win, s, on_clear, |win| clear(&win));
    on!(win, s, on_changed, |win| {
        crate::bind::mark_edited(&win);
        changed(&win);
    });
    on!(win, s, on_minutes_edited, |win| {
        crate::bind::mark_edited(&win);
        minutes_edited(&win);
    });
    on!(win, s, on_pick_folder, |win| pick_output(&win));
    on!(win, s, on_set_folder, |win, path| set_folder(&win, path));
    on!(win, s, on_start, |win| start(&win));
    let weak = win.as_weak();
    s.on_drop_files(move |paths| {
        let Some(win) = weak.upgrade() else {
            return false;
        };
        if !win.global::<SplitState>().get_shown() {
            return false;
        }
        add(&win, paths.iter().map(|p| PathBuf::from(p.as_str())));
        true
    });
}

fn open(win: &MainWindow) {
    let (location, folder, after, minutes) = with(|v| {
        v.files.clear();
        v.shown.clear();
        v.plan = None;
        v.pending = false;
        v.list += 1;
        v.listing = 0;
        v.request_id += 1;
        v.minutes = v.settings.split_minutes;
        (
            v.settings.export.location,
            v.settings.export.working_folder.clone(),
            v.settings.after.split,
            v.minutes,
        )
    });
    let s = win.global::<SplitState>();
    s.set_rows(ModelRc::default());
    s.set_ready(0);
    s.set_busy(false);
    s.set_none_found(false);
    s.set_unread(false);
    s.set_subfolders(false);
    s.set_minutes_text(minutes.to_string().into());
    s.set_minutes_invalid(false);
    s.set_location(i32::from(location == OutputLocation::WorkingFolder));
    let folder = folder.map(|f| f.display().to_string());
    s.set_folder(folder.unwrap_or_default().into());
    s.set_after(crate::bind::after::index(after));
    s.set_can_start(false);
    s.set_shown(true);
    state(win).set_tool_dialog_open(true);
}

fn close(win: &MainWindow) {
    let s = win.global::<SplitState>();
    if !s.get_shown() {
        return;
    }
    TYPING.with(Timer::stop);
    with(|v| {
        v.list += 1;
        v.request_id += 1;
        v.plan = None;
    });
    cancel_check();
    s.set_shown(false);
    let app = state(win);
    app.set_tool_dialog_open(false);
    app.set_text_editing(false);
}

fn options(win: &MainWindow) -> SplitOptions {
    let s = win.global::<SplitState>();
    let folder = s.get_folder();
    SplitOptions {
        minutes: with(|v| v.minutes),
        location: if s.get_location() == 1 {
            OutputLocation::WorkingFolder
        } else {
            OutputLocation::NextToSource
        },
        working_folder: (!folder.is_empty()).then(|| PathBuf::from(folder.as_str())),
        after: crate::bind::after::mode(s.get_after()),
    }
}

fn invalidate(win: &MainWindow) {
    with(|v| {
        v.request_id += 1;
        v.plan = None;
    });
    cancel_check();
    win.global::<SplitState>().set_can_start(false);
}

fn changed(win: &MainWindow) {
    TYPING.with(Timer::stop);
    if let Some(minutes) = typed_minutes(win) {
        with(|v| v.minutes = minutes);
    }
    invalidate(win);
    send_check(win);
}

pub(crate) fn part_minutes(text: &str) -> Option<u32> {
    text.trim().parse().ok().filter(|m| *m > 0)
}

fn typed_minutes(win: &MainWindow) -> Option<u32> {
    part_minutes(&win.global::<SplitState>().get_minutes_text())
}

fn minutes_edited(win: &MainWindow) {
    let s = win.global::<SplitState>();
    s.set_minutes_invalid(typed_minutes(win).is_none());
    // A running check goes on: no other one follows if the text ends up no number.
    s.set_can_start(false);
    let weak = win.as_weak();
    TYPING.with(|t| {
        t.start(TimerMode::SingleShot, DEBOUNCE, move || {
            if let Some(win) = weak.upgrade()
                && win.global::<SplitState>().get_shown()
                && typed_minutes(&win).is_some()
            {
                changed(&win);
            }
        });
    });
}

fn send(cmd: SplitCommand) {
    if let Some(app) = with(|v| v.app.clone()) {
        app.send(UiCommand::Split(cmd));
    }
}

fn cancel_check() {
    if with(|v| std::mem::take(&mut v.pending)) {
        send(SplitCommand::CancelCheck);
    }
}

fn send_check(win: &MainWindow) {
    let s = win.global::<SplitState>();
    let options = options(win);
    let (request_id, files, listing) = with(|v| (v.request_id, v.files.clone(), v.listing > 0));
    if files.is_empty() {
        with(|v| v.shown.clear());
        s.set_rows(ModelRc::default());
        s.set_ready(0);
        s.set_busy(listing);
        return;
    }
    s.set_busy(true);
    with(|v| v.pending = true);
    send(SplitCommand::Check {
        request_id,
        files,
        options,
    });
}

fn add(win: &MainWindow, paths: impl Iterator<Item = PathBuf>) {
    let s = win.global::<SplitState>();
    if !s.get_shown() {
        return;
    }
    crate::bind::mark_edited(win);
    s.set_none_found(false);
    let subfolders = s.get_subfolders();
    for path in paths {
        if path.is_dir() {
            let token = with(|v| {
                v.listing += 1;
                v.list
            });
            send(SplitCommand::ListFolder {
                token,
                dir: path,
                subfolders,
            });
        } else {
            with(|v| {
                if !v.files.contains(&path) {
                    v.files.push(path);
                }
            });
        }
    }
    changed(win);
}

fn listed(win: &MainWindow, token: u64, files: &[PathBuf], incomplete: bool) {
    let s = win.global::<SplitState>();
    let current = with(|v| {
        let current = v.list == token;
        if current {
            v.listing = v.listing.saturating_sub(1);
            for f in files {
                if !v.files.contains(f) {
                    v.files.push(f.clone());
                }
            }
        }
        current
    });
    if !current || !s.get_shown() {
        return;
    }
    if incomplete {
        s.set_unread(true);
    } else if files.is_empty() {
        s.set_none_found(true);
    }
    changed(win);
}

fn remove(win: &MainWindow, row: usize) {
    let s = win.global::<SplitState>();
    let removed = with(|v| {
        if row >= v.shown.len() {
            return false;
        }
        let path = v.shown.remove(row);
        v.files.retain(|f| *f != path);
        true
    });
    if !removed {
        return;
    }
    // At once, so that a second click hits the row it aims at.
    let rows: Vec<SplitRow> = s
        .get_rows()
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != row)
        .map(|(_, r)| r)
        .collect();
    s.set_ready(rows.iter().filter(|r| r.status == 0).count() as i32);
    s.set_rows(ModelRc::new(VecModel::from(rows)));
    crate::bind::mark_edited(win);
    changed(win);
}

fn clear(win: &MainWindow) {
    with(|v| {
        v.files.clear();
        v.list += 1;
        v.listing = 0;
    });
    let s = win.global::<SplitState>();
    s.set_none_found(false);
    s.set_unread(false);
    changed(win);
}

fn set_folder(win: &MainWindow, path: SharedString) {
    let s = win.global::<SplitState>();
    if s.get_shown() {
        s.set_folder(path);
        changed(win);
    }
}

fn pick<F>(win: &MainWindow, task: F, then: impl FnOnce(&MainWindow, Vec<PathBuf>) + 'static)
where
    F: std::future::Future<Output = Option<Vec<rfd::FileHandle>>> + 'static,
{
    let weak = win.as_weak();
    let list = with(|v| v.list);
    let _ = slint::spawn_local(async move {
        let Some(picked) = task.await else { return };
        if let Some(win) = weak.upgrade()
            && with(|v| v.list) == list
        {
            then(
                &win,
                picked.iter().map(|f| f.path().to_path_buf()).collect(),
            );
        }
    });
}

fn pick_files(win: &MainWindow) {
    let s = win.global::<SplitState>();
    let dialog = crate::bind::project::media_dialog(
        s.get_add_title().as_str(),
        s.get_filter_video().as_str(),
        s.get_filter_all().as_str(),
    );
    pick(win, dialog.pick_files(), |win, paths| {
        add(win, paths.into_iter())
    });
}

fn pick_folder(win: &MainWindow) {
    let dialog = rfd::AsyncFileDialog::new();
    let task = async move { dialog.pick_folder().await.map(|f| vec![f]) };
    pick(win, task, |win, paths| add(win, paths.into_iter()));
}

fn pick_output(win: &MainWindow) {
    let title = win.global::<SplitState>().get_folder_title();
    let dialog = rfd::AsyncFileDialog::new().set_title(title.as_str());
    let task = async move { dialog.pick_folder().await.map(|f| vec![f]) };
    pick(win, task, |win, paths| {
        if let Some(folder) = paths.first() {
            set_folder(win, folder.display().to_string().into());
        }
    });
}

fn update_start(win: &MainWindow) {
    let s = win.global::<SplitState>();
    let typed = typed_minutes(win);
    let ready = with(|v| {
        // A plan for the length before the one in the field starts nothing.
        let plan = v.plan.as_ref().filter(|p| Some(p.options.minutes) == typed);
        v.listing == 0 && !v.pending && plan.is_some_and(|p| p.ready() > 0)
    });
    let folder_missing = s.get_location() == 1 && s.get_folder().is_empty();
    s.set_can_start(ready && !folder_missing);
}

fn rows(plan: &SplitPlan) -> Vec<SplitRow> {
    let common = common_folder(plan.items.iter().map(|i| i.path.as_path()));
    plan.items
        .iter()
        .map(|i| {
            let name = i.path.strip_prefix(&common).unwrap_or(&i.path);
            let length = i.duration.map(format_time).unwrap_or_default();
            let parts = match i.parts {
                0 => String::new(),
                n => n.to_string(),
            };
            SplitRow {
                name: name.to_string_lossy().as_ref().into(),
                length: length.split('.').next().unwrap_or_default().into(),
                parts: parts.into(),
                status: match i.status {
                    SplitStatus::Ready => 0,
                    SplitStatus::Unreadable => 1,
                    SplitStatus::TooShort => 2,
                    SplitStatus::PartsExist => 3,
                    SplitStatus::SeveralVideoTracks => 4,
                },
            }
        })
        .collect()
}

fn checked(win: &MainWindow, request_id: u64, plan: &SplitPlan) {
    let s = win.global::<SplitState>();
    if !s.get_shown() || with(|v| v.request_id) != request_id {
        return;
    }
    s.set_rows(ModelRc::new(VecModel::from(rows(plan))));
    s.set_ready(plan.ready() as i32);
    let listing = with(|v| {
        v.shown = plan.items.iter().map(|i| i.path.clone()).collect();
        v.plan = Some(plan.clone());
        v.pending = false;
        v.listing > 0
    });
    s.set_busy(listing);
    update_start(win);
}

fn start(win: &MainWindow) {
    let s = win.global::<SplitState>();
    if !s.get_shown() || !s.get_can_start() {
        return;
    }
    let Some(mut plan) = with(|v| v.plan.take()) else {
        return;
    };
    plan.options.after = crate::bind::after::mode(s.get_after());
    close(win);
    // Before Start: opening the panel saves the UI's settings, which would undo what Start stores.
    win.global::<JobsState>().invoke_open();
    send(SplitCommand::Start(Box::new(plan)));
}

pub fn on_session(win: &MainWindow, event: &SessionEvent) {
    match event {
        SessionEvent::SettingsChanged(s) => with(|v| v.settings = s.clone()),
        SessionEvent::Split(SplitEvent::Listed {
            token,
            files,
            incomplete,
        }) => listed(win, *token, files, *incomplete),
        SessionEvent::Split(SplitEvent::Checked { request_id, plan }) => {
            checked(win, *request_id, plan);
        }
        _ => {}
    }
}
