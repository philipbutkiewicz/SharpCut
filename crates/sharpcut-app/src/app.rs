use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sharpcut_engine::audio::{AudioBackend, NullBackend};
use sharpcut_engine::export::types::{ExportReport, PartResult};
use sharpcut_engine::player::{Event, PresentedFrame, VideoSink};
use sharpcut_engine::session::{Session, SessionDeps, SessionEvent, UiCommand};
use sharpcut_engine::settings::{Settings, config_dir};

use crate::bind::export::default_request;
use crate::message_text::message_text;

pub struct AppDirs {
    pub config: PathBuf,
    pub data: PathBuf,
}

impl AppDirs {
    /// `SHARPCUT_DATA_DIR` overrides the OS data directory, like `SHARPCUT_CONFIG_DIR` does for config.
    pub fn from_environment() -> AppDirs {
        let data = std::env::var_os("SHARPCUT_DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                dirs::data_dir()
                    .unwrap_or_else(|| PathBuf::from("."))
                    .join("SharpCut")
            });
        AppDirs {
            config: config_dir(),
            data,
        }
    }
}

/// The only handle UI components hold. Commands after `shutdown` are dropped.
#[derive(Clone)]
pub struct AppHandle {
    session: Arc<Mutex<Option<Session>>>,
    data_dir: Arc<PathBuf>,
    tap: Arc<Mutex<Option<CommandTap>>>,
    unsaved: Arc<AtomicBool>,
    /// A command that waits for the answer about unsaved changes.
    held: Arc<Mutex<Option<UiCommand>>>,
    ask: Arc<Mutex<Option<Ask>>>,
}

type Ask = Arc<dyn Fn() + Send + Sync>;

/// Commands that drop the open project.
fn replaces(cmd: &UiCommand) -> bool {
    match cmd {
        UiCommand::OpenMedia(_) | UiCommand::OpenProject(_) | UiCommand::Close => true,
        UiCommand::OpenFolder { files, add, .. } => !add && !files.is_empty(),
        UiCommand::OpenUrl { add, .. } => !add,
        _ => false,
    }
}

type CommandTap = Arc<dyn Fn(&UiCommand) + Send + Sync>;

impl AppHandle {
    /// `on_event` runs on the Session controller thread and must not block.
    pub fn start(
        dirs: AppDirs,
        sink: Arc<dyn VideoSink>,
        audio: Box<dyn AudioBackend>,
        on_event: Box<dyn Fn(SessionEvent) + Send + Sync>,
    ) -> AppHandle {
        let data_dir = Arc::new(dirs.data.clone());
        let session = Session::new(SessionDeps {
            sink,
            audio,
            config_dir: dirs.config,
            data_dir: dirs.data,
            on_event,
        });
        AppHandle {
            session: Arc::new(Mutex::new(Some(session))),
            data_dir,
            tap: Arc::default(),
            unsaved: Arc::default(),
            held: Arc::default(),
            ask: Arc::default(),
        }
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn set_tap(&self, tap: impl Fn(&UiCommand) + Send + Sync + 'static) {
        *self.tap.lock().unwrap() = Some(Arc::new(tap));
    }

    /// Puts the Save / Discard / Cancel question on screen.
    pub fn set_ask(&self, ask: impl Fn() + Send + Sync + 'static) {
        *self.ask.lock().unwrap() = Some(Arc::new(ask));
    }

    pub fn set_unsaved(&self, unsaved: bool) {
        self.unsaved.store(unsaved, Ordering::Relaxed);
    }

    pub fn unsaved(&self) -> bool {
        self.unsaved.load(Ordering::Relaxed)
    }

    /// True when `send` would ask about unsaved changes first.
    pub fn would_hold(&self, cmd: &UiCommand) -> bool {
        self.unsaved() && replaces(cmd) && self.ask.lock().unwrap().is_some()
    }

    pub fn take_held(&self) -> Option<UiCommand> {
        self.held.lock().unwrap().take()
    }

    pub fn send(&self, cmd: UiCommand) {
        if self.would_hold(&cmd) {
            *self.held.lock().unwrap() = Some(cmd);
            // Called unlocked: the callback may call back into the handle.
            let ask = self.ask.lock().unwrap().clone();
            if let Some(ask) = ask {
                ask();
            }
            return;
        }
        self.deliver(cmd, false);
    }

    /// Sends without asking; `save` writes the project first and drops `cmd` if that fails.
    pub fn deliver(&self, cmd: UiCommand, save: bool) {
        crate::bind::previews::sending(&cmd);
        let tap = self.tap.lock().unwrap().clone();
        if let Some(tap) = tap {
            tap(&cmd);
        }
        let cmd = if save {
            UiCommand::SaveThen(Box::new(cmd))
        } else {
            cmd
        };
        if let Some(s) = self.session.lock().unwrap().as_ref() {
            s.send(cmd);
        }
    }

    /// Flushes autosave and joins every Session thread. Later calls do nothing.
    pub fn shutdown(&self) {
        let session = self.session.lock().unwrap().take();
        drop(session);
    }
}

/// Longest silence accepted from the session during a smoke run.
const SMOKE_PATIENCE: Duration = Duration::from_secs(120);

#[derive(Debug, PartialEq, Eq)]
pub struct SmokeResult {
    pub ok: usize,
    pub failed: usize,
    pub error: Option<String>,
}

impl SmokeResult {
    pub fn success(&self) -> bool {
        self.ok > 0 && self.failed == 0 && self.error.is_none()
    }

    fn of(report: &ExportReport) -> SmokeResult {
        let ok = report
            .outputs
            .iter()
            .filter(|o| {
                !o.parts.is_empty()
                    && o.parts
                        .iter()
                        .all(|(_, r)| matches!(r, PartResult::Done { .. }))
            })
            .count();
        SmokeResult {
            ok,
            failed: report.outputs.len() - ok,
            error: report.error.as_ref().map(|k| message_text(k).into()),
        }
    }
}

struct NoVideo;

impl VideoSink for NoVideo {
    fn present(&self, _frame: PresentedFrame) {}
}

fn wait<T>(
    events: &Receiver<SessionEvent>,
    mut pick: impl FnMut(SessionEvent) -> Option<Result<T, String>>,
) -> Result<T, String> {
    loop {
        let event = events
            .recv_timeout(SMOKE_PATIENCE)
            .map_err(|_| "no answer from the session".to_string())?;
        if let Some(found) = pick(event) {
            return found;
        }
    }
}

/// `--export-smoke`: opens `media` without a window and exports its segments, or the
/// whole clip when it has none, as separate keyframe cuts into `folder`.
pub fn run_smoke(dirs: AppDirs, media: &Path, folder: &Path) -> Result<SmokeResult, String> {
    let media = std::path::absolute(media).map_err(|e| e.to_string())?;
    let folder = std::path::absolute(folder).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let (tx, events) = channel();
    let tx = Mutex::new(tx);
    let app = AppHandle::start(
        dirs,
        Arc::new(NoVideo),
        Box::new(NullBackend::new()),
        Box::new(move |e| {
            let _ = tx.lock().unwrap().send(e);
        }),
    );
    let result = smoke(&app, &events, media, folder);
    app.shutdown();
    result
}

fn smoke(
    app: &AppHandle,
    events: &Receiver<SessionEvent>,
    media: PathBuf,
    folder: PathBuf,
) -> Result<SmokeResult, String> {
    app.send(UiCommand::OpenMedia(vec![media.clone()]));
    let (mut settings, mut started, mut opened) = (Settings::default(), false, false);
    let segments = wait(events, |e| match e {
        SessionEvent::SettingsChanged(s) => {
            settings = s;
            None
        }
        SessionEvent::Player(Event::OpenStarted) => {
            started = true;
            None
        }
        SessionEvent::Player(Event::Opened(_)) => {
            opened = true;
            None
        }
        SessionEvent::Player(Event::Error(k)) => Some(Err(message_text(&k).into())),
        // Refused before the player was even asked.
        SessionEvent::Rejected(k) if !started => Some(Err(message_text(&k).into())),
        SessionEvent::SegmentsChanged(s, _) if opened => Some(Ok(s)),
        _ => None,
    })?;
    if segments.is_empty() {
        app.send(UiCommand::InsertCut);
        wait(events, |e| match e {
            SessionEvent::SegmentsChanged(..) => Some(Ok(())),
            SessionEvent::Rejected(k) => Some(Err(message_text(&k).into())),
            _ => None,
        })?;
    }
    let request = default_request(&settings.export, &media, folder);
    app.send(UiCommand::ExportStart(request));
    let mut blockers = Vec::new();
    let mut job = None;
    wait(events, |e| match e {
        SessionEvent::ExportQueued(id) => {
            job = Some(id);
            None
        }
        SessionEvent::ExportPlan(plan) => {
            blockers = plan
                .blockers
                .iter()
                .map(|b| message_text(&b.message).to_string())
                .collect();
            None
        }
        SessionEvent::ExportDone(id, report) if id.is_none() || id == job => {
            let mut result = SmokeResult::of(&report);
            if !blockers.is_empty() {
                result.error = Some(blockers.join("; "));
            }
            Some(Ok(result))
        }
        _ => None,
    })
}
