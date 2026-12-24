use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sharpcut_engine::MessageKey;
use sharpcut_engine::batch::{self, BatchOptions, BatchPlan, BatchStatus};
use sharpcut_engine::export::types::OutputLocation;
use sharpcut_engine::fs_profile::FsProfile;
use sharpcut_engine::naming::validate_template;
use sharpcut_engine::session::{BatchCommand, BatchEvent, SessionEvent, UiCommand};
use sharpcut_engine::settings::Settings;
use sharpcut_media::export::CutMode;
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};

use crate::app::AppHandle;
use crate::bind::state;
use crate::message_text::message_text;
use crate::{BatchRow, BatchState, JobsState, MainWindow, TemplateIssueRow};

// Dropdown order in batch.slint; 0 is the source's own.
const DEBOUNCE: Duration = Duration::from_millis(200);

#[derive(Default)]
struct View {
    app: Option<AppHandle>,
    settings: Settings,
    projects: Vec<PathBuf>,
    /// The projects of the rows, in row order.
    shown: Vec<PathBuf>,
    /// The answer to the last check, if it has arrived.
    plan: Option<BatchPlan>,
    /// The last check has not said all it will: its videos may still be read.
    pending: bool,
    request_id: u64,
    // Bumped on opening and Clear, so a late folder or file dialog adds nothing.
    list: u64,
    listing: u32,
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
    let s = win.global::<BatchState>();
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
    on!(win, s, on_template_edited, |win| {
        crate::bind::mark_edited(&win);
        template_edited(&win);
    });
    on!(win, s, on_revert_template, |win| revert(&win));
    on!(win, s, on_pick_folder, |win| pick_output(&win));
    on!(win, s, on_set_folder, |win, path| set_folder(&win, path));
    on!(win, s, on_start, |win| start(&win));
    let weak = win.as_weak();
    s.on_drop_files(move |paths| {
        let Some(win) = weak.upgrade() else {
            return false;
        };
        if !win.global::<BatchState>().get_shown() {
            return false;
        }
        add(&win, paths.iter().map(|p| PathBuf::from(p.as_str())));
        true
    });
}

fn defaults() -> BatchOptions {
    with(|v| BatchOptions::from_settings(&v.settings.export))
}

fn open(win: &MainWindow) {
    let o = defaults();
    with(|v| {
        v.projects.clear();
        v.shown.clear();
        v.plan = None;
        v.pending = false;
        v.list += 1;
        v.listing = 0;
        v.request_id += 1;
    });
    let s = win.global::<BatchState>();
    s.set_rows(ModelRc::default());
    s.set_ready(0);
    s.set_busy(false);
    s.set_none_found(false);
    s.set_unread(false);
    s.set_subfolders(false);
    s.set_location(i32::from(o.location == OutputLocation::WorkingFolder));
    let folder = o.working_folder.map(|f| f.display().to_string());
    s.set_folder(folder.unwrap_or_default().into());
    let container = o
        .container
        .and_then(|c| crate::bind::CONTAINERS.iter().position(|&x| x == c));
    s.set_container(container.map_or(0, |i| i as i32 + 1));
    s.set_cut_mode(i32::from(o.cut_mode == CutMode::Exact));
    s.set_consent(false);
    s.set_again(false);
    s.set_copy_warning(SharedString::new());
    s.set_after(crate::bind::after::index(with(|v| v.settings.after.batch)));
    s.set_template(o.template.as_str().into());
    s.set_template_default(o.template.into());
    check_template(win);
    s.set_can_start(false);
    s.set_shown(true);
    state(win).set_tool_dialog_open(true);
}

fn close(win: &MainWindow) {
    let s = win.global::<BatchState>();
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

fn options(win: &MainWindow) -> BatchOptions {
    let s = win.global::<BatchState>();
    let folder = s.get_folder();
    BatchOptions {
        location: if s.get_location() == 1 {
            OutputLocation::WorkingFolder
        } else {
            OutputLocation::NextToSource
        },
        working_folder: (!folder.is_empty()).then(|| PathBuf::from(folder.as_str())),
        container: usize::try_from(s.get_container() - 1)
            .ok()
            .and_then(|i| crate::bind::CONTAINERS.get(i).copied()),
        cut_mode: if s.get_cut_mode() == 1 {
            CutMode::Exact
        } else {
            CutMode::Keyframe
        },
        template: s.get_template().into(),
        again: s.get_again(),
        after: crate::bind::after::mode(s.get_after()),
    }
}

fn check_template(win: &MainWindow) {
    let s = win.global::<BatchState>();
    let template = s.get_template().to_string();
    let column = |byte: usize| {
        template
            .get(..byte)
            .map_or(byte, |head| head.chars().count()) as i32
    };
    let rows: Vec<TemplateIssueRow> = validate_template(
        &template,
        &[],
        Path::new("a.mp4"),
        ".mp4",
        &FsProfile::strictest(),
    )
    .into_iter()
    .map(|i| TemplateIssueRow {
        text: message_text(&i.clone().into()),
        start: column(i.span.start),
        end: column(i.span.end),
    })
    .collect();
    s.set_template_issues(ModelRc::new(VecModel::from(rows)));
    s.set_name_changes(batch::changes_every_run(&template));
}

/// Forgets the answer: Start stays off until the next one.
fn invalidate(win: &MainWindow) {
    with(|v| {
        v.request_id += 1;
        v.plan = None;
    });
    cancel_check();
    let s = win.global::<BatchState>();
    s.set_can_start(false);
    s.set_copy_warning(SharedString::new());
    check_template(win);
}

fn changed(win: &MainWindow) {
    TYPING.with(Timer::stop);
    invalidate(win);
    send_check(win);
}

fn template_edited(win: &MainWindow) {
    invalidate(win);
    let weak = win.as_weak();
    TYPING.with(|t| {
        t.start(TimerMode::SingleShot, DEBOUNCE, move || {
            if let Some(win) = weak.upgrade()
                && win.global::<BatchState>().get_shown()
            {
                send_check(&win);
            }
        });
    });
}

fn send(cmd: BatchCommand) {
    if let Some(app) = with(|v| v.app.clone()) {
        app.send(UiCommand::Batch(cmd));
    }
}

fn cancel_check() {
    if with(|v| std::mem::take(&mut v.pending)) {
        send(BatchCommand::CancelCheck);
    }
}

fn send_check(win: &MainWindow) {
    let s = win.global::<BatchState>();
    let options = options(win);
    let (request_id, projects, listing) =
        with(|v| (v.request_id, v.projects.clone(), v.listing > 0));
    if projects.is_empty() {
        with(|v| v.shown.clear());
        s.set_rows(ModelRc::default());
        s.set_ready(0);
        s.set_busy(listing);
        return;
    }
    s.set_busy(true);
    with(|v| v.pending = true);
    send(BatchCommand::Check {
        request_id,
        projects,
        options,
    });
}

/// Project files are taken as they are, folders are searched.
fn add(win: &MainWindow, paths: impl Iterator<Item = PathBuf>) {
    let s = win.global::<BatchState>();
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
            send(BatchCommand::ListFolder {
                token,
                dir: path,
                subfolders,
            });
        } else if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("sharpcut"))
        {
            with(|v| {
                if !v.projects.contains(&path) {
                    v.projects.push(path);
                }
            });
        }
    }
    changed(win);
}

fn listed(win: &MainWindow, token: u64, projects: Vec<PathBuf>, incomplete: bool) {
    let s = win.global::<BatchState>();
    let current = with(|v| {
        let current = v.list == token;
        if current {
            v.listing = v.listing.saturating_sub(1);
            for p in &projects {
                if !v.projects.contains(p) {
                    v.projects.push(p.clone());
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
    } else if projects.is_empty() {
        s.set_none_found(true);
    }
    changed(win);
}

fn remove(win: &MainWindow, row: usize) {
    let s = win.global::<BatchState>();
    let removed = with(|v| {
        if row >= v.shown.len() {
            return false;
        }
        let path = v.shown.remove(row);
        v.projects.retain(|p| *p != path);
        true
    });
    if !removed {
        return;
    }
    // At once, so that a second click hits the row it aims at.
    let rows: Vec<BatchRow> = s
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
        v.projects.clear();
        v.list += 1;
        v.listing = 0;
    });
    let s = win.global::<BatchState>();
    s.set_none_found(false);
    s.set_unread(false);
    changed(win);
}

fn revert(win: &MainWindow) {
    let s = win.global::<BatchState>();
    s.set_template(s.get_template_default());
    changed(win);
}

fn set_folder(win: &MainWindow, path: SharedString) {
    let s = win.global::<BatchState>();
    if s.get_shown() {
        s.set_folder(path);
        changed(win);
    }
}

/// Runs a file dialog; its answer is dropped if the dialog has moved on.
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
    let s = win.global::<BatchState>();
    let dialog = rfd::AsyncFileDialog::new()
        .set_title(s.get_add_title().as_str())
        .add_filter(
            s.get_filter().as_str(),
            &crate::bind::filter_extensions(&["sharpcut"]),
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
    let title = win.global::<BatchState>().get_folder_title();
    let dialog = rfd::AsyncFileDialog::new().set_title(title.as_str());
    let task = async move { dialog.pick_folder().await.map(|f| vec![f]) };
    pick(win, task, |win, paths| {
        if let Some(folder) = paths.first() {
            set_folder(win, folder.display().to_string().into());
        }
    });
}

fn update_start(win: &MainWindow) {
    let s = win.global::<BatchState>();
    let ready =
        with(|v| v.listing == 0 && !v.pending && v.plan.as_ref().is_some_and(|p| p.ready() > 0));
    let folder_missing = s.get_location() == 1 && s.get_folder().is_empty();
    let unasked = s.get_cut_mode() == 1 && !s.get_consent();
    s.set_can_start(
        ready && !folder_missing && !unasked && s.get_template_issues().row_count() == 0,
    );
}

/// The folder all projects are in, which the list need not repeat.
fn common_folder(plan: &BatchPlan) -> PathBuf {
    let mut folders = plan.items.iter().filter_map(|i| i.project.parent());
    let Some(first) = folders.next() else {
        return PathBuf::new();
    };
    folders.fold(first.to_path_buf(), |mut common, folder| {
        while !folder.starts_with(&common) && common.pop() {}
        common
    })
}

fn rows(plan: &BatchPlan) -> Vec<BatchRow> {
    let common = common_folder(plan);
    plan.items
        .iter()
        .map(|i| {
            let (status, problem) = match &i.status {
                BatchStatus::Ready => (0, None),
                BatchStatus::Unreadable => (1, None),
                BatchStatus::MissingVideo => (2, None),
                BatchStatus::ChangedVideo => (3, None),
                BatchStatus::NoSegments => (4, None),
                BatchStatus::Unfinished => (5, None),
                BatchStatus::Exported => (6, None),
                BatchStatus::Blocked(key) => (7, Some(message_text(key))),
            };
            let name = i.project.strip_prefix(&common).unwrap_or(&i.project);
            let output = i.output.as_ref().and_then(|p| p.file_name());
            BatchRow {
                name: name.to_string_lossy().as_ref().into(),
                output: output
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
                    .into(),
                status,
                problem: problem.unwrap_or_default(),
            }
        })
        .collect()
}

fn checked(win: &MainWindow, request_id: u64, plan: &BatchPlan, reading: bool) {
    let s = win.global::<BatchState>();
    if !s.get_shown() || with(|v| v.request_id) != request_id {
        return;
    }
    s.set_rows(ModelRc::new(VecModel::from(rows(plan))));
    s.set_ready(plan.ready() as i32);
    let listing = with(|v| {
        v.shown = plan.items.iter().map(|i| i.project.clone()).collect();
        v.plan = Some(plan.clone());
        v.pending = reading;
        v.listing > 0
    });
    s.set_busy(listing || reading);
    update_start(win);
}

fn losses_read(win: &MainWindow, request_id: u64, warnings: &[MessageKey]) {
    let s = win.global::<BatchState>();
    if !s.get_shown() || with(|v| v.request_id) != request_id {
        return;
    }
    let lines: Vec<String> = warnings
        .iter()
        .map(|w| message_text(w).to_string())
        .collect();
    s.set_copy_warning(lines.join("\n").into());
    let listing = with(|v| {
        v.pending = false;
        v.listing > 0
    });
    s.set_busy(listing);
    update_start(win);
}

fn start(win: &MainWindow) {
    let s = win.global::<BatchState>();
    if !s.get_shown() || !s.get_can_start() {
        return;
    }
    let Some(mut plan) = with(|v| v.plan.take()) else {
        return;
    };
    plan.options.after = crate::bind::after::mode(s.get_after());
    send(BatchCommand::Start(Box::new(plan)));
    close(win);
    win.global::<JobsState>().invoke_open();
}

pub fn on_session(win: &MainWindow, event: &SessionEvent) {
    match event {
        SessionEvent::SettingsChanged(s) => with(|v| v.settings = s.clone()),
        SessionEvent::Batch(BatchEvent::Listed {
            token,
            projects,
            incomplete,
        }) => {
            listed(win, *token, projects.clone(), *incomplete);
        }
        SessionEvent::Batch(BatchEvent::Checked {
            request_id,
            plan,
            reading,
        }) => {
            checked(win, *request_id, plan, *reading);
        }
        SessionEvent::Batch(BatchEvent::LossesRead {
            request_id,
            warnings,
        }) => {
            losses_read(win, *request_id, warnings);
        }
        _ => {}
    }
}
