#[path = "support/gate.rs"]
mod gate;
#[path = "../../sharpcut-media/tests/support/mod.rs"]
mod samples;
mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use gate::Gate;
use samples::{Sample, generate};
use sharpcut_engine::Segment;
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::export::types::*;
use sharpcut_engine::jobs::{JobKind, JobState};
use sharpcut_engine::messages::MessageKey;
use sharpcut_engine::player::Event;
use sharpcut_engine::project::Project;
use sharpcut_engine::session::{Session, SessionDeps, SessionEvent, TestHooks, UiCommand};
use sharpcut_engine::settings::{Settings, settings_path};
use sharpcut_engine::tools::ToolEvent;
use sharpcut_media::export::{Container, CutMode, SnapMode};
use sharpcut_media::remote::{self, Credentials};
use sharpcut_testmedia::net::Server;
use sharpcut_testmedia::process_dir;
use support::{RecordingSink, ms};
use tempfile::TempDir;

/// Held by tests that reopen a project or forget what the run knows.
static SECRETS: Mutex<()> = Mutex::new(());

fn secrets() -> std::sync::MutexGuard<'static, ()> {
    SECRETS.lock().unwrap_or_else(|e| e.into_inner())
}

const WAIT: Duration = Duration::from_secs(20);

#[derive(Clone, Default)]
struct Log(Arc<(Mutex<Vec<SessionEvent>>, Condvar)>);

impl Log {
    fn mark(&self) -> usize {
        self.0.0.lock().unwrap().len()
    }

    fn wait<T>(&self, mark: usize, pick: impl Fn(&SessionEvent) -> Option<T>) -> T {
        let until = Instant::now() + WAIT;
        let mut g = self.0.0.lock().unwrap();
        loop {
            if let Some(t) = g.iter().skip(mark).find_map(&pick) {
                return t;
            }
            let left = until.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "event did not arrive: {:?}", &g[mark..]);
            g = self.0.1.wait_timeout(g, left).unwrap().0;
        }
    }

    fn all(&self) -> Vec<SessionEvent> {
        self.0.0.lock().unwrap().clone()
    }
}

struct Rig {
    session: Session,
    log: Log,
    tmp: TempDir,
}

fn rig() -> Rig {
    remote::set_cache(process_dir("cache"), 1 << 30);
    let tmp = tempfile::tempdir().unwrap();
    let cfg = tmp.path().join("cfg");
    fs::create_dir_all(&cfg).unwrap();
    Settings {
        select_cut_under_playhead: false,
        ..Settings::default()
    }
    .save(&settings_path(&cfg))
    .unwrap();
    let sink = RecordingSink::new();
    let log = Log::default();
    let inner = log.0.clone();
    let session = Session::new(SessionDeps {
        sink: sink.clone(),
        audio: Box::new(NullBackend::new()),
        config_dir: cfg,
        data_dir: tmp.path().join("data"),
        on_event: Box::new(move |e| {
            inner.0.lock().unwrap().push(e);
            inner.1.notify_all();
        }),
    });
    sink.attach(session.clock());
    Rig { session, log, tmp }
}

fn sample() -> Vec<u8> {
    fs::read(&generate(Sample::AvH264).path).unwrap()
}

fn segments(e: &SessionEvent) -> Option<Vec<Segment>> {
    match e {
        SessionEvent::SegmentsChanged(s, _) => Some(s.clone()),
        _ => None,
    }
}

fn rejection(e: &SessionEvent) -> Option<MessageKey> {
    match e {
        SessionEvent::Rejected(k) => Some(k.clone()),
        _ => None,
    }
}

fn login(e: &SessionEvent) -> Option<(PathBuf, bool)> {
    match e {
        SessionEvent::RemoteLogin { url, failed } => Some((url.clone(), *failed)),
        _ => None,
    }
}

fn waiting(on: bool) -> impl Fn(&SessionEvent) -> Option<()> {
    move |e| matches!(e, SessionEvent::RemoteOpening(o) if *o == on).then_some(())
}

impl Rig {
    fn send(&self, c: UiCommand) {
        self.session.send(c);
    }

    fn open_url(&self, url: &str, credentials: Option<Credentials>) -> usize {
        self.open_url_as(url, credentials, false)
    }

    fn open_url_as(&self, url: &str, credentials: Option<Credentials>, download: bool) -> usize {
        let m = self.log.mark();
        let (url, inline) = remote::parse_url(url).unwrap();
        self.send(UiCommand::OpenUrl {
            url,
            credentials: credentials.or(inline),
            add: false,
            download,
        });
        m
    }

    fn opened(&self, url: &str) {
        let m = self.open_url(url, None);
        self.log.wait(m, segments);
    }

    /// Cuts 1 s to 2 s and saves the project.
    fn cut_and_save(&self) -> PathBuf {
        for (at, cmd) in [(1000, UiCommand::InsertCut), (2000, UiCommand::SetEnd)] {
            let m = self.log.mark();
            self.send(UiCommand::Seek {
                target: ms(at),
                scrub: false,
            });
            self.send(cmd);
            self.log.wait(m, segments);
        }
        let file = self.tmp.path().join("p.sharpcut");
        let m = self.log.mark();
        self.send(UiCommand::SaveAs(file.clone()));
        self.log.wait(m, |e| {
            matches!(e, SessionEvent::ProjectState(i) if i.explicit_path.is_some()).then_some(())
        });
        file
    }
}

fn everything_under(dir: &Path) -> String {
    let mut out = String::new();
    for e in fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            out += &everything_under(&p);
        } else {
            out += &String::from_utf8_lossy(&fs::read(p).unwrap());
        }
    }
    out
}

#[test]
fn a_url_opens_edits_and_saves_without_a_sidecar() {
    let _secrets = secrets();
    let server = Server::http();
    server.put("/clip.mp4", sample());
    let r = rig();
    let url = server.url("/clip.mp4");
    r.opened(&url);
    let file = r.cut_and_save();
    let p = Project::read(&file).unwrap();
    assert_eq!(p.clips[0].path, PathBuf::from(&url));
    assert!(p.clips[0].size > 0 && p.clips[0].mtime_unix_ms > 0);
    assert_eq!(p.segments.len(), 1);
    assert!(
        !r.log.all().iter().any(|e| rejection(e).is_some()),
        "{:?}",
        r.log.all()
    );

    r.send(UiCommand::Close);
    let m = r.log.mark();
    r.send(UiCommand::OpenProject(file));
    assert_eq!(
        r.log
            .wait(m, |e| segments(e).filter(|s| !s.is_empty()))
            .len(),
        1
    );
}

#[test]
fn an_edit_far_from_what_was_read_waits_for_its_frames() {
    let server = Server::ftp();
    let data = fs::read(&generate(Sample::Hd1080).path).unwrap();
    assert!(data.len() > 2 << 20, "larger than what opening reads");
    server.put("/clip.mp4", data);
    server.throttle_ms.store(1, Ordering::SeqCst);
    let r = rig();
    r.opened(&server.url("/clip.mp4"));
    let m = r.log.mark();
    r.send(UiCommand::InsertCut);
    r.log.wait(m, segments);
    let m = r.log.mark();
    r.send(UiCommand::SetEndAt(ms(6013)));
    let segs = r.log.wait(m, segments);
    assert_eq!(segs[0].end, Some(ms(6000)), "snapped to a frame");
}

#[test]
fn credentials_are_asked_again_and_never_written() {
    let _secrets = secrets();
    let server = Server::http();
    server.put("/secret-clip.mp4", sample());
    server.require_login("alice", "hunter2secret");
    let r = rig();
    let plain = server.url("/secret-clip.mp4");
    let m = r.open_url(&plain, None);
    assert_eq!(r.log.wait(m, login), (PathBuf::from(&plain), false));
    let m = r.open_url(
        &plain,
        Some(Credentials::new("alice".into(), "wrong".into())),
    );
    assert_eq!(r.log.wait(m, login), (PathBuf::from(&plain), true));
    let with = plain.replace("://", "://alice:hunter2secret@");
    r.opened(&with);
    let file = r.cut_and_save();
    r.send(UiCommand::Close);

    let written = everything_under(r.tmp.path());
    assert!(!written.contains("hunter2secret") && !written.contains("alice@"));

    remote::release(Path::new(&plain));
    remote::forget_secrets();
    let m = r.log.mark();
    r.send(UiCommand::OpenProject(file));
    // A file may not reach this computer on its own.
    assert_eq!(r.log.wait(m, address), PathBuf::from(&plain));
    let m = r.open_url(&plain, None);
    assert_eq!(r.log.wait(m, login), (PathBuf::from(&plain), false));
    let m = r.open_url(
        &plain,
        Some(Credentials::new("alice".into(), "hunter2secret".into())),
    );
    assert_eq!(
        r.log
            .wait(m, |e| segments(e).filter(|s| !s.is_empty()))
            .len(),
        1,
        "the pending project opens, not just the video"
    );
}

#[test]
fn a_project_cannot_name_other_protocols() {
    let r = rig();
    for bad in [
        "file:///etc/passwd",
        "concat:/etc/passwd",
        "subfile,,start,0,:x",
    ] {
        let text = format!(
            "(format_version: 1, clips: [(id: 0, path: \"{bad}\", size: 1, mtime_unix_ms: 1)], segments: [])"
        );
        let file = r.tmp.path().join("evil.sharpcut");
        fs::write(&file, text).unwrap();
        let m = r.log.mark();
        r.send(UiCommand::OpenProject(file));
        assert_eq!(
            r.log.wait(m, rejection),
            MessageKey::UrlUnsupported,
            "{bad}"
        );
    }
}

#[test]
fn errors_are_reported_and_cancel_is_immediate() {
    let server = Server::http();
    server.put("/clip.mp4", sample());
    let r = rig();
    let m = r.open_url(&server.url("/nope.mp4"), None);
    assert_eq!(r.log.wait(m, rejection), MessageKey::RemoteNotFound);
    r.log.wait(m, waiting(false));

    server.stall.store(true, Ordering::SeqCst);
    let m = r.open_url(&server.url("/clip.mp4"), None);
    r.log.wait(m, waiting(true));
    let at = Instant::now();
    r.send(UiCommand::CancelOpenUrl);
    r.log.wait(m, waiting(false));
    assert!(at.elapsed() < Duration::from_secs(1));
    let m = r.log.mark();
    r.send(UiCommand::InsertCut);
    assert_eq!(r.log.wait(m, rejection), MessageKey::EditNoVideo);
    server.stall.store(false, Ordering::SeqCst);
}

#[test]
fn a_server_without_ranges_still_plays() {
    let server = Server::http();
    server.no_ranges.store(true, Ordering::SeqCst);
    server.put("/clip.mp4", sample());
    let r = rig();
    let m = r.open_url(&server.url("/clip.mp4"), None);
    r.log.wait(m, segments);
    r.send(UiCommand::Play);
    r.log.wait(m, |e| match e {
        SessionEvent::Player(Event::Clock { position, .. }) => (*position > ms(1000)).then_some(()),
        _ => None,
    });
}

fn export_to(out: &Path) -> ExportRequest {
    ExportRequest {
        request_id: 1,
        mode: ExportMode::Separate,
        cut_mode: CutMode::Keyframe,
        snap: SnapMode::Before,
        container: Container::Mp4,
        same_as_source: false,
        chapters: false,
        template: "${FILENAME}-${SEG_NUM}${EXT}".into(),
        // There is no folder next to a URL.
        location: OutputLocation::NextToSource,
        working_folder: Some(out.to_path_buf()),
        on_exists: OnExists::AutoNumber,
        consent: Default::default(),
        streams: Default::default(),
        segments: None,
        write_log: true,
        after: sharpcut_engine::settings::AfterMode::Keep,
        reencode: None,
    }
}

#[test]
fn export_reads_the_url_and_writes_to_the_chosen_folder() {
    let server = Server::http();
    server.put("/my%20clip.mp4", sample());
    let r = rig();
    r.opened(&server.url("/my%20clip.mp4"));
    r.cut_and_save();
    let out = r.tmp.path().join("out");
    fs::create_dir_all(&out).unwrap();
    let m = r.log.mark();
    r.send(UiCommand::ExportStart(export_to(&out)));
    let report = r.log.wait(m, |e| match e {
        SessionEvent::ExportDone(_, r) => Some(r.clone()),
        _ => None,
    });
    assert!(report.error.is_none(), "{report:?}");
    let names: Vec<String> = fs::read_dir(&out)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        names
            .iter()
            .any(|n| n.starts_with("my clip-") && n.ends_with(".mp4")),
        "{names:?}"
    );
}

#[test]
fn a_url_changed_during_the_export_fails_it_and_outlives_the_project() {
    let server = Server::http();
    server.put("/live.mp4", sample());
    let r = rig();
    let gate = Gate::default();
    r.session.set_test_hooks(TestHooks {
        executor: Some(Arc::new(gate.clone())),
        ..Default::default()
    });
    r.opened(&server.url("/live.mp4"));
    r.cut_and_save();
    let out = r.tmp.path().join("out");
    fs::create_dir_all(&out).unwrap();
    let m = r.log.mark();
    r.send(UiCommand::ExportStart(export_to(&out)));
    gate.wait_reached();
    r.send(UiCommand::Close);
    let mut longer = sample();
    longer.extend_from_slice(b"more");
    server.put("/live.mp4", longer);
    gate.open();
    let report = r.log.wait(m, |e| match e {
        SessionEvent::ExportDone(_, r) => Some(r.clone()),
        _ => None,
    });
    let failed = report.outputs.iter().flat_map(|o| &o.parts).any(|(_, p)| {
        matches!(
            p,
            PartResult::Failed(MessageKey::ExportSourceChanged { .. })
        )
    });
    assert!(failed, "{report:?}");
    let left: Vec<_> = fs::read_dir(&out)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".mp4") || n.ends_with(".part"))
        .filter(|n| !n.starts_with("._"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

fn address(e: &SessionEvent) -> Option<PathBuf> {
    match e {
        SessionEvent::RemoteAddress(url) => Some(url.clone()),
        _ => None,
    }
}

#[test]
fn a_query_token_is_never_written_and_the_address_is_asked_again() {
    let _secrets = secrets();
    let server = Server::http();
    server.put("/signed.mp4", sample());
    let r = rig();
    let typed = server.url("/signed.mp4?token=tOkEn123secret");
    r.opened(&typed);
    let file = r.cut_and_save();
    let out = r.tmp.path().join("out");
    fs::create_dir_all(&out).unwrap();
    let m = r.log.mark();
    r.send(UiCommand::ExportStart(export_to(&out)));
    r.log.wait(m, |e| {
        matches!(e, SessionEvent::ExportDone(..)).then_some(())
    });
    r.send(UiCommand::Close);
    assert!(!everything_under(r.tmp.path()).contains("tOkEn123secret"));
    assert!(!format!("{:?}", r.log.all()).contains("tOkEn123secret"));
    let saved = Project::read(&file).unwrap().clips[0].path.clone();

    remote::release(&saved);
    remote::forget_secrets();
    let before = server.requests().len();
    let m = r.log.mark();
    r.send(UiCommand::OpenProject(file));
    let asked = r.log.wait(m, address);
    assert_eq!(asked, saved);
    assert_eq!(r.log.wait(m, rejection), MessageKey::RemoteConfirm);
    assert_eq!(server.requests().len(), before, "nothing asked without it");
    let m = r.open_url(&typed, None);
    assert_eq!(
        r.log
            .wait(m, |e| segments(e).filter(|s| !s.is_empty()))
            .len(),
        1,
        "the pending project opens"
    );
    assert!(server.requests().last().unwrap().contains("tOkEn123secret"));
}

#[test]
fn a_login_is_not_sent_to_another_address() {
    let (one, two) = (Server::http(), Server::http());
    for server in [&one, &two] {
        server.put("/a.mp4", sample());
        server.require_login("alice", "pw");
    }
    let r = rig();
    let with = one.url("/a.mp4").replace("://", "://alice:pw@");
    let m = r.log.mark();
    r.send(UiCommand::OpenMedia(vec![
        with.into(),
        two.url("/a.mp4").into(),
    ]));
    assert_eq!(
        r.log.wait(m, login),
        (PathBuf::from(two.url("/a.mp4")), false)
    );
}

/// The server takes the job's check for changes and then says nothing.
#[test]
fn cancel_of_an_export_stalled_on_the_change_check_is_prompt() {
    let server = Server::http();
    server.put("/stall.mp4", sample());
    let r = rig();
    r.opened(&server.url("/stall.mp4"));
    r.cut_and_save();
    let out = r.tmp.path().join("out");
    fs::create_dir_all(&out).unwrap();
    let done = |e: &SessionEvent| match e {
        SessionEvent::ExportDone(_, r) => Some(r.clone()),
        _ => None,
    };
    let m = r.log.mark();
    r.send(UiCommand::ExportStart(export_to(&out)));
    r.log.wait(m, done);
    let before = server.requests().len();
    server.stall.store(true, Ordering::SeqCst);
    let m = r.log.mark();
    r.send(UiCommand::ExportStart(export_to(&out)));
    let until = Instant::now() + Duration::from_secs(10);
    while server.requests().len() == before {
        assert!(Instant::now() < until, "the job asked nothing");
        std::thread::sleep(Duration::from_millis(10));
    }
    let at = Instant::now();
    r.send(UiCommand::ExportCancel);
    let report = r.log.wait(m, done);
    assert!(at.elapsed() < Duration::from_secs(3), "{:?}", at.elapsed());
    assert!(report.cancelled, "{report:?}");
    server.stall.store(false, Ordering::SeqCst);
}

#[test]
fn a_dead_url_does_not_keep_a_project_from_opening() {
    let _secrets = secrets();
    let server = Server::http();
    let r = rig();
    let local = generate(Sample::AvH264).path.clone();
    let file = r.tmp.path().join("mixed.sharpcut");
    fs::write(
        &file,
        format!(
            "(format_version: 1, clips: [(id: 0, path: {:?}, size: 1, mtime_unix_ms: 1), \
             (id: 1, path: {:?}, size: 1, mtime_unix_ms: 1)], segments: [])",
            server.url("/gone.mp4"),
            local,
        ),
    )
    .unwrap();
    remote::approve(&PathBuf::from(server.url("/gone.mp4")));
    let m = r.log.mark();
    r.send(UiCommand::OpenProject(file));
    let relink = r.log.wait(m, |e| match e {
        SessionEvent::ProjectState(i) => Some(i.needs_relink),
        _ => None,
    });
    assert!(relink);
}

fn download_job(e: &SessionEvent, state: JobState) -> Option<sharpcut_engine::jobs::JobView> {
    match e {
        SessionEvent::Tools(ToolEvent::Jobs(views)) => views
            .iter()
            .find(|v| v.kind == JobKind::Download && v.state == state)
            .cloned(),
        _ => None,
    }
}

#[test]
fn download_first_fetches_the_file_then_opens_it_and_keeps_the_address() {
    let _secrets = secrets();
    let server = Server::http();
    let data = sample();
    server.put("/clip.mp4", data.clone());
    let r = rig();
    let url = server.url("/clip.mp4");
    let m = r.open_url_as(&url, None, true);
    let job = r.log.wait(m, |e| download_job(e, JobState::Done));
    assert_eq!(fs::read(&job.outputs[0]).unwrap(), data);
    r.log.wait(m, |e| segments(e).filter(|_| true));
    assert!(server.sent.load(Ordering::SeqCst) >= data.len() as u64);

    // Nothing more is asked of the server, whatever it does.
    server.stall.store(true, Ordering::SeqCst);
    let file = r.cut_and_save();
    let p = Project::read(&file).unwrap();
    assert_eq!(p.clips[0].path, PathBuf::from(&url));
    assert!(p.clips[0].size > 0 && p.clips[0].mtime_unix_ms > 0);
    assert!(
        !r.log.all().iter().any(|e| rejection(e).is_some()),
        "{:?}",
        r.log.all()
    );

    r.send(UiCommand::Close);
    remote::release(Path::new(&url));
    server.stall.store(false, Ordering::SeqCst);
    drop(server);
    let m = r.log.mark();
    r.send(UiCommand::OpenProject(file));
    assert_eq!(
        r.log
            .wait(m, |e| segments(e).filter(|s| !s.is_empty()))
            .len(),
        1,
        "reopened from the copy, the server being gone"
    );
}

#[test]
fn a_failed_download_is_a_failed_job_and_opens_nothing() {
    let server = Server::http();
    let r = rig();
    let m = r.open_url_as(&server.url("/nope.mp4"), None, true);
    let job = r.log.wait(m, |e| download_job(e, JobState::Failed));
    assert_eq!(job.error, Some(MessageKey::RemoteNotFound));
    assert!(!r.log.all().iter().skip(m).any(|e| segments(e).is_some()));
}

#[test]
fn a_download_that_needs_a_login_asks_for_it_and_goes_on() {
    let server = Server::http();
    server.require_login("alice", "hunter2secret");
    server.put("/locked.mp4", sample());
    let r = rig();
    let url = server.url("/locked.mp4");
    let m = r.open_url_as(&url, None, true);
    assert_eq!(r.log.wait(m, login), (PathBuf::from(&url), false));
    let m = r.open_url_as(
        &url,
        Some(Credentials::new("alice".into(), "hunter2secret".into())),
        true,
    );
    r.log.wait(m, |e| download_job(e, JobState::Done));
    r.log.wait(m, |e| segments(e).filter(|_| true));
}

#[test]
fn a_cancelled_download_opens_nothing() {
    let server = Server::http();
    server.put("/slow.mp4", sample());
    server.throttle_ms.store(200, Ordering::SeqCst);
    let r = rig();
    let m = r.open_url_as(&server.url("/slow.mp4"), None, true);
    let job = r.log.wait(m, |e| download_job(e, JobState::Running));
    r.send(UiCommand::Tools(
        sharpcut_engine::tools::ToolCommand::CancelJob(job.id),
    ));
    r.log.wait(m, |e| download_job(e, JobState::Cancelled));
    assert!(!r.log.all().iter().skip(m).any(|e| segments(e).is_some()));
}

#[test]
fn an_export_of_a_downloaded_url_reads_the_copy() {
    let _secrets = secrets();
    let server = Server::http();
    server.put("/my%20copy.mp4", sample());
    let r = rig();
    let m = r.open_url_as(&server.url("/my%20copy.mp4"), None, true);
    r.log.wait(m, |e| download_job(e, JobState::Done));
    r.log.wait(m, |e| segments(e).filter(|_| true));
    r.cut_and_save();
    server.stall.store(true, Ordering::SeqCst);
    let out = r.tmp.path().join("out");
    fs::create_dir_all(&out).unwrap();
    let m = r.log.mark();
    r.send(UiCommand::ExportStart(export_to(&out)));
    let report = r.log.wait(m, |e| match e {
        SessionEvent::ExportDone(_, r) => Some(r.clone()),
        _ => None,
    });
    assert!(report.error.is_none(), "{report:?}");
    assert!(
        report.outputs.iter().all(|o| o
            .parts
            .iter()
            .all(|(_, p)| matches!(p, PartResult::Done { .. }))),
        "{report:?}"
    );
    server.stall.store(false, Ordering::SeqCst);
}

#[test]
fn an_address_refused_before_any_server_is_asked_ends_the_wait() {
    let r = rig();
    let m = r.log.mark();
    r.send(UiCommand::OpenMedia(vec!["http://".into()]));
    r.log.wait(m, rejection);
    r.log.wait(m, |e| {
        matches!(e, SessionEvent::Opening(false)).then_some(())
    });
}

#[test]
fn a_queued_download_survives_a_reopen_of_the_open_project() {
    let _secrets = secrets();
    let server = Server::http();
    server.put("/slow.mp4", sample());
    server.throttle_ms.store(200, Ordering::SeqCst);
    let r = rig();
    let made = generate(Sample::AvH264);
    let local = made.path.clone();
    let m = r.log.mark();
    r.send(UiCommand::OpenMedia(vec![local.clone()]));
    r.log.wait(m, |e| segments(e).filter(|_| true));
    let url = server.url("/slow.mp4");
    let m = r.open_url_as(&url, None, true);
    r.log.wait(m, |e| download_job(e, JobState::Running));
    // What a decoder change does: the same clips are opened again.
    let reopen = r.log.mark();
    r.send(UiCommand::OpenMedia(vec![local]));
    r.log.wait(reopen, |e| segments(e).filter(|_| true));
    server.throttle_ms.store(0, Ordering::SeqCst);
    r.log.wait(m, |e| download_job(e, JobState::Done));
    r.log.wait(m, |e| match e {
        SessionEvent::ProjectState(i) if i.clips.iter().any(|c| c.path == Path::new(&url)) => {
            Some(())
        }
        _ => None,
    });
}

#[test]
fn a_queued_download_is_dropped_when_another_file_is_opened() {
    let _secrets = secrets();
    let server = Server::http();
    server.put("/slow.mp4", sample());
    server.throttle_ms.store(200, Ordering::SeqCst);
    let r = rig();
    let made = generate(Sample::AvH264);
    let other = generate(Sample::AvH264);
    let m = r.log.mark();
    r.send(UiCommand::OpenMedia(vec![made.path.clone()]));
    r.log.wait(m, |e| segments(e).filter(|_| true));
    let url = server.url("/slow.mp4");
    let m = r.open_url_as(&url, None, true);
    r.log.wait(m, |e| download_job(e, JobState::Running));
    let reopen = r.log.mark();
    r.send(UiCommand::OpenMedia(vec![other.path.clone()]));
    r.log.wait(reopen, |e| segments(e).filter(|_| true));
    server.throttle_ms.store(0, Ordering::SeqCst);
    r.log.wait(m, |e| download_job(e, JobState::Done));
    std::thread::sleep(Duration::from_millis(500));
    assert!(!r.log.all().iter().skip(m).any(|e| matches!(
        e,
        SessionEvent::ProjectState(i) if i.clips.iter().any(|c| c.path == Path::new(&url))
    )));
}

#[test]
fn a_queued_download_survives_files_added_to_the_open_project() {
    let _secrets = secrets();
    let server = Server::http();
    server.put("/slow.mp4", sample());
    server.throttle_ms.store(200, Ordering::SeqCst);
    let r = rig();
    let made = generate(Sample::AvH264);
    let extra = generate(Sample::AvH264);
    let m = r.log.mark();
    r.send(UiCommand::OpenMedia(vec![made.path.clone()]));
    r.log.wait(m, |e| segments(e).filter(|_| true));
    let url = server.url("/slow.mp4");
    let m = r.open_url_as(&url, None, true);
    r.log.wait(m, |e| download_job(e, JobState::Running));
    let reopen = r.log.mark();
    r.send(UiCommand::AddMedia(vec![extra.path.clone()]));
    r.log.wait(reopen, |e| segments(e).filter(|_| true));
    server.throttle_ms.store(0, Ordering::SeqCst);
    r.log.wait(m, |e| download_job(e, JobState::Done));
    r.log.wait(m, |e| match e {
        SessionEvent::ProjectState(i) if i.clips.iter().any(|c| c.path == Path::new(&url)) => {
            Some(())
        }
        _ => None,
    });
}

/// Position in the log of the first event after `mark` that matches.
fn at(log: &Log, mark: usize, pick: impl Fn(&SessionEvent) -> bool) -> usize {
    log.all()
        .iter()
        .skip(mark)
        .position(pick)
        .expect("the event was sent")
}

#[test]
fn a_server_wait_ends_after_what_it_brought_is_announced() {
    let _secrets = secrets();
    let server = Server::http();
    server.put("/clip.mp4", sample());
    let r = rig();
    let url = server.url("/clip.mp4");
    let m = r.open_url(&url, None);
    r.log.wait(m, waiting(false));
    let answered = |e: &SessionEvent| matches!(e, SessionEvent::RemoteOpening(false));
    let project = |e: &SessionEvent| matches!(e, SessionEvent::ProjectState(i) if i.clips.iter().any(|c| c.path == Path::new(&url)));
    r.log.wait(m, segments);
    assert!(at(&r.log, m, project) < at(&r.log, m, answered));

    server.put("/second.mp4", sample());
    let m = r.log.mark();
    r.send(UiCommand::OpenUrl {
        url: server.url("/second.mp4").into(),
        credentials: None,
        add: true,
        download: false,
    });
    r.log.wait(m, waiting(false));
    let appending = |e: &SessionEvent| matches!(e, SessionEvent::Appending(true));
    r.log.wait(m, |e| appending(e).then_some(()));
    assert!(at(&r.log, m, appending) < at(&r.log, m, answered));
}

#[test]
fn a_panic_in_an_answered_open_still_ends_the_wait() {
    let _secrets = secrets();
    let server = Server::http();
    server.put("/clip.mp4", sample());
    server.throttle_ms.store(200, Ordering::SeqCst);
    let r = rig();
    let panics = Arc::new(std::sync::atomic::AtomicBool::new(false));
    r.session.set_test_hooks(TestHooks {
        command_panics: Some(panics.clone()),
        ..TestHooks::default()
    });
    let m = r.open_url(&server.url("/clip.mp4"), None);
    r.log.wait(m, waiting(true));
    panics.store(true, Ordering::SeqCst);
    r.log.wait(m, |e| {
        (rejection(e) == Some(MessageKey::SessionInternalError)).then_some(())
    });
    r.log.wait(m, waiting(false));
}

/// Whoever waits for the server to be done must already know that a login is wanted.
#[test]
fn a_login_is_asked_for_before_the_wait_ends() {
    let _secrets = secrets();
    let server = Server::http();
    server.put("/ordered.mp4", sample());
    server.require_login("alice", "hunter2secret");
    let r = rig();
    let m = r.open_url(&server.url("/ordered.mp4"), None);
    r.log.wait(m, waiting(false));
    r.log.wait(m, login);
    let events = r.log.all().split_off(m);
    let asked = events.iter().position(|e| login(e).is_some());
    let done = events.iter().position(|e| waiting(false)(e).is_some());
    assert!(asked < done, "{events:?}");
}

/// A download is a job: nothing is waited for, and the window has to hear that.
#[test]
fn a_download_first_open_ends_the_wait_it_never_starts() {
    let server = Server::http();
    server.put("/fetched.mp4", sample());
    let r = rig();
    let m = r.open_url_as(&server.url("/fetched.mp4"), None, true);
    let first = r.log.wait(m, |e| match e {
        SessionEvent::RemoteOpening(on) => Some(*on),
        _ => None,
    });
    assert!(!first, "the download was waited for instead");
}
