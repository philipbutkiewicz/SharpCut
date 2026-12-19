use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use sharpcut_engine::export::types::OnExists;
use sharpcut_engine::fs_profile::FsProfile;
use sharpcut_engine::naming::validate_template;
use sharpcut_engine::session::{SessionEvent, UiCommand};
use sharpcut_engine::settings::Settings;
use sharpcut_engine::tools::{
    Destination, ToolCommand, ToolEvent, ToolPreview, ToolRequest, ToolSpec,
};
use sharpcut_media::export::{Container, StreamType};
use sharpcut_media::remote;
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};

use super::inputs::{self, Tool};
use crate::app::AppHandle;
use crate::bind::{project, state};
use crate::message_text::message_text;
use crate::{
    InputsState, JobsState, MainWindow, RemuxIssue, RemuxRow, RemuxState, TemplateIssueRow,
};

// Dropdown order in remux.slint.
const TEMPLATE: &str = "${FILENAME}-remuxed${EXT}";
const DEBOUNCE: Duration = Duration::from_millis(200);

#[derive(Default)]
struct View {
    app: Option<AppHandle>,
    settings: Settings,
    drop: BTreeSet<(u64, usize)>,
    skip: BTreeSet<u64>,
    // The container the choices above were made for.
    container: i32,
    request_id: u64,
    /// The id of an `Enqueue` not yet answered.
    waiting: Option<u64>,
    /// The last answer to `request_id` allows Start.
    allowed: bool,
    // Counts openings, so a late folder pick does not reach a newer dialog.
    opening: u32,
    streams: Rc<VecModel<RemuxRow>>,
}

thread_local! {
    static VIEW: RefCell<View> = RefCell::new(View::default());
    static TYPING: Timer = Timer::default();
}

fn with<R>(f: impl FnOnce(&mut View) -> R) -> R {
    VIEW.with_borrow_mut(f)
}

pub fn bind(win: &MainWindow, app: &AppHandle) {
    let streams = with(|v| {
        *v = View {
            app: Some(app.clone()),
            ..View::default()
        };
        v.streams.clone()
    });
    let s = win.global::<RemuxState>();
    s.set_streams(ModelRc::from(streams));
    on!(win, s, on_open, |win| open(&win));
    on!(win, s, on_close, |win| close(&win));
    on!(win, s, on_changed, |win| {
        crate::bind::mark_edited(&win);
        changed(&win);
    });
    on!(win, s, on_template_edited, |win| {
        crate::bind::mark_edited(&win);
        template_edited(&win);
    });
    on!(win, s, on_revert_template, |win| revert(&win));
    on!(win, s, on_toggle, |win, id, stream, on| {
        crate::bind::mark_edited(&win);
        toggle(&win, id as u64, stream, on);
    });
    on!(win, s, on_pick_folder, |win| pick_folder(&win));
    on!(win, s, on_set_folder, |win, path| set_folder(&win, path));
    on!(win, s, on_start, |win| start(&win));
    let weak = win.as_weak();
    inputs::on_change(move || {
        if let Some(win) = weak.upgrade()
            && win.global::<RemuxState>().get_shown()
        {
            changed(&win);
        }
    });
}

fn open(win: &MainWindow) {
    let s = win.global::<RemuxState>();
    let (on_exists, write_log, after, streams) = with(|v| {
        v.opening += 1;
        v.drop.clear();
        v.skip.clear();
        v.container = 0;
        v.waiting = None;
        v.allowed = false;
        (
            v.settings.export.on_exists,
            v.settings.export.write_log,
            v.settings.after.remux,
            v.streams.clone(),
        )
    });
    streams.set_vec(Vec::new());
    s.set_container(0);
    s.set_location(0);
    s.set_remote(false);
    s.set_folder(SharedString::new());
    s.set_on_exists(i32::from(on_exists == OnExists::Overwrite));
    s.set_write_log(write_log);
    s.set_after(crate::bind::after::index(after));
    s.set_template(TEMPLATE.into());
    s.set_template_default(TEMPLATE.into());
    s.set_template_issues(ModelRc::default());
    s.set_issues(ModelRc::default());
    s.set_outputs(ModelRc::default());
    s.set_busy(false);
    s.set_can_start(false);
    s.set_shown(true);
    state(win).set_tool_dialog_open(true);
    inputs::open(Tool::Remux, project::open_clips());
}

fn close(win: &MainWindow) {
    let s = win.global::<RemuxState>();
    if !s.get_shown() {
        return;
    }
    TYPING.with(Timer::stop);
    let pending = with(|v| {
        v.request_id += 1;
        v.waiting.take()
    });
    if pending.is_some() {
        send(ToolCommand::CancelPending);
    }
    s.set_shown(false);
    win.global::<InputsState>().invoke_close();
    let app = state(win);
    app.set_tool_dialog_open(false);
    app.set_text_editing(false);
}

fn has_url(win: &MainWindow) -> bool {
    let rows = win.global::<InputsState>().get_rows();
    rows.iter().any(|r| !r.address.is_empty())
}

/// Forgets the shown answer: Start stays off until the next one.
fn invalidate(win: &MainWindow) {
    let s = win.global::<RemuxState>();
    let container = s.get_container();
    let reset = with(|v| {
        v.request_id += 1;
        v.allowed = false;
        // A choice made for one container is not one for another.
        let reset = std::mem::replace(&mut v.container, container) != container;
        if reset {
            v.drop.clear();
            v.skip.clear();
        }
        reset.then(|| v.streams.clone())
    });
    if let Some(streams) = reset {
        streams.set_vec(Vec::new());
    }
    s.set_remote(has_url(win));
    s.set_can_start(false);
    check_template(win);
}

fn changed(win: &MainWindow) {
    TYPING.with(Timer::stop);
    invalidate(win);
    send_preview(win);
}

fn template_edited(win: &MainWindow) {
    invalidate(win);
    let weak = win.as_weak();
    TYPING.with(|t| {
        t.start(TimerMode::SingleShot, DEBOUNCE, move || {
            if let Some(win) = weak.upgrade()
                && win.global::<RemuxState>().get_shown()
            {
                send_preview(&win);
            }
        });
    });
}

fn check_template(win: &MainWindow) {
    let s = win.global::<RemuxState>();
    let template = s.get_template().to_string();
    let source = inputs::infos()
        .first()
        .map_or_else(|| PathBuf::from("a"), |i| i.path.clone());
    let ext = format!(".{}", container(&s).ext());
    let column = |byte: usize| {
        template
            .get(..byte)
            .map_or(byte, |head| head.chars().count()) as i32
    };
    let rows: Vec<TemplateIssueRow> = validate_template(
        &template,
        &[],
        &remote::name(&source),
        &ext,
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
}

fn container(s: &RemuxState<'_>) -> Container {
    crate::bind::CONTAINERS
        .get(s.get_container() as usize)
        .copied()
        .unwrap_or(Container::Mp4)
}

fn request(win: &MainWindow, request_id: u64) -> ToolRequest {
    let s = win.global::<RemuxState>();
    let ids = inputs::ids();
    let folder = s.get_folder();
    let to_folder = (s.get_remote() || s.get_location() == 1) && !folder.is_empty();
    let (drop, skip) = with(|v| {
        let drop = v
            .drop
            .iter()
            .filter(|(id, _)| ids.contains(id))
            .map(|k| (*k, true))
            .collect();
        let skip = v.skip.iter().filter(|i| ids.contains(i)).copied().collect();
        (drop, skip)
    });
    ToolRequest {
        request_id,
        spec: ToolSpec::Remux {
            container: container(&s),
            drop,
            skip,
        },
        inputs: ids,
        dest: if to_folder {
            Destination::Folder(PathBuf::from(folder.as_str()))
        } else {
            Destination::NextToSource
        },
        template: s.get_template().into(),
        on_exists: if s.get_on_exists() == 1 {
            OnExists::Overwrite
        } else {
            OnExists::AutoNumber
        },
        write_log: s.get_write_log(),
        after: crate::bind::after::mode(s.get_after()),
    }
}

fn send(cmd: ToolCommand) {
    if let Some(app) = with(|v| v.app.clone()) {
        app.send(UiCommand::Tools(cmd));
    }
}

fn send_preview(win: &MainWindow) {
    let s = win.global::<RemuxState>();
    if inputs::ids().is_empty() {
        with(|v| v.streams.clone()).set_vec(Vec::new());
        s.set_issues(ModelRc::default());
        s.set_outputs(ModelRc::default());
        s.set_busy(false);
        return;
    }
    s.set_busy(true);
    let id = with(|v| v.request_id);
    send(ToolCommand::Preview(request(win, id)));
}

fn toggle(win: &MainWindow, id: u64, stream: i32, on: bool) {
    let rows = with(|v| {
        match usize::try_from(stream) {
            Ok(stream) if on => _ = v.drop.insert((id, stream)),
            Ok(stream) => _ = v.drop.remove(&(id, stream)),
            Err(_) if on => _ = v.skip.insert(id),
            Err(_) => _ = v.skip.remove(&id),
        }
        v.streams.clone()
    });
    // Kept equal to the checkbox, so the answer does not rebuild the rows.
    for (i, mut row) in rows.iter().enumerate() {
        if row.id as u64 == id && row.stream == stream {
            row.on = on;
            rows.set_row_data(i, row);
        }
    }
    changed(win);
}

fn revert(win: &MainWindow) {
    win.global::<RemuxState>().set_template(TEMPLATE.into());
    changed(win);
}

fn set_folder(win: &MainWindow, path: SharedString) {
    let s = win.global::<RemuxState>();
    if s.get_shown() {
        s.set_folder(path);
        changed(win);
    }
}

fn pick_folder(win: &MainWindow) {
    let weak = win.as_weak();
    let opening = with(|v| v.opening);
    let _ = slint::spawn_local(async move {
        let Some(picked) = rfd::AsyncFileDialog::new().pick_folder().await else {
            return;
        };
        if let Some(win) = weak.upgrade()
            && with(|v| v.opening) == opening
        {
            set_folder(&win, picked.path().display().to_string().into());
        }
    });
}

fn start(win: &MainWindow) {
    let s = win.global::<RemuxState>();
    if !s.get_shown() || !s.get_can_start() {
        return;
    }
    let id = with(|v| {
        v.request_id += 1;
        v.waiting = Some(v.request_id);
        v.request_id
    });
    s.set_can_start(false);
    send(ToolCommand::Enqueue(request(win, id)));
}

fn kind(kind: StreamType) -> i32 {
    match kind {
        StreamType::Video => 0,
        StreamType::Audio => 1,
        StreamType::Subtitle => 2,
        StreamType::Data => 3,
        StreamType::AttachedPic => 4,
        StreamType::Attachment => 5,
    }
}

/// One file row, then its streams, for every input the container cannot take whole.
fn stream_rows(preview: &ToolPreview) -> Vec<RemuxRow> {
    let (drop, skip) = with(|v| (v.drop.clone(), v.skip.clone()));
    let mut rows = Vec::new();
    for input in inputs::infos() {
        let mut dropped = preview
            .dropped
            .iter()
            .filter(|d| d.input == input.id)
            .peekable();
        if dropped.peek().is_none() && !skip.contains(&input.id) {
            continue;
        }
        let name = if input.name.is_empty() {
            remote::name(&input.path)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        } else {
            input.name.clone()
        };
        rows.push(RemuxRow {
            id: input.id as i32,
            stream: -1,
            name: name.into(),
            on: skip.contains(&input.id),
            ..Default::default()
        });
        for d in dropped {
            rows.push(RemuxRow {
                id: input.id as i32,
                stream: d.stream as i32,
                kind: kind(d.kind),
                codec: d.codec.as_str().into(),
                on: drop.contains(&(input.id, d.stream)),
                ..Default::default()
            });
        }
    }
    rows
}

fn show(win: &MainWindow, preview: &ToolPreview) {
    let s = win.global::<RemuxState>();
    if !s.get_shown() {
        return;
    }
    let (current, refused) = with(|v| {
        let refused = v.waiting == Some(preview.request_id);
        if refused {
            v.waiting = None;
        }
        (v.request_id == preview.request_id, refused)
    });
    if !current {
        // Changed while the queue was answering.
        if refused {
            changed(win);
        }
        return;
    }
    let rows = stream_rows(preview);
    let streams = with(|v| v.streams.clone());
    if !streams.iter().eq(rows.iter().cloned()) {
        streams.set_vec(rows);
    }
    // Problems of one file are shown in its row of the list.
    let issues: Vec<RemuxIssue> = preview
        .issues
        .iter()
        .filter(|i| i.input.is_none())
        .map(|i| RemuxIssue {
            text: message_text(&i.message),
            blocks: i.blocks,
        })
        .collect();
    s.set_issues(ModelRc::new(VecModel::from(issues)));
    let outputs: Vec<SharedString> = preview
        .outputs
        .iter()
        .map(|p| file_name(p).into())
        .collect();
    s.set_outputs(ModelRc::new(VecModel::from(outputs)));
    s.set_busy(false);
    let allowed = !preview.outputs.is_empty() && !preview.issues.iter().any(|i| i.blocks);
    with(|v| v.allowed = allowed);
    update_start(win);
}

fn update_start(win: &MainWindow) {
    let s = win.global::<RemuxState>();
    let folder_missing = (s.get_remote() || s.get_location() == 1) && s.get_folder().is_empty();
    s.set_can_start(
        with(|v| v.allowed && v.waiting.is_none())
            && inputs::all_ready()
            && s.get_template_issues().row_count() == 0
            && !folder_missing,
    );
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn enqueued(win: &MainWindow) {
    if with(|v| v.waiting.take()).is_none() {
        return;
    }
    close(win);
    win.global::<JobsState>().invoke_open();
}

pub fn on_event(win: &MainWindow, event: &ToolEvent) {
    match event {
        ToolEvent::Preview(preview) => show(win, preview),
        ToolEvent::Enqueued(_) => enqueued(win),
        _ => {}
    }
}

pub fn on_session(_win: &MainWindow, event: &SessionEvent) {
    if let SessionEvent::SettingsChanged(s) = event {
        with(|v| v.settings = s.clone());
    }
}
