#[path = "support/gate.rs"]
mod gate;
#[path = "../../sharpcut-media/tests/support/mod.rs"]
mod samples;
mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::sleep;
use std::time::{Duration, Instant};

use samples::{Generated, Sample, generate};
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::import::ImportNotice;
use sharpcut_engine::messages::MessageKey;
use sharpcut_engine::player::Event;
use sharpcut_engine::project::{EndSpec, MediaRef, Project, SegmentData, ViewState};
use sharpcut_engine::session::{Session, SessionDeps, SessionEvent, TestHooks, UiCommand};
use sharpcut_engine::settings::{Settings, settings_path};
use sharpcut_engine::store::{MediaIdentity, ProjectStore, Staleness};
use sharpcut_engine::{ClipId, SegmentId};
use sharpcut_testmedia::{Cont, Kind};
use support::{RecordingSink, ms};
use tempfile::TempDir;

const WAIT: Duration = Duration::from_secs(15);

#[derive(Clone, Default)]
struct SessionLog {
    inner: Arc<(Mutex<Vec<SessionEvent>>, Condvar)>,
}

impl SessionLog {
    fn callback(&self) -> Box<dyn Fn(SessionEvent) + Send + Sync> {
        let inner = self.inner.clone();
        Box::new(move |e| {
            inner.0.lock().unwrap().push(e);
            inner.1.notify_all();
        })
    }

    fn all(&self) -> Vec<SessionEvent> {
        self.inner.0.lock().unwrap().clone()
    }

    fn mark(&self) -> usize {
        self.inner.0.lock().unwrap().len()
    }

    fn wait_after(&self, mark: usize, n: usize, pred: impl Fn(&SessionEvent) -> bool) -> bool {
        let deadline = Instant::now() + WAIT;
        let mut g = self.inner.0.lock().unwrap();
        loop {
            if g.iter().skip(mark).filter(|e| pred(e)).count() >= n {
                return true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            g = self.inner.1.wait_timeout(g, left).unwrap().0;
        }
    }

    fn after(&self, mark: usize) -> Vec<SessionEvent> {
        self.all().into_iter().skip(mark).collect()
    }
}

fn is_segments(e: &SessionEvent) -> bool {
    matches!(e, SessionEvent::SegmentsChanged(..))
}

fn is_markers(e: &SessionEvent) -> bool {
    matches!(e, SessionEvent::MarkersChanged(_))
}

fn is_opened(e: &SessionEvent) -> bool {
    matches!(e, SessionEvent::Player(Event::Opened(_)))
}

fn rejected(e: &SessionEvent) -> Option<MessageKey> {
    match e {
        SessionEvent::Rejected(k) => Some(k.clone()),
        _ => None,
    }
}

fn segments_of(e: &SessionEvent) -> Option<Vec<sharpcut_engine::Segment>> {
    match e {
        SessionEvent::SegmentsChanged(s, _) => Some(s.clone()),
        _ => None,
    }
}

struct Rig {
    session: Session,
    log: SessionLog,
    sink: Arc<RecordingSink>,
    data: PathBuf,
}

fn rig_in(cfg: &Path, data: &Path) -> Rig {
    let settings = settings_path(cfg);
    if !settings.exists() {
        fs::create_dir_all(cfg).unwrap();
        Settings {
            autosave_project: false,
            select_cut_under_playhead: false,
            ..Settings::default()
        }
        .save(&settings)
        .unwrap();
    }
    rig_raw(cfg, data)
}

fn rig_raw(cfg: &Path, data: &Path) -> Rig {
    let sink = RecordingSink::new();
    let log = SessionLog::default();
    let session = Session::new(SessionDeps {
        sink: sink.clone(),
        audio: Box::new(NullBackend::new()),
        config_dir: cfg.to_path_buf(),
        data_dir: data.to_path_buf(),
        on_event: log.callback(),
    });
    sink.attach(session.clock());
    Rig {
        session,
        log,
        sink,
        data: data.to_path_buf(),
    }
}

struct Dirs {
    _tmp: TempDir,
    cfg: PathBuf,
    data: PathBuf,
}

fn dirs() -> Dirs {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = tmp.path().join("cfg");
    let data = tmp.path().join("data");
    fs::create_dir_all(&data).unwrap();
    Dirs {
        _tmp: tmp,
        cfg,
        data,
    }
}

impl Rig {
    fn send(&self, c: UiCommand) {
        self.session.send(c);
    }

    fn open(&self, media: &Path) {
        let m = self.log.mark();
        self.send(UiCommand::OpenMedia(vec![media.to_path_buf()]));
        assert!(
            self.log.wait_after(m, 1, is_markers),
            "no MarkersChanged after open"
        );
    }

    fn at(&self, t_ms: i64) {
        self.send(UiCommand::Seek {
            target: ms(t_ms),
            scrub: false,
        });
    }

    fn edit_ok(&self, c: UiCommand) -> Vec<sharpcut_engine::Segment> {
        let m = self.log.mark();
        self.send(c);
        assert!(self.log.wait_after(m, 1, is_segments), "edit not applied");
        assert!(
            self.log
                .wait_after(m, 1, |e| matches!(e, SessionEvent::UndoState { .. })),
            "undo state missing"
        );
        assert!(self.log.wait_after(m, 1, is_markers), "markers missing");
        self.log
            .after(m)
            .iter()
            .filter_map(segments_of)
            .next_back()
            .unwrap()
    }

    fn implicit(&self, media: &Path) -> PathBuf {
        ProjectStore::new(self.data.clone()).implicit_path(&[MediaIdentity::of(media).unwrap()])
    }
}

fn wait_project(path: &Path, pred: impl Fn(&Project) -> bool) -> Project {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Ok(p) = Project::read(path)
            && pred(&p)
        {
            return p;
        }
        assert!(Instant::now() < deadline, "project never reached state");
        sleep(Duration::from_millis(20));
    }
}

fn cut_1_to_2(r: &Rig) {
    r.at(1000);
    r.edit_ok(UiCommand::InsertCut);
    r.at(2000);
    let segs = r.edit_ok(UiCommand::SetEnd);
    assert_eq!(segs[0].start, ms(1000));
    assert_eq!(segs[0].end, Some(ms(2000)));
}

#[test]
fn open_emits_opened_then_empty_segments() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&s.path);
    let events = r.log.all();
    let opened = events.iter().position(is_opened).unwrap();
    let segs = events.iter().position(is_segments).unwrap();
    assert!(opened < segs);
    assert!(segments_of(&events[segs]).unwrap().is_empty());
}

#[test]
fn edits_autosave_and_reopen_restores() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&s.path);
    cut_1_to_2(&r);
    let p = wait_project(&r.implicit(&s.path), |p| {
        p.segments.len() == 1 && p.segments[0].end != EndSpec::Open
    });
    assert_eq!(p.segments[0].start, ms(1000));
    assert_eq!(p.segments[0].end, EndSpec::At(ms(2000)));
    r.send(UiCommand::Close);
    let m = r.log.mark();
    r.send(UiCommand::OpenMedia(vec![s.path.clone()]));
    assert!(
        r.log
            .wait_after(m, 1, |e| { segments_of(e).is_some_and(|s| s.len() == 1) })
    );
}

#[test]
fn closing_saves_the_project_and_reports_the_empty_state() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&s.path);
    cut_1_to_2(&r);
    let m = r.log.mark();
    r.send(UiCommand::Close);
    let empty = |e: &SessionEvent| matches!(e, SessionEvent::ProjectState(i) if i.clips.is_empty() && i.explicit_path.is_none());
    assert!(r.log.wait_after(m, 1, empty));
    assert!(
        r.log
            .wait_after(m, 1, |e| segments_of(e).is_some_and(|s| s.is_empty()))
    );
    let saved = wait_project(&r.implicit(&s.path), |p| p.segments.len() == 1);
    assert_eq!(saved.segments[0].end, EndSpec::At(ms(2000)));
    r.send(UiCommand::Close);
    r.open(&s.path);
}

#[test]
fn undo_redo_round_trip_and_flags() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&s.path);
    let flags = |r: &Rig| {
        r.log
            .all()
            .iter()
            .filter_map(|e| match e {
                SessionEvent::UndoState { can_undo, can_redo } => Some((*can_undo, *can_redo)),
                _ => None,
            })
            .next_back()
    };
    r.at(1000);
    r.edit_ok(UiCommand::InsertCut);
    assert_eq!(flags(&r), Some((true, false)));
    let segs = r.edit_ok(UiCommand::Undo);
    assert!(segs.is_empty());
    assert_eq!(flags(&r), Some((false, true)));
    let segs = r.edit_ok(UiCommand::Redo);
    assert_eq!(segs.len(), 1);
    assert_eq!(flags(&r), Some((true, false)));
}

#[test]
fn typed_start_past_the_end_starts_a_new_open_cut_in_one_step() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&s.path);
    cut_1_to_2(&r);
    let segs = r.edit_ok(UiCommand::SetStartAt(ms(3000)));
    assert_eq!(segs.len(), 2);
    assert_eq!((segs[1].start, segs[1].end), (ms(3000), None));
    let segs = r.edit_ok(UiCommand::Undo);
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].end, Some(ms(2000)));
}

#[test]
fn split_cut_autosaves_and_rejects_on_an_edge() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&s.path);
    cut_1_to_2(&r);
    let m = r.log.mark();
    r.send(UiCommand::SplitCut);
    assert!(r.log.wait_after(m, 1, |e| {
        rejected(e) == Some(MessageKey::EditSplitOutside)
    }));
    r.at(1520);
    let segs = r.edit_ok(UiCommand::SplitCut);
    assert_eq!(segs.len(), 2);
    assert_eq!(segs[0].end, Some(segs[1].start));
    wait_project(&r.implicit(&s.path), |p| p.segments.len() == 2);
}

#[test]
fn insert_cut_while_last_segment_open_is_rejected() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let id = MediaIdentity::of(&s.path).unwrap();
    let project = Project {
        format_version: 1,
        clips: vec![MediaRef {
            id: ClipId(0),
            path: id.path,
            size: id.size,
            mtime_unix_ms: id.mtime_unix_ms,
            duration: None,
        }],
        segments: vec![SegmentData {
            clip: ClipId(0),
            start: ms(1000),
            end: EndSpec::Open,
            name: String::new(),
            color: (1, 2, 3),
        }],
        audio_track: None,
        view: ViewState::default(),
        markers: Vec::new(),
        detections: Vec::new(),
        working_folder: None,
    };
    let file = d.data.join("open.sharpcut");
    project.write(&file).unwrap();
    let r = rig_in(&d.cfg, &d.data);
    let m = r.log.mark();
    r.send(UiCommand::OpenProject(file));
    assert!(
        r.log
            .wait_after(m, 1, |e| segments_of(e).is_some_and(|s| s.len() == 1))
    );
    r.at(2000);
    let m = r.log.mark();
    r.send(UiCommand::InsertCut);
    assert!(r.log.wait_after(m, 1, |e| rejected(e).is_some()));
    sleep(Duration::from_millis(100));
    let ev = r.log.after(m);
    assert_eq!(
        ev.iter().filter_map(rejected).collect::<Vec<_>>(),
        vec![MessageKey::EditLastSegmentOpen]
    );
    assert!(!ev.iter().any(is_segments));
}

#[test]
fn edit_with_nothing_open_is_rejected() {
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    let m = r.log.mark();
    r.send(UiCommand::InsertCut);
    assert!(
        r.log
            .wait_after(m, 1, |e| { rejected(e) == Some(MessageKey::EditNoVideo) })
    );
}

fn grow(path: &Path) {
    use std::io::Write;
    let mut f = fs::OpenOptions::new().append(true).open(path).unwrap();
    f.write_all(&[0, 0, 0, 8, b'f', b'r', b'e', b'e']).unwrap();
}

#[test]
fn changed_media_is_reported_stale() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&s.path);
    let proj = d.data.join("saved.sharpcut");
    r.send(UiCommand::SaveAs(proj.clone()));
    wait_project(&proj, |_| true);
    r.send(UiCommand::Close);
    grow(&s.path);
    let m = r.log.mark();
    r.send(UiCommand::OpenProject(proj));
    let stale = |e: &SessionEvent| matches!(e, SessionEvent::Stale(v) if !v.is_empty());
    assert!(r.log.wait_after(m, 1, stale));
    let got = r.log.after(m).into_iter().find(stale).unwrap();
    let SessionEvent::Stale(v) = got else {
        unreachable!()
    };
    assert_eq!(v, vec![(ClipId(0), Staleness::MediaChanged)]);
}

#[test]
fn save_as_and_open_project_restore_everything() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&s.path);
    cut_1_to_2(&r);
    r.at(2400);
    let before = r.edit_ok(UiCommand::InsertCut);
    let id = before[1].id;
    let before = r.edit_ok(UiCommand::Rename {
        id,
        name: "ending".into(),
    });
    let proj = d.data.join("saved.sharpcut");
    let m = r.log.mark();
    r.send(UiCommand::SaveAs(proj.clone()));
    assert!(r.log.wait_after(
        m,
        1,
        |e| matches!(e, SessionEvent::Recents(v) if !v.is_empty())
    ));
    let saved = Project::read(&proj).unwrap();
    assert_eq!(saved.segments.len(), 2);
    assert!(!proj.starts_with(s.path.parent().unwrap()));
    r.send(UiCommand::Close);
    let m = r.log.mark();
    r.send(UiCommand::OpenProject(proj));
    assert!(
        r.log
            .wait_after(m, 1, |e| segments_of(e).is_some_and(|s| !s.is_empty()))
    );
    let after = r
        .log
        .after(m)
        .iter()
        .filter_map(segments_of)
        .find(|s| !s.is_empty())
        .unwrap();
    let key = |v: &Vec<sharpcut_engine::Segment>| {
        v.iter()
            .map(|s| (s.clip, s.start, s.end, s.name.clone(), s.color))
            .collect::<Vec<_>>()
    };
    assert_eq!(key(&after), key(&before));
}

fn write_v1(dir: &Path, media: &str) -> PathBuf {
    let template = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v1_basic.json"),
    )
    .unwrap();
    let json = template.replace("clip.mp4", &media.replace('\\', "\\\\"));
    let p = dir.join("old.json");
    fs::write(&p, json).unwrap();
    p
}

#[test]
fn v1_project_converts_beside_itself() {
    let s: Generated = generate(Sample::AvH264);
    let d = dirs();
    let v1dir = tempfile::tempdir().unwrap();
    let v1 = write_v1(v1dir.path(), &s.path.to_string_lossy());
    let r = rig_in(&d.cfg, &d.data);
    let m = r.log.mark();
    r.send(UiCommand::OpenProject(v1));
    assert!(r.log.wait_after(m, 1, |e| matches!(
        e,
        SessionEvent::ImportNotices(n) if n.contains(&ImportNotice::SegmentDropped { index: 1 })
    )));
    assert!(r.log.wait_after(m, 1, is_segments));
    assert!(!v1dir.path().join("old.sharpcut").exists());
    let stale = r
        .log
        .after(m)
        .into_iter()
        .any(|e| matches!(e, SessionEvent::Stale(v) if !v.is_empty()));
    assert!(!stale, "freshly converted project must not be stale");
    let SessionEvent::SegmentsChanged(segs, _) =
        r.log.after(m).into_iter().find(is_segments).unwrap()
    else {
        unreachable!()
    };
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].name, "intro");
}

#[test]
fn opening_a_v1_project_again_reuses_its_conversion() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let v1dir = tempfile::tempdir().unwrap();
    let v1 = write_v1(v1dir.path(), &s.path.to_string_lossy());
    let r = rig_in(&d.cfg, &d.data);
    for _ in 0..2 {
        let m = r.log.mark();
        r.send(UiCommand::OpenProject(v1.clone()));
        assert!(r.log.wait_after(m, 1, is_markers));
        r.send(UiCommand::Save);
        wait_project(&v1dir.path().join("old.sharpcut"), |p| {
            p.segments.len() == 1
        });
        close(&r);
    }
    assert_eq!(listing(v1dir.path()), ["old.json", "old.sharpcut"]);
}

#[test]
fn v1_project_with_missing_media_waits_for_relink() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let v1dir = tempfile::tempdir().unwrap();
    let v1 = v1dir.path().join("tail.json");
    fs::write(
        &v1,
        r#"{"cutSegments":[{"start":1.0,"name":"tail"}],"mediaFileName":"/nonexistent/clip.mp4"}"#,
    )
    .unwrap();
    let r = rig_in(&d.cfg, &d.data);
    let m = r.log.mark();
    r.send(UiCommand::OpenProject(v1));
    assert!(r.log.wait_after(m, 1, |e| matches!(
        e,
        SessionEvent::Stale(v) if v == &vec![(ClipId(0), Staleness::MediaMissing)]
    )));
    assert!(r.log.after(m).iter().any(|e| matches!(
        e,
        SessionEvent::ImportNotices(n) if n.contains(&ImportNotice::MediaMissing)
    )));
    assert!(!r.log.after(m).iter().any(is_opened));
    let m = r.log.mark();
    r.send(UiCommand::Relink {
        clip: ClipId(0),
        path: s.path.clone(),
    });
    assert!(
        r.log
            .wait_after(m, 1, |e| segments_of(e).is_some_and(|s| s.len() == 1))
    );
    let segs = r
        .log
        .after(m)
        .iter()
        .filter_map(segments_of)
        .find(|s| s.len() == 1)
        .unwrap();
    assert_eq!(segs[0].name, "tail");
    assert!(segs[0].end.is_some_and(|e| e > ms(2500)));
    assert!(
        r.log
            .after(m)
            .iter()
            .any(|e| matches!(e, SessionEvent::Stale(v) if v.is_empty()))
    );
}

#[test]
fn rapid_edits_keep_project_parseable() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&s.path);
    let path = r.implicit(&s.path);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let reader = {
        let (path, stop) = (path.clone(), stop.clone());
        std::thread::spawn(move || {
            let mut reads = 0;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                if let Ok(text) = fs::read_to_string(&path) {
                    Project::from_ron(&text).expect("torn project file");
                    reads += 1;
                }
            }
            reads
        })
    };
    for i in 0..100i64 {
        r.at((i % 70) * 40);
        r.send(UiCommand::InsertCut);
        r.at((i % 70) * 40 + 20);
        r.send(UiCommand::SetEnd);
        if i % 7 == 0 {
            sleep(Duration::from_millis(350));
        }
    }
    sleep(Duration::from_millis(800));
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(reader.join().unwrap() > 0);
    let latest = || r.log.all().iter().filter_map(segments_of).next_back();
    wait_project(&path, |p| {
        latest().is_some_and(|l| p.segments.len() == l.len())
    });
}

fn listing(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

#[test]
fn nothing_is_written_to_the_media_directory() {
    let s = generate(Sample::AvH264);
    let dir = s.path.parent().unwrap().to_path_buf();
    let before = listing(&dir);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&s.path);
    cut_1_to_2(&r);
    wait_project(&r.implicit(&s.path), |p| p.segments.len() == 1);
    let proj = d.data.join("x.sharpcut");
    r.send(UiCommand::SaveAs(proj.clone()));
    wait_project(&proj, |_| true);
    r.send(UiCommand::Close);
    drop(r);
    assert_eq!(listing(&dir), before);
}

#[test]
fn settings_save_creates_config_dir_and_reloads() {
    let d = dirs();
    assert!(!d.cfg.exists());
    let r = rig_in(&d.cfg, &d.data);
    let m = r.log.mark();
    let new = Settings {
        segments_collapsed: true,
        timeline_collapsed: true,
        ..Settings::default()
    };
    r.send(UiCommand::UpdateSettings(new.clone()));
    assert!(r.log.wait_after(
        m,
        1,
        |e| matches!(e, SessionEvent::SettingsChanged(s) if *s == new)
    ));
    assert_eq!(Settings::load(&settings_path(&d.cfg)), new);
    drop(r);
    let r2 = rig_in(&d.cfg, &d.data);
    assert!(r2.log.wait_after(
        0,
        1,
        |e| matches!(e, SessionEvent::SettingsChanged(s) if *s == new)
    ));
}

#[test]
fn unreadable_implicit_project_is_set_aside() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    let path = r.implicit(&s.path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "(format_version: 1, nonsense").unwrap();
    let m = r.log.mark();
    r.send(UiCommand::OpenMedia(vec![s.path.clone()]));
    assert!(r.log.wait_after(m, 1, is_segments));
    assert!(
        r.log
            .after(m)
            .iter()
            .any(|e| { rejected(e) == Some(MessageKey::SessionProjectUnreadable) })
    );
    let mut bad = path.as_os_str().to_os_string();
    bad.push(".bad");
    assert_eq!(
        fs::read_to_string(PathBuf::from(bad)).unwrap(),
        "(format_version: 1, nonsense"
    );
    r.at(1000);
    r.edit_ok(UiCommand::InsertCut);
    wait_project(&path, |p| p.segments.len() == 1);
}

#[test]
fn a_panic_on_the_controller_thread_is_reported_and_the_session_goes_on() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&s.path);
    let panics = Arc::new(AtomicBool::new(true));
    r.session.set_test_hooks(TestHooks {
        command_panics: Some(panics.clone()),
        ..TestHooks::default()
    });
    let m = r.log.mark();
    r.send(UiCommand::InsertCut);
    assert!(r.log.wait_after(m, 1, |e| rejected(e)
        == Some(MessageKey::SessionInternalError)));
    r.at(1000);
    r.edit_ok(UiCommand::InsertCut);
}

#[test]
fn an_earlier_set_aside_project_is_kept() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    let path = r.implicit(&s.path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let with = |suffix: &str| {
        let mut p = path.as_os_str().to_os_string();
        p.push(suffix);
        PathBuf::from(p)
    };
    fs::write(with(".bad"), "first").unwrap();
    fs::write(&path, "second").unwrap();
    r.open(&s.path);
    assert_eq!(fs::read_to_string(with(".bad")).unwrap(), "first");
    assert_eq!(fs::read_to_string(with(".bad2")).unwrap(), "second");
}

#[test]
fn a_failed_autosave_is_retried() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let blocker = d.data.join("implicit");
    fs::write(&blocker, "in the way").unwrap();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&s.path);
    cut_1_to_2(&r);
    assert!(r.log.wait_after(0, 1, |e| rejected(e)
        == Some(MessageKey::SessionAutosaveFailed)));
    fs::remove_file(&blocker).unwrap();
    wait_project(&r.implicit(&s.path), |p| p.segments.len() == 1);
}

#[test]
fn a_failed_autosave_is_tried_once_more_on_quit() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let blocker = d.data.join("implicit");
    fs::write(&blocker, "in the way").unwrap();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&s.path);
    cut_1_to_2(&r);
    assert!(r.log.wait_after(0, 1, |e| rejected(e)
        == Some(MessageKey::SessionAutosaveFailed)));
    fs::remove_file(&blocker).unwrap();
    let project = r.implicit(&s.path);
    drop(r);
    assert_eq!(Project::read(&project).unwrap().segments.len(), 1);
}

#[test]
fn autosave_failure_is_reported_once_and_editing_continues() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    fs::write(d.data.join("implicit"), "in the way").unwrap();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&s.path);
    for t in [1000, 2000, 2400] {
        r.at(t);
        r.edit_ok(if t == 2000 {
            UiCommand::SetEnd
        } else {
            UiCommand::InsertCut
        });
        sleep(Duration::from_millis(500));
    }
    let n = r
        .log
        .all()
        .iter()
        .filter(|e| rejected(e) == Some(MessageKey::SessionAutosaveFailed))
        .count();
    assert_eq!(n, 1);
    assert_eq!(
        r.log
            .all()
            .iter()
            .filter_map(segments_of)
            .next_back()
            .unwrap()
            .len(),
        2
    );
}

fn spans_of(e: &SessionEvent) -> Option<usize> {
    match e {
        SessionEvent::Player(Event::PlaylistChanged(s)) => Some(s.len()),
        _ => None,
    }
}

fn playlist_len(n: usize) -> impl Fn(&SessionEvent) -> bool {
    move |e| spans_of(e) == Some(n)
}

fn clips_of(r: &Rig, m: usize) -> Option<usize> {
    r.log
        .after(m)
        .iter()
        .filter_map(|e| match e {
            SessionEvent::ProjectState(i) => Some(i.clips.len()),
            _ => None,
        })
        .next_back()
}

fn file_name(p: &Path) -> String {
    p.file_name().unwrap().to_string_lossy().into_owned()
}

impl Rig {
    fn open_all(&self, media: &[&Path], segments: usize) -> usize {
        let m = self.log.mark();
        self.send(UiCommand::OpenMedia(
            media.iter().map(|p| p.to_path_buf()).collect(),
        ));
        assert!(
            self.log.wait_after(m, 1, |e| segments_of(e)
                .is_some_and(|s| s.len() == segments)),
            "project did not open"
        );
        m
    }

    fn add(&self, media: &[&Path]) -> usize {
        let m = self.log.mark();
        self.send(UiCommand::AddMedia(
            media.iter().map(|p| p.to_path_buf()).collect(),
        ));
        m
    }

    fn implicit_all(&self, media: &[&Path]) -> PathBuf {
        let ids: Vec<_> = media
            .iter()
            .map(|p| MediaIdentity::of(p).unwrap())
            .collect();
        ProjectStore::new(self.data.clone()).implicit_path(&ids)
    }
}

/// The clock lands on a frame whose pts depends on the encoder's start offset.
fn wait_clock_past(r: &Rig, t: sharpcut_media::Timestamp) {
    let t0 = Instant::now();
    while r.session.clock().now() < t {
        assert!(
            t0.elapsed() < WAIT,
            "clock stuck at {:?}",
            r.session.clock().now()
        );
        sleep(Duration::from_millis(10));
    }
}

#[test]
fn add_media_appends_a_clip_and_undo_redo_follow_it() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&a.path);
    cut_1_to_2(&r);
    let one_clip = r.implicit(&a.path);
    wait_project(&one_clip, |p| p.segments.len() == 1);
    r.send(UiCommand::Play);
    wait_clock_past(&r, ms(300));
    let before = r.session.clock().now();
    let m = r.add(&[&b.path]);
    assert!(r.log.wait_after(m, 1, playlist_len(2)));
    let segs = r
        .log
        .after(m)
        .iter()
        .filter_map(segments_of)
        .next_back()
        .unwrap();
    assert_eq!(segs.len(), 2);
    assert_eq!(segs[1].clip, ClipId(1));
    assert_eq!(segs[1].name, file_name(&b.path));
    assert_eq!(segs[1].start, ms(0));
    assert_eq!(clips_of(&r, m), Some(2));
    let ev = r.log.after(m);
    assert!(!ev.iter().any(is_opened));
    assert!(
        !ev.iter()
            .any(|e| matches!(e, SessionEvent::Player(Event::OpenStarted)))
    );
    wait_clock_past(&r, ms((before.to_seconds() * 1000.0) as i64 + 300));
    let two = r.implicit_all(&[&a.path, &b.path]);
    wait_project(&two, |p| p.clips.len() == 2 && p.segments.len() == 2);
    let old = Project::read(&one_clip).unwrap();
    assert_eq!((old.clips.len(), old.segments.len()), (1, 1));

    let m = r.log.mark();
    r.send(UiCommand::Undo);
    assert!(r.log.wait_after(m, 1, playlist_len(1)));
    let segs = r
        .log
        .after(m)
        .iter()
        .filter_map(segments_of)
        .next_back()
        .unwrap();
    assert_eq!(segs.len(), 1);
    assert_eq!(clips_of(&r, m), Some(1));
    let m = r.log.mark();
    r.send(UiCommand::Redo);
    assert!(r.log.wait_after(m, 1, playlist_len(2)));
    let segs = r
        .log
        .after(m)
        .iter()
        .filter_map(segments_of)
        .next_back()
        .unwrap();
    assert_eq!(segs.len(), 2);
    assert_eq!(segs[1].name, file_name(&b.path));
    assert_eq!(clips_of(&r, m), Some(2));
    wait_project(&two, |p| p.clips.len() == 2);

    r.send(UiCommand::Close);
    let m = r.open_all(&[&a.path, &b.path], 2);
    assert_eq!(clips_of(&r, m), Some(2));
    r.send(UiCommand::Close);
    let m = r.log.mark();
    r.send(UiCommand::OpenMedia(vec![a.path.clone()]));
    assert!(
        r.log
            .wait_after(m, 1, |e| segments_of(e).is_some_and(|s| s.len() == 1))
    );
    assert_eq!(clips_of(&r, m), Some(1));
    for dir in [a.path.parent().unwrap(), b.path.parent().unwrap()] {
        assert_eq!(listing(dir).len(), 1);
    }
}

#[test]
fn open_media_with_two_files_plays_across_the_boundary() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    let m = r.open_all(&[&a.path, &b.path], 2);
    let segs = r
        .log
        .after(m)
        .iter()
        .filter_map(segments_of)
        .next_back()
        .unwrap();
    assert_eq!(segs[0].name, file_name(&a.path));
    assert_eq!(segs[1].name, file_name(&b.path));
    assert_eq!(segs[0].clip, ClipId(0));
    assert_eq!(segs[1].clip, ClipId(1));
    assert_eq!(segs[0].end, Some(ms(6000)));
    r.at(5500);
    r.send(UiCommand::Play);
    wait_clock_past(&r, ms(6600));
    let frames = r.sink.frames();
    assert!(frames.iter().any(|f| f.clock >= ms(6100)));
}

#[test]
fn add_media_skips_files_without_video() {
    let audio = generate(Sample::AudioOnly);
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&a.path);
    let m = r.add(&[&audio.path, &b.path]);
    assert!(r.log.wait_after(m, 1, playlist_len(2)));
    let ev = r.log.after(m);
    let rejects: Vec<_> = ev.iter().filter_map(rejected).collect();
    assert_eq!(rejects, vec![MessageKey::PlayerNoVideo]);
    let segs = ev.iter().filter_map(segments_of).next_back().unwrap();
    assert_eq!(segs.len(), 2);
    assert_eq!(
        (segs[0].clip, segs[0].name.clone()),
        (ClipId(0), file_name(&a.path))
    );
    assert_eq!(segs[1].name, file_name(&b.path));
    assert_eq!(clips_of(&r, m), Some(2));
}

#[test]
fn add_media_with_only_unusable_files_changes_nothing() {
    let audio = generate(Sample::AudioOnly);
    let a = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&a.path);
    let m = r.add(&[&audio.path]);
    assert!(r.log.wait_after(m, 1, |e| rejected(e).is_some()));
    sleep(Duration::from_millis(200));
    assert!(
        !r.log
            .after(m)
            .iter()
            .any(|e| spans_of(e).is_some() || is_segments(e))
    );
}

#[test]
fn open_media_skips_files_without_video_and_keeps_the_project_when_none_remain() {
    let audio = generate(Sample::AudioOnly);
    let a = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&a.path);
    let m = r.log.mark();
    r.send(UiCommand::OpenMedia(vec![audio.path.clone()]));
    assert!(
        r.log
            .wait_after(m, 1, |e| rejected(e) == Some(MessageKey::PlayerNoVideo))
    );
    sleep(Duration::from_millis(200));
    assert!(
        !r.log
            .after(m)
            .iter()
            .any(|e| is_segments(e) || is_opened(e))
    );
    let m = r.log.mark();
    r.send(UiCommand::OpenMedia(vec![
        audio.path.clone(),
        a.path.clone(),
    ]));
    assert!(r.log.wait_after(m, 1, is_opened));
    assert_eq!(clips_of(&r, m), Some(1));
    assert_eq!(
        r.log
            .after(m)
            .iter()
            .filter_map(rejected)
            .collect::<Vec<_>>(),
        vec![MessageKey::PlayerNoVideo]
    );
}

#[test]
fn two_add_media_in_a_row_are_added_in_order() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let c = generate(Sample::VideoOnly);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&a.path);
    let m = r.log.mark();
    r.send(UiCommand::AddMedia(vec![b.path.clone()]));
    r.send(UiCommand::AddMedia(vec![c.path.clone()]));
    assert!(r.log.wait_after(m, 2, is_segments));
    assert!(r.log.wait_after(m, 1, playlist_len(3)));
    let segs = r
        .log
        .after(m)
        .iter()
        .filter_map(segments_of)
        .next_back()
        .unwrap();
    assert_eq!(
        segs.iter()
            .map(|s| (s.clip, s.name.clone()))
            .collect::<Vec<_>>(),
        vec![
            (ClipId(0), file_name(&a.path)),
            (ClipId(1), file_name(&b.path)),
            (ClipId(2), file_name(&c.path))
        ]
    );
    let two = r.implicit_all(&[&a.path, &b.path, &c.path]);
    wait_project(&two, |p| p.clips.len() == 3 && p.segments.len() == 3);
}

#[test]
fn add_media_then_close_tears_down_cleanly() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&a.path);
    r.send(UiCommand::Play);
    r.send(UiCommand::AddMedia(vec![b.path.clone()]));
    r.send(UiCommand::Close);
    let t0 = Instant::now();
    while r.session.player_threads() != 0 {
        assert!(t0.elapsed() < WAIT, "threads still alive");
        sleep(Duration::from_millis(10));
    }
    r.open(&a.path);
    drop(r);
}

#[test]
fn add_media_then_open_media_ends_with_the_opened_file_only() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&a.path);
    let m = r.log.mark();
    r.send(UiCommand::AddMedia(vec![b.path.clone()]));
    r.send(UiCommand::OpenMedia(vec![b.path.clone()]));
    assert!(r.log.wait_after(m, 1, is_opened));
    assert!(r.log.wait_after(m, 1, |e| matches!(
        e,
        SessionEvent::Player(Event::FrameIndexReady { .. })
    )));
    sleep(Duration::from_millis(300));
    let ev = r.log.after(m);
    let last = ev.iter().filter_map(segments_of).next_back().unwrap();
    assert!(last.is_empty());
    assert_eq!(clips_of(&r, m), Some(1));
    let two = r.implicit_all(&[&a.path, &b.path]);
    let one = r.implicit(&b.path);
    assert_ne!(two, one);
}

#[test]
fn multi_clip_save_as_and_open_project_restore_everything() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open_all(&[&a.path, &b.path], 2);
    r.at(7000);
    let before = r.edit_ok(UiCommand::InsertCut);
    assert_eq!(before.len(), 3);
    let proj = d.data.join("two.sharpcut");
    let m = r.log.mark();
    r.send(UiCommand::SaveAs(proj.clone()));
    assert!(r.log.wait_after(
        m,
        1,
        |e| matches!(e, SessionEvent::Recents(v) if !v.is_empty())
    ));
    let saved = Project::read(&proj).unwrap();
    assert_eq!((saved.clips.len(), saved.segments.len()), (2, 3));
    r.send(UiCommand::Close);
    let m = r.log.mark();
    r.send(UiCommand::OpenProject(proj));
    assert!(
        r.log
            .wait_after(m, 1, |e| segments_of(e).is_some_and(|s| s.len() == 3))
    );
    assert_eq!(clips_of(&r, m), Some(2));
    let after = r
        .log
        .after(m)
        .iter()
        .filter_map(segments_of)
        .find(|s| s.len() == 3)
        .unwrap();
    let key = |v: &Vec<sharpcut_engine::Segment>| {
        v.iter()
            .map(|s| (s.clip, s.start, s.end, s.name.clone(), s.color))
            .collect::<Vec<_>>()
    };
    assert_eq!(key(&after), key(&before));
}

#[test]
fn second_clip_missing_waits_for_its_relink() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let d = dirs();
    let r = rig_raw(&d.cfg, &d.data);
    r.open_all(&[&a.path, &b.path], 2);
    let proj = d.data.join("two.sharpcut");
    r.send(UiCommand::SaveAs(proj.clone()));
    wait_project(&proj, |_| true);
    r.send(UiCommand::Close);
    let mut p = Project::read(&proj).unwrap();
    p.clips[1].path = PathBuf::from("/nonexistent/second.mp4");
    p.write(&proj).unwrap();
    let m = r.log.mark();
    r.send(UiCommand::OpenProject(proj.clone()));
    assert!(r.log.wait_after(m, 1, |e| matches!(
        e,
        SessionEvent::Stale(v) if v == &vec![(ClipId(1), Staleness::MediaMissing)]
    )));
    sleep(Duration::from_millis(200));
    assert!(!r.log.after(m).iter().any(is_opened));
    let m = r.log.mark();
    r.send(UiCommand::Relink {
        clip: ClipId(1),
        path: b.path.clone(),
    });
    assert!(
        r.log
            .wait_after(m, 1, |e| segments_of(e).is_some_and(|s| s.len() == 2))
    );
    assert!(
        r.log
            .after(m)
            .iter()
            .any(|e| matches!(e, SessionEvent::Stale(v) if v.is_empty()))
    );
    assert_eq!(
        Project::read(&proj).unwrap().clips[1].path,
        MediaIdentity::of(&b.path).unwrap().path
    );
}

#[test]
fn changed_second_clip_is_reported_stale_by_clip() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open_all(&[&a.path, &b.path], 2);
    let proj = d.data.join("two.sharpcut");
    r.send(UiCommand::SaveAs(proj.clone()));
    wait_project(&proj, |_| true);
    r.send(UiCommand::Close);
    grow(&b.path);
    let m = r.log.mark();
    r.send(UiCommand::OpenProject(proj));
    assert!(r.log.wait_after(m, 1, |e| matches!(
        e,
        SessionEvent::Stale(v) if v == &vec![(ClipId(1), Staleness::MediaChanged)]
    )));
    assert!(r.log.wait_after(m, 1, is_opened));
}

#[test]
fn cut_navigation_crosses_the_clip_boundary_monotonically() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open_all(&[&a.path, &b.path], 2);
    r.at(7000);
    r.edit_ok(UiCommand::InsertCut);
    let step = |c: UiCommand| {
        let before = r.session.clock().now();
        r.send(c);
        let t0 = Instant::now();
        loop {
            let now = r.session.clock().now();
            if now != before {
                return Some(now);
            }
            if t0.elapsed() > Duration::from_millis(800) {
                return None;
            }
            sleep(Duration::from_millis(10));
        }
    };
    r.at(0);
    sleep(Duration::from_millis(200));
    let mut seen = vec![r.session.clock().now()];
    while let Some(t) = step(UiCommand::NextCut) {
        if t >= ms(9900) {
            seen.push(ms(10000));
            break;
        }
        assert!(
            t > *seen.last().unwrap(),
            "NextCut went backwards: {seen:?} then {t:?}"
        );
        seen.push(t);
        assert!(seen.len() < 10);
    }
    assert!(
        seen.iter().any(|t| *t >= ms(5900) && *t <= ms(6100)),
        "{seen:?}"
    );
    assert!(seen.last().unwrap() >= &ms(6900), "{seen:?}");
    let mut back = vec![*seen.last().unwrap()];
    while let Some(t) = step(UiCommand::PrevCut) {
        assert!(
            t < *back.last().unwrap(),
            "PrevCut went forwards: {back:?} then {t:?}"
        );
        back.push(t);
        assert!(back.len() < 10);
    }
    assert!(back.len() >= 3, "{back:?}");
}

#[test]
fn playback_commands_reach_the_player() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&s.path);
    let m = r.log.mark();
    r.send(UiCommand::Play);
    assert!(r.log.wait_after(m, 1, |e| matches!(
        e,
        SessionEvent::Player(Event::Clock { playing: true, .. })
    )));
    let m = r.log.mark();
    r.send(UiCommand::TogglePause);
    assert!(r.log.wait_after(m, 1, |e| matches!(
        e,
        SessionEvent::Player(Event::Clock { playing: false, .. })
    )));
}

#[test]
fn closing_during_playback_tears_down() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&s.path);
    r.send(UiCommand::Play);
    let t0 = Instant::now();
    while r.sink.len() < 5 {
        assert!(t0.elapsed() < WAIT);
        sleep(Duration::from_millis(10));
    }
    r.send(UiCommand::Close);
    let t0 = Instant::now();
    while r.session.player_threads() != 0 {
        assert!(t0.elapsed() < WAIT, "threads still alive");
        sleep(Duration::from_millis(10));
    }
    r.send(UiCommand::Play);
    r.open(&s.path);
    r.send(UiCommand::Play);
    sleep(Duration::from_millis(200));
    drop(r);
}

fn project_for(media: &Path, segment: (i64, i64)) -> Project {
    let id = MediaIdentity::of(media).unwrap();
    Project {
        format_version: 1,
        clips: vec![MediaRef {
            id: ClipId(0),
            path: id.path,
            size: id.size,
            mtime_unix_ms: id.mtime_unix_ms,
            duration: None,
        }],
        segments: vec![SegmentData {
            clip: ClipId(0),
            start: ms(segment.0),
            end: EndSpec::At(ms(segment.1)),
            name: "late".into(),
            color: (1, 2, 3),
        }],
        audio_track: None,
        view: ViewState::default(),
        markers: Vec::new(),
        detections: Vec::new(),
        working_folder: None,
    }
}

/// B is 4 s long, A is 3 s: a segment at 3.5 s survives only with B's own duration.
fn late_segment_survives(r: &Rig, m: usize) {
    assert!(
        r.log
            .wait_after(m, 1, |e| { segments_of(e).is_some_and(|s| s.len() == 1) })
    );
    sleep(Duration::from_millis(1200));
    let all: Vec<_> = r.log.after(m).iter().filter_map(segments_of).collect();
    let last = all.last().unwrap();
    assert_eq!(last.len(), 1, "the last editor must be B's");
    assert_eq!(last[0].start, ms(3500));
    assert_eq!(last[0].end, Some(ms(3900)));
    assert!(
        all.iter()
            .all(|s| s.is_empty() || s.len() == 1 && s[0].start == ms(3500))
    );
}

#[test]
fn double_open_builds_the_editor_from_the_second_file() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    let b_file = r.implicit(&b.path);
    fs::create_dir_all(b_file.parent().unwrap()).unwrap();
    project_for(&b.path, (3500, 3900)).write(&b_file).unwrap();
    let m = r.log.mark();
    r.send(UiCommand::OpenMedia(vec![a.path.clone()]));
    r.send(UiCommand::OpenMedia(vec![b.path.clone()]));
    late_segment_survives(&r, m);
    let on_disk = Project::read(&b_file).unwrap();
    assert_eq!(on_disk.segments.len(), 1);
    assert_eq!(on_disk.segments[0].end, EndSpec::At(ms(3900)));
}

#[test]
fn open_project_during_an_open_ignores_the_old_events() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let d = dirs();
    let file = d.data.join("b.sharpcut");
    project_for(&b.path, (3500, 3900)).write(&file).unwrap();
    let r = rig_in(&d.cfg, &d.data);
    let m = r.log.mark();
    r.send(UiCommand::OpenMedia(vec![a.path.clone()]));
    r.send(UiCommand::OpenProject(file.clone()));
    late_segment_survives(&r, m);
    sleep(Duration::from_millis(500));
    let on_disk = Project::read(&file).unwrap();
    assert_eq!(on_disk.segments[0].end, EndSpec::At(ms(3900)));
}

#[test]
fn relink_then_open_during_an_open_ignores_the_old_events() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let d = dirs();
    let file = d.data.join("b.sharpcut");
    project_for(&b.path, (3500, 3900)).write(&file).unwrap();
    let v1dir = tempfile::tempdir().unwrap();
    let v1 = v1dir.path().join("x.json");
    fs::write(
        &v1,
        r#"{"cutSegments":[{"start":1.0}],"mediaFileName":"/nonexistent/x.mp4"}"#,
    )
    .unwrap();
    let r = rig_in(&d.cfg, &d.data);
    r.send(UiCommand::OpenProject(v1));
    assert!(
        r.log
            .wait_after(0, 1, |e| matches!(e, SessionEvent::Stale(_)))
    );
    let m = r.log.mark();
    r.send(UiCommand::Relink {
        clip: ClipId(0),
        path: a.path.clone(),
    });
    r.send(UiCommand::OpenProject(file));
    late_segment_survives(&r, m);
}

#[test]
fn missing_media_project_ignores_events_of_the_previous_open() {
    let a = generate(Sample::AvH264);
    let d = dirs();
    let v1dir = tempfile::tempdir().unwrap();
    let v1 = v1dir.path().join("x.json");
    fs::write(
        &v1,
        r#"{"cutSegments":[{"start":1.0}],"mediaFileName":"/nonexistent/x.mp4"}"#,
    )
    .unwrap();
    let r = rig_in(&d.cfg, &d.data);
    r.send(UiCommand::OpenMedia(vec![a.path.clone()]));
    r.send(UiCommand::OpenProject(v1));
    let stale = |e: &SessionEvent| matches!(e, SessionEvent::Stale(v) if !v.is_empty());
    assert!(r.log.wait_after(0, 1, stale));
    sleep(Duration::from_millis(1500));
    let ev = r.log.all();
    let at = ev.iter().position(stale).unwrap();
    assert_eq!(ev.iter().skip(at).filter(|e| is_segments(e)).count(), 1);
    assert!(!ev.iter().skip(at).any(is_opened));
}

#[test]
fn relink_is_persisted_without_further_edits() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let v1dir = tempfile::tempdir().unwrap();
    let v1 = v1dir.path().join("x.json");
    fs::write(
        &v1,
        r#"{"cutSegments":[{"start":1.0}],"mediaFileName":"/nonexistent/x.mp4"}"#,
    )
    .unwrap();
    let r = rig_raw(&d.cfg, &d.data);
    r.send(UiCommand::OpenProject(v1));
    assert!(
        r.log
            .wait_after(0, 1, |e| matches!(e, SessionEvent::Stale(_)))
    );
    r.send(UiCommand::Relink {
        clip: ClipId(0),
        path: s.path.clone(),
    });
    r.send(UiCommand::Close);
    drop(r);
    let saved = Project::read(&v1dir.path().join("x.sharpcut")).unwrap();
    assert_eq!(
        saved.clips[0].path,
        MediaIdentity::of(&s.path).unwrap().path
    );
    assert_ne!(saved.clips[0].size, 0);
}

#[test]
fn select_and_remove_segment_by_id_through_the_session() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&s.path);
    cut_1_to_2(&r);
    let id = r.log.all().iter().rev().find_map(segments_of).unwrap()[0].id;

    let m = r.log.mark();
    r.send(UiCommand::SelectSegment(id));
    assert!(r.log.wait_after(m, 1, |e| matches!(
        e,
        SessionEvent::SegmentsChanged(_, Some(sel)) if *sel == id
    )));

    let m = r.log.mark();
    r.send(UiCommand::RemoveSegment(sharpcut_engine::SegmentId(
        u64::MAX,
    )));
    assert!(r.log.wait_after(m, 1, |e| rejected(e).is_some()));
    assert!(r.log.after(m).iter().all(|e| !is_segments(e)));

    let segs = r.edit_ok(UiCommand::RemoveSegment(id));
    assert!(segs.is_empty());
}

fn slow(r: &Rig, ms_: u64) {
    r.session.set_test_hooks(TestHooks {
        scan_delay: Duration::from_millis(ms_),
        ..Default::default()
    });
}

#[test]
fn a_slow_scan_does_not_block_the_controller() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&a.path);
    slow(&r, 2500);
    let m = r.add(&[&b.path]);
    r.send(UiCommand::Pause);
    r.at(2000);
    let t0 = Instant::now();
    wait_clock_past(&r, ms(1900));
    assert!(t0.elapsed() < Duration::from_millis(2000));
    assert!(!r.log.after(m).iter().any(|e| spans_of(e).is_some()));
    assert!(r.log.wait_after(m, 1, playlist_len(2)));
    r.send(UiCommand::Close);
    let t0 = Instant::now();
    while r.session.player_threads() != 0 {
        assert!(t0.elapsed() < WAIT);
        sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_scan_result_after_close_is_dropped() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&a.path);
    slow(&r, 500);
    r.send(UiCommand::AddMedia(vec![b.path.clone()]));
    r.send(UiCommand::Close);
    let m = r.log.mark();
    sleep(Duration::from_millis(1200));
    let ev = r.log.after(m);
    assert!(!ev.iter().any(|e| spans_of(e).is_some()));
    assert!(
        !ev.iter()
            .any(|e| segments_of(e).is_some_and(|s| !s.is_empty()))
    );
    assert!(
        !ev.iter()
            .any(|e| matches!(e, SessionEvent::ProjectState(i) if !i.clips.is_empty()))
    );
}

#[test]
fn a_scan_result_after_a_new_open_is_dropped() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&a.path);
    slow(&r, 500);
    r.send(UiCommand::AddMedia(vec![b.path.clone()]));
    let m = r.log.mark();
    r.send(UiCommand::OpenMedia(vec![a.path.clone()]));
    sleep(Duration::from_millis(1500));
    assert!(!r.log.after(m).iter().any(|e| spans_of(e).is_some()));
    assert_eq!(clips_of(&r, m), Some(1));
}

#[test]
fn queued_adds_behind_a_slow_scan_apply_in_order() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let c = generate(Sample::VideoOnly);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&a.path);
    slow(&r, 300);
    let m = r.log.mark();
    r.send(UiCommand::AddMedia(vec![b.path.clone()]));
    r.send(UiCommand::AddMedia(vec![c.path.clone()]));
    assert!(r.log.wait_after(m, 1, playlist_len(3)));
    let names: Vec<_> = r
        .log
        .after(m)
        .iter()
        .filter_map(segments_of)
        .next_back()
        .unwrap()
        .iter()
        .map(|s| s.name.clone())
        .collect();
    assert_eq!(
        names,
        vec![file_name(&a.path), file_name(&b.path), file_name(&c.path)]
    );
}

#[test]
fn unreadable_files_are_rejected_when_added() {
    let a = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&a.path);
    let cut = generate(Sample::Truncated);
    let junk = d.data.join("junk.mp4");
    fs::write(&junk, vec![7u8; 4096]).unwrap();
    for (name, path) in [("truncated", &cut.path), ("junk", &junk)] {
        let m = r.add(&[path]);
        assert!(r.log.wait_after(m, 1, |e| rejected(e).is_some()), "{name}");
        sleep(Duration::from_millis(200));
        let ev = r.log.after(m);
        assert!(!ev.iter().any(|e| spans_of(e).is_some()), "{name}");
        assert!(!ev.iter().any(is_segments), "{name}");
    }
}

#[test]
fn a_clip_the_player_refuses_sends_the_project_to_relink() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&a.path);
    let gone = b.path.clone();
    r.session.set_test_hooks(TestHooks {
        before_playlist: Some(Arc::new(move || {
            fs::remove_file(&gone).unwrap();
        })),
        ..Default::default()
    });
    let m = r.add(&[&b.path]);
    assert!(r.log.wait_after(m, 1, |e| matches!(
        e,
        SessionEvent::Stale(v) if v == &vec![(ClipId(1), Staleness::MediaMissing)]
    )));
    assert!(r.log.wait_after(m, 1, |e| matches!(
        e,
        SessionEvent::ProjectState(i) if i.needs_relink && i.clips.len() == 2
    )));
}

#[test]
fn add_media_before_the_editor_exists_is_rejected_as_busy() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    let m = r.log.mark();
    r.send(UiCommand::OpenMedia(vec![a.path.clone()]));
    r.send(UiCommand::AddMedia(vec![b.path.clone()]));
    assert!(r.log.wait_after(m, 1, |e| rejected(e)
        == Some(MessageKey::SessionBusyOpening)));
}

#[test]
fn a_panicking_scan_is_rejected_and_later_adds_still_work() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&a.path);
    let flag = Arc::new(AtomicBool::new(true));
    r.session.set_test_hooks(TestHooks {
        scan_panics: Some(flag.clone()),
        ..Default::default()
    });
    let m = r.add(&[&b.path]);
    assert!(
        r.log
            .wait_after(m, 1, |e| rejected(e) == Some(MessageKey::SessionAddFailed))
    );
    flag.store(false, Ordering::SeqCst);
    let m = r.add(&[&b.path]);
    assert!(r.log.wait_after(m, 1, playlist_len(2)));
}

#[test]
fn a_stale_scan_stops_reading() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&a.path);
    let reads = Arc::new(AtomicU64::new(0));
    r.session.set_test_hooks(TestHooks {
        scan_delay: Duration::from_secs(5),
        scan_reads: Some(reads.clone()),
        ..Default::default()
    });
    r.send(UiCommand::AddMedia(vec![b.path.clone()]));
    sleep(Duration::from_millis(200));
    assert!(reads.load(Ordering::SeqCst) > 0);
    let m = r.log.mark();
    r.send(UiCommand::Close);
    assert!(
        r.log
            .wait_after(m, 1, |e| rejected(e) == Some(MessageKey::SessionAddFailed))
    );
    sleep(Duration::from_millis(200));
    let settled = reads.load(Ordering::SeqCst);
    sleep(Duration::from_millis(400));
    assert_eq!(reads.load(Ordering::SeqCst), settled);
}

fn refuse(r: &Rig) {
    r.session.set_test_hooks(TestHooks {
        refuse_playlist: true,
        ..Default::default()
    });
}

fn started(r: &Rig, m: usize) -> usize {
    r.log
        .after(m)
        .iter()
        .filter(|e| matches!(e, SessionEvent::Player(Event::OpenStarted)))
        .count()
}

#[test]
fn a_refused_playlist_reopens_the_player_and_restores_a_paused_position() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&a.path);
    r.at(2000);
    wait_clock_past(&r, ms(1900));
    refuse(&r);
    let m = r.add(&[&b.path]);
    assert!(r.log.wait_after(m, 1, is_opened));
    assert_eq!(started(&r, m), 1);
    assert_eq!(clips_of(&r, m), Some(2));
    let t0 = Instant::now();
    loop {
        let now = r.session.clock().now().to_seconds();
        if (now - 2.0).abs() < 0.15 {
            break;
        }
        assert!(t0.elapsed() < WAIT, "position not restored: {now}");
        sleep(Duration::from_millis(10));
    }
    sleep(Duration::from_millis(300));
    assert!(
        (r.session.clock().now().to_seconds() - 2.0).abs() < 0.15,
        "moved while paused"
    );
}

#[test]
fn a_refused_playlist_reopens_the_player_and_keeps_playing() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&a.path);
    r.at(1000);
    r.send(UiCommand::Play);
    wait_clock_past(&r, ms(1500));
    refuse(&r);
    let m = r.add(&[&b.path]);
    assert!(r.log.wait_after(m, 1, is_opened));
    assert_eq!(started(&r, m), 1);
    assert!(r.log.wait_after(m, 1, |e| matches!(
        e,
        SessionEvent::Player(Event::Clock { playing: true, .. })
    )));
    wait_clock_past(&r, ms(1400));
    let first = r.session.clock().now();
    sleep(Duration::from_millis(400));
    assert!(r.session.clock().now() > first);
}

fn baks(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.to_string_lossy().contains(".bak"))
        .collect();
    v.sort();
    v
}

fn all_baks(r: &Rig) -> Vec<PathBuf> {
    let mut v = Vec::new();
    for sub in fs::read_dir(&r.data).unwrap() {
        let p = sub.unwrap().path();
        if p.is_dir() {
            v.extend(baks(&p));
        }
    }
    v.extend(baks(&r.data));
    v
}

#[test]
fn a_cut_on_an_earlier_segment_start_is_kept_on_reload() {
    let a = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&a.path);
    for (start, end) in [(5000, 6000), (8000, 9000)] {
        r.at(start);
        r.edit_ok(UiCommand::InsertCut);
        r.at(end);
        r.edit_ok(UiCommand::SetEnd);
    }
    r.at(5000);
    r.edit_ok(UiCommand::InsertCut);
    wait_project(&r.implicit(&a.path), |p| p.segments.len() == 3);
    r.send(UiCommand::Close);
    let m = r.log.mark();
    r.send(UiCommand::OpenMedia(vec![a.path.clone()]));
    assert!(
        r.log
            .wait_after(m, 1, |e| segments_of(e).is_some_and(|s| s.len() == 3))
    );
}

fn short_media_project(r: &Rig, d: &Dirs, long: &Path, short: &Path) -> PathBuf {
    let proj = d.data.join("late.sharpcut");
    let mut p = project_for(short, (1000, 2000));
    p.segments.push(SegmentData {
        clip: ClipId(0),
        start: ms(5000),
        end: EndSpec::At(ms(5500)),
        name: "gone".into(),
        color: (4, 5, 6),
    });
    let _ = (r, long);
    p.write(&proj).unwrap();
    proj
}

#[test]
fn segments_dropped_on_load_are_reported_and_backed_up_before_the_first_autosave() {
    let long = generate(Sample::AvH264);
    let short = generate(Sample::AvSecond);
    let d = dirs();
    let r = rig_raw(&d.cfg, &d.data);
    let proj = short_media_project(&r, &d, &long.path, &short.path);
    let original = fs::read_to_string(&proj).unwrap();
    let m = r.log.mark();
    r.send(UiCommand::OpenProject(proj.clone()));
    assert!(r.log.wait_after(m, 1, |e| rejected(e)
        == Some(MessageKey::SessionSegmentsSkipped { count: 1 })));
    assert!(
        r.log
            .wait_after(m, 1, |e| segments_of(e).is_some_and(|s| s.len() == 1))
    );
    assert!(baks(&d.data).is_empty(), "no backup before an autosave");
    r.at(3000);
    r.edit_ok(UiCommand::InsertCut);
    wait_project(&proj, |p| p.segments.len() == 3);
    let bak = baks(&d.data);
    assert_eq!(bak.len(), 1);
    assert_eq!(fs::read_to_string(&bak[0]).unwrap(), original);
    assert!(
        Project::read(&bak[0])
            .unwrap()
            .segments
            .iter()
            .any(|s| s.name == "gone")
    );
    assert!(
        Project::read(&proj)
            .unwrap()
            .segments
            .iter()
            .any(|s| s.name == "gone")
    );
    r.at(3500);
    r.edit_ok(UiCommand::SetEnd);
    sleep(Duration::from_millis(700));
    assert_eq!(baks(&d.data).len(), 1, "backed up once per load");
}

#[test]
fn a_clean_load_creates_no_backup() {
    let a = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&a.path);
    cut_1_to_2(&r);
    wait_project(&r.implicit(&a.path), |p| p.segments.len() == 1);
    r.send(UiCommand::Close);
    r.open_all(&[&a.path], 1);
    r.at(3000);
    r.edit_ok(UiCommand::InsertCut);
    wait_project(&r.implicit(&a.path), |p| p.segments.len() == 2);
    assert!(all_baks(&r).is_empty());
}

#[test]
fn autosave_over_an_existing_project_of_another_session_keeps_a_backup() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let d = dirs();
    {
        let r = rig_in(&d.cfg, &d.data);
        r.open_all(&[&a.path, &b.path], 2);
        r.at(1000);
        r.edit_ok(UiCommand::InsertCut);
        r.at(2000);
        r.edit_ok(UiCommand::SetEnd);
        wait_project(&r.implicit_all(&[&a.path, &b.path]), |p| {
            p.segments.len() == 3
        });
    }
    let r = rig_in(&d.cfg, &d.data);
    r.open(&a.path);
    let m = r.add(&[&b.path]);
    assert!(r.log.wait_after(m, 1, |e| rejected(e)
        == Some(MessageKey::SessionExistingProjectBacked)));
    let key = r.implicit_all(&[&a.path, &b.path]);
    let bak = baks(key.parent().unwrap());
    assert_eq!(bak.len(), 1);
    assert_eq!(Project::read(&bak[0]).unwrap().segments.len(), 3);
    wait_project(&key, |p| p.clips.len() == 2);
    sleep(Duration::from_millis(700));
    assert_eq!(baks(key.parent().unwrap()).len(), 1);
    let notices = r
        .log
        .all()
        .iter()
        .filter(|e| rejected(e) == Some(MessageKey::SessionExistingProjectBacked))
        .count();
    assert_eq!(notices, 1);
}

#[test]
fn undo_and_redo_of_an_added_clip_do_not_back_up_the_sessions_own_file() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&a.path);
    let m = r.add(&[&b.path]);
    assert!(r.log.wait_after(m, 1, playlist_len(2)));
    wait_project(&r.implicit_all(&[&a.path, &b.path]), |p| p.clips.len() == 2);
    r.edit_ok(UiCommand::Undo);
    r.edit_ok(UiCommand::Redo);
    sleep(Duration::from_millis(700));
    assert!(all_baks(&r).is_empty());
}

fn stem(p: &Path) -> String {
    p.file_stem().unwrap().to_string_lossy().into_owned()
}

fn sidecar_of(media: &Path) -> PathBuf {
    media.with_file_name(format!("{}.sharpcut", stem(media)))
}

fn last_explicit(r: &Rig) -> Option<PathBuf> {
    r.log
        .all()
        .iter()
        .filter_map(|e| match e {
            SessionEvent::ProjectState(i) => Some(i.explicit_path.clone()),
            _ => None,
        })
        .next_back()
        .flatten()
}

fn rejections(r: &Rig, key: MessageKey) -> usize {
    r.log
        .all()
        .iter()
        .filter(|e| rejected(e) == Some(key.clone()))
        .count()
}

/// The clock lands on a frame whose pts depends on the encoder's start offset.
fn wait_clock(r: &Rig, t_ms: i64) {
    let deadline = Instant::now() + WAIT;
    loop {
        let now = r.session.clock().now().to_seconds() * 1000.0;
        if (now - t_ms as f64).abs() < 21.0 {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "clock stuck at {now} ms, wanted {t_ms}"
        );
        sleep(Duration::from_millis(10));
    }
}

fn selected_of(e: &SessionEvent) -> Option<Option<sharpcut_engine::SegmentId>> {
    match e {
        SessionEvent::SegmentsChanged(_, s) => Some(*s),
        _ => None,
    }
}

#[test]
fn segment_navigation_moves_the_clock_and_selects() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&s.path);
    r.at(1000);
    r.edit_ok(UiCommand::InsertCut);
    r.at(2000);
    r.edit_ok(UiCommand::SetEnd);
    r.at(3000);
    r.edit_ok(UiCommand::InsertCut);
    r.at(4000);
    let segs = r.edit_ok(UiCommand::SetEnd);
    let (a, b) = (segs[0].id, segs[1].id);
    // Seeks settle on the 40 ms grid; off-grid starts only read back while the clock is held.
    let nav = |cmd: UiCommand, from: i64, to: Option<(i64, _)>| {
        r.at(from);
        wait_clock(&r, from);
        let m = r.log.mark();
        r.send(cmd);
        match to {
            Some((t, id)) => {
                wait_clock(&r, t);
                assert!(r.log.wait_after(m, 1, is_segments));
                let sel = r.log.after(m).iter().filter_map(selected_of).next_back();
                assert_eq!(sel, Some(Some(id)));
            }
            None => {
                sleep(Duration::from_millis(150));
                assert!(r.log.after(m).iter().all(|e| !is_segments(e)));
                wait_clock(&r, from);
            }
        }
    };
    nav(UiCommand::GoToSegmentStart, 3520, Some((3000, b)));
    nav(UiCommand::GoToSegmentStart, 3000, Some((1000, a)));
    nav(UiCommand::GoToSegmentStart, 1000, None);
    nav(UiCommand::GoToSegmentEnd, 3520, Some((4000, b)));
    nav(UiCommand::GoToSegmentEnd, 1520, Some((2000, a)));
    nav(UiCommand::GoToSegmentEnd, 2000, Some((4000, b)));
    nav(UiCommand::GoToSegmentEnd, 4000, None);
    nav(UiCommand::GoToSegmentStart, 2520, Some((1000, a)));
}

#[test]
fn segment_navigation_in_the_second_clip() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open_all(&[&a.path, &b.path], 2);
    r.at(7000);
    r.edit_ok(UiCommand::InsertCut);
    r.at(8000);
    wait_clock(&r, 8000);
    r.send(UiCommand::GoToSegmentStart);
    wait_clock(&r, 7000);
    r.send(UiCommand::GoToSegmentStart);
    wait_clock(&r, 6000);
}

#[test]
fn navigation_without_a_project_is_rejected() {
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    let m = r.log.mark();
    r.send(UiCommand::GoToSegmentEnd);
    assert!(
        r.log
            .wait_after(m, 1, |e| rejected(e) == Some(MessageKey::EditNoVideo))
    );
}

#[test]
fn first_cut_creates_the_sidecar_and_later_edits_autosave_to_it() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_raw(&d.cfg, &d.data);
    r.open(&s.path);
    let side = sidecar_of(&s.path);
    assert!(!side.exists());
    cut_1_to_2(&r);
    let p = wait_project(&side, |p| {
        p.segments.len() == 1 && p.segments[0].end == EndSpec::At(ms(2000))
    });
    assert_eq!(p.clips.len(), 1);
    assert_eq!(
        last_explicit(&r).map(|p| fs::canonicalize(p).unwrap()),
        Some(fs::canonicalize(&side).unwrap())
    );
    assert!(!r.implicit(&s.path).exists());
    r.at(3000);
    r.edit_ok(UiCommand::InsertCut);
    wait_project(&side, |p| p.segments.len() == 2);
    assert!(!side.with_extension("sharpcut.bak").exists());
    assert_eq!(rejections(&r, MessageKey::SessionExistingProjectBacked), 0);
}

#[test]
fn option_off_creates_no_sidecar() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&s.path);
    cut_1_to_2(&r);
    wait_project(&r.implicit(&s.path), |p| p.segments.len() == 1);
    assert!(!sidecar_of(&s.path).exists());
    assert_eq!(last_explicit(&r), None);
}

#[test]
fn an_existing_foreign_file_is_not_overwritten() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_raw(&d.cfg, &d.data);
    let side = sidecar_of(&s.path);
    fs::write(&side, "not a project").unwrap();
    r.open(&s.path);
    cut_1_to_2(&r);
    let second = s
        .path
        .with_file_name(format!("{}-2.sharpcut", stem(&s.path)));
    wait_project(&second, |p| p.segments.len() == 1);
    assert_eq!(fs::read_to_string(&side).unwrap(), "not a project");
}

#[cfg(unix)]
#[test]
fn a_read_only_media_dir_falls_back_to_the_implicit_project_with_one_notice() {
    use std::os::unix::fs::PermissionsExt;
    let s = generate(Sample::AvH264);
    let d = dirs();
    let dir = s.path.parent().unwrap().to_path_buf();
    let restore = |mode| fs::set_permissions(&dir, fs::Permissions::from_mode(mode)).unwrap();
    restore(0o555);
    if fs::write(dir.join("probe"), "x").is_ok() {
        restore(0o755);
        eprintln!("skipped: the directory stays writable (running as root)");
        return;
    }
    let r = rig_raw(&d.cfg, &d.data);
    r.open(&s.path);
    cut_1_to_2(&r);
    r.at(3000);
    r.edit_ok(UiCommand::InsertCut);
    let p = wait_project(&r.implicit(&s.path), |p| p.segments.len() == 2);
    restore(0o755);
    assert!(r.log.wait_after(0, 1, |e| rejected(e)
        == Some(MessageKey::SessionSidecarNotWritable)));
    assert_eq!(p.clips.len(), 1);
    assert_eq!(rejections(&r, MessageKey::SessionSidecarNotWritable), 1);
    assert!(!sidecar_of(&s.path).exists());
    assert_eq!(last_explicit(&r), None);
}

#[cfg(windows)]
#[test]
fn a_read_only_media_dir_falls_back_to_the_implicit_project_with_one_notice() {
    eprintln!("skipped on Windows: directory permissions cannot be made read-only like chmod");
}

#[test]
fn reopening_the_media_restores_the_sidecar_project() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_raw(&d.cfg, &d.data);
    r.open(&s.path);
    cut_1_to_2(&r);
    let side = sidecar_of(&s.path);
    wait_project(&side, |p| p.segments.len() == 1);
    r.send(UiCommand::Close);
    let m = r.log.mark();
    r.send(UiCommand::OpenMedia(vec![s.path.clone()]));
    assert!(
        r.log
            .wait_after(m, 1, |e| segments_of(e).is_some_and(|s| s.len() == 1))
    );
    assert_eq!(
        last_explicit(&r).map(|p| fs::canonicalize(p).unwrap()),
        Some(fs::canonicalize(&side).unwrap())
    );
}

#[test]
fn multi_clip_sidecar_is_named_after_the_first_clip() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let d = dirs();
    let r = rig_raw(&d.cfg, &d.data);
    r.open_all(&[&a.path, &b.path], 2);
    assert!(!sidecar_of(&a.path).exists());
    r.at(7000);
    r.edit_ok(UiCommand::InsertCut);
    let p = wait_project(&sidecar_of(&a.path), |p| p.segments.len() == 3);
    assert_eq!(p.clips.len(), 2);
    assert!(!sidecar_of(&b.path).exists());
}

#[test]
fn undoing_the_first_cut_keeps_the_sidecar() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_raw(&d.cfg, &d.data);
    r.open(&s.path);
    r.at(1000);
    r.edit_ok(UiCommand::InsertCut);
    let side = sidecar_of(&s.path);
    wait_project(&side, |p| p.segments.len() == 1);
    assert!(r.edit_ok(UiCommand::Undo).is_empty());
    wait_project(&side, |p| p.segments.is_empty());
    assert!(side.exists());
}

#[test]
fn toggling_the_setting_applies_to_the_next_first_cut() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&s.path);
    let on = Settings::default();
    let m = r.log.mark();
    r.send(UiCommand::UpdateSettings(on));
    assert!(
        r.log
            .wait_after(m, 1, |e| matches!(e, SessionEvent::SettingsChanged(_)))
    );
    cut_1_to_2(&r);
    wait_project(&sidecar_of(&s.path), |p| p.segments.len() == 1);
    r.send(UiCommand::Close);
    let off = Settings {
        autosave_project: false,
        ..Settings::default()
    };
    let m = r.log.mark();
    r.send(UiCommand::UpdateSettings(off));
    assert!(
        r.log
            .wait_after(m, 1, |e| matches!(e, SessionEvent::SettingsChanged(_)))
    );
    let t = generate(Sample::AvSecond);
    r.open(&t.path);
    r.at(1000);
    r.edit_ok(UiCommand::InsertCut);
    wait_project(&r.implicit(&t.path), |p| p.segments.len() == 1);
    assert!(!sidecar_of(&t.path).exists());
}

#[test]
fn turning_autosave_off_stops_rewriting_an_existing_sidecar() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_raw(&d.cfg, &d.data);
    r.open(&s.path);
    cut_1_to_2(&r);
    let side = sidecar_of(&s.path);
    wait_project(&side, |p| p.segments.len() == 1);
    let m = r.log.mark();
    r.send(UiCommand::UpdateSettings(Settings {
        autosave_project: false,
        ..Settings::default()
    }));
    assert!(
        r.log
            .wait_after(m, 1, |e| matches!(e, SessionEvent::SettingsChanged(_)))
    );
    r.at(3000);
    r.edit_ok(UiCommand::InsertCut);
    sleep(Duration::from_millis(900));
    assert_eq!(Project::read(&side).unwrap().segments.len(), 1);
}

#[test]
fn a_sidecar_after_a_gap_in_the_numbering_is_still_found() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_raw(&d.cfg, &d.data);
    r.open(&s.path);
    cut_1_to_2(&r);
    let side = sidecar_of(&s.path);
    wait_project(&side, |p| p.segments.len() == 1);
    let m = r.log.mark();
    r.send(UiCommand::Close);
    assert!(
        r.log
            .wait_after(m, 1, |e| segments_of(e).is_some_and(|s| s.is_empty()))
    );
    let third = s
        .path
        .with_file_name(format!("{}-3.sharpcut", stem(&s.path)));
    fs::rename(&side, &third).unwrap();
    let m = r.log.mark();
    r.send(UiCommand::OpenMedia(vec![s.path.clone()]));
    assert!(
        r.log
            .wait_after(m, 1, |e| segments_of(e).is_some_and(|s| s.len() == 1))
    );
    assert_eq!(
        last_explicit(&r).map(|p| fs::canonicalize(p).unwrap()),
        Some(fs::canonicalize(&third).unwrap())
    );
}

fn two_cuts(r: &Rig) -> (SegmentId, SegmentId) {
    cut_1_to_2(r);
    r.at(2400);
    r.edit_ok(UiCommand::InsertCut);
    r.at(3000);
    let segs = r.edit_ok(UiCommand::SetEnd);
    r.at(2200);
    r.send(UiCommand::UpdateSettings(Settings {
        autosave_project: false,
        select_cut_under_playhead: true,
        ..Settings::default()
    }));
    (segs[0].id, segs[1].id)
}

fn selections(r: &Rig, mark: usize) -> Vec<Option<SegmentId>> {
    sleep(Duration::from_millis(300));
    r.log
        .after(mark)
        .iter()
        .filter_map(|e| match e {
            SessionEvent::SegmentsChanged(_, s) => Some(*s),
            _ => None,
        })
        .collect()
}

#[test]
fn the_cut_under_the_playhead_is_selected_once_per_change() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&s.path);
    let (a, b) = two_cuts(&r);
    let m = r.log.mark();
    r.at(1400);
    r.at(1600);
    assert_eq!(selections(&r, m), [Some(a)]);
    let m = r.log.mark();
    r.send(UiCommand::Seek {
        target: ms(2600),
        scrub: true,
    });
    assert_eq!(selections(&r, m), [Some(b)]);
    let m = r.log.mark();
    r.at(2200);
    assert_eq!(selections(&r, m), [], "a gap keeps the selection");
}

#[test]
fn playback_moves_the_selection_without_fighting_a_list_click() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&s.path);
    let (a, b) = two_cuts(&r);
    r.at(1100);
    assert_eq!(selections(&r, 0).last(), Some(&Some(a)));
    let m = r.log.mark();
    r.send(UiCommand::SelectSegment(b));
    r.send(UiCommand::Play);
    sleep(Duration::from_millis(400));
    assert_eq!(selections(&r, m), [Some(b)], "still inside the first cut");
    let m = r.log.mark();
    r.send(UiCommand::SelectSegment(a));
    assert!(r.log.wait_after(
        m,
        1,
        |e| matches!(e, SessionEvent::SegmentsChanged(_, s) if *s == Some(b))
    ));
}

#[test]
fn following_the_playhead_can_be_turned_off() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&s.path);
    two_cuts(&r);
    r.send(UiCommand::UpdateSettings(Settings {
        autosave_project: false,
        select_cut_under_playhead: false,
        ..Settings::default()
    }));
    let m = r.log.mark();
    r.at(1400);
    assert_eq!(selections(&r, m), []);
}

fn zoomed() -> ViewState {
    ViewState {
        zoom: 4.0,
        scroll: 0.5,
    }
}

#[test]
fn a_view_change_alone_creates_no_project_file() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_raw(&d.cfg, &d.data);
    r.open(&s.path);
    r.send(UiCommand::SetView(zoomed()));
    r.send(UiCommand::Close);
    r.open(&s.path);
    assert!(!sidecar_of(&s.path).exists());
    assert!(!r.implicit(&s.path).exists());
}

#[test]
fn the_view_is_saved_into_an_existing_project_on_close_and_restored() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_raw(&d.cfg, &d.data);
    r.open(&s.path);
    cut_1_to_2(&r);
    let side = sidecar_of(&s.path);
    wait_project(&side, |p| {
        p.segments.len() == 1 && p.segments[0].end == EndSpec::At(ms(2000))
    });
    let before = fs::read(&side).unwrap();
    r.send(UiCommand::SetView(zoomed()));
    sleep(Duration::from_millis(1500));
    assert_eq!(fs::read(&side).unwrap(), before, "no autosave for the view");
    r.send(UiCommand::Close);
    wait_project(&side, |p| p.view == zoomed());
    let m = r.log.mark();
    r.open(&s.path);
    assert!(r.log.wait_after(
        m,
        1,
        |e| matches!(e, SessionEvent::View(v) if *v == zoomed())
    ));
    assert!(!side.with_extension("sharpcut.bak").exists());
}

fn video_folder(d: &Dirs) -> (PathBuf, Vec<PathBuf>) {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let dir = d.data.parent().unwrap().join("videos");
    fs::create_dir_all(&dir).unwrap();
    let dir = fs::canonicalize(dir).unwrap();
    let videos: Vec<PathBuf> = [("clip1.mp4", &a), ("clip2.mp4", &b), ("clip10.mp4", &a)]
        .iter()
        .map(|(n, s)| {
            let to = dir.join(n);
            fs::copy(&s.path, &to).unwrap();
            to
        })
        .collect();
    fs::write(dir.join("clip3.mp4"), b"not a video").unwrap();
    fs::write(dir.join("notes.txt"), b"x").unwrap();
    (dir, videos)
}

impl Rig {
    fn open_folder(&self, dir: &Path, add: bool) -> usize {
        let m = self.log.mark();
        let l = sharpcut_engine::folder::list_videos(dir).unwrap();
        self.send(UiCommand::OpenFolder {
            files: l.videos,
            skipped: l.skipped,
            add,
        });
        m
    }
}

fn last_segments(r: &Rig, m: usize) -> Vec<sharpcut_engine::Segment> {
    r.log
        .after(m)
        .iter()
        .filter_map(segments_of)
        .next_back()
        .unwrap_or_default()
}

fn segment_count(n: usize) -> impl Fn(&SessionEvent) -> bool {
    move |e| segments_of(e).is_some_and(|s| s.len() == n)
}

fn folder_toasts(r: &Rig, m: usize) -> Vec<MessageKey> {
    r.log.after(m).iter().filter_map(rejected).collect()
}

fn is_skip_toast(e: &SessionEvent) -> bool {
    matches!(rejected(e), Some(MessageKey::SessionFolderSkipped { .. }))
}

#[test]
fn folder_opens_the_first_clip_then_appends_the_rest_without_reopening() {
    let d = dirs();
    let (dir, videos) = video_folder(&d);
    let r = rig_in(&d.cfg, &d.data);
    r.session.set_test_hooks(TestHooks {
        scan_delay: Duration::from_millis(1500),
        ..TestHooks::default()
    });
    let m = r.open_folder(&dir, false);
    assert!(r.log.wait_after(m, 1, is_opened), "first clip not open");
    assert!(r.log.wait_after(m, 1, is_segments));
    assert_eq!(clips_of(&r, m), Some(1), "the rest must still be loading");
    r.send(UiCommand::Play);
    wait_clock_past(&r, ms(300));
    assert!(
        r.log.wait_after(m, 1, segment_count(3)),
        "clips not appended"
    );
    assert!(r.log.wait_after(m, 1, is_skip_toast));
    let segs = last_segments(&r, m);
    let names: Vec<&str> = segs.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["clip1.mp4", "clip2.mp4", "clip10.mp4"]);
    assert_eq!(clips_of(&r, m), Some(videos.len()));
    assert_eq!(r.log.after(m).iter().filter(|e| is_opened(e)).count(), 1);
    assert_eq!(
        folder_toasts(&r, m),
        [MessageKey::SessionFolderSkipped { count: 2 }]
    );
    assert!(
        !r.log
            .after(m)
            .iter()
            .any(|e| matches!(e, SessionEvent::UndoState { can_undo: true, .. }))
    );
}

#[test]
fn a_cut_made_while_a_folder_loads_survives_and_undoes_without_dropping_clips() {
    let d = dirs();
    let (dir, _) = video_folder(&d);
    let r = rig_in(&d.cfg, &d.data);
    r.session.set_test_hooks(TestHooks {
        scan_delay: Duration::from_millis(1500),
        ..TestHooks::default()
    });
    let m = r.open_folder(&dir, false);
    assert!(r.log.wait_after(m, 1, is_segments));
    r.at(1000);
    r.edit_ok(UiCommand::InsertCut);
    assert!(r.log.wait_after(m, 1, segment_count(3)));
    let m2 = r.log.mark();
    r.send(UiCommand::Undo);
    assert!(r.log.wait_after(m2, 1, is_segments));
    let segs = last_segments(&r, m2);
    assert_eq!(segs.len(), 3);
    assert!(
        !r.log
            .after(m2)
            .iter()
            .any(|e| spans_of(e).is_some_and(|n| n < 3))
    );
}

#[test]
fn folder_without_a_video_keeps_the_open_project() {
    let a = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&a.path);
    let empty = d.data.parent().unwrap().join("empty");
    fs::create_dir_all(&empty).unwrap();
    fs::write(empty.join("clip.mp4"), b"not a video").unwrap();
    let m = r.open_folder(&empty, false);
    assert!(r.log.wait_after(m, 1, |e| {
        rejected(e) == Some(MessageKey::SessionFolderNoVideos)
    }));
    assert_eq!(clips_of(&r, m), None);
    assert_eq!(folder_toasts(&r, m).len(), 1);
}

#[test]
fn folder_added_to_a_project_appends_its_videos() {
    let a = generate(Sample::AvH264);
    let d = dirs();
    let (dir, _) = video_folder(&d);
    let r = rig_in(&d.cfg, &d.data);
    r.open(&a.path);
    let m = r.open_folder(&dir, true);
    assert!(r.log.wait_after(m, 1, segment_count(4)));
    assert!(r.log.wait_after(m, 1, is_skip_toast));
    assert_eq!(clips_of(&r, m), Some(4));
    assert!(!r.log.after(m).iter().any(is_opened));
}

#[test]
fn opening_something_else_stops_a_folder_quietly() {
    let a = generate(Sample::AvH264);
    let d = dirs();
    let (dir, _) = video_folder(&d);
    let r = rig_in(&d.cfg, &d.data);
    r.session.set_test_hooks(TestHooks {
        scan_delay: Duration::from_millis(800),
        ..TestHooks::default()
    });
    let m = r.open_folder(&dir, false);
    assert!(r.log.wait_after(m, 1, is_segments));
    let m = r.log.mark();
    r.open(&a.path);
    sleep(Duration::from_millis(1500));
    assert_eq!(clips_of(&r, m), Some(1));
    assert!(folder_toasts(&r, m).is_empty());
}

#[test]
fn reopening_a_folder_restores_the_saved_cuts() {
    let d = dirs();
    let (dir, _) = video_folder(&d);
    let r = rig_raw(&d.cfg, &d.data);
    let m = r.open_folder(&dir, false);
    assert!(r.log.wait_after(m, 1, segment_count(3)));
    r.at(1000);
    let m = r.log.mark();
    r.send(UiCommand::SplitCut);
    assert!(r.log.wait_after(m, 1, segment_count(4)));
    r.send(UiCommand::Close);
    let m = r.open_folder(&dir, false);
    assert!(
        r.log.wait_after(m, 1, segment_count(4)),
        "cuts not restored"
    );
    assert!(r.log.wait_after(m, 1, is_skip_toast));
    assert_eq!(clips_of(&r, m), Some(3));
}

fn split_in_folder(r: &Rig, dir: &Path) {
    let m = r.open_folder(dir, false);
    assert!(r.log.wait_after(m, 1, segment_count(3)));
    r.at(1000);
    let m = r.log.mark();
    r.send(UiCommand::SplitCut);
    assert!(r.log.wait_after(m, 1, segment_count(4)));
    r.send(UiCommand::Close);
}

#[test]
fn a_video_added_to_the_folder_keeps_the_saved_cuts() {
    let d = dirs();
    let (dir, videos) = video_folder(&d);
    let r = rig_raw(&d.cfg, &d.data);
    split_in_folder(&r, &dir);
    fs::copy(&videos[0], dir.join("clip0.mp4")).unwrap();
    let m = r.open_folder(&dir, false);
    assert!(
        r.log.wait_after(m, 1, segment_count(5)),
        "cuts not restored"
    );
    let names: Vec<String> = last_segments(&r, m).into_iter().map(|s| s.name).collect();
    assert_eq!(names.last().unwrap(), "clip0.mp4");
    assert_eq!(clips_of(&r, m), Some(4));
}

#[test]
fn closing_while_a_folder_loads_keeps_the_cuts_for_the_next_open() {
    let d = dirs();
    let (dir, _) = video_folder(&d);
    let r = rig_raw(&d.cfg, &d.data);
    r.session.set_test_hooks(TestHooks {
        scan_delay: Duration::from_millis(600),
        ..TestHooks::default()
    });
    let m = r.open_folder(&dir, false);
    assert!(r.log.wait_after(m, 1, segment_count(2)));
    r.at(1000);
    let m = r.log.mark();
    r.send(UiCommand::SplitCut);
    assert!(r.log.wait_after(m, 1, segment_count(3)));
    r.send(UiCommand::Close);
    r.session.set_test_hooks(TestHooks::default());
    let m = r.open_folder(&dir, false);
    assert!(
        r.log.wait_after(m, 1, segment_count(4)),
        "cuts not restored"
    );
    assert_eq!(clips_of(&r, m), Some(3));
}

#[test]
fn a_truncated_video_in_the_folder_does_not_hide_the_saved_cuts() {
    let d = dirs();
    let (dir, videos) = video_folder(&d);
    let bytes = fs::read(&videos[0]).unwrap();
    fs::write(dir.join("clip5.mp4"), &bytes[..bytes.len() / 2]).unwrap();
    let r = rig_raw(&d.cfg, &d.data);
    split_in_folder(&r, &dir);
    let m = r.open_folder(&dir, false);
    assert!(
        r.log.wait_after(m, 1, segment_count(4)),
        "cuts not restored"
    );
}

#[test]
fn replacing_the_project_while_a_folder_is_being_added_is_reported() {
    let a = generate(Sample::AvH264);
    let d = dirs();
    let (dir, _) = video_folder(&d);
    let r = rig_in(&d.cfg, &d.data);
    r.open(&a.path);
    r.session.set_test_hooks(TestHooks {
        scan_delay: Duration::from_millis(800),
        ..TestHooks::default()
    });
    let m = r.open_folder(&dir, true);
    r.open(&a.path);
    assert!(r.log.wait_after(m, 1, |e| {
        rejected(e) == Some(MessageKey::SessionAddFailed)
    }));
}

#[cfg(unix)]
#[test]
fn a_read_only_folder_left_while_loading_keeps_the_cuts() {
    use std::os::unix::fs::PermissionsExt;
    let d = dirs();
    let (dir, _) = video_folder(&d);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
    let r = rig_raw(&d.cfg, &d.data);
    r.session.set_test_hooks(TestHooks {
        scan_delay: Duration::from_millis(600),
        ..TestHooks::default()
    });
    let m = r.open_folder(&dir, false);
    assert!(r.log.wait_after(m, 1, segment_count(2)));
    r.at(1000);
    let m = r.log.mark();
    r.send(UiCommand::SplitCut);
    assert!(r.log.wait_after(m, 1, segment_count(3)));
    r.send(UiCommand::Close);
    r.session.set_test_hooks(TestHooks::default());
    let m = r.open_folder(&dir, false);
    let restored = r.log.wait_after(m, 1, segment_count(4));
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(restored, "cuts not restored");
}

fn saved_then_lost(d: &Dirs) -> (PathBuf, PathBuf, TempDir) {
    let s = generate(Sample::AvH264);
    let media = tempfile::tempdir().unwrap();
    let file = media.path().join("trip.mp4");
    fs::copy(&s.path, &file).unwrap();
    let mut p = project_for(&file, (1000, 2000));
    for (a, b) in [(3000, 3500), (5000, 5500)] {
        p.segments.push(SegmentData {
            clip: ClipId(0),
            start: ms(a),
            end: EndSpec::At(ms(b)),
            name: String::new(),
            color: (1, 2, 3),
        });
    }
    let proj = d.data.join("trip.sharpcut");
    p.write(&proj).unwrap();
    let moved = media.path().join("elsewhere.mp4");
    fs::rename(&file, &moved).unwrap();
    (proj, moved, media)
}

fn open_missing(r: &Rig, proj: &Path) {
    let m = r.log.mark();
    r.send(UiCommand::OpenProject(proj.to_path_buf()));
    assert!(
        r.log
            .wait_after(m, 1, |e| matches!(e, SessionEvent::Stale(_)))
    );
}

#[test]
fn a_relink_that_would_drop_segments_asks_and_writes_nothing() {
    let short = generate(Sample::AvSecond);
    let d = dirs();
    let (proj, _, _media) = saved_then_lost(&d);
    let original = fs::read_to_string(&proj).unwrap();
    let r = rig_in(&d.cfg, &d.data);
    open_missing(&r, &proj);
    let m = r.log.mark();
    r.send(UiCommand::Relink {
        clip: ClipId(0),
        path: short.path.clone(),
    });
    assert!(r.log.wait_after(m, 1, |e| matches!(
        e,
        SessionEvent::RelinkConfirm { dropped: 1, .. }
    )));
    r.send(UiCommand::Close);
    drop(r);
    assert_eq!(fs::read_to_string(&proj).unwrap(), original);
}

#[test]
fn a_confirmed_wrong_relink_keeps_the_segments_for_the_right_file() {
    let short = generate(Sample::AvSecond);
    let d = dirs();
    let (proj, right, _media) = saved_then_lost(&d);
    let original = fs::read_to_string(&proj).unwrap();
    let r = rig_in(&d.cfg, &d.data);
    open_missing(&r, &proj);
    let m = r.log.mark();
    r.send(UiCommand::RelinkAnyway {
        clip: ClipId(0),
        path: short.path.clone(),
    });
    assert!(r.log.wait_after(m, 1, |e| matches!(
        e,
        SessionEvent::Stale(s) if s.iter().any(|(_, s)| *s == Staleness::MediaChanged)
    )));
    assert_eq!(
        fs::read_to_string(&proj).unwrap(),
        original,
        "auto-save off"
    );
    let m = r.log.mark();
    r.send(UiCommand::Relink {
        clip: ClipId(0),
        path: right,
    });
    assert!(
        r.log
            .wait_after(m, 1, |e| segments_of(e).is_some_and(|s| s.len() == 3))
    );
    r.send(UiCommand::Save);
    wait_project(&proj, |p| {
        let order: Vec<_> = p.segments.iter().map(|s| s.start).collect();
        order == [ms(1000), ms(3000), ms(5000)] && p.clips[0].size > 0
    });
}

#[test]
fn saving_after_a_wrong_relink_still_holds_the_dropped_segments() {
    let short = generate(Sample::AvSecond);
    let d = dirs();
    let (proj, _, _media) = saved_then_lost(&d);
    let r = rig_raw(&d.cfg, &d.data);
    open_missing(&r, &proj);
    let m = r.log.mark();
    r.send(UiCommand::RelinkAnyway {
        clip: ClipId(0),
        path: short.path.clone(),
    });
    assert!(r.log.wait_after(m, 1, is_opened));
    r.send(UiCommand::Close);
    drop(r);
    assert_eq!(Project::read(&proj).unwrap().segments.len(), 3);
}

fn unsaved(on: bool) -> impl Fn(&SessionEvent) -> bool {
    move |e| matches!(e, SessionEvent::Unsaved(u) if *u == on)
}

fn unsaved_cut(r: &Rig, d: &Dirs, media: &Path) -> PathBuf {
    r.open(media);
    let proj = d.data.join("p.sharpcut");
    let m = r.log.mark();
    r.send(UiCommand::SaveAs(proj.clone()));
    assert!(
        r.log
            .wait_after(m, 1, |e| matches!(e, SessionEvent::ProjectState(_)))
    );
    let m = r.log.mark();
    cut_1_to_2(r);
    assert!(r.log.wait_after(m, 1, unsaved(true)), "not flagged unsaved");
    proj
}

#[test]
fn autosave_off_flags_unsaved_changes_and_save_writes_them() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    let proj = unsaved_cut(&r, &d, &s.path);
    assert!(Project::read(&proj).unwrap().segments.is_empty());
    let m = r.log.mark();
    r.send(UiCommand::Save);
    assert!(r.log.wait_after(m, 1, unsaved(false)));
    assert_eq!(Project::read(&proj).unwrap().segments.len(), 1);
}

#[test]
fn save_then_saves_before_opening_and_a_plain_open_discards() {
    let s = generate(Sample::AvH264);
    let other = generate(Sample::AvSecond);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    let proj = unsaved_cut(&r, &d, &s.path);
    let m = r.log.mark();
    r.send(UiCommand::SaveThen(Box::new(UiCommand::OpenMedia(vec![
        other.path.clone(),
    ]))));
    assert!(r.log.wait_after(m, 1, unsaved(false)));
    assert!(r.log.wait_after(m, 1, is_opened));
    assert_eq!(Project::read(&proj).unwrap().segments.len(), 1);
}

#[test]
fn turning_autosave_on_writes_what_was_unsaved() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    let proj = unsaved_cut(&r, &d, &s.path);
    r.send(UiCommand::UpdateSettings(Settings::default()));
    wait_project(&proj, |p| p.segments.len() == 1);
}

#[test]
fn a_video_moved_with_its_sidecar_reopens_with_its_segments() {
    let s = generate(Sample::AvH264);
    let root = tempfile::tempdir().unwrap();
    let (old, new) = (root.path().join("old"), root.path().join("new"));
    fs::create_dir(&old).unwrap();
    fs::copy(&s.path, old.join("a.mp4")).unwrap();
    let d = dirs();
    let r = rig_raw(&d.cfg, &d.data);
    r.open(&old.join("a.mp4"));
    cut_1_to_2(&r);
    wait_project(&old.join("a.sharpcut"), |p| p.segments.len() == 1);
    r.send(UiCommand::Close);
    drop(r);
    fs::rename(&old, &new).unwrap();
    for open in [
        UiCommand::OpenMedia(vec![new.join("a.mp4")]),
        UiCommand::OpenProject(new.join("a.sharpcut")),
    ] {
        let r = rig_raw(&d.cfg, &d.data);
        let m = r.log.mark();
        r.send(open.clone());
        assert!(
            r.log
                .wait_after(m, 1, |e| segments_of(e).is_some_and(|s| s.len() == 1)),
            "{open:?}"
        );
    }
    assert!(!new.join("a-2.sharpcut").exists());
}

#[test]
fn volume_and_mute_persist_and_survive_other_settings_changes() {
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.send(UiCommand::SetVolume(0.1));
    r.send(UiCommand::SetMuted(true));
    let m = r.log.mark();
    r.send(UiCommand::UpdateSettings(Settings {
        segments_collapsed: true,
        ..Settings::default()
    }));
    assert!(r.log.wait_after(m, 1, |e| matches!(
        e,
        SessionEvent::SettingsChanged(s) if s.volume == 0.1 && s.muted && s.segments_collapsed
    )));
    r.send(UiCommand::SetVolume(0.3));
    let file = settings_path(&d.cfg);
    let end = Instant::now() + WAIT;
    while Settings::load(&file).volume != 0.3 {
        assert!(Instant::now() < end, "volume never saved");
        sleep(Duration::from_millis(20));
    }
    r.send(UiCommand::SetMuted(false));
    drop(r);
    assert!(!Settings::load(&file).muted, "not saved at shutdown");
}

#[test]
fn a_recovery_reopen_keeps_undo_history() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&a.path);
    refuse(&r);
    let m = r.add(&[&b.path]);
    assert!(r.log.wait_after(m, 1, is_opened));
    let reopened = r
        .log
        .after(m)
        .iter()
        .position(|e| matches!(e, SessionEvent::Player(Event::OpenStarted)))
        .unwrap();
    assert!(r.log.wait_after(m + reopened, 1, |e| matches!(
        e,
        SessionEvent::UndoState { .. }
    )));
    sleep(Duration::from_millis(200));
    let last = r
        .log
        .after(m + reopened)
        .iter()
        .rev()
        .find_map(|e| match e {
            SessionEvent::UndoState { can_undo, .. } => Some(*can_undo),
            _ => None,
        });
    assert_eq!(last, Some(true));
}

#[test]
fn editing_with_no_video_is_rejected() {
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    for command in [
        UiCommand::InsertCut,
        UiCommand::SplitCut,
        UiCommand::RemoveCut,
        UiCommand::SetStart,
        UiCommand::SetEnd,
        UiCommand::PrevCut,
        UiCommand::NextCut,
        UiCommand::Undo,
        UiCommand::Redo,
    ] {
        let what = format!("{command:?}");
        let m = r.log.mark();
        r.send(command);
        assert!(
            r.log
                .wait_after(m, 1, |e| rejected(e) == Some(MessageKey::EditNoVideo)),
            "{what}"
        );
    }
}

/// Copies, so a file beside them is not seen by other tests.
fn own_copy(dir: &Path, sample: Sample, name: &str) -> PathBuf {
    let to = dir.join(name);
    fs::copy(&generate(sample).path, &to).unwrap();
    fs::canonicalize(to).unwrap()
}

fn write_llc(path: &Path, media: &str) -> Vec<u8> {
    let text = format!(
        "{{version: 1, mediaFileName: '{media}', cutSegments: [{{start: 1, end: 2, name: 'one'}}, {{start: 3, name: 'two'}}]}}"
    );
    fs::write(path, &text).unwrap();
    text.into_bytes()
}

fn names(segs: &[sharpcut_engine::Segment]) -> Vec<String> {
    segs.iter().map(|s| s.name.clone()).collect()
}

fn latest_segments(r: &Rig) -> Vec<sharpcut_engine::Segment> {
    r.log
        .all()
        .iter()
        .filter_map(segments_of)
        .next_back()
        .unwrap()
}

fn noticed(r: &Rig, key: MessageKey) -> bool {
    r.log.wait_after(
        0,
        1,
        |e| matches!(e, SessionEvent::Player(Event::Notice(k)) if *k == key),
    )
}

#[test]
fn opening_a_video_imports_the_llc_beside_it() {
    let d = dirs();
    let media = tempfile::tempdir().unwrap();
    let video = own_copy(media.path(), Sample::AvH264, "v.mp4");
    let llc = media.path().join("v-proj.llc");
    let before = write_llc(&llc, "v.mp4");
    let r = rig_in(&d.cfg, &d.data);
    r.open(&video);
    let segs = latest_segments(&r);
    assert_eq!(names(&segs), ["one", "two"]);
    assert_eq!((segs[0].start, segs[0].end), (ms(1000), Some(ms(2000))));
    assert!(noticed(
        &r,
        MessageKey::LlcImported {
            name: "v-proj.llc".into()
        }
    ));
    r.send(UiCommand::Close);
    drop(r);
    assert_eq!(fs::read(&llc).unwrap(), before);
    assert_eq!(fs::read_dir(media.path()).unwrap().count(), 2);
}

#[test]
fn a_saved_project_wins_over_the_llc() {
    let d = dirs();
    let media = tempfile::tempdir().unwrap();
    let video = own_copy(media.path(), Sample::AvH264, "v.mp4");
    let r = rig_in(&d.cfg, &d.data);
    r.open(&video);
    cut_1_to_2(&r);
    wait_project(&r.implicit(&video), |p| p.segments.len() == 1);
    close(&r);
    write_llc(&media.path().join("v.llc"), "v.mp4");
    r.open(&video);
    assert_eq!(latest_segments(&r).len(), 1);

    let d = dirs();
    Project {
        format_version: 1,
        clips: vec![MediaRef {
            id: ClipId(0),
            path: PathBuf::from("elsewhere.mp4"),
            size: 1,
            mtime_unix_ms: 1,
            duration: None,
        }],
        segments: Vec::new(),
        audio_track: None,
        view: ViewState::default(),
        markers: Vec::new(),
        detections: Vec::new(),
        working_folder: None,
    }
    .write(&media.path().join("v.sharpcut"))
    .unwrap();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&video);
    assert!(latest_segments(&r).is_empty());
}

#[test]
fn a_broken_or_foreign_llc_still_opens_the_video() {
    let d = dirs();
    let media = tempfile::tempdir().unwrap();
    let video = own_copy(media.path(), Sample::AvH264, "v.mp4");
    let llc = media.path().join("v-proj.llc");
    for text in [
        "{ nope",
        "{mediaFileName: 'w.mp4', cutSegments: [{start: 1}]}",
    ] {
        fs::write(&llc, text).unwrap();
        let r = rig_in(&d.cfg, &d.data);
        r.open(&video);
        assert!(latest_segments(&r).is_empty());
        assert!(noticed(
            &r,
            MessageKey::LlcUnusable {
                name: "v-proj.llc".into()
            }
        ));
    }
}

#[test]
fn several_videos_import_their_own_llc() {
    let d = dirs();
    let media = tempfile::tempdir().unwrap();
    let a = own_copy(media.path(), Sample::AvH264, "a.mp4");
    let b = own_copy(media.path(), Sample::AvSecond, "b.mp4");
    write_llc(&media.path().join("b-proj.llc"), "b.mp4");
    let r = rig_in(&d.cfg, &d.data);
    let m = r.log.mark();
    r.send(UiCommand::OpenMedia(vec![a, b]));
    assert!(r.log.wait_after(m, 1, is_markers));
    let segs = latest_segments(&r);
    assert_eq!(names(&segs), ["a.mp4", "one", "two"]);
    assert_eq!(segs[1].clip, ClipId(1));
}

#[test]
fn a_folder_imports_for_the_first_and_later_videos() {
    let d = dirs();
    let media = tempfile::tempdir().unwrap();
    let a = own_copy(media.path(), Sample::AvH264, "a.mp4");
    let b = own_copy(media.path(), Sample::AvSecond, "b.mp4");
    write_llc(&media.path().join("a-proj.llc"), "a.mp4");
    write_llc(&media.path().join("b-proj.llc"), "b.mp4");
    let r = rig_in(&d.cfg, &d.data);
    r.send(UiCommand::OpenFolder {
        files: vec![a, b],
        skipped: 0,
        add: false,
    });
    assert!(r.log.wait_after(0, 1, |e| {
        segments_of(e).is_some_and(|s| names(&s) == ["one", "two", "one", "two"])
    }));
    assert!(noticed(
        &r,
        MessageKey::LlcImported {
            name: "b-proj.llc".into()
        }
    ));
    assert!(
        !r.log
            .all()
            .iter()
            .any(|e| matches!(e, SessionEvent::UndoState { can_undo: true, .. }))
    );
}

#[test]
fn an_added_video_brings_its_llc_in_one_undo_step() {
    let d = dirs();
    let media = tempfile::tempdir().unwrap();
    let a = own_copy(media.path(), Sample::AvH264, "a.mp4");
    let b = own_copy(media.path(), Sample::AvSecond, "b.mp4");
    write_llc(&media.path().join("b.llc"), "b.mp4");
    let r = rig_in(&d.cfg, &d.data);
    r.open(&a);
    let m = r.log.mark();
    r.send(UiCommand::AddMedia(vec![b]));
    assert!(r.log.wait_after(m, 1, |e| {
        segments_of(e).is_some_and(|s| names(&s) == ["a.mp4", "one", "two"])
    }));
    assert!(noticed(
        &r,
        MessageKey::LlcImported {
            name: "b.llc".into()
        }
    ));
    assert!(r.edit_ok(UiCommand::Undo).is_empty());
    assert_eq!(names(&r.edit_ok(UiCommand::Redo)), ["a.mp4", "one", "two"]);
}

fn on_disk(dir: &Path) -> Vec<(String, Vec<u8>, std::time::SystemTime)> {
    listing(dir)
        .into_iter()
        .map(|n| {
            let p = dir.join(&n);
            let changed = fs::metadata(&p).unwrap().modified().unwrap();
            (n, fs::read(&p).unwrap_or_default(), changed)
        })
        .collect()
}

fn close(r: &Rig) {
    let m = r.log.mark();
    r.send(UiCommand::Close);
    assert!(r.log.wait_after(m, 1, is_markers), "not closed");
}

fn browse(r: &Rig) {
    r.send(UiCommand::SetView(zoomed()));
    r.send(UiCommand::SetAudioTrack(0));
    r.at(1500);
    r.send(UiCommand::Play);
    r.send(UiCommand::Pause);
    r.send(UiCommand::SelectAt(ms(1500)));
    // Past the autosave delay.
    sleep(Duration::from_millis(1500));
}

#[test]
fn opening_and_browsing_a_saved_project_writes_nothing() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let dir = s.path.parent().unwrap().to_path_buf();
    let side = sidecar_of(&s.path);
    project_for(&s.path, (500, 900)).write(&side).unwrap();
    let before = on_disk(&dir);
    let r = rig_raw(&d.cfg, &d.data);
    r.open(&s.path);
    browse(&r);
    close(&r);
    let m = r.log.mark();
    r.send(UiCommand::OpenProject(side));
    assert!(r.log.wait_after(m, 1, is_segments));
    browse(&r);
    close(&r);
    assert_eq!(on_disk(&dir), before);
}

#[test]
fn a_change_saves_the_view_and_audio_track_with_it() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let side = sidecar_of(&s.path);
    project_for(&s.path, (500, 900)).write(&side).unwrap();
    let r = rig_raw(&d.cfg, &d.data);
    r.open(&s.path);
    r.at(1000);
    r.edit_ok(UiCommand::InsertCut);
    wait_project(&side, |p| p.segments.len() == 2);
    r.send(UiCommand::SetView(zoomed()));
    r.send(UiCommand::SetAudioTrack(0));
    close(&r);
    wait_project(&side, |p| p.view == zoomed() && p.audio_track == Some(0));
}

#[test]
fn edits_that_change_nothing_write_nothing() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let dir = s.path.parent().unwrap().to_path_buf();
    let side = sidecar_of(&s.path);
    project_for(&s.path, (1000, 2000)).write(&side).unwrap();
    let before = on_disk(&dir);
    let r = rig_raw(&d.cfg, &d.data);
    r.open(&s.path);
    let id = r
        .log
        .all()
        .iter()
        .filter_map(segments_of)
        .next_back()
        .unwrap()[0]
        .id;
    r.edit_ok(UiCommand::Rename {
        id,
        name: "late".into(),
    });
    r.edit_ok(UiCommand::Undo);
    r.send(UiCommand::StoreMarkers {
        path: s.path.clone(),
        markers: Vec::new(),
    });
    sleep(Duration::from_millis(1500));
    close(&r);
    r.send(UiCommand::StoreMarkers {
        path: s.path.clone(),
        markers: Vec::new(),
    });
    r.open(&s.path);
    assert_eq!(on_disk(&dir), before);
}

#[test]
fn a_video_with_an_llc_is_written_only_after_a_change() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let dir = s.path.parent().unwrap().to_path_buf();
    let name = s.path.file_name().unwrap().to_string_lossy().into_owned();
    write_llc(&dir.join(format!("{}-proj.llc", stem(&s.path))), &name);
    let before = on_disk(&dir);
    let r = rig_raw(&d.cfg, &d.data);
    r.open(&s.path);
    browse(&r);
    close(&r);
    assert_eq!(on_disk(&dir), before);
}

#[test]
fn a_converted_project_is_written_at_the_first_change() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let v1dir = tempfile::tempdir().unwrap();
    let v1 = write_v1(v1dir.path(), &s.path.to_string_lossy());
    let canon = fs::canonicalize(&v1).unwrap();
    let out = v1dir.path().join("old.sharpcut");
    let before = on_disk(v1dir.path());
    let r = rig_raw(&d.cfg, &d.data);
    let store = ProjectStore::new(d.data.clone());
    let recents = || -> Vec<PathBuf> { store.recents().into_iter().map(|e| e.path).collect() };

    let m = r.log.mark();
    r.send(UiCommand::OpenProject(v1.clone()));
    assert!(r.log.wait_after(m, 1, is_markers));
    browse(&r);
    close(&r);
    assert_eq!(on_disk(v1dir.path()), before);
    assert_eq!(recents(), std::slice::from_ref(&canon));

    let m = r.log.mark();
    r.send(UiCommand::OpenProject(canon));
    assert!(r.log.wait_after(m, 1, is_markers));
    let m = r.log.mark();
    r.at(2900);
    r.edit_ok(UiCommand::InsertCut);
    wait_project(&out, |p| p.segments.len() == 2);
    assert!(
        r.log
            .wait_after(m, 1, |e| matches!(e, SessionEvent::Recents(_)))
    );
    assert_eq!(recents(), [fs::canonicalize(&out).unwrap()]);
    assert_eq!(listing(v1dir.path()), ["old.json", "old.sharpcut"]);
}

#[test]
fn save_writes_a_converted_project_without_a_change() {
    let s = generate(Sample::AvH264);
    let d = dirs();
    let v1dir = tempfile::tempdir().unwrap();
    let v1 = write_v1(v1dir.path(), &s.path.to_string_lossy());
    let r = rig_in(&d.cfg, &d.data);
    let m = r.log.mark();
    r.send(UiCommand::OpenProject(v1));
    assert!(r.log.wait_after(m, 1, is_markers));
    assert!(!v1dir.path().join("old.sharpcut").exists());
    r.send(UiCommand::Save);
    wait_project(&v1dir.path().join("old.sharpcut"), |p| {
        p.segments.len() == 1
    });
}

#[test]
fn a_converted_llc_wins_when_its_video_is_opened() {
    let d = dirs();
    let media = tempfile::tempdir().unwrap();
    let video = own_copy(media.path(), Sample::AvH264, "v.mp4");
    let llc = media.path().join("v-proj.llc");
    write_llc(&llc, "v.mp4");
    let r = rig_raw(&d.cfg, &d.data);
    let m = r.log.mark();
    r.send(UiCommand::OpenProject(fs::canonicalize(&llc).unwrap()));
    assert!(r.log.wait_after(m, 1, is_markers));
    r.at(500);
    r.edit_ok(UiCommand::InsertCut);
    let converted = media.path().join("v-proj.sharpcut");
    wait_project(&converted, |p| p.segments.len() == 3);
    close(&r);
    r.open(&video);
    assert_eq!(latest_segments(&r).len(), 3);
}

#[test]
fn clips_still_to_be_appended_are_announced() {
    let d = dirs();
    let (dir, _) = video_folder(&d);
    let r = rig_in(&d.cfg, &d.data);
    let m = r.open_folder(&dir, false);
    let appending =
        |on: bool| move |e: &SessionEvent| matches!(e, SessionEvent::Appending(o) if *o == on);
    assert!(r.log.wait_after(m, 1, appending(true)));
    assert!(r.log.wait_after(m, 1, appending(false)));
    assert_eq!(
        clips_of(&r, m),
        Some(3),
        "reported before the last clip was in"
    );
}

#[test]
fn opening_a_missing_file_says_it_was_not_found() {
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    let m = r.log.mark();
    r.send(UiCommand::OpenMedia(vec!["/nonexistent/x.mp4".into()]));
    assert!(
        r.log
            .wait_after(m, 1, |e| rejected(e) == Some(MessageKey::MediaNotFound))
    );
}

#[test]
fn undoing_an_add_leaves_the_single_clip_project_current_and_the_two_clip_file_gone() {
    let a = generate(Sample::AvH264);
    let b = generate(Sample::AvSecond);
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&a.path);
    r.at(1000);
    r.edit_ok(UiCommand::InsertCut);
    let m = r.add(&[&b.path]);
    assert!(r.log.wait_after(m, 1, playlist_len(2)));
    let two = r.implicit_all(&[&a.path, &b.path]);
    wait_project(&two, |p| p.clips.len() == 2);
    r.edit_ok(UiCommand::Undo);
    let one = wait_project(&r.implicit(&a.path), |p| p.clips.len() == 1);
    assert_eq!(one.clips.len(), 1);
    sleep(Duration::from_millis(1500));
    assert!(!two.exists(), "stale two-clip project: {two:?}");
}

/// 12 s with a keyframe every second, so 4 s parts meet at 4 s and 8 s.
fn twelve_seconds(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    fs::copy(
        &sharpcut_testmedia::generate(Kind::ClosedGop, Cont::Mp4).path,
        &path,
    )
    .unwrap();
    path
}

fn slow_split() -> TestHooks {
    TestHooks {
        scan_delay: Duration::from_millis(500),
        ..TestHooks::default()
    }
}

fn splitting(media: &[PathBuf], hooks: TestHooks) -> (Rig, Dirs) {
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    r.open(&media[0]);
    for more in &media[1..] {
        r.edit_ok(UiCommand::AddMedia(vec![more.clone()]));
    }
    r.session.set_test_hooks(TestHooks {
        split_seconds: Some(4),
        ..hooks
    });
    (r, d)
}

fn is_split_done(e: &SessionEvent) -> bool {
    matches!(e, SessionEvent::SplitEveryDone)
}

/// What the session holds now: any edit reports it.
fn spans_after(r: &Rig, c: UiCommand) -> Vec<(u64, f64, f64)> {
    r.edit_ok(c)
        .iter()
        .map(|s| {
            let end = s.end.unwrap().to_seconds();
            (s.clip.0, s.start.to_seconds(), end)
        })
        .collect()
}

/// Returns the events of the whole command.
fn split_every(r: &Rig) -> Vec<SessionEvent> {
    let m = r.log.mark();
    r.send(UiCommand::SplitEvery { minutes: 1 });
    assert!(r.log.wait_after(m, 1, is_split_done), "no answer");
    r.log.after(m)
}

#[test]
fn split_every_takes_the_video_under_the_playhead() {
    let tmp = tempfile::tempdir().unwrap();
    let media = [
        twelve_seconds(tmp.path(), "a.mp4"),
        twelve_seconds(tmp.path(), "b.mp4"),
    ];
    let (r, _d) = splitting(&media, TestHooks::default());
    r.at(14_000);
    let events = split_every(&r);
    let new = events.iter().filter_map(segments_of).next_back().unwrap();
    let got: Vec<(u64, f64)> = new
        .iter()
        .map(|s| (s.clip.0, s.start.to_seconds()))
        .collect();
    assert_eq!(got, [(0, 0.0), (1, 0.0), (1, 4.0), (1, 8.0)]);
    assert!(events.iter().all(|e| rejected(e).is_none()));
    // One step: a single undo is back to both files whole.
    let undone = spans_after(&r, UiCommand::Undo);
    assert_eq!(undone, [(0, 0.0, 12.0), (1, 0.0, 12.0)]);
}

#[test]
fn a_late_result_after_close_is_dropped() {
    let tmp = tempfile::tempdir().unwrap();
    let media = [twelve_seconds(tmp.path(), "a.mp4")];
    let (r, _d) = splitting(&media, slow_split());
    let m = r.log.mark();
    r.send(UiCommand::SplitEvery { minutes: 1 });
    r.send(UiCommand::Close);
    r.open(&media[0]);
    assert!(r.log.wait_after(m, 1, is_split_done), "no answer");
    // Past the delay, so a scan that went on would have answered.
    sleep(Duration::from_secs(1));
    let after = r.log.after(m);
    assert!(after.iter().all(|e| rejected(e).is_none()), "{after:?}");
    let mut segments = after.iter().filter_map(segments_of);
    assert!(segments.all(|s| s.is_empty()));
}

#[test]
fn an_edit_during_the_scan_wins() {
    let tmp = tempfile::tempdir().unwrap();
    let media = [twelve_seconds(tmp.path(), "a.mp4")];
    let (r, _d) = splitting(&media, slow_split());
    let m = r.log.mark();
    r.send(UiCommand::SplitEvery { minutes: 1 });
    r.at(2000);
    r.edit_ok(UiCommand::InsertCut);
    assert!(r.log.wait_after(m, 1, is_split_done), "no answer");
    assert!(r.log.after(m).iter().all(|e| rejected(e).is_none()));
    r.at(6000);
    let spans = spans_after(&r, UiCommand::SetEnd);
    assert_eq!(spans, [(0, 2.0, 6.0)]);
}

#[test]
fn a_cancelled_split_every_changes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let media = [twelve_seconds(tmp.path(), "a.mp4")];
    let (r, _d) = splitting(&media, slow_split());
    let m = r.log.mark();
    r.send(UiCommand::SplitEvery { minutes: 1 });
    r.send(UiCommand::CancelSplitEvery);
    sleep(Duration::from_secs(1));
    let after = r.log.after(m);
    assert!(!after.iter().any(|e| is_split_done(e) || is_segments(e)));
}

#[test]
fn split_every_with_one_part_keeps_the_segments() {
    let tmp = tempfile::tempdir().unwrap();
    let media = [twelve_seconds(tmp.path(), "a.mp4")];
    let (r, _d) = splitting(&media, TestHooks::default());
    r.session.set_test_hooks(TestHooks::default());
    let events = split_every(&r);
    assert!(
        !events
            .iter()
            .any(|e| is_segments(e) || rejected(e).is_some())
    );
}

#[test]
fn split_every_remembers_the_length() {
    let d = dirs();
    let r = rig_in(&d.cfg, &d.data);
    let m = r.log.mark();
    r.send(UiCommand::SplitEvery { minutes: 45 });
    assert!(r.log.wait_after(m, 1, is_split_done), "no answer");
    let told = r.log.after(m);
    assert!(
        told.iter()
            .any(|e| matches!(rejected(e), Some(MessageKey::EditNoVideo)))
    );
    assert!(told.iter().any(|e| matches!(
        e,
        SessionEvent::SettingsChanged(s) if s.split_minutes == 45
    )));
    drop(r);
    assert_eq!(Settings::load(&settings_path(&d.cfg)).split_minutes, 45);
}

#[test]
fn a_scan_that_finished_before_close_does_not_reach_the_reopened_file() {
    let tmp = tempfile::tempdir().unwrap();
    let media = [twelve_seconds(tmp.path(), "a.mp4")];
    let gate = gate::Gate::default();
    let held = gate.clone();
    let (r, _d) = splitting(
        &media,
        TestHooks {
            after_split_scan: Some(Arc::new(move || held.hold())),
            ..TestHooks::default()
        },
    );
    r.send(UiCommand::SplitEvery { minutes: 1 });
    gate.wait_reached();

    let m = r.log.mark();
    r.send(UiCommand::Close);
    let closed =
        |e: &SessionEvent| matches!(e, SessionEvent::ProjectState(i) if i.clips.is_empty());
    assert!(r.log.wait_after(m, 1, closed), "not closed");
    let m = r.log.mark();
    r.send(UiCommand::OpenMedia(media.to_vec()));
    assert!(r.log.wait_after(m, 1, is_segments), "not reopened");

    let m = r.log.mark();
    gate.open();
    assert!(r.log.wait_after(m, 1, is_split_done), "no answer");
    let after = r.log.after(m);
    assert!(
        !after
            .iter()
            .any(|e| is_segments(e) || rejected(e).is_some()),
        "{after:?}"
    );
}

#[test]
fn a_file_that_grew_is_split_up_to_the_length_it_had() {
    let tmp = tempfile::tempdir().unwrap();
    let media = [twelve_seconds(tmp.path(), "a.mp4")];
    let (r, _d) = splitting(&media, TestHooks::default());
    r.session.set_test_hooks(TestHooks {
        split_seconds: Some(5),
        ..TestHooks::default()
    });
    // Written on while it was open: now 24 s.
    let grown = tmp.path().join("grown.mp4");
    let status = std::process::Command::new(sharpcut_testmedia::ffmpeg_bin())
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-stream_loop",
            "1",
            "-i",
        ])
        .arg(&media[0])
        .args(["-c", "copy"])
        .arg(&grown)
        .status()
        .unwrap();
    assert!(status.success());
    // In place: a rename over a file the player holds open fails on Windows.
    fs::write(&media[0], fs::read(&grown).unwrap()).unwrap();

    let events = split_every(&r);
    assert!(events.iter().all(|e| rejected(e).is_none()));
    let new = events.iter().filter_map(segments_of).next_back().unwrap();
    let got: Vec<(f64, f64)> = new
        .iter()
        .map(|s| (s.start.to_seconds(), s.end.unwrap().to_seconds()))
        .collect();
    assert_eq!(got, [(0.0, 5.0), (5.0, 12.0)]);
}

#[test]
fn a_panic_in_the_split_scan_still_answers() {
    let tmp = tempfile::tempdir().unwrap();
    let media = [twelve_seconds(tmp.path(), "a.mp4")];
    let panics = Arc::new(AtomicBool::new(true));
    let (r, _d) = splitting(
        &media,
        TestHooks {
            scan_panics: Some(panics.clone()),
            ..TestHooks::default()
        },
    );
    let events = split_every(&r);
    let errors: Vec<MessageKey> = events.iter().filter_map(rejected).collect();
    assert_eq!(errors, [MessageKey::SessionInternalError]);
    assert!(!events.iter().any(is_segments));

    panics.store(false, Ordering::SeqCst);
    let events = split_every(&r);
    assert!(events.iter().any(is_segments));
}
