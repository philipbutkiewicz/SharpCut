//! The input list shared by the tool dialogs.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use sharpcut_engine::MessageKey;
use sharpcut_engine::folder::list_videos;
use sharpcut_engine::session::UiCommand;
use sharpcut_engine::tools::{
    InputInfo, InspectError, ToolCommand, ToolEvent, ToolIssue, ToolPreview,
};
use sharpcut_media::remote::{self, Credentials};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel, Weak};

use crate::app::AppHandle;
use crate::message_text::message_text;
use crate::ui_bridge::format_time;
use crate::{InputRow, InputsState, MainWindow};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Merge,
    Remux,
    Transcode,
    Transform,
    Detect,
}

enum Phase {
    Inspecting,
    Ready(Box<InputInfo>),
    Login { failed: bool },
    Confirm,
    Failed(SharedString),
}

struct Item {
    id: u64,
    path: PathBuf,
    phase: Phase,
    issue: String,
    blocks: bool,
}

type Listener = Rc<dyn Fn()>;

#[derive(Default)]
struct View {
    app: Option<AppHandle>,
    win: Weak<MainWindow>,
    tool: Option<Tool>,
    items: Vec<Item>,
    last_id: u64,
    /// Transform only: the file whose picture is shown.
    selected: Option<u64>,
    // Bumped on close, so that a late file dialog adds nothing.
    session: u64,
    rows: Rc<VecModel<InputRow>>,
    listeners: Vec<Listener>,
}

thread_local! {
    static VIEW: RefCell<View> = RefCell::new(View::default());
}

/// Empties the list, then adds `prefill`.
pub fn open(tool: Tool, prefill: Vec<PathBuf>) {
    clear();
    VIEW.with_borrow_mut(|v| v.tool = Some(tool));
    if matches!(tool, Tool::Merge | Tool::Transcode) {
        send(ToolCommand::DetectEncoders);
    }
    for path in prefill {
        add(&path);
    }
    changed();
}

/// Inputs read so far, in list order.
pub fn ids() -> Vec<u64> {
    with_infos(|infos| infos.iter().map(|i| i.id).collect())
}

pub fn infos() -> Vec<InputInfo> {
    with_infos(|infos| infos.iter().map(|i| (*i).clone()).collect())
}

/// As `infos`, without copies. `f` must not come back here.
pub fn with_infos<R>(f: impl FnOnce(&[&InputInfo]) -> R) -> R {
    VIEW.with_borrow(|v| {
        let infos: Vec<&InputInfo> = v
            .items
            .iter()
            .filter_map(|i| match &i.phase {
                Phase::Ready(info) => Some(&**info),
                _ => None,
            })
            .collect();
        f(&infos)
    })
}

/// False while an input is being read, needs the user or has failed.
pub fn all_ready() -> bool {
    VIEW.with_borrow(|v| v.items.iter().all(|i| matches!(i.phase, Phase::Ready(_))))
}

/// Called after the list or what is known about it changed.
pub fn on_change(f: impl Fn() + 'static) {
    VIEW.with_borrow_mut(|v| v.listeners.push(Rc::new(f)));
}

/// The row that is chosen, whether or not its file is read.
pub fn selected() -> Option<u64> {
    VIEW.with_borrow(|v| v.selected)
}

fn select(id: u64) {
    let new = VIEW.with_borrow_mut(|v| {
        v.items.iter().any(|i| i.id == id) && v.selected.replace(id) != Some(id)
    });
    if new {
        changed();
    }
}

/// Chooses the first row of this file, if it is listed.
pub fn select_path(path: &Path) {
    let id = VIEW.with_borrow(|v| v.items.iter().find(|i| i.path == path).map(|i| i.id));
    if let Some(id) = id {
        select(id);
    }
}

/// The preview's errors and warnings that are not on an input's row.
pub fn general_issues(preview: &ToolPreview) -> (Vec<SharedString>, Vec<SharedString>) {
    let infos = infos();
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let mut said = Vec::new();
    for issue in &preview.issues {
        let text = message_text(&issue.message);
        said.push(text.clone());
        if issue.input.is_none() {
            if issue.blocks {
                errors.push(text);
            } else {
                warnings.push(text);
            }
        }
    }
    for d in &preview.dropped {
        let Some(input) = infos.iter().find(|i| i.id == d.input) else {
            continue;
        };
        let text = message_text(&MessageKey::ToolStreamDropped {
            name: input.name.clone(),
            stream: format!("#{} {}", d.stream, d.codec),
        });
        if !said.contains(&text) {
            warnings.push(text);
        }
    }
    (errors, warnings)
}

/// As in its row.
pub fn name(info: &InputInfo) -> String {
    if info.name.is_empty() {
        path_name(&info.path)
    } else {
        info.name.clone()
    }
}

/// An address without a file name is its own.
fn path_name(path: &Path) -> String {
    match remote::name(path).file_name() {
        Some(name) => name.to_string_lossy().into_owned(),
        None if remote::is_remote(path) => remote::display_url(path),
        None => String::new(),
    }
}

pub fn file_name(path: Option<&PathBuf>) -> SharedString {
    path.and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
        .into()
}

fn edited() {
    if let Some(win) = window() {
        crate::bind::mark_edited(&win);
    }
}

fn changed() {
    VIEW.with_borrow_mut(|v| {
        // The first row takes over from one that is gone.
        if !v.items.iter().any(|i| Some(i.id) == v.selected) {
            v.selected = v.items.first().map(|i| i.id);
        }
    });
    render();
    for f in VIEW.with_borrow(|v| v.listeners.clone()) {
        f();
    }
}

fn send(cmd: ToolCommand) {
    if let Some(app) = VIEW.with_borrow(|v| v.app.clone()) {
        app.send(UiCommand::Tools(cmd));
    }
}

fn window() -> Option<MainWindow> {
    VIEW.with_borrow(|v| v.win.upgrade())
}

/// A login in the address is sent apart from it and kept nowhere.
fn add(path: &Path) {
    let (path, login) = if remote::is_remote(path) {
        match remote::parse_url(&path.to_string_lossy()) {
            Ok(parsed) => parsed,
            Err(_) => return,
        }
    } else {
        (path.to_path_buf(), None)
    };
    let id = VIEW.with_borrow_mut(|v| {
        v.last_id += 1;
        v.items.push(Item {
            id: v.last_id,
            path: path.clone(),
            phase: Phase::Inspecting,
            issue: String::new(),
            blocks: false,
        });
        v.last_id
    });
    send(ToolCommand::Inspect { id, path, login });
}

fn clear() {
    let ids: Vec<u64> = VIEW.with_borrow_mut(|v| {
        v.session += 1;
        v.tool = None;
        v.items.drain(..).map(|i| i.id).collect()
    });
    for id in ids {
        send(ToolCommand::Forget(id));
    }
    if let Some(win) = window() {
        let s = win.global::<InputsState>();
        s.set_url_open(false);
        s.set_url_text("".into());
        s.set_url_invalid(false);
        s.set_login_user("".into());
        s.set_login_password("".into());
        s.set_drag_from(-1);
        s.set_drag_to(-1);
        s.set_focus_row(-1);
    }
}

pub fn close() {
    clear();
    changed();
}

fn remove(id: u64) {
    let removed = VIEW.with_borrow_mut(|v| {
        let at = v.items.iter().position(|i| i.id == id)?;
        Some(v.items.remove(at))
    });
    if removed.is_some() {
        edited();
        send(ToolCommand::Forget(id));
        changed();
    }
}

fn move_row(from: i32, to: i32) {
    let moved = VIEW.with_borrow_mut(|v| {
        let len = v.items.len() as i32;
        let valid = v.tool == Some(Tool::Merge)
            && from != to
            && (0..len).contains(&from)
            && (0..len).contains(&to);
        valid.then(|| {
            let item = v.items.remove(from as usize);
            let id = item.id;
            v.items.insert(to as usize, item);
            id
        })
    });
    if let Some(id) = moved {
        edited();
        if let Some(win) = window() {
            win.global::<InputsState>().set_focus_row(id as i32);
        }
        changed();
    }
}

fn add_url(text: &str) {
    let Some(win) = window() else { return };
    let s = win.global::<InputsState>();
    if VIEW.with_borrow(|v| v.tool.is_none()) {
        return;
    }
    if remote::parse_url(text).is_err() {
        s.set_url_invalid(true);
        return;
    }
    edited();
    add(Path::new(text.trim()));
    s.set_url_open(false);
    s.set_url_text("".into());
    s.set_url_invalid(false);
    changed();
}

fn add_files(paths: impl IntoIterator<Item = PathBuf>) -> bool {
    if VIEW.with_borrow(|v| v.tool.is_none()) {
        return false;
    }
    for path in paths {
        if !remote::is_remote(&path) && path.is_dir() {
            for video in list_videos(&path).unwrap_or_default().videos {
                add(&video);
            }
        } else {
            add(&path);
        }
    }
    changed();
    true
}

fn pick_files() {
    let Some(win) = window() else { return };
    let s = win.global::<InputsState>();
    let dialog = crate::bind::project::media_dialog(
        s.get_add_title().as_str(),
        s.get_filter_video().as_str(),
        s.get_filter_all().as_str(),
    );
    let session = VIEW.with_borrow(|v| v.session);
    let _ = slint::spawn_local(async move {
        if let Some(files) = dialog.pick_files().await
            && VIEW.with_borrow(|v| v.session) == session
        {
            add_files(files.iter().map(|f| f.path().to_path_buf()));
        }
    });
}

/// Sends the input back to be read again.
fn retry(id: u64, path: Option<PathBuf>, login: Option<Credentials>) {
    let path = VIEW.with_borrow_mut(|v| {
        let item = v.items.iter_mut().find(|i| i.id == id)?;
        if let Some(path) = path {
            item.path = path;
        }
        item.phase = Phase::Inspecting;
        Some(item.path.clone())
    });
    if let Some(path) = path {
        send(ToolCommand::Inspect { id, path, login });
        changed();
    }
}

fn submit_login() {
    let Some(win) = window() else { return };
    let s = win.global::<InputsState>();
    let (id, user, password) = (s.get_login_id(), s.get_login_user(), s.get_login_password());
    if id < 0 || user.is_empty() {
        return;
    }
    s.set_login_user("".into());
    s.set_login_password("".into());
    let login = Credentials::new(user.into(), password.into());
    retry(id as u64, None, Some(login));
}

fn confirm() {
    let Some(win) = window() else { return };
    let s = win.global::<InputsState>();
    let id = s.get_confirm_id() as u64;
    let asked = VIEW.with_borrow(|v| v.items.iter().find(|i| i.id == id).map(|i| i.path.clone()));
    let Some(asked) = asked else { return };
    match remote::parse_url(&s.get_confirm_text()) {
        Ok((path, login)) if remote::answers(&path, &asked) => retry(id, Some(path), login),
        _ => s.set_confirm_invalid(true),
    }
}

pub fn bind(win: &MainWindow, app: &AppHandle) {
    let s = win.global::<InputsState>();
    let rows = VIEW.with_borrow_mut(|v| {
        v.app = Some(app.clone());
        v.win = win.as_weak();
        v.rows.clone()
    });
    s.set_rows(ModelRc::from(rows));
    s.on_open(|tool| {
        let tool = match tool {
            0 => Tool::Merge,
            1 => Tool::Remux,
            _ => Tool::Transcode,
        };
        open(tool, Vec::new());
    });
    s.on_close(close);
    s.on_add_files(pick_files);
    s.on_add_paths(|paths| {
        if add_files(paths.iter().map(|p| PathBuf::from(p.as_str()))) {
            edited();
        }
    });
    s.on_drop_files(|paths| {
        let taken = add_files(paths.iter().map(|p| PathBuf::from(p.as_str())));
        if taken {
            edited();
        }
        taken
    });
    s.on_add_url(|text| add_url(&text));
    s.on_remove(|id| remove(id as u64));
    s.on_select(|id| select(id as u64));
    s.on_move(move_row);
    s.on_submit_login(submit_login);
    s.on_confirm(confirm);
}

pub fn on_event(_win: &MainWindow, event: &ToolEvent) {
    match event {
        ToolEvent::Inspected(id, result) => inspected(*id, result),
        ToolEvent::Preview(preview) => set_issues(&preview.issues),
        _ => {}
    }
}

fn inspected(id: u64, result: &Result<Box<InputInfo>, InspectError>) {
    let known = VIEW.with_borrow_mut(|v| {
        let Some(item) = v.items.iter_mut().find(|i| i.id == id) else {
            return false;
        };
        item.phase = match result {
            Ok(info) => Phase::Ready(info.clone()),
            Err(InspectError::Login { failed }) => Phase::Login { failed: *failed },
            Err(InspectError::Confirm) => Phase::Confirm,
            Err(InspectError::Failed(key)) => Phase::Failed(message_text(key)),
        };
        true
    });
    if known {
        changed();
    } else if result.is_ok() {
        // Removed while it was being read: a URL it opened must not stay open.
        send(ToolCommand::Forget(id));
    }
}

fn set_issues(issues: &[ToolIssue]) {
    VIEW.with_borrow_mut(|v| {
        for item in &mut v.items {
            let own = || issues.iter().filter(|i| i.input == Some(item.id));
            let text: Vec<String> = own().map(|i| message_text(&i.message).into()).collect();
            item.blocks = own().any(|i| i.blocks);
            item.issue = text.join("\n");
        }
    });
    render();
}

fn render() {
    let Some(win) = window() else { return };
    let s = win.global::<InputsState>();
    let (rows, new, reorderable, selectable, selected, login, confirm) = VIEW.with_borrow(|v| {
        let new: Vec<InputRow> = v.items.iter().map(row).collect();
        let first = |state| {
            new.iter()
                .find(|r| r.state == state)
                .map_or((-1, SharedString::new()), |r| (r.id, r.address.clone()))
        };
        let (login, confirm) = (first(2).0, first(3));
        let reorderable = v.tool == Some(Tool::Merge);
        let selectable = v.tool == Some(Tool::Transform);
        (
            v.rows.clone(),
            new,
            reorderable,
            selectable,
            v.selected,
            login,
            confirm,
        )
    });
    while rows.row_count() > new.len() {
        rows.remove(rows.row_count() - 1);
    }
    for (i, row) in new.into_iter().enumerate() {
        match rows.row_data(i) {
            Some(old) if old == row => {}
            Some(_) => rows.set_row_data(i, row),
            None => rows.push(row),
        }
    }
    s.set_reorderable(reorderable);
    s.set_selectable(selectable);
    s.set_selected(selected.map_or(-1, |id| id as i32));
    if s.get_login_id() != login {
        s.set_login_user("".into());
        s.set_login_password("".into());
        s.set_login_id(login);
    }
    if s.get_confirm_id() != confirm.0 {
        s.set_confirm_text(confirm.1);
        s.set_confirm_invalid(false);
        s.set_confirm_id(confirm.0);
    }
}

fn row(item: &Item) -> InputRow {
    let address = if remote::is_remote(&item.path) {
        remote::display_url(&item.path)
    } else {
        String::new()
    };
    let name = path_name(&item.path);
    let mut row = InputRow {
        id: item.id as i32,
        name: name.into(),
        address: address.into(),
        issue: item.issue.as_str().into(),
        blocks: item.blocks,
        ..Default::default()
    };
    match &item.phase {
        Phase::Inspecting => {}
        Phase::Ready(info) => {
            row.state = 1;
            if !info.name.is_empty() {
                row.name = info.name.as_str().into();
            }
            summarize(&mut row, info);
            row.subtitles = info.media.subtitle_streams as i32;
        }
        Phase::Login { failed } => {
            row.state = 2;
            row.login_failed = *failed;
        }
        Phase::Confirm => row.state = 3,
        Phase::Failed(text) => {
            row.state = 4;
            row.error = text.clone();
        }
    }
    row
}

fn summarize(row: &mut InputRow, info: &InputInfo) {
    if let Some(duration) = info.media.duration {
        let time = format_time(duration);
        row.duration = time.split('.').next().unwrap_or(&time).into();
    }
    if let Some(v) = &info.params.video {
        row.size = format!("{}x{}", v.width, v.height).into();
        let mut video = v.codec.clone();
        let (num, den) = v.frame_rate;
        if num > 0 && den > 0 {
            let fps = format!("{:.2}", num as f64 / den as f64);
            let fps = fps.trim_end_matches('0').trim_end_matches('.');
            video.push_str(&format!(" {fps} fps"));
        }
        if v.hdr {
            video.push_str(" HDR");
        }
        row.video = video.into();
    }
    let audio: Vec<String> = info
        .params
        .audio
        .iter()
        .map(|a| format!("{} {}ch", a.codec, a.channels))
        .collect();
    row.audio = audio.join(", ").into();
}
