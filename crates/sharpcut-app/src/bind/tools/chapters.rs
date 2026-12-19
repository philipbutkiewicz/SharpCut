use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use sharpcut_engine::MessageKey;
use sharpcut_engine::fsutil::atomic_write;
use sharpcut_engine::jobs::Protected;
use sharpcut_engine::session::{SessionEvent, UiCommand};
use sharpcut_engine::settings::Settings;
use sharpcut_engine::tools::{
    ChapterFormat, ChapterRequest, ChapterResult, TimeBasis, ToolCommand, ToolEvent,
};
use sharpcut_media::remote;
use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel};

use crate::app::AppHandle;
use crate::bind::state;
use crate::message_text::message_text;
use crate::{ChaptersState, MainWindow};

const POLL: Duration = Duration::from_millis(50);

#[derive(Default)]
struct View {
    app: Option<AppHandle>,
    settings: Option<Settings>,
    sources: Vec<PathBuf>,
    project: Option<PathBuf>,
    // As the engine returned it: the CSV byte order mark is kept for saving.
    text: String,
    // Counts openings, so a late save does not report into a newer dialog.
    opening: u32,
}

thread_local! {
    static VIEW: RefCell<View> = RefCell::new(View::default());
    static SAVING: Timer = Timer::default();
}

pub fn bind(win: &MainWindow, app: &AppHandle) {
    VIEW.with_borrow_mut(|v| {
        *v = View {
            app: Some(app.clone()),
            ..View::default()
        }
    });
    let s = win.global::<ChaptersState>();
    on!(win, s, on_open, |win, format| open(&win, format));
    on!(win, s, on_changed, |win| request(&win));
    on!(win, s, on_close, |win| close(&win));
    on!(win, s, on_save, |win| pick(&win));
    on!(win, s, on_save_to, |win, path| save(
        &win,
        PathBuf::from(path.as_str())
    ));
}

fn open(win: &MainWindow, format: i32) {
    let s = win.global::<ChaptersState>();
    let stored = VIEW.with_borrow_mut(|v| {
        v.opening += 1;
        v.text.clear();
        v.settings
            .as_ref()
            .map(|s| s.chapters_start_name.clone())
            .unwrap_or_default()
    });
    s.set_format(format);
    s.set_ready(false);
    s.set_preview("".into());
    s.set_clip_text("".into());
    s.set_warnings(ModelRc::default());
    s.set_basis(0);
    s.set_merged(false);
    s.set_forced(false);
    s.set_needs_leading(false);
    s.set_add_leading(false);
    s.set_leading_name(if stored.is_empty() {
        s.get_start_name()
    } else {
        stored.into()
    });
    s.set_status(0);
    s.set_shown(true);
    state(win).set_tool_dialog_open(true);
    request(win);
}

fn close(win: &MainWindow) {
    let s = win.global::<ChaptersState>();
    remember_name(&s);
    SAVING.with(Timer::stop);
    s.set_shown(false);
    let app = state(win);
    app.set_tool_dialog_open(false);
    app.set_text_editing(false);
}

fn typed_name(s: &ChaptersState<'_>) -> String {
    s.get_leading_name().trim().to_string()
}

fn remember_name(s: &ChaptersState<'_>) {
    let mut name = typed_name(s);
    if name == s.get_start_name().as_str() {
        name.clear();
    }
    VIEW.with_borrow_mut(|v| {
        let Some(settings) = v.settings.as_mut() else {
            return;
        };
        if settings.chapters_start_name == name {
            return;
        }
        settings.chapters_start_name = name;
        if let Some(app) = &v.app {
            app.send(UiCommand::UpdateSettings(settings.clone()));
        }
    });
}

fn request(win: &MainWindow) {
    let s = win.global::<ChaptersState>();
    let leading = s.get_add_leading().then(|| {
        Some(typed_name(&s))
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| s.get_start_name().into())
    });
    let request = ChapterRequest {
        format: if s.get_format() == 0 {
            ChapterFormat::YouTube
        } else {
            ChapterFormat::Csv
        },
        basis: if s.get_basis() == 0 {
            TimeBasis::Source
        } else {
            TimeBasis::Merged
        },
        leading,
        default_name: s.get_segment_name().into(),
    };
    s.set_status(0);
    if let Some(app) = VIEW.with_borrow(|v| v.app.clone()) {
        app.send(UiCommand::Tools(ToolCommand::Chapters(request)));
    }
}

fn show(win: &MainWindow, result: &ChapterResult) {
    let s = win.global::<ChaptersState>();
    if !s.get_shown() {
        return;
    }
    VIEW.with_borrow_mut(|v| v.text = result.text.clone());
    let clip = result.text.trim_start_matches('\u{feff}');
    let merged = result.basis == TimeBasis::Merged;
    // Asking for the source timeline and getting the merged one means there is no choice.
    if merged && s.get_basis() == 0 {
        s.set_forced(true);
    }
    s.set_merged(merged);
    s.set_clip_text(clip.into());
    s.set_preview(clip.replace('\r', "").into());
    let warnings: Vec<SharedString> = result.warnings.iter().map(message_text).collect();
    s.set_warnings(ModelRc::new(VecModel::from(warnings)));
    s.set_needs_leading(result.needs_leading);
    s.set_ready(true);
}

fn extension(format: i32) -> &'static str {
    if format == 0 { "txt" } else { "csv" }
}

fn pick(win: &MainWindow) {
    let s = win.global::<ChaptersState>();
    let extension = extension(s.get_format());
    let title = s.get_save_title().to_string();
    let (folder, stem) = VIEW.with_borrow(|v| {
        let source = v.sources.first();
        let folder = source
            .filter(|p| !remote::is_remote(p))
            .and_then(|p| p.parent())
            .map(Path::to_path_buf);
        let stem = source
            .and_then(|p| {
                remote::name(p)
                    .file_stem()
                    .map(|n| n.to_string_lossy().into_owned())
            })
            .map_or_else(|| "chapters".to_string(), |n| format!("{n}-chapters"));
        (folder, stem)
    });
    let weak = win.as_weak();
    let _ = slint::spawn_local(async move {
        let mut dialog = rfd::AsyncFileDialog::new()
            .set_title(title)
            .set_file_name(format!("{stem}.{extension}"))
            .add_filter(extension.to_uppercase(), &[extension]);
        if let Some(folder) = folder {
            dialog = dialog.set_directory(folder);
        }
        let picked = dialog.save_file().await;
        if let (Some(file), Some(win)) = (picked, weak.upgrade()) {
            let mut path = file.path().to_path_buf();
            if path.extension().is_none() {
                path.set_extension(extension);
            }
            win.global::<ChaptersState>()
                .invoke_save_to(path.to_string_lossy().as_ref().into());
        }
    });
}

fn write(path: &Path, text: &str, protected: &Protected) -> Result<(), MessageKey> {
    if protected.contains(path) {
        let name = path.file_name().unwrap_or_default();
        return Err(MessageKey::ToolOutputIsSource {
            name: name.to_string_lossy().into_owned(),
        });
    }
    atomic_write(path, text.as_bytes()).map_err(|_| MessageKey::ExportMuxFailed)
}

fn save(win: &MainWindow, path: PathBuf) {
    let s = win.global::<ChaptersState>();
    if !s.get_shown() || !s.get_ready() {
        return;
    }
    s.set_status(0);
    let protected = Protected::default();
    let (text, opening) = VIEW.with_borrow(|v| {
        protected.set(v.sources.iter().chain(&v.project).cloned().collect());
        (v.text.clone(), v.opening)
    });
    // The source check touches the disk, so it runs with the write.
    let worker: JoinHandle<_> = thread::spawn(move || write(&path, &text, &protected));
    let mut worker = Some(worker);
    let weak = win.as_weak();
    SAVING.with(|t| {
        t.start(TimerMode::Repeated, POLL, move || {
            if !worker.as_ref().is_some_and(JoinHandle::is_finished) {
                return;
            }
            SAVING.with(Timer::stop);
            let written = worker.take().and_then(|w| w.join().ok());
            let Some(win) = weak.upgrade() else { return };
            if VIEW.with_borrow(|v| v.opening) != opening {
                return;
            }
            let s = win.global::<ChaptersState>();
            match written.unwrap_or(Err(MessageKey::ExportMuxFailed)) {
                Ok(()) => s.set_status(2),
                Err(key) => {
                    s.set_error(message_text(&key));
                    s.set_status(3);
                }
            }
        });
    });
}

pub fn on_event(win: &MainWindow, event: &ToolEvent) {
    if let ToolEvent::Chapters(result) = event {
        show(win, result);
    }
}

pub fn on_session(win: &MainWindow, event: &SessionEvent) {
    let shown = win.global::<ChaptersState>().get_shown();
    match event {
        SessionEvent::SettingsChanged(s) => VIEW.with_borrow_mut(|v| v.settings = Some(s.clone())),
        SessionEvent::ProjectState(info) => {
            VIEW.with_borrow_mut(|v| {
                v.sources = info.clips.iter().map(|c| c.path.clone()).collect();
                v.project = info.explicit_path.clone();
            });
            if shown && info.clips.is_empty() {
                close(win);
            }
        }
        SessionEvent::SegmentsChanged(..) if shown => request(win),
        _ => {}
    }
}
