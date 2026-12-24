//! Each tool end to end through a real Session, and the plan's Review Focus.

mod support;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::export::types::OnExists;
use sharpcut_engine::jobs::{JobId, JobState, JobView, Stage};
use sharpcut_engine::messages::MessageKey;
use sharpcut_engine::naming::DEFAULT_ROTATE_TEMPLATE;
use sharpcut_engine::session::{Session, SessionDeps, SessionEvent, UiCommand};
use sharpcut_engine::tools::*;
use sharpcut_media::export::streams::probe_streams;
use sharpcut_media::export::{Container, StreamType};
use sharpcut_media::probe;
use sharpcut_media::remote::{self, Credentials};
use sharpcut_media::transcode::{
    AudioCodec, AudioTarget, HdrMode, RateControl, Rotate, can_tone_map,
};
use sharpcut_testmedia::net::Server;
use sharpcut_testmedia::process_dir;
use sharpcut_testmedia::{
    Cont, Facts, Kind, StreamKind, ffmpeg_bin, generate, inspect, x264_or_skip, x265_or_skip,
};
use tempfile::TempDir;

const WAIT: Duration = Duration::from_secs(90);

fn ffmpeg(args: &[&str], out: &Path) {
    let done = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-y"])
        .args(args)
        .arg(out)
        .output()
        .expect("run ffmpeg");
    assert!(
        done.status.success(),
        "{}",
        String::from_utf8_lossy(&done.stderr)
    );
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn shared_dir() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| process_dir("shared"))
}

/// About 20 MB, so that a download takes several requests.
fn big() -> &'static [u8] {
    static DATA: OnceLock<Vec<u8>> = OnceLock::new();
    DATA.get_or_init(|| {
        let out = shared_dir().join("big.mp4");
        ffmpeg(
            &[
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x240:rate=30:duration=8,noise=alls=100:allf=t",
                "-f",
                "lavfi",
                "-i",
                "sine=duration=8",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-b:v",
                "20M",
                "-g",
                "30",
                "-c:a",
                "aac",
                "-movflags",
                "+faststart",
            ],
            &out,
        );
        fs::read(out).unwrap()
    })
}

/// Hours of video, so that a job is still running when it is cancelled.
fn long() -> &'static Path {
    static FILE: OnceLock<PathBuf> = OnceLock::new();
    FILE.get_or_init(|| {
        let source = generate(Kind::LongSparse, Cont::Mp4);
        let out = shared_dir().join("long.mp4");
        ffmpeg(
            &["-stream_loop", "19", "-i", s(&source.path), "-c", "copy"],
            &out,
        );
        out
    })
}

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
            assert!(!left.is_zero(), "event did not arrive");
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
    dir: TempDir,
}

fn rig() -> Rig {
    remote::set_cache(process_dir("cache"), 1 << 30);
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("out")).unwrap();
    let log = Log::default();
    let inner = log.0.clone();
    let session = Session::new(SessionDeps {
        sink: support::RecordingSink::new(),
        audio: Box::new(NullBackend::new()),
        config_dir: dir.path().join("cfg"),
        data_dir: dir.path().join("data"),
        on_event: Box::new(move |e| {
            inner.0.lock().unwrap().push(e);
            inner.1.notify_all();
        }),
    });
    Rig { session, log, dir }
}

fn job_of(e: &SessionEvent, id: JobId) -> Option<&JobView> {
    match e {
        SessionEvent::Tools(ToolEvent::Jobs(views)) => views.iter().find(|v| v.id == id),
        _ => None,
    }
}

fn ended(state: JobState) -> bool {
    matches!(
        state,
        JobState::Done | JobState::Failed | JobState::Cancelled
    )
}

impl Rig {
    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn out(&self) -> PathBuf {
        self.path("out")
    }

    /// Everything in the output folder, part files too.
    fn written(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.out())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| !n.starts_with("._"))
            .collect();
        names.sort();
        names
    }

    fn no_parts(&self) {
        for dir in [self.out(), self.dir.path().to_path_buf()] {
            for e in fs::read_dir(dir).unwrap() {
                let name = e.unwrap().file_name().to_string_lossy().into_owned();
                assert!(name.starts_with("._") || !name.ends_with(".part"), "{name}");
            }
        }
    }

    fn copy(&self, from: &Path, name: &str) -> PathBuf {
        let to = self.path(name);
        fs::copy(from, &to).unwrap();
        to
    }

    fn clip(&self, name: &str) -> PathBuf {
        self.copy(&generate(Kind::ClosedGop, Cont::Mp4).path, name)
    }

    fn send(&self, c: ToolCommand) {
        self.session.send(UiCommand::Tools(c));
    }

    fn try_inspect(&self, id: u64, path: &Path) -> Result<InputInfo, InspectError> {
        let mark = self.log.mark();
        self.send(ToolCommand::Inspect {
            id,
            path: path.to_path_buf(),
            login: None,
        });
        self.log.wait(mark, |e| match e {
            SessionEvent::Tools(ToolEvent::Inspected(n, r)) if *n == id => {
                Some(r.clone().map(|i| *i))
            }
            _ => None,
        })
    }

    fn inspect(&self, id: u64, path: &Path) -> InputInfo {
        self.try_inspect(id, path).expect("inspected")
    }

    fn preview(&self, req: ToolRequest) -> ToolPreview {
        let mark = self.log.mark();
        let want = req.request_id;
        self.send(ToolCommand::Preview(req));
        self.log.wait(mark, |e| match e {
            SessionEvent::Tools(ToolEvent::Preview(p)) if p.request_id == want => Some(p.clone()),
            _ => None,
        })
    }

    fn enqueue(&self, req: ToolRequest) -> Vec<JobId> {
        let mark = self.log.mark();
        self.send(ToolCommand::Enqueue(req));
        self.log.wait(mark, |e| match e {
            SessionEvent::Tools(ToolEvent::Enqueued(ids)) => Some(ids.clone()),
            SessionEvent::Tools(ToolEvent::Preview(p)) => panic!("blocked: {:?}", p.issues),
            _ => None,
        })
    }

    fn one(&self, req: ToolRequest) -> JobId {
        let ids = self.enqueue(req);
        assert_eq!(ids.len(), 1);
        ids[0]
    }

    fn finished(&self, id: JobId) -> JobView {
        self.log
            .wait(0, |e| job_of(e, id).filter(|v| ended(v.state)).cloned())
    }

    fn done(&self, id: JobId) -> PathBuf {
        let v = self.finished(id);
        assert_eq!(v.state, JobState::Done, "{:?}", v.error);
        assert_eq!(v.outputs.len(), 1);
        v.outputs[0].clone()
    }

    fn failed(&self, id: JobId) -> MessageKey {
        let v = self.finished(id);
        assert_eq!(v.state, JobState::Failed, "{:?}", v.outputs);
        v.error.expect("error")
    }

    /// Returns once the running job reports work in the given stage.
    fn reached(&self, id: JobId, stage: Stage) {
        self.log.wait(0, |e| {
            let v = job_of(e, id)?;
            assert!(!ended(v.state), "ended before {stage:?}: {:?}", v.error);
            v.progress
                .as_ref()
                .filter(|p| p.stage == stage && p.fraction > 0.0)
                .map(drop)
        });
    }

    fn cancel(&self, id: JobId) -> Duration {
        let at = Instant::now();
        self.send(ToolCommand::CancelJob(id));
        assert_eq!(self.finished(id).state, JobState::Cancelled);
        at.elapsed()
    }

    fn request(&self, inputs: &[u64], spec: ToolSpec, template: &str) -> ToolRequest {
        ToolRequest {
            request_id: self.log.mark() as u64 + 1,
            inputs: inputs.to_vec(),
            spec,
            dest: Destination::Folder(self.out()),
            template: template.into(),
            on_exists: OnExists::AutoNumber,
            write_log: false,
            after: sharpcut_engine::settings::AfterMode::Keep,
        }
    }
}

fn remux() -> ToolSpec {
    ToolSpec::Remux {
        container: Container::Mkv,
        drop: Default::default(),
        skip: Default::default(),
    }
}

fn options() -> TranscodeOptions {
    TranscodeOptions {
        container: Container::Mkv,
        ..Default::default()
    }
}

fn transcode() -> ToolSpec {
    ToolSpec::Transcode { options: options() }
}

fn merge(layout: TrackLayout) -> ToolSpec {
    ToolSpec::Merge {
        container: Container::Mkv,
        reencode: None,
        chapters: true,
        layout,
    }
}

fn tools() -> [ToolSpec; 3] {
    [remux(), transcode(), merge(TrackLayout::KeepAll)]
}

fn ids(spec: &ToolSpec) -> &'static [u64] {
    match spec {
        ToolSpec::Merge { .. } => &[1, 2],
        _ => &[1],
    }
}

fn frames(path: &Path) -> Facts {
    let facts = inspect(path);
    assert_eq!(facts.decode_errors, 0, "{}", path.display());
    assert!(!facts.truncated);
    facts
}

fn audio_languages(path: &Path) -> Vec<String> {
    probe_streams(path)
        .unwrap()
        .into_iter()
        .filter(|s| s.kind == StreamType::Audio)
        .map(|s| {
            s.metadata
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("language"))
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        })
        .collect()
}

#[test]
fn each_tool_runs_on_local_files() {
    if !x264_or_skip() {
        return;
    }
    let r = rig();
    for (n, name) in ["a.mp4", "b.mp4"].into_iter().enumerate() {
        r.inspect(n as u64 + 1, &r.clip(name));
    }
    for (spec, want) in tools().into_iter().zip([360, 360, 720]) {
        let req = r.request(ids(&spec), spec.clone(), "${FILENAME}-x${EXT}");
        let shown = r.preview(req.clone()).outputs;
        let out = r.done(r.one(req));
        assert_eq!(shown, std::slice::from_ref(&out));
        assert_eq!(frames(&out).frame_counters.len(), want);
    }
    r.no_parts();
}

#[test]
fn each_tool_runs_on_urls() {
    if !x264_or_skip() {
        return;
    }
    let r = rig();
    let server = Server::http();
    let data = fs::read(generate(Kind::ClosedGop, Cont::Mp4).path.clone()).unwrap();
    for (n, name) in ["/a.mp4", "/b.mp4"].into_iter().enumerate() {
        server.put(name, data.clone());
        r.inspect(n as u64 + 1, Path::new(&server.url(name)));
    }
    for (spec, want) in tools().into_iter().zip([360, 360, 720]) {
        let req = r.request(ids(&spec), spec.clone(), "${FILENAME}-x${EXT}");
        let out = r.done(r.one(req));
        assert_eq!(out.parent().unwrap(), r.out());
        assert_eq!(frames(&out).frame_counters.len(), want);
    }
    r.no_parts();
}

#[test]
fn chapters_of_a_local_and_a_url_project() {
    if !x264_or_skip() {
        return;
    }
    let server = Server::http();
    let data = fs::read(generate(Kind::ClosedGop, Cont::Mp4).path.clone()).unwrap();
    server.put("/c.mp4", data);
    for remote_source in [false, true] {
        let r = rig();
        let mark = r.log.mark();
        r.session.send(if remote_source {
            UiCommand::OpenUrl {
                url: server.url("/c.mp4").into(),
                credentials: None,
                add: false,
                download: false,
            }
        } else {
            UiCommand::OpenMedia(vec![r.clip("c.mp4")])
        });
        let opened =
            |e: &SessionEvent| matches!(e, SessionEvent::SegmentsChanged(..)).then_some(());
        r.log.wait(mark, opened);
        for (at, command) in [
            (0, UiCommand::InsertCut),
            (3000, UiCommand::SplitCut),
            (7000, UiCommand::SplitCut),
        ] {
            let mark = r.log.mark();
            r.session.send(UiCommand::Seek {
                target: support::ms(at),
                scrub: false,
            });
            r.session.send(command);
            r.log.wait(mark, opened);
        }
        let mark = r.log.mark();
        r.send(ToolCommand::Chapters(ChapterRequest {
            format: ChapterFormat::Csv,
            basis: TimeBasis::Source,
            leading: None,
            default_name: "Chapter".into(),
        }));
        let result = r.log.wait(mark, |e| match e {
            SessionEvent::Tools(ToolEvent::Chapters(c)) => Some(c.clone()),
            _ => None,
        });
        assert_eq!(result.text.lines().count(), 4, "{}", result.text);
    }
}

#[test]
fn a_local_job_cancelled_mid_run_leaves_nothing() {
    if !x264_or_skip() {
        return;
    }
    let r = rig();
    r.inspect(1, &r.copy(long(), "a.mp4"));
    r.inspect(2, &r.copy(long(), "b.mp4"));
    let stages = [Stage::Copying, Stage::Encoding, Stage::Copying];
    for (spec, stage) in tools().into_iter().zip(stages) {
        let id = r.one(r.request(ids(&spec), spec.clone(), "out${EXT}"));
        r.reached(id, stage);
        let took = r.cancel(id);
        assert!(took < Duration::from_secs(3), "{stage:?} {took:?}");
        assert_eq!(r.written(), Vec::<String>::new());
        r.no_parts();
    }
}

#[test]
fn a_url_job_cancelled_mid_download_leaves_nothing() {
    if !x264_or_skip() {
        return;
    }
    let r = rig();
    let server = Server::http();
    for spec in tools() {
        // A fresh address each time, so that nothing is cached.
        server.state.throttle_ms.store(0, Ordering::SeqCst);
        let tag = format!("{}", ids(&spec).len() + r.log.mark());
        for n in ids(&spec) {
            let name = format!("/{tag}-{n}.mp4");
            server.put(&name, big().to_vec());
            r.inspect(*n, Path::new(&server.url(&name)));
        }
        server.state.throttle_ms.store(30, Ordering::SeqCst);
        let id = r.one(r.request(ids(&spec), spec.clone(), "out${EXT}"));
        r.reached(id, Stage::Downloading);
        let took = r.cancel(id);
        assert!(took < Duration::from_secs(3), "{took:?}");
        assert_eq!(r.written(), Vec::<String>::new());
        r.no_parts();
    }
}

fn pass_dirs() -> usize {
    let prefix = format!("sharpcut-pass-{}-", std::process::id());
    fs::read_dir(std::env::temp_dir())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
        .count()
}

#[test]
fn quitting_during_a_two_pass_encode_removes_part_and_stats() {
    if !x264_or_skip() {
        return;
    }
    let r = rig();
    r.inspect(1, &r.copy(long(), "a.mp4"));
    let spec = ToolSpec::Transcode {
        options: TranscodeOptions {
            rate: RateControl::Bitrate {
                kbps: 200,
                two_pass: true,
            },
            ..options()
        },
    };
    let id = r.one(r.request(&[1], spec, "out${EXT}"));
    r.reached(id, Stage::Encoding);
    let at = Instant::now();
    let Rig { session, log, dir } = r;
    drop(session);
    assert!(at.elapsed() < Duration::from_secs(3), "{:?}", at.elapsed());
    drop(log);
    assert_eq!(fs::read_dir(dir.path().join("out")).unwrap().count(), 0);
    assert_eq!(pass_dirs(), 0);
}

/// The file is already cached; the server accepts the job's check for changes
/// and then says nothing.
fn stalled(r: &Rig, server: &Server) -> JobId {
    server.put("/s.mp4", big().to_vec());
    r.inspect(1, Path::new(&server.url("/s.mp4")));
    r.done(r.one(r.request(&[1], remux(), "out${EXT}")));
    let before = server.requests().len();
    server.state.stall.store(true, Ordering::SeqCst);
    let id = r.one(r.request(&[1], remux(), "out${EXT}"));
    let until = Instant::now() + Duration::from_secs(10);
    while server.requests().len() == before {
        assert!(Instant::now() < until, "the job asked nothing");
        std::thread::sleep(Duration::from_millis(10));
    }
    id
}

#[test]
fn cancel_of_a_stalled_url_job_is_prompt() {
    if !x264_or_skip() {
        return;
    }
    let (r, server) = (rig(), Server::http());
    let id = stalled(&r, &server);
    let took = r.cancel(id);
    assert!(took < Duration::from_secs(3), "{took:?}");
    assert_eq!(r.written(), ["out.mkv"]);
}

#[test]
fn quit_with_a_stalled_url_job_is_prompt() {
    if !x264_or_skip() {
        return;
    }
    let (r, server) = (rig(), Server::http());
    stalled(&r, &server);
    let at = Instant::now();
    drop(r.session);
    assert!(at.elapsed() < Duration::from_secs(3), "{:?}", at.elapsed());
}

/// Starts a job on a slowly served 20 MB file and returns once it downloads.
fn downloading(r: &Rig, server: &Server, spec: ToolSpec) -> JobId {
    for n in ids(&spec) {
        let name = format!("/m{n}.mp4");
        server.put(&name, big().to_vec());
        r.inspect(*n, Path::new(&server.url(&name)));
    }
    server.state.throttle_ms.store(5, Ordering::SeqCst);
    let id = r.one(r.request(ids(&spec), spec, "out${EXT}"));
    r.reached(id, Stage::Downloading);
    id
}

#[test]
fn a_file_replaced_on_the_server_mid_job_fails_it() {
    if !x264_or_skip() {
        return;
    }
    for spec in tools() {
        let (r, server) = (rig(), Server::http());
        let id = downloading(&r, &server, spec);
        server.put("/m1.mp4", big().to_vec());
        r.failed(id);
        assert_eq!(r.written(), Vec::<String>::new());
    }
}

#[test]
fn a_file_replaced_while_the_job_waits_fails_it() {
    if !x264_or_skip() {
        return;
    }
    let (r, server) = (rig(), Server::http());
    r.inspect(2, &r.clip("local.mp4"));
    let ahead = downloading(&r, &server, remux());
    server.put("/w.mp4", big().to_vec());
    r.inspect(3, Path::new(&server.url("/w.mp4")));
    let waiting = r.one(r.request(&[3], remux(), "w${EXT}"));
    server.put("/w.mp4", big().to_vec());
    r.done(ahead);
    let key = r.failed(waiting);
    assert!(
        matches!(
            key,
            MessageKey::ToolInputChanged { .. } | MessageKey::RemoteChanged
        ),
        "{key:?}"
    );
    assert_eq!(r.written(), ["out.mkv"]);
}

#[test]
fn a_server_that_goes_away_mid_job_fails_it() {
    if !x264_or_skip() {
        return;
    }
    let (r, server) = (rig(), Server::http());
    let id = downloading(&r, &server, remux());
    drop(server);
    r.failed(id);
    assert_eq!(r.written(), Vec::<String>::new());
}

#[test]
fn a_login_lost_mid_job_fails_it_without_showing_the_password() {
    if !x264_or_skip() {
        return;
    }
    let (r, server) = (rig(), Server::http());
    server.require_login("bob", "s3cret");
    server.put("/l.mp4", big().to_vec());
    let url = PathBuf::from(server.url("/l.mp4"));
    let mark = r.log.mark();
    r.send(ToolCommand::Inspect {
        id: 1,
        path: url,
        login: Some(Credentials {
            user: "bob".into(),
            password: "s3cret".into(),
        }),
    });
    r.log.wait(mark, |e| match e {
        SessionEvent::Tools(ToolEvent::Inspected(1, result)) => {
            assert!(result.is_ok(), "{result:?}");
            Some(())
        }
        _ => None,
    });
    server.state.throttle_ms.store(5, Ordering::SeqCst);
    let id = r.one(r.request(&[1], remux(), "out${EXT}"));
    r.reached(id, Stage::Downloading);
    server.require_login("bob", "changed");
    r.failed(id);
    assert_eq!(r.written(), Vec::<String>::new());
    for e in r.log.all() {
        if let SessionEvent::Tools(ToolEvent::Jobs(views)) = e {
            assert!(!format!("{views:?}").contains("s3cret"));
        }
    }
}

#[test]
fn closing_the_project_leaves_the_job_reading_its_url() {
    if !x264_or_skip() {
        return;
    }
    let (r, server) = (rig(), Server::http());
    server.put("/p.mp4", big().to_vec());
    let url = PathBuf::from(server.url("/p.mp4"));
    // Slow from the start, so that the job still has to download.
    server.state.throttle_ms.store(5, Ordering::SeqCst);
    let mark = r.log.mark();
    r.session.send(UiCommand::OpenUrl {
        url: url.clone(),
        credentials: None,
        add: false,
        download: false,
    });
    r.log.wait(mark, |e| {
        matches!(e, SessionEvent::SegmentsChanged(..)).then_some(())
    });
    r.inspect(1, &url);
    let id = r.one(r.request(&[1], remux(), "out${EXT}"));
    r.reached(id, Stage::Downloading);
    r.session.send(UiCommand::Close);
    r.send(ToolCommand::Forget(1));
    let out = r.done(id);
    let video = frames(&out);
    assert_eq!(video.frame_counters.len(), 240);
    let until = Instant::now() + Duration::from_secs(5);
    while remote::source(&url).is_some() {
        assert!(Instant::now() < until, "the source stays open");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn four_queued_jobs_one_failing() {
    if !x264_or_skip() {
        return;
    }
    let (r, server) = (rig(), Server::http());
    let first = downloading(&r, &server, remux());
    let mut jobs = vec![first];
    for n in 2..5 {
        r.inspect(n, &r.clip(&format!("q{n}.mp4")));
        jobs.push(r.one(r.request(&[n], remux(), "${FILENAME}${EXT}")));
    }
    fs::write(r.path("q3.mp4"), b"replaced").unwrap();
    let states: Vec<JobState> = jobs.iter().map(|id| r.finished(*id).state).collect();
    assert_eq!(
        states,
        [
            JobState::Done,
            JobState::Done,
            JobState::Failed,
            JobState::Done
        ]
    );
    assert_eq!(r.written(), ["out.mkv", "q2.mkv", "q4.mkv"]);
    for e in r.log.all() {
        if let SessionEvent::Tools(ToolEvent::Jobs(views)) = e {
            let running = views.iter().filter(|v| v.state == JobState::Running);
            assert!(running.count() <= 1);
        }
    }
}

/// Two seconds of video with a sine per language.
fn tracks(r: &Rig, name: &str, languages: &[&str]) -> PathBuf {
    let video = generate(Kind::ClosedGop, Cont::Mp4);
    let out = r.path(name);
    let mut a: Vec<String> = ["-i", s(&video.path)].map(String::from).into();
    for n in 0..languages.len() {
        a.extend(["-f", "lavfi", "-i"].map(String::from));
        a.push(format!("sine=frequency={}:duration=2", 440 * (n + 1)));
    }
    a.extend(
        [
            "-map",
            "0:v",
            "-c:v",
            "copy",
            "-frames:v",
            "60",
            "-c:a",
            "aac",
        ]
        .map(String::from),
    );
    for (n, language) in languages.iter().enumerate() {
        a.extend(["-map".into(), format!("{}:a", n + 1)]);
        a.extend([format!("-metadata:s:a:{n}"), format!("language={language}")]);
    }
    ffmpeg(&a.iter().map(String::as_str).collect::<Vec<_>>(), &out);
    out
}

#[test]
fn merge_writes_each_track_layout() {
    if !x264_or_skip() {
        return;
    }
    let r = rig();
    r.inspect(1, &tracks(&r, "a.mkv", &["eng", "pol"]));
    r.inspect(2, &tracks(&r, "b.mkv", &["eng", "ger"]));
    let custom = TrackLayout::Custom(vec![OutputTrack {
        kind: StreamType::Audio,
        sources: BTreeMap::from([(1, 2), (2, 2)]),
    }]);
    let cases = [
        (TrackLayout::Follow(1), vec!["eng", "pol"]),
        (TrackLayout::KeepAll, vec!["eng", "pol", "ger"]),
        (custom, vec!["pol"]),
    ];
    for (layout, want) in cases {
        let out = r.done(r.one(r.request(&[1, 2], merge(layout), "m${EXT}")));
        assert_eq!(audio_languages(&out), want);
        assert_eq!(frames(&out).frame_counters.len(), 120);
    }
    r.no_parts();
}

#[test]
fn merge_following_the_second_file_keeps_its_languages() {
    if !x264_or_skip() {
        return;
    }
    let r = rig();
    r.inspect(1, &tracks(&r, "a.mkv", &["eng", "pol"]));
    r.inspect(2, &tracks(&r, "b.mkv", &["eng", "ger"]));
    let reencode = ToolSpec::Merge {
        container: Container::Mkv,
        reencode: Some(TranscodeOptions {
            audio: AudioTarget::Encode {
                codec: AudioCodec::Aac,
                kbps: 128,
                channels: None,
                sample_rate: None,
            },
            ..options()
        }),
        chapters: true,
        layout: TrackLayout::Follow(2),
    };
    for spec in [merge(TrackLayout::Follow(2)), reencode] {
        let preview = r.preview(r.request(&[1, 2], spec.clone(), "m${EXT}"));
        let shown: Vec<_> = preview
            .tracks
            .iter()
            .map(|t| t.language.as_deref())
            .collect();
        assert_eq!(shown, [Some("eng"), Some("ger")]);
        let out = r.done(r.one(r.request(&[1, 2], spec, "m${EXT}")));
        assert_eq!(audio_languages(&out), ["eng", "ger"]);
    }
}

#[test]
fn overwrite_never_reaches_a_queued_input_or_the_open_project() {
    if !x264_or_skip() {
        return;
    }
    let (r, server) = (rig(), Server::http());
    let ahead = downloading(&r, &server, remux());
    // Both sit in the output folder, so that a job can be aimed at them.
    let queued = r.clip("out/queued.mkv");
    let open = r.clip("out/open.mkv");
    let mark = r.log.mark();
    r.session.send(UiCommand::OpenMedia(vec![open.clone()]));
    r.log.wait(mark, |e| {
        matches!(e, SessionEvent::SegmentsChanged(..)).then_some(())
    });
    let before = [fs::read(&queued).unwrap(), fs::read(&open).unwrap()];
    r.inspect(2, &r.clip("a.mp4"));
    r.inspect(3, &queued);
    let mut at_open = r.request(&[2], remux(), "open${EXT}");
    at_open.on_exists = OnExists::Overwrite;
    let preview = r.preview(at_open);
    assert!(
        preview
            .issues
            .iter()
            .any(|i| i.blocks && matches!(i.message, MessageKey::ToolOutputIsSource { .. })),
        "{:?}",
        preview.issues
    );
    let mut aimed = r.request(&[2], remux(), "queued${EXT}");
    aimed.on_exists = OnExists::Overwrite;
    let aimed = r.one(aimed);
    let mut reader = r.request(&[3], remux(), "read${EXT}");
    reader.on_exists = OnExists::Overwrite;
    let reader = r.one(reader);
    r.done(ahead);
    assert!(matches!(
        r.failed(aimed),
        MessageKey::ToolOutputIsSource { .. }
    ));
    r.done(reader);
    assert_eq!(
        [fs::read(&queued).unwrap(), fs::read(&open).unwrap()],
        before
    );
    r.no_parts();
}

#[test]
fn a_name_differing_only_in_case_is_the_source() {
    if !x264_or_skip() {
        return;
    }
    let r = rig();
    let source = r.copy(&generate(Kind::ClosedGop, Cont::Mkv).path, "case.mkv");
    // Only where the volume folds case.
    if !r.path("CASE.mkv").exists() {
        return;
    }
    r.inspect(1, &source);
    let mut req = r.request(&[1], remux(), "CASE${EXT}");
    req.dest = Destination::NextToSource;
    req.on_exists = OnExists::Overwrite;
    let preview = r.preview(req);
    assert!(
        preview
            .issues
            .iter()
            .any(|i| i.blocks && matches!(i.message, MessageKey::ToolOutputIsSource { .. }))
    );
}

#[test]
fn two_jobs_planning_one_name_both_keep_their_output() {
    if !x264_or_skip() {
        return;
    }
    for on_exists in [OnExists::AutoNumber, OnExists::Overwrite] {
        let (r, server) = (rig(), Server::http());
        let ahead = downloading(&r, &server, remux());
        let jobs: Vec<JobId> = (2..4)
            .map(|n| {
                r.inspect(n, &r.clip(&format!("{n}.mp4")));
                let mut req = r.request(&[n], remux(), "same${EXT}");
                req.on_exists = on_exists;
                r.one(req)
            })
            .collect();
        r.done(ahead);
        let outputs: Vec<PathBuf> = jobs.into_iter().map(|id| r.done(id)).collect();
        assert_ne!(outputs[0], outputs[1], "{on_exists:?}");
        assert_eq!(r.written().len(), 3);
    }
}

#[test]
fn a_url_dialog_reads_only_the_headers() {
    if !x264_or_skip() {
        return;
    }
    let (r, server) = (rig(), Server::http());
    for n in 1..3 {
        let name = format!("/h{n}.mp4");
        server.put(&name, big().to_vec());
        r.inspect(n, Path::new(&server.url(&name)));
    }
    // Slow enough that reading everything would show.
    server.state.throttle_ms.store(5, Ordering::SeqCst);
    for spec in tools() {
        r.preview(r.request(ids(&spec), spec.clone(), "out${EXT}"));
    }
    let sent = server.state.sent.load(Ordering::SeqCst);
    assert!(sent < big().len() as u64, "{sent} bytes for two dialogs");
}

/// An HDR10 file, with a turned copy as a phone would tag it.
fn hdr(r: &Rig) -> [PathBuf; 2] {
    let flat = r.copy(&generate(Kind::Hdr10Hevc10, Cont::Mp4).path, "hdr.mp4");
    let turned = r.path("turned.mp4");
    ffmpeg(
        &["-display_rotation", "90", "-i", s(&flat), "-c", "copy"],
        &turned,
    );
    [flat, turned]
}

#[test]
fn hdr_is_tone_mapped_or_blocked() {
    if !x264_or_skip() || !x265_or_skip() {
        return;
    }
    let r = rig();
    let [flat, turned] = hdr(&r);
    r.inspect(1, &flat);
    r.inspect(2, &turned);
    let spec = ToolSpec::Transcode {
        options: TranscodeOptions {
            hdr: HdrMode::ToneMap,
            ..options()
        },
    };
    if !can_tone_map() {
        let preview = r.preview(r.request(&[1], spec, "sdr${EXT}"));
        assert!(
            preview
                .issues
                .iter()
                .any(|i| i.blocks && i.message == MessageKey::ToolToneMapUnavailable)
        );
        return;
    }
    let jobs = r.enqueue(r.request(&[1, 2], spec, "${FILENAME}-sdr${EXT}"));
    let shapes: Vec<(u32, u32)> = jobs
        .into_iter()
        .map(|id| {
            let out = r.done(id);
            let facts = frames(&out);
            assert!(facts.hdr.is_none(), "{:?}", facts.hdr);
            let v = facts
                .streams
                .iter()
                .find(|s| s.kind == StreamKind::Video)
                .unwrap();
            (v.width, v.height)
        })
        .collect();
    assert_eq!(shapes[0], (shapes[1].1, shapes[1].0));
}

#[test]
fn matching_merge_of_hdr_and_sdr_tone_maps_or_blocks() {
    if !x264_or_skip() || !x265_or_skip() {
        return;
    }
    let r = rig();
    r.inspect(1, &r.clip("sdr.mp4"));
    r.inspect(2, &hdr(&r)[0]);
    let spec = ToolSpec::Merge {
        container: Container::Mkv,
        reencode: Some(TranscodeOptions {
            hdr: HdrMode::ToneMap,
            audio: AudioTarget::Encode {
                codec: AudioCodec::Aac,
                kbps: 128,
                channels: None,
                sample_rate: None,
            },
            ..options()
        }),
        chapters: true,
        layout: TrackLayout::Follow(1),
    };
    let req = r.request(&[1, 2], spec, "m${EXT}");
    if !can_tone_map() {
        let preview = r.preview(req);
        assert!(
            preview
                .issues
                .iter()
                .any(|i| i.blocks && i.message == MessageKey::ToolToneMapUnavailable)
        );
        return;
    }
    let out = r.done(r.one(req));
    let facts = frames(&out);
    assert!(facts.hdr.is_none(), "{:?}", facts.hdr);
    let source = frames(&r.path("sdr.mp4")).frame_counters.len();
    let other = frames(&r.path("hdr.mp4")).frame_counters.len();
    assert!(facts.frame_counters.len().abs_diff(source + other) <= 2);
}

#[test]
fn a_transform_copies_what_it_can_and_encodes_the_rest() {
    if !x264_or_skip() {
        return;
    }
    let r = rig();
    r.inspect(1, &r.clip("a.mp4"));
    r.inspect(
        2,
        &r.copy(&generate(Kind::ClosedGop, Cont::Ts).path, "b.ts"),
    );
    let spec = ToolSpec::Transform {
        change: Change::Rotate(Rotate::Quarter),
        method: Method::Lossless,
        quality: 70,
    };
    let req = r.request(&[1, 2], spec, DEFAULT_ROTATE_TEMPLATE);
    let preview = r.preview(req.clone());
    let reencoded: Vec<bool> = preview.transforms.iter().map(|t| t.reencoded).collect();
    assert_eq!(reencoded, [false, true]);
    let ids = r.enqueue(req);
    assert_eq!(ids.len(), 2);
    for (id, turned) in ids.into_iter().zip([90, 0]) {
        let v = probe(&r.done(id)).unwrap().video.unwrap();
        assert_eq!(v.rotation, turned);
        assert_eq!(v.width > v.height, turned == 90);
    }
    assert_eq!(r.written(), ["a-rotated.mp4", "b-rotated.ts"]);
    r.no_parts();
}
