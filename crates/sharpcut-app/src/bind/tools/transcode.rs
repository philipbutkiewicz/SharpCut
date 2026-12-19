//! The Transcode dialog.

use std::cell::RefCell;
use std::path::PathBuf;

use sharpcut_engine::export::types::OnExists;
use sharpcut_engine::session::UiCommand;
use sharpcut_engine::tools::{
    Destination, ToolCommand, ToolEvent, ToolPreview, ToolRequest, ToolSpec,
};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel, Weak};

use super::{inputs, options};
use crate::app::AppHandle;
use crate::bind::{project, state};
use crate::message_text::message_text;
use crate::{InputsState, JobsState, MainWindow, OptionsState, TranscodeState};

const DEFAULT_TEMPLATE: &str = "${FILENAME}-transcoded${EXT}";
// Apart from the other tools' ids, whose late previews must not be taken for ours.
const FIRST_ID: u64 = 3 << 32;

#[derive(Default)]
struct View {
    app: Option<AppHandle>,
    win: Weak<MainWindow>,
    folder: Option<PathBuf>,
    encoders_known: bool,
    request_id: u64,
    // The preview of `request_id` arrived and nothing in it blocks.
    ready: bool,
    /// The id of an `Enqueue` not yet answered.
    waiting: Option<u64>,
    // Counts openings, so a late folder dialog does not report into a newer one.
    opening: u32,
}

thread_local! {
    static VIEW: RefCell<View> = RefCell::new(View::default());
}

fn window() -> Option<MainWindow> {
    VIEW.with_borrow(|v| v.win.upgrade())
}

fn send(cmd: ToolCommand) {
    if let Some(app) = VIEW.with_borrow(|v| v.app.clone()) {
        app.send(UiCommand::Tools(cmd));
    }
}

fn shown() -> Option<MainWindow> {
    window().filter(|w| w.global::<TranscodeState>().get_shown())
}

fn strings(list: Vec<SharedString>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(list))
}

fn show_ready(win: &MainWindow) {
    let ready = VIEW.with_borrow(|v| v.ready && v.waiting.is_none());
    win.global::<TranscodeState>().set_ready(ready);
}

fn open(win: &MainWindow) {
    VIEW.with_borrow_mut(|v| {
        v.opening += 1;
        v.ready = false;
        v.waiting = None;
    });
    let s = win.global::<TranscodeState>();
    s.set_after(crate::bind::after::index(
        project::after_settings().transcode,
    ));
    clear_preview(win);
    s.set_shown(true);
    state(win).set_tool_dialog_open(true);
    inputs::open(inputs::Tool::Transcode, project::open_clips());
}

fn close(win: &MainWindow) {
    if VIEW.with_borrow_mut(|v| v.waiting.take()).is_some() {
        send(ToolCommand::CancelPending);
    }
    let s = win.global::<TranscodeState>();
    s.set_shown(false);
    s.set_ready(false);
    win.global::<InputsState>().invoke_close();
    let app = state(win);
    app.set_tool_dialog_open(false);
    app.set_text_editing(false);
}

fn clear_preview(win: &MainWindow) {
    win.global::<OptionsState>().set_estimate("".into());
    let s = win.global::<TranscodeState>();
    s.set_ready(false);
    s.set_first_output("".into());
    s.set_last_output("".into());
    s.set_errors(ModelRc::default());
    s.set_warnings(ModelRc::default());
}

/// None while there is nothing to plan.
fn request(win: &MainWindow) -> Option<ToolRequest> {
    let s = win.global::<TranscodeState>();
    let ids = inputs::ids();
    let (known, folder) = VIEW.with_borrow(|v| (v.encoders_known, v.folder.clone()));
    if !known || ids.is_empty() || !inputs::all_ready() {
        return None;
    }
    let dest = match s.get_destination() {
        0 => Destination::NextToSource,
        _ => Destination::Folder(folder?),
    };
    Some(ToolRequest {
        request_id: VIEW.with_borrow(|v| v.request_id),
        inputs: ids,
        spec: ToolSpec::Transcode {
            options: options::get(),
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

/// Something the plan depends on changed: ask for a new preview.
fn replan() {
    let Some(win) = shown() else { return };
    VIEW.with_borrow_mut(|v| {
        v.request_id += 1;
        v.ready = false;
    });
    show_ready(&win);
    match request(&win) {
        Some(r) => send(ToolCommand::Preview(r)),
        None => clear_preview(&win),
    }
}

fn start(win: &MainWindow) {
    if !win.global::<TranscodeState>().get_can_start() {
        return;
    }
    // Its own id, so that a refusal is told apart from a late preview.
    VIEW.with_borrow_mut(|v| v.request_id += 1);
    let Some(r) = request(win) else { return };
    VIEW.with_borrow_mut(|v| v.waiting = Some(r.request_id));
    show_ready(win);
    send(ToolCommand::Enqueue(r));
}

fn previewed(win: &MainWindow, preview: &ToolPreview) {
    let (current, refused) = VIEW.with_borrow_mut(|v| {
        let refused = v.waiting == Some(preview.request_id);
        if refused {
            v.waiting = None;
        }
        (preview.request_id == v.request_id, refused)
    });
    if !current {
        // Changed while the queue was answering.
        if refused {
            replan();
        }
        return;
    }
    let s = win.global::<TranscodeState>();
    let name = |p: Option<&PathBuf>| -> SharedString {
        p.and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
            .into()
    };
    s.set_first_output(name(preview.outputs.first()));
    s.set_last_output(name(preview.outputs.last()));
    let infos = inputs::infos();
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let mut said = Vec::new();
    for issue in &preview.issues {
        let text = message_text(&issue.message);
        said.push(text.clone());
        // An input's own issues are on its row.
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
        let text = message_text(&sharpcut_engine::MessageKey::ToolStreamDropped {
            name: input.name.clone(),
            stream: format!("#{} {}", d.stream, d.codec),
        });
        if !said.contains(&text) {
            warnings.push(text);
        }
    }
    s.set_errors(strings(errors));
    s.set_warnings(strings(warnings));
    VIEW.with_borrow_mut(|v| {
        v.ready = !preview.issues.iter().any(|i| i.blocks);
    });
    show_ready(win);
}

fn set_folder(win: &MainWindow, folder: PathBuf) {
    win.global::<TranscodeState>()
        .set_folder(folder.display().to_string().into());
    VIEW.with_borrow_mut(|v| v.folder = Some(folder));
    replan();
}

fn pick_folder() {
    let opening = VIEW.with_borrow(|v| v.opening);
    let _ = slint::spawn_local(async move {
        let Some(picked) = rfd::AsyncFileDialog::new().pick_folder().await else {
            return;
        };
        if let Some(win) = shown()
            && VIEW.with_borrow(|v| v.opening) == opening
        {
            set_folder(&win, picked.path().to_path_buf());
        }
    });
}

pub fn bind(win: &MainWindow, app: &AppHandle) {
    VIEW.with_borrow_mut(|v| {
        *v = View {
            app: Some(app.clone()),
            win: win.as_weak(),
            request_id: FIRST_ID,
            ..View::default()
        }
    });
    let s = win.global::<TranscodeState>();
    s.set_template(DEFAULT_TEMPLATE.into());
    s.set_template_default(DEFAULT_TEMPLATE.into());
    s.on_open(|| {
        if let Some(win) = window() {
            open(&win);
        }
    });
    s.on_close(|| {
        if let Some(win) = window() {
            close(&win);
        }
    });
    s.on_start(|| {
        if let Some(win) = window() {
            start(&win);
        }
    });
    s.on_changed(|| {
        if let Some(win) = window() {
            crate::bind::mark_edited(&win);
        }
        replan();
    });
    s.on_pick_folder(pick_folder);
    s.on_folder_picked(|path| {
        if let Some(win) = window() {
            set_folder(&win, PathBuf::from(path.as_str()));
        }
    });
    inputs::on_change(replan);
    options::on_change(replan);
}

pub fn on_event(win: &MainWindow, event: &ToolEvent) {
    if !win.global::<TranscodeState>().get_shown() {
        if let ToolEvent::Encoders { .. } = event {
            VIEW.with_borrow_mut(|v| v.encoders_known = true);
        }
        return;
    }
    match event {
        ToolEvent::Encoders { .. } => {
            VIEW.with_borrow_mut(|v| v.encoders_known = true);
            replan();
        }
        ToolEvent::Preview(preview) => previewed(win, preview),
        ToolEvent::Enqueued(_) if VIEW.with_borrow(|v| v.waiting.is_some()) => {
            VIEW.with_borrow_mut(|v| v.waiting = None);
            close(win);
            win.global::<JobsState>().invoke_open();
        }
        _ => {}
    }
}
