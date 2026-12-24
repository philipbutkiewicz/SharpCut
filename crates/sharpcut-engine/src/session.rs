pub use detect::ClipDetections;
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use sharpcut_media::remote::{self, Credentials};
use sharpcut_media::{Demuxer, MediaError, MediaInfo, Rational, StreamKind, Timestamp};

use crate::PlaybackClock;
use crate::audio::AudioBackend;
use crate::cache;
use crate::detection::{DetectRequest, MarkerSpan};
use crate::export::ExportExecutor;
use crate::export::run::MediaExecutor;
use crate::export::service::{ExportContext, ExportDeps, ExportMsg, ExportService};
use crate::export::types::{ExportPlan, ExportProgress, ExportReport, ExportRequest};
use crate::fs_detect::system_probe;
use crate::fsutil;
use crate::import::{self, ImportNotice, MediaProbe};
use crate::job::{CancelToken, JobId};
use crate::jobs::Detected;
use crate::jobs::{Queue, QueueMsg, TaskReport};
use crate::markers::{Marker, MarkerKind};
use crate::messages::MessageKey;
use crate::player::{ClipSpan, Command, Event, OnScreen, Player, PlayerSettings, VideoSink};
use crate::project::{EndSpec, MediaRef, Project, ProjectError, SegmentData, ViewState};
use crate::segments::{ClipId, ClipInfo, EditRejected, Editor, FrameIndex, Segment, SegmentId};
use crate::settings::{Settings, settings_path};
use crate::store::{self, MediaIdentity, ProjectStore, RecentEntry, Staleness};
use crate::tools::service::{ToolMsg, ToolsDeps, ToolsService};
use crate::tools::{ToolCommand, ToolEvent, ToolSpec, chapters};
use crate::working_folder::{self, WorkingFolder};

mod batch;
mod capture;
mod detect;
mod disposal;
mod folder_open;
mod llc;
mod recovery;
mod remote_open;

pub use batch::{BatchCommand, BatchEvent};
use disposal::DisposalMsg;
pub use disposal::{Confirm, DisposalCommand, DisposalEvent};
use folder_open::{Job, Source};
use recovery::Offers;
pub use recovery::{RecoveryAnswer, RecoveryOffer};

const DEBOUNCE: Duration = Duration::from_millis(300);
/// Continuous editing must not postpone the write forever.
const MAX_DELAY: Duration = Duration::from_secs(2);
const AUTOSAVE_RETRY: Duration = Duration::from_secs(2);
const MICROS: Rational = Rational::new(1, 1_000_000);

pub struct SessionDeps {
    pub sink: Arc<dyn VideoSink>,
    pub audio: Box<dyn AudioBackend>,
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub on_event: Box<dyn Fn(SessionEvent) + Send + Sync>,
}

#[derive(Clone, Debug)]
pub struct ProjectInfo {
    pub explicit_path: Option<PathBuf>,
    pub clips: Vec<MediaRef>,
    pub needs_relink: bool,
    pub audio_track: Option<usize>,
    /// The project's own working folder, absolute.
    pub working_folder: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub enum UiCommand {
    /// Frees the output device for the test tone.
    SuspendAudio,
    ResumeAudio,
    OpenMedia(Vec<PathBuf>),
    AddMedia(Vec<PathBuf>),
    /// The videos of a folder, in order. `skipped` counts its other files; `add` appends to the open project.
    OpenFolder {
        files: Vec<PathBuf>,
        skipped: usize,
        add: bool,
    },
    OpenProject(PathBuf),
    SaveAs(PathBuf),
    Relink {
        clip: ClipId,
        path: PathBuf,
    },
    /// The answer to `RelinkConfirm`.
    RelinkAnyway {
        clip: ClipId,
        path: PathBuf,
    },
    /// Writes a saved project now, whatever auto-save says.
    Save,
    /// Sent by the window at start: from then on recovery copies are written, and those of
    /// apps no longer running are offered.
    CheckRecovery,
    /// The answer to `Recovery`.
    Recover(RecoveryAnswer),
    /// The app quits: the question about unsaved changes was answered with Discard.
    DiscardChanges,
    /// Discard was answered for this command, which replaces the project. `edits` is the
    /// session's own and is sent as `None`.
    DiscardThen {
        cmd: Box<UiCommand>,
        edits: Option<u64>,
    },
    /// `Save`, then the command; the command is dropped when saving fails.
    SaveThen(Box<UiCommand>),
    Close,
    Play,
    Pause,
    TogglePause,
    Seek {
        target: Timestamp,
        scrub: bool,
    },
    Step {
        forward: bool,
    },
    SetSpeed(f64),
    SetVolume(f32),
    SetMuted(bool),
    SetAudioTrack(usize),
    InsertCut,
    SplitCut,
    RemoveCut,
    ClearSegments,
    SetStart,
    SetEnd,
    SetStartAt(Timestamp),
    SetEndAt(Timestamp),
    /// Clip-local times; one undo step.
    SetBounds {
        id: SegmentId,
        start: Timestamp,
        end: Option<Timestamp>,
    },
    PrevCut,
    NextCut,
    GoToStart,
    GoToEnd,
    GoToSegmentStart,
    GoToSegmentEnd,
    GoTo(Timestamp),
    SelectAt(Timestamp),
    Rename {
        id: SegmentId,
        name: String,
    },
    SelectSegment(SegmentId),
    RemoveSegment(SegmentId),
    Reorder {
        id: SegmentId,
        index: usize,
    },
    Undo,
    Redo,
    UpdateSettings(Settings),
    /// Logical size, stored for the next start. In the file only this and the volume change:
    /// another copy of the app may have written it since.
    SetWindowSize(u32, u32),
    /// HTTP, HTTPS or FTP, without a login in the address. Also the answer to `RemoteLogin`.
    OpenUrl {
        url: PathBuf,
        credentials: Option<Credentials>,
        add: bool,
        /// Fetch the whole file as a job first; for http and https.
        download: bool,
    },
    CancelOpenUrl,
    ClearCache,
    /// The project's own working folder; `None` clears it. A folder that cannot be used is rejected.
    SetWorkingFolder(Option<PathBuf>),
    ExportPrepare(ExportRequest),
    ExportStart(ExportRequest),
    ExportCancel,
    Tools(ToolCommand),
    Batch(BatchCommand),
    Disposal(DisposalCommand),
    /// Saves the frame on screen, or at the playhead while it moves, as an image.
    CaptureFrame,
    /// Stored with the project; on its own it never triggers a save of a new file.
    SetView(ViewState),
    Detect(DetectRequest),
    /// What object detection found in a file; replaces its earlier objects.
    StoreMarkers {
        path: PathBuf,
        markers: Vec<Marker>,
    },
    /// By `MarkerSpan::index`.
    RemoveMarker(usize),
    ClearMarkers,
    /// Replaces the segments with the markers, or with everything else.
    CreateSegments {
        keep_markers: bool,
    },
}

#[derive(Clone, Debug)]
pub enum SessionEvent {
    Player(Event),
    SegmentsChanged(Vec<Segment>, Option<SegmentId>),
    UndoState {
        can_undo: bool,
        can_redo: bool,
    },
    Rejected(MessageKey),
    /// A saved project has changes that auto-save, being off, does not write.
    Unsaved(bool),
    /// A recovery copy to ask about; `None` takes the question away.
    Recovery(Option<RecoveryOffer>),
    /// The picked file is too short for `dropped` segments; nothing has changed yet.
    RelinkConfirm {
        clip: ClipId,
        path: PathBuf,
        dropped: usize,
    },
    ProjectState(ProjectInfo),
    Stale(Vec<(ClipId, Staleness)>),
    ImportNotices(Vec<ImportNotice>),
    Recents(Vec<RecentEntry>),
    SettingsChanged(Settings),
    ExportScanning,
    ExportPlan(Box<ExportPlan>),
    ExportQueued(JobId),
    ExportProgress(JobId, ExportProgress),
    /// No id when it ended before becoming a job.
    ExportDone(Option<JobId>, ExportReport),
    Tools(ToolEvent),
    Batch(BatchEvent),
    Disposal(DisposalEvent),
    /// The picture of `CaptureFrame` is saved here.
    Captured(PathBuf),
    /// The timeline view of a newly opened project.
    View(ViewState),
    MarkersChanged(Vec<MarkerSpan>),
    /// Stored boxes; a clip with no frames has had them cleared.
    Detections(Vec<ClipDetections>),
    /// A server is being asked; `CancelOpenUrl` gives up.
    RemoteOpening(bool),
    /// An open command is reading its files, which waits while a disk spins up. `false` comes only when no player open follows.
    Opening(bool),
    /// Files are still being scanned or wait to be appended to the project.
    Appending(bool),
    /// The address has to be entered or confirmed; answered by `OpenUrl`.
    RemoteAddress(PathBuf),
    /// `failed` when a login was given and refused.
    RemoteLogin {
        url: PathBuf,
        failed: bool,
    },
}

enum Msg {
    Cmd(UiCommand),
    Player(Event),
    Scanned {
        token: u64,
        results: Vec<Result<(Checked, FrameIndex), MessageKey>>,
        folder: Option<(bool, usize, bool)>,
    },
    Hooks(TestHooks),
    Export(ExportMsg),
    Queue(QueueMsg),
    Tools(ToolMsg),
    Remote(remote_open::Opened),
    Batch(BatchEvent),
    Disposal(DisposalMsg),
    Captured(Result<PathBuf, MessageKey>),
    OnScreen(Sender<Option<OnScreen>>),
    /// The frames an edit needs are there, or could not be had.
    Warmed {
        token: u64,
        found: bool,
        cmd: Box<UiCommand>,
        playhead: Timestamp,
    },
    Quit,
}

/// Lets tests slow the background scan and act between a finished scan and the playlist change.
#[doc(hidden)]
#[derive(Clone, Default)]
pub struct TestHooks {
    pub scan_delay: Duration,
    pub before_playlist: Option<Arc<dyn Fn() + Send + Sync>>,
    /// The next command, or open that a server answered, panics while set.
    pub command_panics: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// Stands in for the system trash.
    pub trasher: Option<Arc<dyn crate::disposal::Trasher>>,
    /// The scan panics while set.
    pub scan_panics: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// Counts the cancellation checks of the scan loop.
    pub scan_reads: Option<Arc<AtomicU64>>,
    /// After each playlist change the controller queues a `PlayerBadPlaylist` error for itself, as if the player had refused it.
    pub refuse_playlist: bool,
    /// Writes the exports instead of the real executor.
    pub executor: Option<Arc<dyn ExportExecutor>>,
}

/// A file that passed the cheap probe (stream check, duration), before its frame scan.
#[derive(Clone)]
struct Checked {
    id: MediaIdentity,
    info: MediaInfo,
}

pub struct Session {
    tx: Sender<Msg>,
    player: Arc<Player>,
    thread: Option<JoinHandle<()>>,
}

impl Session {
    /// `on_event` runs on the controller thread and must not block for long.
    pub fn new(deps: SessionDeps) -> Session {
        let (tx, rx) = mpsc::channel::<Msg>();
        let player_tx = tx.clone();
        let player = Arc::new(Player::new(
            deps.sink,
            deps.audio,
            Box::new(move |e| {
                let _ = player_tx.send(Msg::Player(e));
            }),
        ));
        let emit: Arc<dyn Fn(SessionEvent) + Send + Sync> = Arc::from(deps.on_event);
        let export_tx = tx.clone();
        let export = ExportService::new(ExportDeps {
            emit: emit.clone(),
            post: Arc::new(move |m| {
                let _ = export_tx.send(Msg::Export(m));
            }),
            probe: system_probe(),
            executor: Arc::new(MediaExecutor),
        });
        let queue_tx = tx.clone();
        let queue = Queue::new(Arc::new(move |m| {
            let _ = queue_tx.send(Msg::Queue(m));
        }));
        let tools_tx = tx.clone();
        let tools = ToolsService::new(ToolsDeps {
            emit: emit.clone(),
            post: Arc::new(move |m| {
                let _ = tools_tx.send(Msg::Tools(m));
            }),
            config_dir: deps.config_dir.clone(),
        });
        let controller = Controller {
            export,
            queue,
            tools,
            open_sources: Vec::new(),
            clock: player.clock(),
            player: player.clone(),
            emit,
            recovery_dir: deps.data_dir.join("recovery"),
            offers: Offers::default(),
            edits: 0,
            store: ProjectStore::new(deps.data_dir),
            config_dir: deps.config_dir,
            settings: Settings::default(),
            loaded: None,
            playhead: None,
            playing: false,
            dirty_since: None,
            deadline: None,
            unsaved_sent: false,
            settings_due: None,
            autosave_failed: false,
            copy_failed: false,
            opens_sent: 0,
            appending: false,
            opens_seen: 0,
            player_open: false,
            indexing: false,
            tx: tx.clone(),
            token: Arc::new(AtomicU64::new(0)),
            scanning: false,
            queued_scans: VecDeque::new(),
            scanning_add: false,
            folder_skipped: 0,
            hooks: TestHooks::default(),
            under: Vec::new(),
            last_clock: None,
            scrubbing: false,
            stepped: false,
            playlists_inflight: 0,
            resume: None,
            awaiting_play: false,
            owned: Default::default(),
            backup_once: None,
            remote: Default::default(),
            detecting: HashMap::new(),
            batch_check: None,
            disposal_next: 0,
            disposals: HashMap::new(),
        };
        let thread = thread::spawn(move || controller.run(rx));
        Session {
            tx,
            player,
            thread: Some(thread),
        }
    }

    pub fn send(&self, cmd: UiCommand) {
        let _ = self.tx.send(Msg::Cmd(cmd));
    }

    /// For tests: `Player::frame_on_screen`, asked after every command sent before has been
    /// passed on to the player.
    #[doc(hidden)]
    pub fn frame_on_screen(&self) -> Option<OnScreen> {
        let (tx, rx) = mpsc::channel();
        self.tx.send(Msg::OnScreen(tx)).ok()?;
        rx.recv().ok()?
    }

    #[doc(hidden)]
    pub fn set_test_hooks(&self, hooks: TestHooks) {
        let _ = self.tx.send(Msg::Hooks(hooks));
    }

    pub fn clock(&self) -> PlaybackClock {
        self.player.clock()
    }

    pub fn player_threads(&self) -> usize {
        self.player.thread_count()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Quit);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

struct Loaded {
    project: Project,
    explicit: Option<PathBuf>,
    spans: Option<Vec<ClipSpan>>,
    frames: Vec<Option<FrameIndex>>,
    editor: Option<Editor>,
    needs_relink: bool,
    /// A new multi-clip project gets one whole-file segment per clip; a loaded one keeps its own segments.
    fresh: bool,
    /// The editor from before a recovery reopen, to keep its undo history.
    kept: Option<Editor>,
    /// Clips whose addition was undone, in redo order.
    removed: Vec<MediaRef>,
    /// Changed by the user since it was opened. Until then autosave writes nothing.
    touched: bool,
    /// The sidecar was attempted once for this project; a failure is not retried or reported again.
    sidecar_tried: bool,
    view_changed: bool,
    /// Segments that do not fit the media. They are written back, so the right file brings them back.
    skipped: Vec<(usize, SegmentData)>,
    /// Changed since `explicit` was last written.
    edited: bool,
    /// What `explicit` was converted from, listed in recents until the conversion is written.
    source: Option<PathBuf>,
    /// The content `explicit` holds, to tell when changes were undone.
    saved: Option<Project>,
    /// `file_stamp` of `explicit` when it was last read or written.
    base: Option<String>,
    copy: Option<crate::recovery::Claim>,
    /// Discard was answered: the copy goes with the project.
    discarded: bool,
    /// Opened from a recovery copy and not yet built.
    restored: bool,
}

struct Controller {
    player: Arc<Player>,
    clock: PlaybackClock,
    emit: Arc<dyn Fn(SessionEvent) + Send + Sync>,
    export: ExportService,
    queue: Queue,
    tools: ToolsService,
    /// As last given to the queue.
    open_sources: Vec<PathBuf>,
    store: ProjectStore,
    config_dir: PathBuf,
    settings: Settings,
    loaded: Option<Loaded>,
    /// Pins the playhead while paused: a seek reaches the clock asynchronously, an edit right after it must still see the target.
    playhead: Option<Timestamp>,
    playing: bool,
    dirty_since: Option<Instant>,
    deadline: Option<Instant>,
    unsaved_sent: bool,
    /// When a changed volume or mute is written to the settings file.
    settings_due: Option<Instant>,
    autosave_failed: bool,
    /// The last write of the recovery copy failed, and that has been said.
    copy_failed: bool,
    opens_sent: u64,
    /// What the last `Appending` event said.
    appending: bool,
    opens_seen: u64,
    player_open: bool,
    /// The player is still reading a file that has no seek index.
    indexing: bool,
    tx: Sender<Msg>,
    /// Bumped by every command that replaces or closes the project: a scan result carrying an older token is dropped.
    token: Arc<AtomicU64>,
    scanning: bool,
    queued_scans: VecDeque<Job>,
    /// The running scan adds to the project, which is reported when dropped.
    scanning_add: bool,
    folder_skipped: usize,
    hooks: TestHooks,
    /// Segments under the playhead when it was last followed.
    under: Vec<SegmentId>,
    last_clock: Option<Timestamp>,
    /// A scrub shows the keyframe before the target, so its clock must not move the selection.
    scrubbing: bool,
    stepped: bool,
    /// `SetPlaylist` commands sent whose answer (`PlaylistChanged` or an error) has not arrived.
    playlists_inflight: u32,
    /// Position and play state to restore once a recovery reopen reports `Opened`.
    resume: Option<(Timestamp, bool)>,
    /// Set between a resumed `Play` and the first clock that shows it.
    awaiting_play: bool,
    /// Project files this session loaded or wrote.
    owned: std::collections::HashSet<PathBuf>,
    backup_once: Option<PathBuf>,
    remote: remote_open::Remotes,
    /// The kinds each queued detection looks for.
    detecting: HashMap<JobId, Vec<MarkerKind>>,
    /// The running Batch Export check.
    batch_check: Option<CancelToken>,
    disposal_next: u64,
    disposals: HashMap<u64, disposal::Pending>,
    recovery_dir: PathBuf,
    offers: Offers,
    /// Counts the changes made.
    edits: u64,
}

fn zero() -> Timestamp {
    Timestamp::new(0, MICROS)
}

fn is_v1_name(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("json") || e.eq_ignore_ascii_case("llc"))
}

/// The cheap probe shared by open and add: the file must have a video stream.
fn check_media(path: &Path) -> Result<Checked, MessageKey> {
    let info = match sharpcut_media::probe(path) {
        Ok(i) if i.video.is_some() => i,
        Ok(_) | Err(MediaError::NoVideo) => return Err(MessageKey::PlayerNoVideo),
        Err(e) => return Err(e.into()),
    };
    let id = MediaIdentity::of(path).map_err(|_| MessageKey::PlayerOpenFailed)?;
    Ok(Checked { id, info })
}

/// Read on demand for a file that seeks directly; otherwise every frame time, as the player's scan does. A file without frames or cut short is a failure: cuts could land on frames that do not exist.
fn frame_index(
    path: &Path,
    info: &MediaInfo,
    cancelled: &dyn Fn() -> bool,
) -> Result<FrameIndex, MessageKey> {
    let video = info.video.as_ref().ok_or(MessageKey::PlayerNoVideo)?;
    let open = || Demuxer::open(path, Some(usize::MAX)).map_err(|_| MessageKey::PlayerOpenFailed);
    // The video stream's own duration is preferred: the container duration can be an estimate or include a longer audio track.
    let total = video.duration.or(info.duration);
    if open()?.has_seek_index() {
        let frames = FrameIndex::lazy(path, info.start, video.time_base);
        let end = total.unwrap_or(Timestamp::new(0, MICROS));
        let last = frames
            .around(end)
            .times()
            .last()
            .ok_or(MessageKey::PlayerOpenFailed)?;
        check_length(last, total)?;
        return Ok(frames);
    }
    let mut demuxer = open()?;
    let mut pts = Vec::new();
    loop {
        if cancelled() {
            return Err(MessageKey::PlayerOpenFailed);
        }
        let packet = match demuxer.read() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            Err(_) => return Err(MessageKey::PlayerOpenFailed),
        };
        if packet.kind != StreamKind::Video {
            continue;
        }
        let Some(t) = packet.pts.or(packet.dts) else {
            continue;
        };
        pts.push(t.pts.saturating_sub(info.start.rescale(t.tb).pts));
    }
    let Some(&last) = pts.iter().max() else {
        return Err(MessageKey::PlayerOpenFailed);
    };
    check_length(Timestamp::new(last, video.time_base), total)?;
    Ok(FrameIndex::new(pts, video.time_base))
}

/// A file cut short reads to a clean end of file, so only a big gap against the expected length gives it away. Short of 80% and by more than a second is judged cut off; smaller gaps are normal for streams that end early.
fn check_length(last: Timestamp, total: Option<Timestamp>) -> Result<(), MessageKey> {
    if let Some(d) = total {
        let (last, total) = (last.to_seconds(), d.to_seconds());
        if total - last > 1.0 && last < total * 0.8 {
            return Err(MessageKey::MediaTruncated);
        }
    }
    Ok(())
}

/// For the importer, which wants everything or nothing.
fn probe_media(path: &Path) -> Option<MediaProbe> {
    let checked = check_media(path).ok()?;
    let duration = checked.info.duration?;
    let frames = frame_index(path, &checked.info, &|| false).ok()?;
    Some(MediaProbe {
        duration,
        time_base: checked.info.video.as_ref()?.time_base,
        frames,
    })
}

/// Highest `-N` looked at when matching an existing sidecar; gaps are tolerated.
const SIDECAR_SCAN: usize = 99;

/// `<stem>.sharpcut`, then `<stem>-2.sharpcut`, `-3` ... next to the media.
fn sidecar_candidates(media: &Path) -> impl Iterator<Item = PathBuf> {
    let dir = media.parent().map(Path::to_path_buf).unwrap_or_default();
    let stem = media
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    (1..1000).map(move |n| {
        if n == 1 {
            dir.join(format!("{stem}.sharpcut"))
        } else {
            dir.join(format!("{stem}-{n}.sharpcut"))
        }
    })
}

/// The files a video's project is looked for in: its sidecars, then what converting its `-proj.llc` made.
fn project_candidates(media: &Path) -> impl Iterator<Item = PathBuf> {
    let converted = media.file_stem().map(|stem| {
        let dir = media.parent().map(Path::to_path_buf).unwrap_or_default();
        let stem = format!("{}-proj", stem.to_string_lossy());
        (1..1000).map(move |n| {
            if n == 1 {
                dir.join(format!("{stem}.sharpcut"))
            } else {
                dir.join(format!("{stem}-{n}.sharpcut"))
            }
        })
    });
    sidecar_candidates(media)
        .take(SIDECAR_SCAN)
        .chain(converted.into_iter().flatten().take(SIDECAR_SCAN))
}

fn fresh_project(ids: Vec<MediaIdentity>) -> Project {
    Project {
        format_version: crate::project::FORMAT_VERSION,
        clips: ids
            .into_iter()
            .enumerate()
            .map(|(i, id)| MediaRef {
                id: ClipId(i as u64),
                path: id.path,
                size: id.size,
                mtime_unix_ms: id.mtime_unix_ms,
                duration: None,
            })
            .collect(),
        segments: Vec::new(),
        audio_track: None,
        view: ViewState::default(),
        markers: Vec::new(),
        detections: Vec::new(),
        working_folder: None,
    }
}

/// The playhead arrives rounded to microseconds, which can land on either side of the exact frame time of a cut. A cut that resolves to the frame already under the playhead is skipped, or repeated stepping would stall on it.
fn neighbour_cut(editor: &Editor, playhead: Timestamp, forward: bool) -> Option<Timestamp> {
    let here = editor.resolve(playhead)?;
    let mut p = editor.to_timeline(here.0, here.1);
    loop {
        let t = if forward {
            editor.next_cut_location(p)
        } else {
            editor.prev_cut_location(p)
        }?;
        if editor.resolve(t) != Some(here) {
            return Some(t);
        }
        p = t;
    }
}

/// The project as it would be written: the editor's segments, then the ones that do not fit.
fn snapshot_of(l: &Loaded) -> Project {
    let Some(editor) = &l.editor else {
        return l.project.clone();
    };
    let mut p = Project::from_editor(
        l.project.clips.clone(),
        editor,
        l.project.audio_track,
        l.project.view,
    );
    // An undone clip keeps its markers in memory, not in the file.
    p.markers = l.project.markers.clone();
    p.markers.retain(|m| p.clips.iter().any(|c| c.id == m.clip));
    p.detections = l.project.detections.clone();
    p.detections
        .retain(|d| p.clips.iter().any(|c| c.id == d.clip));
    p.working_folder = l.project.working_folder.clone();
    for (at, s) in &l.skipped {
        if p.clips.iter().any(|c| c.id == s.clip) {
            p.segments.insert((*at).min(p.segments.len()), s.clone());
        }
    }
    p
}

/// A clip that moved together with its project is found by name, size and time in the project's folder.
pub(crate) fn beside(dir: &Path, clip: &MediaRef) -> Option<PathBuf> {
    if remote::is_remote(&clip.path) {
        return None;
    }
    let text = clip.path.to_string_lossy();
    // A path written on Windows does not split elsewhere.
    let names = [
        clip.path.file_name().map(|n| n.to_owned()),
        text.rsplit('\\').next().map(Into::into),
    ];
    names.into_iter().flatten().find_map(|name| {
        let id = MediaIdentity::of(&dir.join(name)).ok()?;
        ((id.size, id.mtime_unix_ms) == (clip.size, clip.mtime_unix_ms)).then_some(id.path)
    })
}

impl Controller {
    fn emit(&self, e: SessionEvent) {
        (self.emit)(e);
    }

    fn reject(&self, k: MessageKey) {
        self.emit(SessionEvent::Rejected(k));
    }

    fn run(mut self, rx: Receiver<Msg>) {
        remote::set_nonblocking(true);
        self.settings = Settings::load(&settings_path(&self.config_dir));
        self.emit(SessionEvent::SettingsChanged(self.settings.clone()));
        self.apply_settings_to_player();
        self.emit(SessionEvent::Recents(self.store.recents()));
        loop {
            let msg = match self.deadline.into_iter().chain(self.settings_due).min() {
                Some(d) => match rx.recv_timeout(d.saturating_duration_since(Instant::now())) {
                    Ok(m) => Some(m),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                },
                None => match rx.recv() {
                    Ok(m) => Some(m),
                    Err(_) => break,
                },
            };
            if matches!(msg, Some(Msg::Quit)) {
                self.token.fetch_add(1, Ordering::SeqCst);
                break;
            }
            let answered = matches!(msg, Some(Msg::Remote(_)));
            // A panic here would leave a window that answers nothing and never saves.
            let turn = std::panic::AssertUnwindSafe(|| self.turn(msg));
            if std::panic::catch_unwind(turn).is_err() {
                self.reject(MessageKey::SessionInternalError);
                self.emit(SessionEvent::Opening(false));
                // The open that followed a server's answer did not get to end the wait.
                if answered {
                    self.end_wait();
                }
            }
            self.sync_appending();
        }
        if let Some(check) = self.batch_check.take() {
            check.cancel();
        }
        self.flush();
        self.drop_discarded();
        if self.settings_due.is_some() {
            self.save_settings();
        }
        // Part files are gone once this returns.
        self.queue.shutdown();
        self.export.close();
        self.tools.shutdown();
        self.release_remote(&[]);
        self.player.send(Command::Close);
    }

    fn sync_appending(&mut self) {
        let appending = self.scanning || !self.queued_scans.is_empty();
        if std::mem::replace(&mut self.appending, appending) != appending {
            self.emit(SessionEvent::Appending(appending));
        }
    }

    fn turn(&mut self, msg: Option<Msg>) {
        match msg {
            Some(Msg::Quit) => unreachable!("the loop ends on it"),
            Some(Msg::Cmd(c)) => {
                if let Some(p) = &self.hooks.command_panics
                    && p.swap(false, Ordering::SeqCst)
                {
                    panic!("command panic injected by a test");
                }
                self.command(c);
            }
            Some(Msg::Player(e)) => self.player_event(e),
            Some(Msg::OnScreen(reply)) => {
                let _ = reply.send(self.player.frame_on_screen());
            }
            Some(Msg::Scanned {
                token,
                results,
                folder,
            }) => self.scanned(token, results, folder),
            Some(Msg::Hooks(h)) => {
                if let Some(executor) = h.executor.clone() {
                    self.export.set_executor(executor);
                }
                self.hooks = h;
            }
            Some(Msg::Export(m)) => self.export.on_msg(m, &mut self.queue),
            Some(Msg::Queue(m)) => {
                if let Some((id, report)) = self.queue.on_msg(m) {
                    match report {
                        Some(report) => self.jobs_changed(None, Some((id, report))),
                        None => self.jobs_changed(Some(id), None),
                    }
                }
            }
            Some(Msg::Tools(m)) => {
                let used = self.used_paths();
                if self.tools.on_msg(m, &mut self.queue, &used) {
                    self.jobs_changed(None, None);
                }
            }
            Some(Msg::Remote(opened)) => self.remote_opened(opened),
            Some(Msg::Batch(event)) => self.batch_done(event),
            Some(Msg::Disposal(msg)) => self.disposal_msg(msg),
            Some(Msg::Captured(result)) => self.captured(result),
            Some(Msg::Warmed {
                token,
                found,
                cmd,
                playhead,
            }) => self.warmed(token, found, *cmd, playhead),
            None => {}
        }
        if self.export.take_pushed() {
            self.jobs_changed(None, None);
        }
        self.follow_open_sources();
        if self.deadline.is_some_and(|d| Instant::now() >= d) {
            self.flush();
        }
        if self.settings_due.is_some_and(|d| Instant::now() >= d) {
            self.save_settings();
        }
        self.sync_unsaved();
    }

    fn apply_settings_to_player(&self) {
        let s = &self.settings;
        let limit = cache::limit_bytes(s.cache_limit_percent, &cache::measure());
        remote::set_cache_limit(cache::split(limit).0);
        self.player.send(Command::SetVolume(s.volume));
        self.player.send(Command::SetMuted(s.muted));
        self.player.send(Command::SetAudioSettings(s.audio.clone()));
        self.player
            .send(Command::SetHardwareDecode(s.hardware_decode));
    }

    fn editor(&mut self) -> Option<&mut Editor> {
        self.loaded.as_mut().and_then(|l| l.editor.as_mut())
    }

    fn playhead(&self) -> Timestamp {
        self.playhead.unwrap_or_else(|| self.clock.now())
    }

    fn mark_dirty(&mut self) {
        self.edits += 1;
        let now = Instant::now();
        let since = *self.dirty_since.get_or_insert(now);
        if let Some(l) = self.loaded.as_mut() {
            l.touched = true;
            l.edited = true;
            l.discarded = false;
        }
        self.deadline = Some((now + DEBOUNCE).min(since + MAX_DELAY));
    }

    fn target_path(&self) -> Option<PathBuf> {
        let l = self.loaded.as_ref()?;
        Some(l.explicit.clone().unwrap_or_else(|| {
            let ids: Vec<MediaIdentity> = l
                .project
                .clips
                .iter()
                .map(|c| MediaIdentity {
                    path: c.path.clone(),
                    size: c.size,
                    mtime_unix_ms: c.mtime_unix_ms,
                })
                .collect();
            self.store.implicit_path(&ids)
        }))
    }

    fn snapshot(&self) -> Option<Project> {
        let l = self.loaded.as_ref()?;
        Some(snapshot_of(l))
    }

    /// `replacing` is for autosave: a file this session did not load or write itself is somebody's earlier work (another clip list with the same key, a project from last week) and is kept as `.bak` first. A file whose load dropped segments is copied once before the first write over it.
    fn write_project(&mut self, path: &Path, replacing: bool) -> Result<(), ProjectError> {
        let project = self
            .snapshot()
            .ok_or_else(|| ProjectError::Io(std::io::Error::other("no project is open")))?;
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        if path.exists() {
            let skipped = self.backup_once.as_deref() == Some(path);
            let foreign = replacing && !self.owned.contains(path);
            if skipped || foreign {
                fs::copy(path, fsutil::free_name(path, ".bak"))?;
                self.backup_once = None;
                if foreign {
                    self.reject(MessageKey::SessionExistingProjectBacked);
                }
            }
        }
        project.write(path)?;
        self.owned.insert(path.to_path_buf());
        let mut source = None;
        let mut own = false;
        if let Some(l) = self.loaded.as_mut() {
            l.view_changed = false;
            if l.explicit.as_deref() == Some(path) {
                l.edited = false;
                source = l.source.take();
                own = true;
            }
        }
        if own {
            self.saved_as(&project);
        }
        if let Some(source) = source {
            let _ = self.store.replace_recent(&source, path);
            self.emit(SessionEvent::Recents(self.store.recents()));
        }
        Ok(())
    }

    fn set_view(&mut self, view: ViewState) {
        if let Some(l) = self.loaded.as_mut()
            && l.project.view != view
        {
            l.project.view = view;
            l.view_changed = true;
        }
    }

    /// A changed view or audio track is saved only into a changed project, in a file this session already loaded or wrote.
    fn view_unsaved(&self) -> bool {
        self.loaded
            .as_ref()
            .is_some_and(|l| l.view_changed && l.touched)
            && self.target_path().is_some_and(|p| {
                p.exists() && self.owned.contains(&p) && self.backup_once.as_ref() != Some(&p)
            })
    }

    fn flush(&mut self) {
        self.deadline = None;
        if self.dirty_since.is_none() && !self.view_unsaved() {
            return;
        }
        // Also before the editor is built: the project in memory is then the whole state.
        let discarded = self.loaded.as_ref().is_some_and(|l| l.discarded);
        if discarded || !self.may_autosave() {
            self.forget_unsaved();
            return self.keep_copy();
        }
        // Markers can change before the editor is built; they stay pending.
        if self.loaded.as_ref().is_none_or(|l| l.editor.is_none()) {
            return;
        }
        let Some(path) = self.target_path() else {
            return self.forget_unsaved();
        };
        match self.write_project(&path, true) {
            Ok(()) => {
                self.autosave_failed = false;
                self.forget_unsaved();
            }
            Err(_) => {
                self.retry_later();
                if !self.autosave_failed {
                    self.autosave_failed = true;
                    self.reject(MessageKey::SessionAutosaveFailed);
                }
            }
        }
    }

    fn forget_unsaved(&mut self) {
        self.dirty_since = None;
        self.deadline = None;
    }

    fn retry_later(&mut self) {
        let now = Instant::now();
        self.dirty_since = Some(now);
        self.deadline = Some(now + AUTOSAVE_RETRY);
    }

    /// Implicit projects are the app's own and are always written.
    fn may_autosave(&self) -> bool {
        self.settings.autosave_project || self.loaded.as_ref().is_none_or(|l| l.explicit.is_none())
    }

    fn sync_unsaved(&mut self) {
        let unsaved = !self.may_autosave() && self.loaded.as_ref().is_some_and(|l| l.edited);
        if unsaved != self.unsaved_sent {
            self.unsaved_sent = unsaved;
            self.emit(SessionEvent::Unsaved(unsaved));
        }
    }

    fn save(&mut self) -> bool {
        let Some(path) = self.loaded.as_ref().and_then(|l| l.explicit.clone()) else {
            return true;
        };
        let saved = self.write_project(&path, true).is_ok();
        if saved {
            self.forget_unsaved();
        } else {
            self.reject(MessageKey::SessionSaveFailed);
        }
        saved
    }

    fn changed(&mut self, dirty: bool) {
        let Some(e) = self.loaded.as_ref().and_then(|l| l.editor.as_ref()) else {
            return;
        };
        let event = SessionEvent::SegmentsChanged(e.segments().to_vec(), e.selected());
        let undo = SessionEvent::UndoState {
            can_undo: e.can_undo(),
            can_redo: e.can_redo(),
        };
        self.emit(event);
        self.emit(undo);
        self.emit(SessionEvent::MarkersChanged(self.marker_spans()));
        if dirty {
            self.mark_dirty();
            self.maybe_create_sidecar();
        }
    }

    /// The first segment of a project that lives only in the implicit store moves it next to the first clip. Without write access the project stays implicit and the user is told once.
    fn maybe_create_sidecar(&mut self) {
        if !self.settings.autosave_project {
            return;
        }
        let Some(l) = self.loaded.as_mut() else {
            return;
        };
        let has_segments = l.editor.as_ref().is_some_and(|e| !e.segments().is_empty());
        let marked = !l.project.markers.is_empty()
            || !l.project.detections.is_empty()
            || l.project.working_folder.is_some();
        if l.explicit.is_some() || l.sidecar_tried || !(has_segments || marked) {
            return;
        }
        l.sidecar_tried = true;
        let Some(first) = l.project.clips.first().map(|c| c.path.clone()) else {
            return;
        };
        // Its autosave stays in the app's data folder.
        if remote::is_remote(&first) {
            return;
        }
        let path = sidecar_candidates(&first).find(|p| !p.exists());
        let written = path
            .as_ref()
            .is_some_and(|p| self.write_project(p, false).is_ok());
        match path {
            Some(path) if written => {
                let _ = self.store.touch_recent(&path);
                if let Some(l) = self.loaded.as_mut() {
                    l.explicit = Some(path);
                }
                if let Some(project) = self.snapshot() {
                    self.saved_as(&project);
                }
                self.emit_project_state();
                self.emit(SessionEvent::Recents(self.store.recents()));
            }
            _ => self.reject(MessageKey::SessionSidecarNotWritable),
        }
    }

    fn cleared(&mut self) {
        // The closed player's own events are dropped, so end its progress here.
        if std::mem::take(&mut self.indexing) {
            self.emit(SessionEvent::Player(Event::Indexing {
                end: 0,
                percent: None,
            }));
        }
        self.emit(SessionEvent::SegmentsChanged(Vec::new(), None));
        self.emit(SessionEvent::UndoState {
            can_undo: false,
            can_redo: false,
        });
        self.emit(SessionEvent::MarkersChanged(Vec::new()));
    }

    /// Events carry no open id: every `Open` is answered by one `OpenStarted`, queued behind all events of the previous open, so anything seen before the counts match again belongs to an older open.
    fn player_event(&mut self, e: Event) {
        if matches!(e, Event::OpenStarted) {
            self.opens_seen += 1;
        } else if !self.player_open || self.opens_seen != self.opens_sent {
            return;
        }
        if matches!(e, Event::Opened(_))
            && let Some((at, play)) = self.resume.take()
        {
            self.player.send(Command::Seek {
                target: at,
                scrub: false,
            });
            if play {
                self.player.send(Command::Play);
                self.playing = true;
                self.awaiting_play = true;
            } else {
                self.playhead = Some(at);
            }
        }
        if matches!(
            e,
            Event::Error(
                MessageKey::PlayerBadPlaylist
                    | MessageKey::PlayerOpenFailed
                    | MessageKey::PlayerNoVideo
            )
        ) && self.playlists_inflight > 0
        {
            self.emit(SessionEvent::Player(e));
            return self.recover_player();
        }
        if matches!(e, Event::PlaylistChanged(_)) {
            self.playlists_inflight = self.playlists_inflight.saturating_sub(1);
        }
        match &e {
            Event::OpenStarted => self.indexing = false,
            Event::Indexing { percent, .. } => self.indexing = percent.is_some(),
            Event::Clock { playing, .. } => {
                if let Some(playing) = resumed_playing(&mut self.awaiting_play, *playing) {
                    self.playing = playing;
                }
            }
            Event::Ended => {
                self.awaiting_play = false;
                self.playing = false;
            }
            Event::PlaylistChanged(spans) => {
                if let Some(l) = self.loaded.as_mut()
                    && spans.len() == l.project.clips.len()
                {
                    for (c, s) in l.project.clips.iter_mut().zip(spans) {
                        c.duration = s.info.duration.or(Some(s.duration));
                    }
                }
            }
            _ => {}
        }
        let opened = match &e {
            Event::Opened(spans) => Some(spans.clone()),
            _ => None,
        };
        let frames = match &e {
            Event::FrameIndexReady { clip, frames } => Some((*clip, frames.clone())),
            _ => None,
        };
        let clock = match &e {
            Event::Clock { position, playing } => Some((*position, *playing)),
            _ => None,
        };
        self.emit(SessionEvent::Player(e));
        // Paused seeks are followed by their target; a clock queued from before one would undo that.
        if let Some((at, playing)) = clock
            && self.last_clock.replace(at) != Some(at)
            && !self.scrubbing
            && (self.stepped || playing)
        {
            self.follow_playhead(at, false);
        }
        if let Some(l) = self.loaded.as_mut() {
            if let Some(spans) = opened
                && l.spans.is_none()
            {
                for (c, s) in l.project.clips.iter_mut().zip(&spans) {
                    c.duration = s.info.duration.or(Some(s.duration));
                }
                l.spans = Some(spans);
            }
            if let Some((clip, f)) = frames
                && let Some(slot) = l.frames.get_mut(clip)
            {
                *slot = Some(f);
            }
        }
        self.try_build();
    }

    fn try_build(&mut self) {
        let Some(l) = self.loaded.as_mut() else {
            return;
        };
        let (Some(spans), None) = (&l.spans, &l.editor) else {
            return;
        };
        if l.frames.iter().any(Option::is_none) || spans.len() != l.frames.len() {
            return;
        }
        let clips: Vec<ClipInfo> = l
            .project
            .clips
            .iter()
            .zip(spans)
            .zip(&l.frames)
            .map(|((c, s), f)| ClipInfo {
                id: c.id,
                name: remote::name(&c.path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                duration: s.info.duration.unwrap_or(s.duration),
                frames: f
                    .clone()
                    .unwrap_or_else(|| FrameIndex::new(Vec::new(), MICROS)),
            })
            .collect();
        let mut skipped = Vec::new();
        let mut notices = Vec::new();
        let kept = l.kept.take().filter(|e| {
            e.clips()
                .iter()
                .map(|c| c.id)
                .eq(clips.iter().map(|c| c.id))
        });
        let editor = if let Some(kept) = kept {
            l.fresh = false;
            kept
        } else if std::mem::take(&mut l.fresh) {
            let found = llc::find(l.project.clips.iter().map(|c| c.path.as_path()));
            let mut own = Vec::new();
            for (clip, c) in clips.iter().zip(&l.project.clips) {
                let found = found.get(&c.path);
                own.push(
                    found.map_or_else(Vec::new, |f| llc::segments(f, &c.path, clip, &mut notices)),
                );
            }
            let mut e = if clips.len() > 1 {
                let mut e = Editor::with_clips(Vec::new());
                for c in clips {
                    e.add_clip(c);
                }
                e
            } else {
                Editor::with_clips(clips)
            };
            let ids: Vec<ClipId> = e.clips().iter().map(|c| c.id).collect();
            let mut all = Vec::new();
            for (id, own) in ids.into_iter().zip(own) {
                if own.is_empty() {
                    let whole = e.segments().iter().filter(|s| s.clip == id);
                    all.extend(whole.cloned());
                } else {
                    all.extend(own.into_iter().map(|s| Segment { clip: id, ..s }));
                }
            }
            e.load_segments(
                all.into_iter()
                    .map(|s| (s.clip, s.start, s.end, s.name, s.color))
                    .collect(),
            );
            e
        } else {
            let mut e = Editor::with_clips(clips);
            skipped = l
                .project
                .apply_to(&mut e)
                .iter()
                .map(|r| (r.index, l.project.segments[r.index].clone()))
                .collect();
            e
        };
        l.editor = Some(editor);
        l.skipped = skipped;
        let count = l.skipped.len();
        self.notify(notices);
        let Some(l) = self.loaded.as_mut() else {
            return;
        };
        if count > 0 {
            // Flagged like changed media, so that Relink stays on offer.
            let mut stale = store::check(&l.project);
            for (_, s) in &l.skipped {
                if l.project.clips.iter().any(|c| c.id == s.clip)
                    && stale.iter().all(|(id, _)| *id != s.clip)
                {
                    stale.push((s.clip, Staleness::MediaChanged));
                }
            }
            self.emit(SessionEvent::Stale(stale));
            self.backup_once = self.target_path().filter(|p| p.exists());
            self.reject(MessageKey::SessionSegmentsSkipped { count });
        }
        self.changed(false);
        self.after_build();
        self.start_scan();
    }

    fn after_build(&mut self) {
        let Some(l) = self.loaded.as_mut() else {
            return;
        };
        if l.saved.is_none() && !l.touched && l.explicit.is_some() {
            l.saved = Some(recovery::content(&snapshot_of(l)));
        }
        // With auto-save on, restored changes are written like any others.
        if std::mem::take(&mut l.restored) && self.may_autosave() {
            self.mark_dirty();
        }
    }

    fn command(&mut self, cmd: UiCommand) {
        let Some(cmd) = self.fetch_first(cmd) else {
            return;
        };
        if !self.wait_for_frames(&cmd) {
            self.run_command(cmd);
        }
    }

    fn run_command(&mut self, cmd: UiCommand) {
        if !matches!(
            cmd,
            UiCommand::OpenMedia(_)
                | UiCommand::AddMedia(_)
                | UiCommand::OpenFolder { .. }
                | UiCommand::OpenProject(_)
                | UiCommand::Recover(RecoveryAnswer::Restore)
        ) {
            return self.dispatch(cmd);
        }
        let sent = self.opens_sent;
        self.emit(SessionEvent::Opening(true));
        self.dispatch(cmd);
        if self.opens_sent == sent {
            self.emit(SessionEvent::Opening(false));
        }
    }

    fn dispatch(&mut self, cmd: UiCommand) {
        match cmd {
            UiCommand::OpenMedia(paths) => self.open_media(paths),
            UiCommand::AddMedia(paths) => self.add_media(paths),
            UiCommand::OpenFolder {
                files,
                skipped,
                add,
            } => self.open_folder(files, skipped, add),
            UiCommand::OpenProject(p) => self.open_project(&p),
            UiCommand::SaveAs(p) => self.save_as(p),
            UiCommand::Relink { clip, path } => self.relink(clip, &path, false),
            UiCommand::RelinkAnyway { clip, path } => self.relink(clip, &path, true),
            UiCommand::Save => {
                self.save();
            }
            UiCommand::CheckRecovery => self.check_recovery(),
            UiCommand::Recover(answer) => self.recover(answer),
            UiCommand::DiscardChanges => {
                if let Some(l) = self.loaded.as_mut() {
                    l.discarded = true;
                }
            }
            UiCommand::DiscardThen { cmd, edits } => self.discard_then(*cmd, edits),
            UiCommand::SaveThen(next) => {
                if self.save() {
                    self.command(*next);
                }
            }
            UiCommand::Close => self.close(),
            UiCommand::Play => self.play(),
            UiCommand::Pause => self.pause(),
            UiCommand::TogglePause => {
                if self.playing {
                    self.pause();
                } else {
                    self.play();
                }
            }
            UiCommand::Seek { target, scrub } => self.seek(target, scrub),
            UiCommand::Step { forward } => {
                self.playhead = None;
                self.scrubbing = false;
                self.stepped = true;
                self.player.send(Command::Step { forward });
            }
            UiCommand::SetSpeed(s) => self.player.send(Command::SetSpeed(s)),
            UiCommand::SetVolume(v) => {
                if !v.is_nan() {
                    self.settings.volume = v.clamp(0.0, 1.0);
                    self.settings_due.get_or_insert(Instant::now() + DEBOUNCE);
                }
                self.player.send(Command::SetVolume(v));
            }
            UiCommand::SetMuted(m) => {
                self.settings.muted = m;
                self.settings_due.get_or_insert(Instant::now() + DEBOUNCE);
                self.player.send(Command::SetMuted(m));
            }
            UiCommand::SetAudioTrack(n) => {
                self.player.send(Command::SetAudioTrack(n));
                if let Some(l) = self.loaded.as_mut() {
                    l.view_changed |= l.project.audio_track != Some(n);
                    l.project.audio_track = Some(n);
                }
            }
            UiCommand::InsertCut => self.edit(|e, p| e.insert_cut(p)),
            UiCommand::SplitCut => self.edit(|e, p| e.split_cut(p)),
            UiCommand::RemoveCut => self.edit(|e, _| e.remove_cut()),
            UiCommand::ClearSegments => self.edit(|e, _| e.clear_segments()),
            UiCommand::SetStart => self.edit(|e, p| e.start_here(p)),
            UiCommand::SetEnd => self.edit(|e, p| e.set_end(p)),
            UiCommand::SetStartAt(t) => self.edit(move |e, _| e.set_start(t)),
            UiCommand::SetEndAt(t) => self.edit(move |e, _| e.set_end(t)),
            UiCommand::SetBounds { id, start, end } => self.set_bounds(id, start, end),
            UiCommand::Rename { id, name } => self.edit(move |e, _| e.rename(id, name)),
            UiCommand::Reorder { id, index } => self.reorder(id, index),
            UiCommand::PrevCut => self.jump(false),
            UiCommand::NextCut => self.jump(true),
            UiCommand::GoToSegmentStart => self.go_to_segment(false),
            UiCommand::GoToSegmentEnd => self.go_to_segment(true),
            UiCommand::GoToStart => self.seek(zero(), false),
            UiCommand::GoToEnd => self.go_to_end(),
            UiCommand::GoTo(t) => self.seek(t, false),
            UiCommand::SelectAt(t) => {
                let Some(e) = self.editor() else {
                    return self.reject(MessageKey::EditNoVideo);
                };
                e.select_at(t);
                self.changed(false);
            }
            UiCommand::SelectSegment(id) => {
                let Some(e) = self.editor() else {
                    return self.reject(MessageKey::EditNoVideo);
                };
                if e.select_segment(id) {
                    self.changed(false);
                } else {
                    self.reject(EditRejected::NothingSelected.into());
                }
            }
            UiCommand::RemoveSegment(id) => self.edit(move |e, _| e.remove_segment(id)),
            UiCommand::Undo => self.history(true),
            UiCommand::Redo => self.history(false),
            UiCommand::SetWindowSize(w, h) => self.set_window_size(w, h),
            UiCommand::UpdateSettings(s) => self.update_settings(s),
            UiCommand::SetWorkingFolder(folder) => self.set_working_folder(folder),
            UiCommand::ExportPrepare(mut req) => match self.export_context() {
                Some(context) => {
                    req.working_folder = req.working_folder.or(self.working_folder().path);
                    self.export.prepare(req, context, &mut self.queue)
                }
                None => self.reject(MessageKey::EditNoVideo),
            },
            UiCommand::ExportStart(mut req) => match self.export_context() {
                Some(mut context) => {
                    req.working_folder = req.working_folder.or(self.working_folder().path);
                    let mut s = self.settings.clone();
                    s.export.write_log = req.write_log;
                    s.after.export = req.after;
                    if s != self.settings {
                        self.update_settings(s);
                        context.settings = self.settings.clone();
                    }
                    // The queue must know them before the job starts.
                    self.follow_open_sources();
                    self.export.start(req, context, &mut self.queue)
                }
                None => self.export.refuse(MessageKey::EditNoVideo),
            },
            UiCommand::ExportCancel => {
                self.export.cancel(&mut self.queue);
                self.jobs_changed(None, None);
            }
            UiCommand::Tools(cmd) => self.tool_command(cmd),
            UiCommand::Batch(cmd) => self.batch(cmd),
            UiCommand::Disposal(cmd) => self.disposal(cmd),
            UiCommand::CaptureFrame => self.capture_frame(),
            UiCommand::SetView(view) => self.set_view(view),
            UiCommand::Detect(request) => self.detect(request),
            UiCommand::StoreMarkers { path, markers } => {
                self.store_markers(&[MarkerKind::Object], &Detected { path, markers }, None)
            }
            UiCommand::RemoveMarker(index) => self.remove_marker(index),
            UiCommand::ClearMarkers => self.clear_markers(),
            UiCommand::CreateSegments { keep_markers } => self.create_segments(keep_markers),
            UiCommand::SuspendAudio => self.player.send(Command::SuspendAudio),
            UiCommand::ResumeAudio => self.player.send(Command::ResumeAudio),
            // Answered by `fetch_first` unless the file is already open.
            UiCommand::OpenUrl { url, add: true, .. } => self.add_media(vec![url]),
            UiCommand::OpenUrl { url, .. } => self.open_media(vec![url]),
            UiCommand::CancelOpenUrl => {}
            UiCommand::ClearCache => {
                remote::clear_cache();
                self.emit(SessionEvent::Player(Event::Notice(
                    MessageKey::CacheCleared,
                )));
            }
        }
    }

    /// Selects the cut the playhead has moved over. A current selection stays while the playhead is under it or under a cut overlapping it. Without `seeked`, only entering or leaving a cut counts, so a selection made in the list holds during playback.
    fn follow_playhead(&mut self, at: Timestamp, seeked: bool) {
        if !self.settings.select_cut_under_playhead {
            return;
        }
        let Some(e) = self.loaded.as_mut().and_then(|l| l.editor.as_mut()) else {
            return;
        };
        let under = e.cuts_at(at);
        if !seeked && under == self.under {
            return;
        }
        // Stacked cuts are the user's to choose between.
        let pick = under.first().copied().filter(|&next| {
            !e.selected()
                .is_some_and(|s| under.len() > 1 || under.contains(&s) || e.overlap(s, next))
        });
        self.under = under;
        // No `UndoState`: a command's own answer stays recognisable by it.
        if pick.is_some_and(|id| e.select_segment(id)) {
            let event = SessionEvent::SegmentsChanged(e.segments().to_vec(), e.selected());
            self.emit(event);
        }
    }

    fn play(&mut self) {
        self.scrubbing = false;
        self.playhead = None;
        self.playing = true;
        self.player.send(Command::Play);
    }

    fn pause(&mut self) {
        self.playhead = Some(self.clock.now());
        self.playing = false;
        self.awaiting_play = false;
        self.player.send(Command::Pause);
    }

    fn seek(&mut self, target: Timestamp, scrub: bool) {
        let target = target.max(zero());
        self.playhead = (!self.playing).then_some(target);
        self.player.send(Command::Seek { target, scrub });
        self.scrubbing = scrub;
        self.stepped = false;
        self.follow_playhead(target, true);
    }

    fn go_to_end(&mut self) {
        let Some(e) = self.editor() else {
            return;
        };
        let Some(last) = e.clips().last() else {
            return;
        };
        let end = e.to_timeline(last.id, last.duration);
        self.seek(end, false);
    }

    fn go_to_segment(&mut self, end: bool) {
        let p = self.playhead();
        let Some(e) = self.editor() else {
            return self.reject(MessageKey::EditNoVideo);
        };
        if let Some((id, t)) = e.segment_boundary(p, end) {
            e.select_segment(id);
            self.changed(false);
            self.seek(t, false);
        }
    }

    fn jump(&mut self, forward: bool) {
        let p = self.playhead();
        let Some(e) = self.editor() else {
            return self.reject(MessageKey::EditNoVideo);
        };
        if let Some(t) = neighbour_cut(e, p, forward) {
            self.seek(t, false);
        }
    }

    fn edit(&mut self, f: impl FnOnce(&mut Editor, Timestamp) -> Result<(), EditRejected>) {
        // Edits act on the picture; at the very end the playhead means the whole clip.
        let shown = (self.player_open && self.editor().is_some())
            .then(|| self.player.frame_on_screen())
            .flatten();
        let p = match shown {
            Some(s) if !s.at_end => s.pts,
            _ => self.playhead(),
        };
        let busy = if self.indexing {
            MessageKey::SessionBusyOpening
        } else {
            MessageKey::EditNoVideo
        };
        let Some(e) = self.editor() else {
            return self.reject(busy);
        };
        let before = e.segments().to_vec();
        match f(e, p) {
            Ok(()) => {
                let dirty = e.segments() != before;
                self.changed(dirty);
            }
            Err(r) => self.reject(r.into()),
        }
    }

    fn set_bounds(&mut self, id: SegmentId, start: Timestamp, end: Option<Timestamp>) {
        let Some(e) = self.editor() else {
            return self.reject(MessageKey::EditNoVideo);
        };
        match e.set_bounds(id, start, end) {
            // Unchanged is still answered, so the preview of a drag ends.
            Ok(changed) => self.changed(changed),
            Err(r) => self.reject(r.into()),
        }
    }

    fn reorder(&mut self, id: SegmentId, index: usize) {
        let Some(e) = self.editor() else {
            return self.reject(MessageKey::EditNoVideo);
        };
        let before = e.segments().to_vec();
        e.reorder(id, index);
        let moved = e.segments() != before;
        if moved {
            self.changed(true);
        }
    }

    fn history(&mut self, undo: bool) {
        if self.editor().is_none() {
            return self.reject(MessageKey::EditNoVideo);
        }
        // Pending edits belong to the implicit file of the current clip list, which an undone or redone clip addition changes.
        self.flush();
        let Some(e) = self.editor() else {
            return;
        };
        let before = (e.segments().to_vec(), e.clips().len());
        let done = if undo { e.undo() } else { e.redo() };
        if done {
            let dirty = before != (e.segments().to_vec(), e.clips().len());
            let old = self.target_path();
            self.sync_clips();
            if undo && let (Some(old), Some(new)) = (old, self.target_path()) {
                self.drop_stale_implicit(&old, &new);
            }
            self.changed(dirty);
        }
    }

    /// The implicit file of a clip list an undo left behind is this session's own autosave; a file it did not write is somebody's work and stays.
    fn drop_stale_implicit(&mut self, old: &Path, new: &Path) {
        // A project file path never changes with the clip list, so differing paths mean implicit ones.
        if old != new && self.owned.remove(old) {
            let _ = fs::remove_file(old);
        }
    }

    /// The editor drops or restores clips on undo and redo; the project's clip list and the player's playlist follow.
    fn sync_clips(&mut self) {
        let Some(l) = self.loaded.as_mut() else {
            return;
        };
        let Some(e) = l.editor.as_ref() else {
            return;
        };
        let n = e.clips().len();
        let have = l.project.clips.len();
        if n == have {
            return;
        }
        let end = e.clips().last().map(|c| e.to_timeline(c.id, c.duration));
        l.frames = e.clips().iter().map(|c| Some(c.frames.clone())).collect();
        if n < have {
            let tail = l.project.clips.split_off(n);
            l.removed.splice(0..0, tail);
            // A pinned playhead inside a removed clip would make edits resolve against the last frame of another clip; the clock follows the player instead.
            if let (Some(p), Some(end)) = (self.playhead, end)
                && p >= end
            {
                self.playhead = None;
            }
        } else {
            let take = (n - have).min(l.removed.len());
            let back: Vec<MediaRef> = l.removed.drain(..take).collect();
            l.project.clips.extend(back);
        }
        self.send_playlist();
        self.emit_project_state();
    }

    fn send_playlist(&mut self) {
        let Some(l) = &self.loaded else {
            return;
        };
        let clips = l.project.clips.iter().map(|c| c.path.clone()).collect();
        self.playlists_inflight += 1;
        // Queued first, or the player's own answer can overtake the refusal.
        if self.hooks.refuse_playlist {
            let _ = self
                .tx
                .send(Msg::Player(Event::Error(MessageKey::PlayerBadPlaylist)));
        }
        self.player.send(Command::SetPlaylist { clips });
    }

    /// The player refused a playlist the editor already has: the two disagree for good unless the player is reopened from the project's clip list. A clip whose file is gone sends the project to the relink-needed state instead.
    fn recover_player(&mut self) {
        self.playlists_inflight = 0;
        let resume = (self.playhead(), self.playing);
        if let Some(l) = self.loaded.as_mut()
            && l.skipped.is_empty()
        {
            l.project.segments = snapshot_of(l).segments;
            l.kept = l.editor.take();
        }
        self.reload(Some(resume));
    }

    /// Without an open project this is an open. While the editor is not built yet (the player is still opening, or media is missing) the request is rejected. The cheap probe runs here; the frame scan runs on a worker, one job at a time in the order received, and its result is applied by `scanned`.
    fn add_media(&mut self, paths: Vec<PathBuf>) {
        if self.loaded.is_none() {
            return self.open_media(paths);
        }
        if self.editor().is_none() {
            return self.reject(MessageKey::SessionBusyOpening);
        }
        let accepted = self.check_all(&paths);
        if accepted.is_empty() {
            return;
        }
        self.queued_scans.push_back(Job::Add(accepted));
        self.start_scan();
    }

    /// Files without video or that cannot be read are rejected one by one; the rest are returned in order.
    fn check_all(&self, paths: &[PathBuf]) -> Vec<Checked> {
        let mut out = Vec::new();
        for path in paths {
            match self.checked(path) {
                Ok(c) if c.info.duration.is_some() => out.push(c),
                Ok(_) => self.reject(MessageKey::PlayerOpenFailed),
                Err(k) => self.reject(k),
            }
        }
        out
    }

    fn start_scan(&mut self) {
        if self.scanning {
            return;
        }
        // Folder clips wait for the first one to be ready to append to.
        let ready = self.loaded.as_ref().is_some_and(|l| l.editor.is_some());
        if !ready && matches!(self.queued_scans.front(), Some(Job::Folder { .. })) {
            return;
        }
        let Some(job) = self.queued_scans.pop_front() else {
            return;
        };
        let (job, folder): (Vec<Source>, _) = match job {
            Job::Add(checked) => (
                checked
                    .into_iter()
                    .map(|c| Source::Checked(Box::new(c)))
                    .collect(),
                None,
            ),
            Job::Folder {
                paths,
                add,
                skipped,
                last,
            } => (
                paths.into_iter().map(Source::Path).collect(),
                Some((add, skipped, last)),
            ),
        };
        self.scanning = true;
        self.scanning_add = folder.is_none_or(|(add, ..)| add);
        let token = self.token.load(Ordering::SeqCst);
        let current = self.token.clone();
        let tx = self.tx.clone();
        let delay = self.hooks.scan_delay;
        let panics = self.hooks.scan_panics.clone();
        let reads = self.hooks.scan_reads.clone();
        let stop = self.token.clone();
        let stop = Arc::new(move || stop.load(Ordering::SeqCst) != token);
        thread::spawn(move || {
            remote::with_cancel(stop, move || {
                let cancelled = || {
                    if let Some(r) = &reads {
                        r.fetch_add(1, Ordering::SeqCst);
                    }
                    current.load(Ordering::SeqCst) != token
                };
                let end = Instant::now() + delay;
                while Instant::now() < end && !cancelled() {
                    thread::sleep(Duration::from_millis(5));
                }
                let results = job
                    .into_iter()
                    .map(|source| {
                        // A panic in the scan must still answer, or `scanning` would stay set and every later add would queue forever.
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            if panics.as_ref().is_some_and(|p| p.load(Ordering::SeqCst)) {
                                panic!("scan panic injected by a test");
                            }
                            if cancelled() {
                                return Err(MessageKey::PlayerOpenFailed);
                            }
                            let c = match source {
                                Source::Checked(c) => *c,
                                Source::Path(path) => check_media(&path)?,
                            };
                            if c.info.duration.is_none() {
                                return Err(MessageKey::PlayerOpenFailed);
                            }
                            let frames = frame_index(&c.id.path, &c.info, &cancelled)?;
                            Ok((c, frames))
                        }))
                        .unwrap_or(Err(MessageKey::SessionAddFailed))
                    })
                    .collect();
                let _ = tx.send(Msg::Scanned {
                    token,
                    results,
                    folder,
                });
            })
        });
    }

    /// Commands that replace or close the project call this: queued adds are dropped and a running scan stops and its result is ignored. Undo, redo and edits do not: the finished add is appended after them.
    fn invalidate_scans(&mut self) {
        let dropped = (self.scanning && self.scanning_add)
            || self
                .queued_scans
                .iter()
                .any(|j| matches!(j, Job::Add(_) | Job::Folder { add: true, .. }));
        self.token.fetch_add(1, Ordering::SeqCst);
        self.scanning = false;
        self.queued_scans.clear();
        self.folder_skipped = 0;
        if dropped {
            self.reject(MessageKey::SessionAddFailed);
        }
        self.playlists_inflight = 0;
        self.resume = None;
    }

    fn scanned(
        &mut self,
        token: u64,
        results: Vec<Result<(Checked, FrameIndex), MessageKey>>,
        folder: Option<(bool, usize, bool)>,
    ) {
        if token != self.token.load(Ordering::SeqCst) {
            return;
        }
        self.scanning = false;
        let mut ok = Vec::new();
        for r in results {
            match r {
                Ok(clip) => ok.push(clip),
                Err(_) if folder.is_some() => self.folder_skipped += 1,
                Err(k) => self.reject(k),
            }
        }
        self.append_clips(ok, folder.is_some_and(|(add, ..)| !add));
        if let Some((_, skipped, last)) = folder {
            self.folder_skipped += skipped;
            if last {
                let count = std::mem::take(&mut self.folder_skipped);
                self.report_skipped(count);
            }
        }
        self.start_scan();
    }

    fn append_clips(&mut self, accepted: Vec<(Checked, FrameIndex)>, opening: bool) {
        if accepted.is_empty() {
            return;
        }
        if self.editor().is_none() {
            return self.reject(MessageKey::SessionBusyOpening);
        }
        self.flush();
        let found = llc::find(accepted.iter().map(|(c, _)| c.id.path.as_path()));
        let mut notices = Vec::new();
        let Some(l) = self.loaded.as_mut() else {
            return;
        };
        let Some(editor) = l.editor.as_mut() else {
            return;
        };
        l.removed.clear();
        // Those of undone clips, whose ids are about to be used again.
        let clips = &l.project.clips;
        l.project
            .markers
            .retain(|m| clips.iter().any(|c| c.id == m.clip));
        l.project
            .detections
            .retain(|d| clips.iter().any(|c| c.id == d.clip));
        let first = l
            .project
            .clips
            .iter()
            .map(|c| c.id.0 + 1)
            .chain(editor.clips().iter().map(|c| c.id.0 + 1))
            .chain(l.skipped.iter().map(|(_, s)| s.clip.0 + 1))
            .max()
            .unwrap_or(0);
        let mut seeded = true;
        for (clip, (c, frames)) in (first..).map(ClipId).zip(accepted) {
            let Some(duration) = c.info.duration else {
                continue;
            };
            let info = ClipInfo {
                id: clip,
                name: remote::name(&c.id.path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                duration,
                frames: frames.clone(),
            };
            let own = found.get(&c.id.path).map_or_else(Vec::new, |f| {
                llc::segments(f, &c.id.path, &info, &mut notices)
            });
            let added = if opening {
                editor.append_opened_with(info, &own)
            } else {
                editor.add_clip_with(info, seeded, &own).is_some()
            };
            if !added {
                (self.emit)(SessionEvent::Rejected(MessageKey::SessionAddFailed));
                continue;
            }
            seeded = false;
            l.frames.push(Some(frames));
            l.project.clips.push(MediaRef {
                id: clip,
                path: c.id.path,
                size: c.id.size,
                mtime_unix_ms: c.id.mtime_unix_ms,
                duration: Some(duration),
            });
        }
        let save = !opening || l.touched;
        if let Some(h) = self.hooks.before_playlist.clone() {
            h();
        }
        self.send_playlist();
        self.emit_project_state();
        self.changed(save);
        self.notify(notices);
    }

    /// Volume and mute belong to the transport: whatever `s` says about them is out of date.
    fn update_settings(&mut self, mut s: Settings) {
        s.volume = self.settings.volume;
        s.muted = self.settings.muted;
        let was = self.settings.autosave_project;
        if was && !s.autosave_project {
            self.flush();
        }
        self.settings = s;
        let unsaved = |l: &Loaded| l.edited && !l.discarded;
        if !was && self.settings.autosave_project && self.loaded.as_ref().is_some_and(unsaved) {
            self.mark_dirty();
        }
        self.under.clear();
        self.save_settings();
        self.apply_settings_to_player();
        self.emit(SessionEvent::SettingsChanged(self.settings.clone()));
    }

    fn set_window_size(&mut self, w: u32, h: u32) {
        self.settings.window = Some((w, h));
        let stored = Settings::load(&settings_path(&self.config_dir));
        self.write_settings(&Settings {
            window: self.settings.window,
            volume: self.settings.volume,
            muted: self.settings.muted,
            ..stored
        });
    }

    fn save_settings(&mut self) {
        self.write_settings(&self.settings.clone());
    }

    fn write_settings(&mut self, settings: &Settings) {
        self.settings_due = None;
        let saved = fs::create_dir_all(&self.config_dir)
            .and_then(|()| settings.save(&settings_path(&self.config_dir)));
        if saved.is_err() {
            self.reject(MessageKey::SessionSettingsSaveFailed);
        }
    }

    fn export_context(&self) -> Option<ExportContext> {
        let l = self.loaded.as_ref()?;
        Some(ExportContext {
            // Undone additions are still sources a redo brings back.
            media: l.project.clips.iter().chain(&l.removed).cloned().collect(),
            segments: l.editor.as_ref()?.segments().to_vec(),
            settings: self.settings.clone(),
            project_file: self.target_path(),
        })
    }

    /// The open project's working folder, else the global default.
    pub(super) fn working_folder(&self) -> WorkingFolder {
        working_folder::resolve(
            self.loaded
                .as_ref()
                .and_then(|l| l.project.working_folder.as_deref()),
            self.settings.export.working_folder.as_deref(),
        )
    }

    fn set_working_folder(&mut self, folder: Option<PathBuf>) {
        if self.loaded.is_none() {
            return self.reject(MessageKey::EditNoVideo);
        }
        let folder = folder.filter(|f| !f.as_os_str().is_empty());
        if let Some(f) = &folder
            && let Err(k) = working_folder::validate(f)
        {
            return self.reject(k);
        }
        if let Some(l) = self.loaded.as_mut() {
            if l.project.working_folder == folder {
                return self.emit_project_state();
            }
            l.project.working_folder = folder;
        }
        self.emit_project_state();
        self.mark_dirty();
        self.maybe_create_sidecar();
    }

    fn tool_command(&mut self, cmd: ToolCommand) {
        match cmd {
            ToolCommand::Chapters(req) => {
                let (segments, clips) = self
                    .loaded
                    .as_ref()
                    .and_then(|l| l.editor.as_ref())
                    .map_or((&[][..], 0), |e| (e.segments(), e.clips().len()));
                let result = chapters::chapters(segments, clips, &req);
                return self.emit(SessionEvent::Tools(ToolEvent::Chapters(result)));
            }
            ToolCommand::Detect { inputs, options } => self.queue_detect(inputs, options),
            ToolCommand::CancelJob(id) => self.queue.cancel(id),
            ToolCommand::PauseJob(id) => self.queue.pause(id),
            ToolCommand::ResumeJob(id) => self.queue.resume(id),
            ToolCommand::PauseAllJobs => self.queue.pause_all(),
            ToolCommand::ResumeAllJobs => self.queue.resume_all(),
            ToolCommand::DetectObjects(request) => {
                self.queue
                    .push(crate::tools::service::held(crate::detect::job(request)));
            }
            ToolCommand::CancelAllJobs => {
                self.tools.cancel_pending();
                self.queue.cancel_all();
            }
            ToolCommand::ClearFinished => self.queue.clear_finished(),
            ToolCommand::RetrySoftware(id) => {
                self.queue.retry_software(id);
            }
            cmd => {
                if let ToolCommand::Enqueue(req) = &cmd {
                    let mut s = self.settings.clone();
                    match req.spec {
                        ToolSpec::Remux { .. } => s.after.remux = req.after,
                        ToolSpec::Merge { .. } => s.after.merge = req.after,
                        ToolSpec::Transcode { .. } => s.after.transcode = req.after,
                        ToolSpec::Transform { .. } => s.after.transform = req.after,
                    }
                    if s != self.settings {
                        self.update_settings(s);
                    }
                }
                let used = self.used_paths();
                return self
                    .tools
                    .command(cmd, &self.settings, &used, &self.open_sources);
            }
        }
        self.jobs_changed(None, None);
    }

    fn jobs_changed(&mut self, progressed: Option<JobId>, finished: Option<(JobId, TaskReport)>) {
        if let Some((job, report)) = &finished {
            self.download_finished(*job, report);
        }
        let views = self.queue.views();
        let detected = finished
            .as_ref()
            .and_then(|(job, r)| Some((*job, r.detected.clone()?)));
        let objects = finished.as_ref().and_then(|(job, r)| {
            let found = r.objects.clone()?;
            Some((*job, found, !r.cancelled && r.error.is_none()))
        });
        self.export.jobs_changed(&views, progressed, finished);
        self.emit(SessionEvent::Tools(ToolEvent::Jobs(views)));
        self.runs_ended();
        if let Some((job, found)) = detected {
            self.store_detected(job, &found);
            self.emit(SessionEvent::Tools(ToolEvent::Detected {
                job,
                path: found.path,
                markers: found.markers,
            }));
        }
        if let Some((job, found, complete)) = objects {
            // A stopped or failed run must not replace a full one in the project.
            if complete {
                self.store_objects(&found);
            }
            self.emit(SessionEvent::Tools(ToolEvent::Objects { job, found }));
        }
    }

    /// Project clips, undone ones too, and the URLs being opened for it.
    fn used_paths(&self) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = self
            .loaded
            .iter()
            .flat_map(|l| l.project.clips.iter().chain(&l.removed))
            .map(|c| c.path.clone())
            .collect();
        paths.extend(self.remote.urls().cloned());
        paths
    }

    fn follow_open_sources(&mut self) {
        let clips = self
            .loaded
            .iter()
            .flat_map(|l| l.project.clips.iter().chain(&l.removed))
            .map(|c| &c.path);
        if !clips.clone().eq(&self.open_sources) {
            self.open_sources = clips.cloned().collect();
            self.queue.set_open_sources(self.open_sources.clone());
        }
    }

    fn close(&mut self) {
        self.invalidate_scans();
        self.flush();
        self.forget_unsaved();
        // Before the player stops: its reads of a slow server fail at once.
        self.release_remote(&[]);
        self.export.close();
        self.player.send(Command::Close);
        self.player_open = false;
        self.drop_discarded();
        self.loaded = None;
        self.playhead = None;
        self.playing = false;
        self.cleared();
        self.emit(SessionEvent::ProjectState(ProjectInfo {
            explicit_path: None,
            clips: Vec::new(),
            needs_relink: false,
            audio_track: None,
            working_folder: None,
        }));
    }

    /// Files without video are skipped with a rejection each; when none remain the open project stays.
    fn open_media(&mut self, paths: Vec<PathBuf>) {
        let mut ids = Vec::new();
        for path in &paths {
            match self.checked(path) {
                Ok(c) => ids.push(c.id),
                Err(k) => self.reject(k),
            }
        }
        if ids.is_empty() {
            return;
        }
        self.invalidate_scans();
        self.flush();
        self.export.close();
        let key = self.store.implicit_path(&ids);
        let n = ids.len();
        let mut project = fresh_project(ids);
        let mut fresh = true;
        let mut explicit = None;
        let paths: Vec<PathBuf> = project.clips.iter().map(|c| c.path.clone()).collect();
        let candidates = (!remote::is_remote(&paths[0])).then(|| project_candidates(&paths[0]));
        for cand in candidates.into_iter().flatten() {
            if !cand.exists() {
                continue;
            }
            let dir = cand.parent().unwrap_or(Path::new(""));
            if let Ok(mut p) = Project::read(&cand)
                && p.clips.len() == n
                && p.clips.iter().zip(&paths).all(|(c, want)| {
                    c.path == *want
                        || fs::canonicalize(&c.path).is_ok_and(|x| x == *want)
                        || beside(dir, c).as_ref() == Some(want)
                })
            {
                for (c, want) in p.clips.iter_mut().zip(&paths) {
                    c.path.clone_from(want);
                }
                project = p;
                fresh = false;
                self.owned.insert(cand.clone());
                explicit = Some(cand);
                break;
            }
        }
        if explicit.is_none() && key.exists() {
            match Project::read(&key) {
                Ok(p) if p.clips.len() == n => {
                    project = p;
                    fresh = false;
                    self.owned.insert(key.clone());
                }
                _ => {
                    let _ = fs::rename(&key, fsutil::free_name(&key, ".bad"));
                    self.reject(MessageKey::SessionProjectUnreadable);
                }
            }
        }
        self.start(project, explicit, fresh);
    }

    fn open_project(&mut self, path: &Path) {
        self.flush();
        let read = if is_v1_name(path) {
            None
        } else {
            match Project::read(path) {
                Ok(p) => Some(Ok(p)),
                Err(ProjectError::Syntax(_)) => None,
                Err(e) => Some(Err(e)),
            }
        };
        let mut source = None;
        let (mut project, explicit) = match read {
            Some(Ok(p)) => (p, path.to_path_buf()),
            Some(Err(ProjectError::Reference)) => {
                return self.reject(MessageKey::UrlUnsupported);
            }
            Some(Err(_)) => return self.reject(MessageKey::SessionProjectUnreadable),
            None => match self.convert(path) {
                Some((project, out)) => {
                    source = (!out.exists()).then(|| path.to_path_buf());
                    (project, out)
                }
                None => return self.reject(MessageKey::SessionProjectUnreadable),
            },
        };
        if project.clips.is_empty() {
            return self.reject(MessageKey::SessionProjectUnreadable);
        }
        let dir = explicit.parent().unwrap_or(Path::new(""));
        for c in &mut project.clips {
            if !remote::is_remote(&c.path)
                && !c.path.exists()
                && let Some(found) = beside(dir, c)
            {
                c.path = found;
            }
        }
        self.export.close();
        self.invalidate_scans();
        let _ = self
            .store
            .touch_recent(source.as_deref().unwrap_or(&explicit));
        self.emit(SessionEvent::Recents(self.store.recents()));
        // A file that appears later is somebody else's and is backed up.
        if source.is_none() {
            self.owned.insert(explicit.clone());
        }
        self.start(project, Some(explicit), false);
        if let Some(l) = self.loaded.as_mut() {
            l.source = source;
        }
    }

    /// `convert_file` records no size or mtime, so a converted project would look changed at once; they are filled in.
    fn convert(&mut self, path: &Path) -> Option<(Project, PathBuf)> {
        let (out, imported) = import::convert_file(path, probe_media).ok()?;
        self.emit(SessionEvent::ImportNotices(imported.notices.clone()));
        let mut project = imported.project;
        // An earlier conversion keeps its recorded size and time.
        if project.clips.iter().any(|c| c.size == 0) {
            for c in &mut project.clips {
                if let Ok(id) = MediaIdentity::of(&c.path) {
                    c.path = id.path;
                    c.size = id.size;
                    c.mtime_unix_ms = id.mtime_unix_ms;
                }
            }
        }
        Some((project, out))
    }

    fn start(&mut self, project: Project, explicit: Option<PathBuf>, fresh: bool) {
        let keep: Vec<PathBuf> = project.clips.iter().map(|c| c.path.clone()).collect();
        self.release_remote(&keep);
        // Whatever could not be written belonged to the project being replaced.
        self.forget_unsaved();
        let stale = store::check(&project);
        if !stale.is_empty() {
            self.emit(SessionEvent::Stale(stale.clone()));
        }
        let missing = stale.iter().any(|(_, s)| s.blocks_playback());
        self.drop_discarded();
        let base = explicit.as_deref().and_then(crate::recovery::file_stamp);
        self.loaded = Some(Loaded {
            frames: vec![None; project.clips.len()],
            project,
            explicit,
            spans: None,
            editor: None,
            needs_relink: missing,
            fresh,
            removed: Vec::new(),
            kept: None,
            touched: false,
            sidecar_tried: false,
            view_changed: false,
            skipped: Vec::new(),
            edited: false,
            source: None,
            saved: None,
            base,
            copy: None,
            discarded: false,
            restored: false,
        });
        self.emit_project_state();
        self.emit_detections();
        if let Some(l) = &self.loaded {
            self.emit(SessionEvent::View(l.project.view));
        }
        if missing {
            self.player.send(Command::Close);
            self.player_open = false;
            self.cleared();
        } else {
            self.open_player();
        }
    }

    fn emit_project_state(&self) {
        if let Some(l) = &self.loaded {
            self.emit(SessionEvent::ProjectState(ProjectInfo {
                explicit_path: l.explicit.clone(),
                clips: l.project.clips.clone(),
                needs_relink: l.needs_relink,
                audio_track: l.project.audio_track,
                working_folder: l.project.working_folder.clone(),
            }));
        }
    }

    fn open_player(&mut self) {
        let Some(l) = &self.loaded else {
            return;
        };
        self.playhead = Some(zero());
        self.playing = false;
        self.awaiting_play = false;
        self.under.clear();
        self.last_clock = Some(zero());
        self.scrubbing = false;
        self.opens_sent += 1;
        self.playlists_inflight = 0;
        self.player_open = true;
        self.player.send(Command::Open {
            clips: l.project.clips.iter().map(|c| c.path.clone()).collect(),
            settings: PlayerSettings {
                hardware_decode: self.settings.hardware_decode,
                audio: self.settings.audio.clone(),
                audio_track: l.project.audio_track,
                history_bytes: (self.settings.history_mb as usize) << 20,
                ..PlayerSettings::default()
            },
        });
    }

    fn save_as(&mut self, path: PathBuf) {
        self.flush();
        if self.loaded.is_none() {
            return self.reject(MessageKey::EditNoVideo);
        }
        if self.write_project(&path, false).is_err() {
            return self.reject(MessageKey::SessionSaveFailed);
        }
        let _ = self.store.touch_recent(&path);
        if let Some(l) = self.loaded.as_mut() {
            l.explicit = Some(path);
            l.edited = false;
            l.source = None;
        }
        if let Some(project) = self.snapshot() {
            self.saved_as(&project);
        }
        self.emit_project_state();
        self.emit(SessionEvent::Recents(self.store.recents()));
    }

    /// Segments of `clip` that a file of this length cannot hold.
    fn misfits(&self, clip: ClipId, duration: Timestamp) -> usize {
        let Some(l) = &self.loaded else {
            return 0;
        };
        // The ones already set aside are not lost by this.
        let p = match &l.editor {
            Some(e) => Project::from_editor(
                l.project.clips.clone(),
                e,
                l.project.audio_track,
                l.project.view,
            ),
            None => l.project.clone(),
        };
        p.segments
            .iter()
            .filter(|s| s.clip == clip)
            .filter(|s| s.start >= duration || matches!(s.end, EndSpec::At(e) if e > duration))
            .count()
    }

    fn relink(&mut self, clip: ClipId, path: &Path, anyway: bool) {
        if self
            .loaded
            .as_ref()
            .is_none_or(|l| l.project.clips.iter().all(|c| c.id != clip))
        {
            return self.reject(MessageKey::EditNoVideo);
        }
        let Ok(id) = MediaIdentity::of(path) else {
            return self.reject(MessageKey::PlayerOpenFailed);
        };
        let info = match sharpcut_media::probe(path) {
            Ok(i) if i.video.is_some() => i,
            Ok(_) | Err(MediaError::NoVideo) => return self.reject(MessageKey::PlayerNoVideo),
            Err(e) => return self.reject(e.into()),
        };
        if !anyway && let Some(duration) = info.duration {
            let dropped = self.misfits(clip, duration);
            if dropped > 0 {
                return self.emit(SessionEvent::RelinkConfirm {
                    clip,
                    path: path.to_path_buf(),
                    dropped,
                });
            }
        }
        self.flush();
        if let Some(l) = self.loaded.as_mut() {
            l.edited = true;
            l.touched = true;
        }
        if let Some(l) = self.loaded.as_mut()
            && let Some(c) = l.project.clips.iter_mut().find(|c| c.id == clip)
        {
            c.path = id.path;
            c.size = id.size;
            c.mtime_unix_ms = id.mtime_unix_ms;
            c.duration = info.duration;
        }
        self.reload(None);
        // With auto-save on the reload has written it.
        if !self.may_autosave() {
            self.mark_dirty();
        }
    }

    /// Rebuilds player and editor from the project's current clip list, keeping the segments; `resume` restores position and play state after the reopen.
    fn reload(&mut self, resume: Option<(Timestamp, bool)>) {
        self.invalidate_scans();
        self.flush();
        let Some(mut l) = self.loaded.take() else {
            return;
        };
        if l.kept.is_none() {
            l.project.segments = snapshot_of(&l).segments;
        }
        l.skipped.clear();
        let stale = store::check(&l.project);
        self.emit(SessionEvent::Stale(stale.clone()));
        let missing = stale.iter().any(|(_, s)| s.blocks_playback());
        l.needs_relink = missing;
        l.spans = None;
        l.editor = None;
        l.fresh = false;
        if !stale.is_empty() {
            l.kept = None;
        }
        if l.kept.is_none() {
            l.removed.clear();
        }
        l.frames = vec![None; l.project.clips.len()];
        let touched = l.touched;
        self.loaded = Some(l);
        self.emit_project_state();
        if touched && self.may_autosave() {
            self.save_now();
        }
        if missing {
            self.player.send(Command::Close);
            self.player_open = false;
            self.cleared();
        } else {
            self.open_player();
            self.resume = resume;
        }
    }

    fn save_now(&mut self) {
        let Some(path) = self.target_path() else {
            return;
        };
        if self.write_project(&path, true).is_err() {
            self.retry_later();
            self.reject(MessageKey::SessionAutosaveFailed);
        }
    }
}

/// What a `Clock` says about playing, or `None` when it predates a resumed `Play`.
fn resumed_playing(awaiting: &mut bool, reported: bool) -> Option<bool> {
    if *awaiting && !reported {
        return None;
    }
    *awaiting = false;
    Some(reported)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TB: Rational = Rational::new(1001, 30000);

    fn editor() -> Editor {
        let frames = FrameIndex::new((0..600).collect(), TB);
        let mut e = Editor::new(Timestamp::new(600, TB), frames);
        for k in 0..40i64 {
            e.insert_cut(Timestamp::new(k * 13 + 1, TB)).unwrap();
            e.set_end(Timestamp::new(k * 13 + 5, TB)).unwrap();
        }
        e
    }

    fn walk(e: &Editor, start: Timestamp, forward: bool) -> Vec<Timestamp> {
        let mut seen = Vec::new();
        let mut p = start;
        while let Some(t) = neighbour_cut(e, p, forward) {
            if let Some(&last) = seen.last() {
                assert!(if forward { t > last } else { t < last });
            }
            assert!(seen.len() < 200, "did not terminate");
            seen.push(t);
            p = t.rescale(MICROS);
        }
        seen
    }

    #[test]
    fn next_cut_visits_every_cut_once_at_ntsc_rates() {
        let e = editor();
        let got = walk(&e, Timestamp::new(0, MICROS), true);
        assert_eq!(got.len(), 80);
    }

    #[test]
    fn prev_cut_visits_every_cut_once_at_ntsc_rates() {
        let e = editor();
        let end = Timestamp::new(600, TB).rescale(MICROS);
        let got = walk(&e, end, false);
        assert_eq!(got.len(), 80);
    }

    #[test]
    fn a_clock_from_before_the_resumed_play_is_ignored() {
        let mut awaiting = true;
        assert_eq!(super::resumed_playing(&mut awaiting, false), None);
        assert_eq!(super::resumed_playing(&mut awaiting, true), Some(true));
        assert_eq!(super::resumed_playing(&mut awaiting, false), Some(false));
    }
}
