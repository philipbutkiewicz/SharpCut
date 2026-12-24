#[path = "../../sharpcut-media/tests/support/mod.rs"]
mod samples;
mod support;

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::{Duration, Instant};

use samples::{Generated, Sample, generate};
use sharpcut_engine::ClipId;
use sharpcut_engine::MessageKey;
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::project::Project;
use sharpcut_engine::recovery::{Claim, orphans};
use sharpcut_engine::session::{
    RecoveryAnswer, RecoveryOffer, Session, SessionDeps, SessionEvent, UiCommand,
};
use sharpcut_engine::settings::{Settings, settings_path};
use sharpcut_media::remote::Credentials;
use sharpcut_testmedia::net::Server;
use support::{RecordingSink, ms, wait_until};
use tempfile::TempDir;

const WAIT: Duration = Duration::from_secs(15);
/// Past the autosave debounce.
const SETTLE: Duration = Duration::from_millis(900);

struct Dirs {
    _tmp: TempDir,
    cfg: PathBuf,
    data: PathBuf,
    media: PathBuf,
}

/// The video lies in the folder of the project, which the project file then names relatively.
fn dirs(sample: &Generated, autosave: bool) -> Dirs {
    let tmp = tempfile::tempdir().unwrap();
    let (cfg, data) = (tmp.path().join("cfg"), tmp.path().join("data"));
    let videos = tmp.path().join("videos");
    for d in [&cfg, &data, &videos] {
        fs::create_dir_all(d).unwrap();
    }
    let media = videos.join("a.mp4");
    fs::copy(&sample.path, &media).unwrap();
    Settings {
        autosave_project: autosave,
        select_cut_under_playhead: false,
        ..Settings::default()
    }
    .save(&settings_path(&cfg))
    .unwrap();
    Dirs {
        cfg,
        data,
        media,
        _tmp: tmp,
    }
}

impl Dirs {
    fn project(&self) -> PathBuf {
        self.media.with_file_name("p.sharpcut")
    }

    fn copies(&self) -> Vec<PathBuf> {
        let Ok(entries) = fs::read_dir(self.data.join("recovery")) else {
            return Vec::new();
        };
        entries
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "ron"))
            .collect()
    }
}

struct App {
    session: Session,
    events: Arc<Mutex<Vec<SessionEvent>>>,
    /// The next replacement of the project panics while set.
    open_panics: Arc<AtomicBool>,
}

impl App {
    fn start(cfg: &Path, data: &Path) -> App {
        let events: Arc<Mutex<Vec<SessionEvent>>> = Arc::default();
        let seen = events.clone();
        let open_panics: Arc<AtomicBool> = Arc::default();
        let panics = open_panics.clone();
        let sink = RecordingSink::new();
        let session = Session::new(SessionDeps {
            sink: sink.clone(),
            audio: Box::new(NullBackend::new()),
            config_dir: cfg.to_path_buf(),
            data_dir: data.to_path_buf(),
            on_event: Box::new(move |e| {
                let opening = matches!(e, SessionEvent::Opening(true));
                seen.lock().unwrap().push(e);
                if opening && panics.swap(false, Ordering::SeqCst) {
                    panic!("open panic injected by a test");
                }
            }),
        });
        sink.attach(session.clock());
        App {
            session,
            events,
            open_panics,
        }
    }

    /// As the window starts it.
    fn gui(d: &Dirs) -> App {
        let app = App::start(&d.cfg, &d.data);
        app.send(UiCommand::CheckRecovery);
        app
    }

    fn send(&self, c: UiCommand) {
        self.session.send(c);
    }

    fn mark(&self) -> usize {
        self.events.lock().unwrap().len()
    }

    fn wait<T>(&self, mark: usize, what: &str, pick: impl Fn(&SessionEvent) -> Option<T>) -> T {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(found) = self
                .events
                .lock()
                .unwrap()
                .iter()
                .skip(mark)
                .find_map(&pick)
            {
                return found;
            }
            assert!(Instant::now() < deadline, "no {what}");
            sleep(Duration::from_millis(10));
        }
    }

    fn open(&self, c: UiCommand) {
        let m = self.mark();
        self.send(c);
        self.wait(m, "open", |e| {
            matches!(e, SessionEvent::MarkersChanged(_)).then_some(())
        });
    }

    fn edit(&self, c: UiCommand) -> usize {
        let m = self.mark();
        self.send(c);
        self.wait(m, "edit", |e| match e {
            SessionEvent::SegmentsChanged(s, _) => Some(s.len()),
            _ => None,
        })
    }

    fn cut(&self, from: i64, to: i64) {
        self.send(UiCommand::Seek {
            target: ms(from),
            scrub: false,
        });
        self.edit(UiCommand::InsertCut);
        self.send(UiCommand::Seek {
            target: ms(to),
            scrub: false,
        });
        self.edit(UiCommand::SetEnd);
    }

    fn save_as(&self, path: PathBuf) {
        let m = self.mark();
        self.send(UiCommand::SaveAs(path));
        self.wait(m, "save as", |e| {
            matches!(e, SessionEvent::ProjectState(_)).then_some(())
        });
    }

    fn offer(&self, mark: usize) -> Option<RecoveryOffer> {
        self.wait(mark, "recovery event", |e| match e {
            SessionEvent::Recovery(o) => Some(o.clone()),
            _ => None,
        })
    }
}

fn copy_appears(d: &Dirs) -> PathBuf {
    assert!(wait_until(WAIT, || d.copies().len() == 1), "no copy");
    d.copies().remove(0)
}

fn no_copy(d: &Dirs) {
    assert!(
        wait_until(WAIT, || d.copies().is_empty()),
        "{:?}",
        d.copies()
    );
}

/// A saved project with one more segment than its file.
fn unsaved(app: &App, d: &Dirs) {
    app.open(UiCommand::OpenMedia(vec![d.media.clone()]));
    app.save_as(d.project());
    app.cut(1000, 2000);
}

fn segments_on_disk(d: &Dirs) -> usize {
    Project::read(&d.project()).unwrap().segments.len()
}

#[test]
fn a_copy_is_written_while_changes_are_unsaved_and_the_project_is_left_alone() {
    let s = generate(Sample::AvH264);
    let d = dirs(&s, false);
    let app = App::gui(&d);
    unsaved(&app, &d);
    let copy = copy_appears(&d);
    assert_eq!(segments_on_disk(&d), 0);
    let text = fs::read_to_string(copy).unwrap();
    let media = fs::canonicalize(&d.media).unwrap();
    // A Windows path is escaped twice: the project is text inside the copy.
    let media = media.to_str().unwrap().replace('\\', r"\\\\");
    assert!(text.contains(&media), "{text}");
}

#[test]
fn saving_removes_the_copy() {
    let s = generate(Sample::AvH264);
    let d = dirs(&s, false);
    let app = App::gui(&d);
    unsaved(&app, &d);
    copy_appears(&d);
    app.send(UiCommand::Save);
    no_copy(&d);
    app.cut(3000, 4000);
    copy_appears(&d);
    app.save_as(d.project().with_file_name("q.sharpcut"));
    no_copy(&d);
}

#[test]
fn turning_autosave_on_removes_the_copy() {
    let s = generate(Sample::AvH264);
    let d = dirs(&s, false);
    let app = App::gui(&d);
    unsaved(&app, &d);
    copy_appears(&d);
    app.send(UiCommand::UpdateSettings(Settings::default()));
    no_copy(&d);
    assert_eq!(segments_on_disk(&d), 1);
}

#[test]
fn undoing_to_the_saved_state_removes_the_copy() {
    let s = generate(Sample::AvH264);
    let d = dirs(&s, false);
    let app = App::gui(&d);
    unsaved(&app, &d);
    copy_appears(&d);
    app.edit(UiCommand::Undo);
    app.edit(UiCommand::Undo);
    no_copy(&d);
    app.edit(UiCommand::Redo);
    copy_appears(&d);
}

#[test]
fn discarding_through_the_question_removes_the_copy() {
    let s = generate(Sample::AvH264);
    for replace in [true, false] {
        let d = dirs(&s, false);
        let app = App::gui(&d);
        unsaved(&app, &d);
        copy_appears(&d);
        // The question's Discard, then the command that was held, or the end of the app.
        if replace {
            app.send(discarding(UiCommand::Close));
            no_copy(&d);
        } else {
            app.send(UiCommand::DiscardChanges);
        }
        drop(app);
        assert!(d.copies().is_empty(), "{replace}");
    }
}

fn discarding(cmd: UiCommand) -> UiCommand {
    UiCommand::DiscardThen {
        cmd: Box::new(cmd),
        edits: None,
    }
}

#[test]
fn a_discard_takes_the_copy_with_each_command_that_replaces_the_project() {
    let s = generate(Sample::AvH264);
    let other = generate(Sample::AvSecond);
    let d = dirs(&s, false);
    let mut bytes = fs::read(&s.path).unwrap();
    bytes.push(0);
    let server = Server::http();
    server.put("/a.mp4", bytes.clone());
    server.put("/b.mp4", bytes);
    for cmd in [
        UiCommand::OpenMedia(vec![other.path.clone()]),
        UiCommand::OpenFolder {
            files: vec![other.path.clone()],
            skipped: 0,
            add: false,
        },
        // Waits for the server first.
        UiCommand::OpenMedia(vec![server.url("/a.mp4").into()]),
        UiCommand::OpenUrl {
            url: server.url("/b.mp4").into(),
            credentials: None,
            add: false,
            download: false,
        },
    ] {
        let app = App::gui(&d);
        unsaved(&app, &d);
        copy_appears(&d);
        app.open(discarding(cmd.clone()));
        assert!(d.copies().is_empty(), "{cmd:?}");
        drop(app);
        fs::remove_file(d.project()).unwrap();
    }
}

#[test]
fn a_discard_takes_nothing_when_the_server_cannot_be_reached() {
    let s = generate(Sample::AvH264);
    let d = dirs(&s, false);
    let app = App::gui(&d);
    unsaved(&app, &d);
    let m = app.mark();
    app.send(discarding(UiCommand::OpenUrl {
        url: "http://127.0.0.1:1/x.mp4".into(),
        credentials: None,
        add: false,
        download: false,
    }));
    app.wait(m, "refusal", |e| {
        matches!(e, SessionEvent::Rejected(_)).then_some(())
    });
    drop(app);
    assert_eq!(d.copies().len(), 1);
}

#[test]
fn a_discard_waits_with_the_command_for_a_login() {
    let s = generate(Sample::AvH264);
    let d = dirs(&s, false);
    let server = Server::http();
    server.put("/a.mp4", fs::read(&s.path).unwrap());
    server.require_login("u", "p");
    let url = PathBuf::from(server.url("/a.mp4"));
    let open = |credentials| UiCommand::OpenUrl {
        url: url.clone(),
        credentials,
        add: false,
        download: false,
    };
    for answered in [false, true] {
        let app = App::gui(&d);
        unsaved(&app, &d);
        copy_appears(&d);
        let m = app.mark();
        app.send(discarding(open(None)));
        app.wait(m, "login", |e| {
            matches!(e, SessionEvent::RemoteLogin { .. }).then_some(())
        });
        if answered {
            app.open(open(Some(Credentials {
                user: "u".into(),
                password: "p".into(),
            })));
        } else {
            app.send(UiCommand::CancelOpenUrl);
        }
        drop(app);
        assert_eq!(d.copies().len(), usize::from(!answered), "{answered}");
        for (claim, _) in orphans(&d.data.join("recovery")) {
            claim.remove();
        }
        fs::remove_file(d.project()).unwrap();
    }
}

#[test]
fn an_edit_after_a_discard_that_was_not_followed_by_a_quit_is_copied_again() {
    let s = generate(Sample::AvH264);
    let d = dirs(&s, false);
    let app = App::gui(&d);
    unsaved(&app, &d);
    copy_appears(&d);
    app.send(UiCommand::DiscardChanges);
    app.cut(3000, 4000);
    drop(app);
    assert_eq!(d.copies().len(), 1);
}

/// Another copy of the app turned autosave on, and this one takes it over after the answer.
#[test]
fn autosave_turned_on_after_a_discard_writes_nothing() {
    let s = generate(Sample::AvH264);
    for settled in [true, false] {
        let d = dirs(&s, false);
        let app = App::gui(&d);
        unsaved(&app, &d);
        if settled {
            copy_appears(&d);
        }
        app.send(UiCommand::DiscardChanges);
        app.send(UiCommand::UpdateSettings(Settings::default()));
        drop(app);
        assert_eq!(segments_on_disk(&d), 0, "copy written before: {settled}");
        assert!(d.copies().is_empty(), "{settled}");
    }
}

#[test]
fn autosave_on_writes_no_copy() {
    let s = generate(Sample::AvH264);
    let d = dirs(&s, true);
    let app = App::gui(&d);
    unsaved(&app, &d);
    sleep(SETTLE);
    assert!(d.copies().is_empty());
}

#[test]
fn a_session_that_was_not_asked_to_neither_writes_nor_offers() {
    let s = generate(Sample::AvH264);
    let d = dirs(&s, false);
    let left = App::gui(&d);
    unsaved(&left, &d);
    drop(left);
    let copy = copy_appears(&d);
    let text = fs::read(&copy).unwrap();
    let app = App::start(&d.cfg, &d.data);
    app.open(UiCommand::OpenMedia(vec![d.media.clone()]));
    app.save_as(d.project().with_file_name("q.sharpcut"));
    app.cut(1000, 2000);
    sleep(SETTLE);
    drop(app);
    assert_eq!(d.copies(), std::slice::from_ref(&copy));
    assert_eq!(fs::read(&copy).unwrap(), text);
}

#[test]
fn the_copy_of_a_closed_app_is_offered_and_restored() {
    let s = generate(Sample::AvH264);
    let d = dirs(&s, false);
    let before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let first = App::gui(&d);
    unsaved(&first, &d);
    // Ends at once, as on a signal: the last edit is still within the debounce.
    drop(first);

    let app = App::start(&d.cfg, &d.data);
    let m = app.mark();
    app.send(UiCommand::CheckRecovery);
    let offer = app.offer(m).expect("offered");
    assert_eq!(offer.name, "p");
    assert!(offer.saved_unix_ms >= before);

    let m = app.mark();
    app.send(UiCommand::Recover(RecoveryAnswer::Restore));
    let segments = app.wait(m, "segments", |e| match e {
        SessionEvent::SegmentsChanged(s, _) if !s.is_empty() => Some(s.clone()),
        _ => None,
    });
    assert_eq!(
        (segments[0].start, segments[0].end),
        (ms(1000), Some(ms(2000)))
    );
    app.wait(m, "unsaved", |e| {
        matches!(e, SessionEvent::Unsaved(true)).then_some(())
    });
    assert_eq!(segments_on_disk(&d), 0);
    assert_eq!(d.copies().len(), 1, "kept until saved");

    app.send(UiCommand::Save);
    no_copy(&d);
    assert_eq!(segments_on_disk(&d), 1);
    let clip = &Project::read(&d.project()).unwrap().clips[0];
    assert_eq!(
        fs::canonicalize(&clip.path).unwrap(),
        fs::canonicalize(&d.media).unwrap()
    );
}

/// Somebody else's work: the project file with another content.
fn saved_elsewhere(d: &Dirs) -> Vec<u8> {
    let mut p = Project::read(&d.project()).unwrap();
    p.view.zoom += 1.0;
    p.write(&d.project()).unwrap();
    fs::read(d.project()).unwrap()
}

fn backup(d: &Dirs) -> PathBuf {
    d.project().with_file_name("p.sharpcut.bak")
}

fn restore(d: &Dirs) -> App {
    let app = App::gui(d);
    app.offer(0).expect("offered");
    app.open(UiCommand::Recover(RecoveryAnswer::Restore));
    app
}

#[test]
fn a_project_saved_by_another_app_before_the_last_edit_is_backed_up() {
    let s = generate(Sample::AvH264);
    let d = dirs(&s, false);
    let first = App::gui(&d);
    unsaved(&first, &d);
    copy_appears(&d);
    let theirs = saved_elsewhere(&d);
    sleep(Duration::from_millis(50));
    first.cut(3000, 4000);
    drop(first);

    let app = restore(&d);
    app.send(UiCommand::Save);
    no_copy(&d);
    assert_eq!(fs::read(backup(&d)).unwrap(), theirs);
}

#[test]
fn an_edit_after_a_restore_does_not_make_a_changed_project_the_apps_own() {
    let s = generate(Sample::AvH264);
    let d = dirs(&s, false);
    let first = App::gui(&d);
    unsaved(&first, &d);
    drop(first);
    let theirs = saved_elsewhere(&d);

    let second = restore(&d);
    second.cut(3000, 4000);
    drop(second);
    let app = restore(&d);
    app.send(UiCommand::Save);
    no_copy(&d);
    assert_eq!(fs::read(backup(&d)).unwrap(), theirs);
}

#[test]
fn a_project_that_was_away_at_the_restore_is_backed_up_when_it_is_back() {
    let s = generate(Sample::AvH264);
    let d = dirs(&s, false);
    let first = App::gui(&d);
    unsaved(&first, &d);
    drop(first);
    let theirs = saved_elsewhere(&d);
    let away = d.project().with_extension("away");
    fs::rename(d.project(), &away).unwrap();

    let app = restore(&d);
    fs::rename(&away, d.project()).unwrap();
    app.send(UiCommand::Save);
    no_copy(&d);
    assert_eq!(fs::read(backup(&d)).unwrap(), theirs);
}

#[test]
fn an_unchanged_project_is_not_backed_up_whatever_its_time_says() {
    let s = generate(Sample::AvH264);
    let d = dirs(&s, false);
    let first = App::gui(&d);
    unsaved(&first, &d);
    drop(first);
    sleep(Duration::from_millis(50));
    fs::write(d.project(), fs::read(d.project()).unwrap()).unwrap();

    let app = restore(&d);
    app.send(UiCommand::Save);
    no_copy(&d);
    assert!(!backup(&d).exists());
}

#[test]
fn a_discard_takes_nothing_when_the_replacing_open_fails() {
    let s = generate(Sample::AvH264);
    let d = dirs(&s, false);
    let video = d.media.with_file_name("broken.mp4");
    fs::write(&video, "no video").unwrap();
    for cmd in [
        UiCommand::OpenProject(d.media.with_file_name("missing.sharpcut")),
        UiCommand::OpenMedia(vec![video]),
    ] {
        let app = App::gui(&d);
        unsaved(&app, &d);
        // Still within the debounce.
        app.send(discarding(cmd.clone()));
        drop(app);
        let found = orphans(&d.data.join("recovery"));
        assert_eq!(found.len(), 1, "{cmd:?}");
        assert_eq!(found[0].1.project.segments.len(), 1, "{cmd:?}");
        for (claim, _) in found {
            claim.remove();
        }
        fs::remove_file(d.project()).unwrap();
    }
}

#[test]
fn what_no_running_app_holds_is_cleaned_up() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    for name in [
        "1-a.lock",
        "1-b.ron.2f-0.tmp",
        "1-c.lock",
        "1-c.ron.2f-1.tmp",
        "other.txt",
    ] {
        fs::write(dir.join(name), "").unwrap();
    }
    fs::write(dir.join("1-d.ron"), "damaged").unwrap();
    fs::write(dir.join("1-d.ron.3-0.tmp"), "").unwrap();
    let running = Claim::new(dir).unwrap();
    let names = || {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    };
    let held: Vec<String> = names()
        .into_iter()
        .filter(|n| n.ends_with(".lock") && !n.starts_with("1-"))
        .collect();
    assert!(orphans(dir).is_empty());
    let mut left = vec!["1-d.lock".to_string(), "1-d.ron".into(), "other.txt".into()];
    left.extend(held);
    left.sort();
    assert_eq!(names(), left);
    drop(running);
}

/// Not part of the recovery copy itself: a relink was a change before, too.
#[test]
fn a_relink_without_autosave_is_unsaved_and_copied() {
    let s = generate(Sample::AvH264);
    let d = dirs(&s, false);
    let app = App::gui(&d);
    app.open(UiCommand::OpenMedia(vec![d.media.clone()]));
    app.save_as(d.project());
    let other = d.media.with_file_name("b.mp4");
    fs::copy(&d.media, &other).unwrap();
    let m = app.mark();
    app.send(UiCommand::Relink {
        clip: ClipId(0),
        path: other.clone(),
    });
    app.wait(m, "unsaved", |e| {
        matches!(e, SessionEvent::Unsaved(true)).then_some(())
    });
    copy_appears(&d);
    drop(app);
    let copy = orphans(&d.data.join("recovery")).remove(0).1;
    assert_eq!(copy.project.clips[0].path.file_name(), other.file_name());
}

#[test]
fn keeping_leaves_the_copy_for_the_next_start_and_discarding_removes_it() {
    let s = generate(Sample::AvH264);
    let d = dirs(&s, false);
    let first = App::gui(&d);
    unsaved(&first, &d);
    drop(first);

    for answer in [RecoveryAnswer::Keep, RecoveryAnswer::Discard] {
        let app = App::gui(&d);
        app.offer(0).expect("offered");
        let m = app.mark();
        app.send(UiCommand::Recover(answer));
        assert_eq!(app.offer(m), None);
        drop(app);
        assert_eq!(
            d.copies().len(),
            usize::from(answer == RecoveryAnswer::Keep)
        );
    }
    let app = App::gui(&d);
    assert_eq!(app.offer(0), None);
}

#[test]
fn a_running_apps_copy_is_neither_offered_nor_removed() {
    let s = generate(Sample::AvH264);
    let d = dirs(&s, false);
    let running = App::gui(&d);
    unsaved(&running, &d);
    let copy = copy_appears(&d);
    let other = App::gui(&d);
    assert_eq!(other.offer(0), None);
    drop(other);
    assert!(copy.exists());
    assert!(orphans(&d.data.join("recovery")).is_empty());
    drop(running);
    assert_eq!(orphans(&d.data.join("recovery")).len(), 1);
}

#[test]
fn a_copy_being_offered_is_not_offered_twice() {
    let s = generate(Sample::AvH264);
    let d = dirs(&s, false);
    let first = App::gui(&d);
    unsaved(&first, &d);
    drop(first);
    let asking = App::gui(&d);
    asking.offer(0).expect("offered");
    let other = App::gui(&d);
    assert_eq!(other.offer(0), None);
}

#[test]
fn a_damaged_copy_is_passed_over_and_left() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("x.ron"), "not a copy").unwrap();
    assert!(orphans(tmp.path()).is_empty());
    assert!(tmp.path().join("x.ron").exists());
}

#[test]
fn media_named_relatively_is_found_from_the_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let here = std::env::current_dir().unwrap();
    let s = generate(Sample::AvH264);
    let mut project = {
        let d = dirs(&s, false);
        let app = App::gui(&d);
        unsaved(&app, &d);
        drop(app);
        orphans(&d.data.join("recovery")).remove(0).1.project
    };
    project.clips[0].path = PathBuf::from("rel.mp4");
    let claim = Claim::new(tmp.path()).unwrap();
    claim
        .write(Path::new("p.sharpcut"), None, &project)
        .unwrap();
    drop(claim);
    let copy = orphans(tmp.path()).remove(0).1;
    assert_eq!(copy.original, here.join("p.sharpcut"));
    assert_eq!(copy.project.clips[0].path, here.join("rel.mp4"));
}

const CHILD: &str = "SHARPCUT_TEST_RECOVERY";

/// Not a test by itself: the app the next one kills.
#[test]
fn child() {
    let Some(root) = std::env::var_os(CHILD).map(PathBuf::from) else {
        return;
    };
    let app = App::start(&root.join("cfg"), &root.join("data"));
    app.send(UiCommand::CheckRecovery);
    let media = root.join("videos/a.mp4");
    app.open(UiCommand::OpenMedia(vec![media]));
    app.save_as(root.join("videos/p.sharpcut"));
    app.cut(1000, 2000);
    println!("\nREADY");
    sleep(Duration::from_secs(60));
}

#[test]
fn a_killed_app_leaves_a_copy_that_the_next_start_offers() {
    let s = generate(Sample::AvH264);
    let d = dirs(&s, false);
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child", "--nocapture"])
        .env(CHILD, d.cfg.parent().unwrap())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    assert!(lines.any(|l| l.unwrap() == "READY"), "child ended early");
    let copy = copy_appears(&d);
    assert!(
        orphans(&d.data.join("recovery")).is_empty(),
        "it is running"
    );

    child.kill().unwrap();
    child.wait().unwrap();
    println!(
        "killed; left behind: {}",
        copy.file_name().unwrap().display()
    );
    assert_eq!(segments_on_disk(&d), 0);
    let app = App::gui(&d);
    let offer = app.offer(0).expect("offered");
    println!("offered: {offer:?}");
    assert_eq!(offer.name, "p");
}

fn times_rejected(app: &App, key: MessageKey) -> usize {
    let events = app.events.lock().unwrap();
    let is = |e: &&SessionEvent| matches!(e, SessionEvent::Rejected(k) if *k == key);
    events.iter().filter(is).count()
}

#[test]
fn a_copy_that_cannot_be_written_is_reported_once_per_run_of_failures() {
    const FAILED: MessageKey = MessageKey::SessionRecoveryFailed;
    /// Past two retries.
    const RETRIES: Duration = Duration::from_millis(4500);
    let s = generate(Sample::AvH264);
    let d = dirs(&s, false);
    let blocker = d.data.join("recovery");
    fs::write(&blocker, "in the way").unwrap();
    let app = App::gui(&d);
    unsaved(&app, &d);
    assert!(wait_until(WAIT, || times_rejected(&app, FAILED) == 1));
    app.cut(3000, 4000);
    sleep(RETRIES);
    assert_eq!(times_rejected(&app, FAILED), 1);

    fs::remove_file(&blocker).unwrap();
    let copy = copy_appears(&d);
    assert_eq!(times_rejected(&app, FAILED), 1);

    fs::remove_file(&copy).unwrap();
    fs::create_dir(&copy).unwrap();
    fs::write(copy.join("in the way"), "").unwrap();
    app.cut(5000, 6000);
    assert!(wait_until(WAIT, || times_rejected(&app, FAILED) == 2));
    sleep(RETRIES);
    assert_eq!(times_rejected(&app, FAILED), 2);

    fs::remove_dir_all(&copy).unwrap();
    assert!(wait_until(WAIT, || copy.is_file()), "not retried");
}

#[test]
fn a_panic_while_replacing_after_discard_keeps_the_copy_armed() {
    let s = generate(Sample::AvH264);
    let other = generate(Sample::AvSecond);
    let d = dirs(&s, false);
    let app = App::gui(&d);
    unsaved(&app, &d);
    let copy = copy_appears(&d);
    // Only arming the copy again writes it: no edit follows.
    fs::remove_file(&copy).unwrap();
    app.open_panics.store(true, Ordering::SeqCst);
    app.send(discarding(UiCommand::OpenMedia(vec![other.path.clone()])));
    assert!(wait_until(WAIT, || times_rejected(
        &app,
        MessageKey::SessionInternalError
    ) == 1));
    assert!(wait_until(WAIT, || copy.is_file()), "not written again");
    drop(app);
    assert_eq!(d.copies(), [copy]);
}
