use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sharpcut_engine::MessageKey;
use sharpcut_engine::audio::{AudioBackend, NullBackend};
use sharpcut_engine::disposal::{Keep, Removal};
use sharpcut_engine::export::types::{ExportReport, PartResult};
use sharpcut_engine::messages::SOURCE_SHORT;
use sharpcut_engine::player::{Event, PresentedFrame, VideoSink};
use sharpcut_engine::session::{
    DisposalCommand, DisposalEvent, RecoveryAnswer, Session, SessionDeps, SessionEvent, UiCommand,
};
use sharpcut_engine::settings::{AfterMode, Settings, config_dir};

use crate::bind::export::{default_request, saved_request};
use crate::cli::{Options, Place};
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
    /// Counts the commands that replace or close the project.
    replaced: Arc<AtomicU64>,
    /// The address of the last answer to a server's prompt, until it is delivered.
    answer: Arc<Mutex<Option<PathBuf>>>,
    /// An answer was delivered and the Session has not been heard from about it.
    answering: Arc<AtomicBool>,
    /// A command that waits for the answer about unsaved changes.
    held: Arc<Mutex<Option<UiCommand>>>,
    ask: Arc<Mutex<Option<Ask>>>,
}

type Ask = Arc<dyn Fn() + Send + Sync>;

/// Commands that drop the open project.
fn replaces(cmd: &UiCommand) -> bool {
    match cmd {
        UiCommand::OpenMedia(_)
        | UiCommand::OpenProject(_)
        | UiCommand::Recover(RecoveryAnswer::Restore)
        | UiCommand::Close => true,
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
            replaced: Arc::default(),
            answer: Arc::default(),
            answering: Arc::default(),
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

    pub fn replaced(&self) -> u64 {
        self.replaced.load(Ordering::Relaxed)
    }

    pub fn answering(&self) -> bool {
        self.answering.load(Ordering::Relaxed)
    }

    pub fn answer_heard(&self) {
        self.answering.store(false, Ordering::Relaxed);
    }

    /// `send` for an open that answers a server's prompt: it goes on with the open already
    /// waiting, so it does not count as another one.
    pub fn send_answer(&self, cmd: UiCommand) {
        if let UiCommand::OpenUrl { url, .. } = &cmd {
            *self.answer.lock().unwrap() = Some(url.clone());
        }
        self.send(cmd);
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
        self.pass_on(cmd, |cmd| {
            if save {
                UiCommand::SaveThen(Box::new(cmd))
            } else {
                cmd
            }
        });
    }

    /// `deliver` after a Discard: the session drops the changes only if `cmd` drops the project.
    pub fn deliver_discarding(&self, cmd: UiCommand) {
        self.pass_on(cmd, |cmd| UiCommand::DiscardThen {
            cmd: Box::new(cmd),
            edits: None,
        });
    }

    fn pass_on(&self, cmd: UiCommand, wrap: impl FnOnce(UiCommand) -> UiCommand) {
        let answers = matches!(&cmd, UiCommand::OpenUrl { url, .. }
            if self.answer.lock().unwrap().take_if(|a| a == url).is_some());
        if answers {
            self.answering.store(true, Ordering::Relaxed);
        } else if replaces(&cmd) {
            self.replaced.fetch_add(1, Ordering::Relaxed);
        }
        crate::bind::previews::sending(&cmd);
        let tap = self.tap.lock().unwrap().clone();
        let tapped = tap.as_ref().map(|_| cmd.clone());
        let cmd = wrap(cmd);
        if let (Some(tap), Some(tapped)) = (tap, tapped) {
            // The tests see a discard, not the save before an open.
            tap(if matches!(cmd, UiCommand::DiscardThen { .. }) {
                &cmd
            } else {
                &tapped
            });
        }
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

/// What `--export` wrote.
#[derive(Debug, PartialEq, Eq)]
pub struct Exported {
    pub result: SmokeResult,
    pub outputs: Vec<PathBuf>,
    /// What happened to the sources, when asked to do something with them.
    pub after: Option<String>,
    /// A source is damaged or cut off.
    pub damaged: Option<String>,
    /// The crop and rotation that the copy loses.
    pub losses: Vec<String>,
}

/// `--export`: opens `project` without a window and exports its segments with the saved
/// export settings, changed by `options`.
pub fn run_export(dirs: AppDirs, project: &Path, options: &Options) -> Result<Exported, String> {
    let folder = match &options.place {
        Place::Folder(folder) => Some(folder.as_path()),
        _ => None,
    };
    let config = dirs.config.clone();
    let project = std::path::absolute(project).map_err(|e| e.to_string())?;
    let folder = folder
        .map(std::path::absolute)
        .transpose()
        .map_err(|e| e.to_string())?;
    if let Some(folder) = &folder {
        std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
    }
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
    let result = export_project(&app, &events, project, folder, options, &config);
    app.shutdown();
    result
}

fn export_project(
    app: &AppHandle,
    events: &Receiver<SessionEvent>,
    project: PathBuf,
    folder: Option<PathBuf>,
    options: &Options,
    config: &Path,
) -> Result<Exported, String> {
    app.send(UiCommand::OpenProject(project));
    let (mut settings, mut started, mut opened) = (Settings::default(), false, false);
    let mut clips = Vec::new();
    let segments = wait(events, |e| match e {
        SessionEvent::SettingsChanged(s) => {
            settings = s;
            None
        }
        SessionEvent::ProjectState(info) if info.needs_relink => {
            Some(Err("a video of the project is missing".into()))
        }
        SessionEvent::ProjectState(info) => {
            clips = info.clips;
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
        SessionEvent::Rejected(k) if !started => Some(Err(message_text(&k).into())),
        SessionEvent::SegmentsChanged(s, _) if opened => Some(Ok(s)),
        _ => None,
    })?;
    let Some(first) = segments.first() else {
        return Err("the project has no segments".into());
    };
    let source = clips
        .iter()
        .find(|c| c.id == first.clip)
        .ok_or("the project has no video")?;
    let mut export = settings.export.clone();
    export.mode = options.mode.unwrap_or(export.mode);
    let mut request = saved_request(&export, &source.path, folder);
    let ids: Vec<_> = segments.iter().map(|s| s.id).collect();
    let clip_ids: Vec<_> = clips.iter().map(|c| c.id).collect();
    options.apply(&mut request, &export, &ids, &clip_ids, config)?;
    // A start that goes well reports no plan, so it is asked for first.
    app.send(UiCommand::ExportPrepare(request.clone()));
    let losses = wait(events, |e| match e {
        SessionEvent::ExportPlan(plan) => {
            let losses = plan.warnings.iter().filter(|w| {
                matches!(
                    w,
                    MessageKey::ExportCropShows { .. }
                        | MessageKey::ExportRotationLost { .. }
                        | MessageKey::ToolSecondViewLost { .. }
                )
            });
            Some(Ok(losses.map(|w| message_text(w).into()).collect()))
        }
        _ => None,
    })?;
    app.send(UiCommand::ExportStart(request));
    // An open source is never deleted, and there is no editor here to keep it open in.
    let exported = finished(events, || {
        if options.after != AfterMode::Keep {
            app.send(UiCommand::Close);
        }
    });
    let exported = exported.and_then(|mut e| {
        if options.after != AfterMode::Keep && e.result.success() {
            e.after = Some(dispose(app, events)?);
        }
        if e.result.ok > 0 {
            e.losses = losses;
        }
        Ok(e)
    });
    // Starting an export remembers its choices; a run from the command line must not.
    app.send(UiCommand::UpdateSettings(settings));
    exported
}

/// What happened to the sources.
fn dispose(app: &AppHandle, events: &Receiver<SessionEvent>) -> Result<String, String> {
    let kept = |kept: Vec<(PathBuf, Keep)>| -> Vec<String> {
        kept.iter()
            .map(|(path, why)| format!("kept {} ({why:?})", path.display()))
            .collect()
    };
    wait(events, |e| match e {
        SessionEvent::Disposal(DisposalEvent::Confirm(c)) => {
            // `--yes` was required to get here.
            app.send(UiCommand::Disposal(DisposalCommand::Answer {
                run: c.run,
                delete: true,
            }));
            None
        }
        SessionEvent::Disposal(DisposalEvent::Listed { list, .. }) => {
            Some(Ok(format!("delete list {}", list.display())))
        }
        SessionEvent::Disposal(DisposalEvent::ListFailed { error, .. }) => Some(Err(format!(
            "the delete list could not be written: {error}"
        ))),
        SessionEvent::Disposal(DisposalEvent::NoneLeft { kept: k, .. }) => {
            Some(Ok(kept(k).join("\n")))
        }
        SessionEvent::Disposal(DisposalEvent::Removed {
            results, kept: k, ..
        }) => {
            let mut lines = kept(k);
            let mut failed = false;
            for r in results {
                failed |= matches!(r.result, Removal::Failed(_));
                lines.push(format!("{:?} {}", r.result, r.path.display()));
            }
            let text = lines.join("\n");
            Some(if failed { Err(text) } else { Ok(text) })
        }
        _ => None,
    })
}

fn finished(events: &Receiver<SessionEvent>, mut queued: impl FnMut()) -> Result<Exported, String> {
    let mut blockers = Vec::new();
    let mut undecided = false;
    let mut job = None;
    wait(events, |e| match e {
        SessionEvent::ExportQueued(id) => {
            job = Some(id);
            queued();
            None
        }
        SessionEvent::ExportPlan(plan) => {
            blockers = plan
                .blockers
                .iter()
                .map(|b| message_text(&b.message).to_string())
                .collect();
            undecided = !plan.consent_needed.is_empty();
            None
        }
        SessionEvent::ExportDone(id, report) if id.is_none() || id == job => {
            let mut result = SmokeResult::of(&report);
            if !blockers.is_empty() {
                result.error = Some(blockers.join("; "));
            }
            if undecided && job.is_none() {
                result.error = Some("an exact cut needs --boundary reencode or keyframe".into());
            }
            let outputs = report.outputs.iter().map(|o| o.path.clone()).collect();
            Some(Ok(Exported {
                result,
                outputs,
                after: None,
                damaged: report
                    .warnings
                    .contains(&SOURCE_SHORT)
                    .then(|| message_text(&SOURCE_SHORT).into()),
                losses: Vec::new(),
            }))
        }
        _ => None,
    })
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
    finished(events, || {}).map(|e| e.result)
}
