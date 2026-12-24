use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use sharpcut_engine::disposal::{
    Keep, Outcome, Removal, Trasher, World, assess, list_target, remove, write_list,
};

fn file(dir: &Path, name: &str, bytes: usize) -> PathBuf {
    let p = dir.join(name);
    fs::write(&p, vec![7u8; bytes]).unwrap();
    p
}

fn done(sources: &[&Path], outputs: &[&Path]) -> Outcome {
    Outcome {
        sources: sources.iter().map(|p| p.to_path_buf()).collect(),
        outputs: outputs.iter().map(|p| p.to_path_buf()).collect(),
        ok: true,
        damaged: false,
    }
}

fn paths(a: &sharpcut_engine::disposal::Assessment) -> Vec<PathBuf> {
    a.candidates.iter().map(|c| c.path.clone()).collect()
}

fn kept(a: &sharpcut_engine::disposal::Assessment, p: &Path) -> Option<Keep> {
    a.kept
        .iter()
        .find(|(k, _)| k == p)
        .map(|(_, why)| why.clone())
}

#[derive(Default)]
struct Fake {
    no_trash: bool,
    fail: Vec<PathBuf>,
    trashed: Mutex<Vec<PathBuf>>,
    deleted: Mutex<Vec<PathBuf>>,
}

impl Trasher for Fake {
    fn available(&self, _: &Path) -> Option<bool> {
        Some(!self.no_trash)
    }

    fn trash(&self, path: &Path) -> io::Result<()> {
        if self.no_trash || self.fail.iter().any(|f| f == path) {
            return Err(io::Error::other("refused"));
        }
        self.trashed.lock().unwrap().push(path.into());
        fs::remove_file(path)
    }

    fn delete(&self, path: &Path) -> io::Result<()> {
        if self.fail.iter().any(|f| f == path) {
            return Err(io::Error::other("refused"));
        }
        self.deleted.lock().unwrap().push(path.into());
        fs::remove_file(path)
    }
}

#[test]
fn a_finished_job_makes_its_source_a_candidate() {
    let d = tempfile::tempdir().unwrap();
    let (src, out) = (file(d.path(), "a.mp4", 10), file(d.path(), "a-cut.mp4", 5));
    let a = assess(&[done(&[&src], &[&out])], &World::default());
    assert_eq!(paths(&a), vec![src]);
    assert_eq!(a.candidates[0].size, 10);
    assert_eq!(a.total_size(), 10);
    assert!(a.kept.is_empty());
}

#[test]
fn a_failed_job_keeps_its_sources() {
    let d = tempfile::tempdir().unwrap();
    let (src, out) = (file(d.path(), "a.mp4", 10), file(d.path(), "o.mp4", 5));
    let mut job = done(&[&src], &[&out]);
    job.ok = false;
    let a = assess(&[job], &World::default());
    assert!(a.candidates.is_empty());
    assert_eq!(kept(&a, &src), Some(Keep::Unfinished));
}

#[test]
fn a_job_that_met_damage_keeps_its_sources() {
    let d = tempfile::tempdir().unwrap();
    let (src, out) = (file(d.path(), "a.mp4", 10), file(d.path(), "o.mp4", 5));
    let mut job = done(&[&src], &[&out]);
    job.damaged = true;
    let a = assess(&[done(&[&src], &[&out]), job], &World::default());
    assert!(a.candidates.is_empty());
    assert_eq!(kept(&a, &src), Some(Keep::Damaged));
}

#[test]
fn a_job_without_outputs_keeps_its_sources() {
    let d = tempfile::tempdir().unwrap();
    let src = file(d.path(), "a.mp4", 10);
    let a = assess(&[done(&[&src], &[])], &World::default());
    assert_eq!(kept(&a, &src), Some(Keep::Unfinished));
}

#[test]
fn a_missing_or_empty_output_keeps_the_source() {
    let d = tempfile::tempdir().unwrap();
    let (a1, a2) = (file(d.path(), "a.mp4", 10), file(d.path(), "b.mp4", 10));
    let empty = file(d.path(), "empty.mp4", 0);
    let gone = d.path().join("gone.mp4");
    let a = assess(
        &[done(&[&a1], &[&empty]), done(&[&a2], &[&gone])],
        &World::default(),
    );
    assert_eq!(kept(&a, &a1), Some(Keep::NoOutput));
    assert_eq!(kept(&a, &a2), Some(Keep::NoOutput));
}

#[test]
fn a_source_used_by_two_jobs_needs_both_to_succeed() {
    let d = tempfile::tempdir().unwrap();
    let shared = file(d.path(), "shared.mp4", 10);
    let (o1, o2) = (file(d.path(), "o1.mp4", 3), file(d.path(), "o2.mp4", 3));
    let mut bad = done(&[&shared], &[&o2]);
    bad.ok = false;
    let a = assess(&[done(&[&shared], &[&o1]), bad], &World::default());
    assert_eq!(kept(&a, &shared), Some(Keep::Unfinished));
    let a = assess(
        &[done(&[&shared], &[&o1]), done(&[&shared], &[&o2])],
        &World::default(),
    );
    assert_eq!(paths(&a), vec![shared]);
}

#[test]
fn a_source_listed_by_two_jobs_appears_once() {
    let d = tempfile::tempdir().unwrap();
    let shared = file(d.path(), "shared.mp4", 10);
    let (o1, o2) = (file(d.path(), "o1.mp4", 3), file(d.path(), "o2.mp4", 3));
    let a = assess(
        &[done(&[&shared], &[&o1]), done(&[&shared, &shared], &[&o2])],
        &World::default(),
    );
    assert_eq!(a.candidates.len(), 1);
}

#[test]
fn a_failed_project_does_not_protect_the_others_but_shares_nothing() {
    let d = tempfile::tempdir().unwrap();
    let (v1, v2) = (file(d.path(), "v1.mp4", 4), file(d.path(), "v2.mp4", 4));
    let (o1, o2) = (file(d.path(), "o1.mp4", 3), file(d.path(), "o2.mp4", 3));
    let mut bad = done(&[&v2], &[&o2]);
    bad.ok = false;
    let a = assess(&[done(&[&v1], &[&o1]), bad], &World::default());
    assert_eq!(paths(&a), vec![v1]);
    assert_eq!(kept(&a, &v2), Some(Keep::Unfinished));
}

#[test]
fn a_merge_keeps_all_inputs_together() {
    let d = tempfile::tempdir().unwrap();
    let (a1, a2) = (file(d.path(), "a.mp4", 4), file(d.path(), "b.mp4", 4));
    let out = file(d.path(), "m.mp4", 3);
    let a = assess(&[done(&[&a1, &a2], &[&out])], &World::default());
    assert_eq!(paths(&a), vec![a1, a2]);
}

#[test]
fn a_source_that_is_an_output_is_kept() {
    let d = tempfile::tempdir().unwrap();
    let (a1, b) = (file(d.path(), "a.mp4", 4), file(d.path(), "b.mp4", 4));
    let out = file(d.path(), "o.mp4", 3);
    let jobs = [done(&[&a1], &[&out]), done(&[&out], &[&b])];
    let a = assess(&jobs, &World::default());
    assert_eq!(kept(&a, &out), Some(Keep::IsOutput));
    assert_eq!(paths(&a), vec![a1]);
}

#[test]
fn a_source_written_earlier_in_the_session_is_kept() {
    let d = tempfile::tempdir().unwrap();
    let (src, out) = (file(d.path(), "a.mp4", 4), file(d.path(), "o.mp4", 3));
    let world = World {
        written: vec![src.clone()],
        ..World::default()
    };
    let a = assess(&[done(&[&src], &[&out])], &world);
    assert_eq!(kept(&a, &src), Some(Keep::IsOutput));
}

#[test]
fn an_open_source_is_kept() {
    let d = tempfile::tempdir().unwrap();
    let (src, out) = (file(d.path(), "a.mp4", 4), file(d.path(), "o.mp4", 3));
    let world = World {
        open: vec![src.clone()],
        ..World::default()
    };
    let a = assess(&[done(&[&src], &[&out])], &world);
    assert_eq!(kept(&a, &src), Some(Keep::Open));
}

#[test]
fn a_source_of_another_queued_job_is_kept() {
    let d = tempfile::tempdir().unwrap();
    let (src, out) = (file(d.path(), "a.mp4", 4), file(d.path(), "o.mp4", 3));
    let world = World {
        busy: vec![src.clone()],
        ..World::default()
    };
    let a = assess(&[done(&[&src], &[&out])], &world);
    assert_eq!(kept(&a, &src), Some(Keep::InUse));
}

#[test]
fn urls_and_missing_files_and_folders_are_kept() {
    let d = tempfile::tempdir().unwrap();
    let out = file(d.path(), "o.mp4", 3);
    let url = PathBuf::from("https://example.com/a.mp4");
    let missing = d.path().join("missing.mp4");
    let dir = d.path().join("folder");
    fs::create_dir(&dir).unwrap();
    let a = assess(&[done(&[&url, &missing, &dir], &[&out])], &World::default());
    assert_eq!(kept(&a, &url), Some(Keep::Remote));
    assert_eq!(kept(&a, &missing), Some(Keep::Missing));
    assert_eq!(kept(&a, &dir), Some(Keep::NotAFile));
}

#[cfg(unix)]
#[test]
fn a_symlink_is_kept() {
    let d = tempfile::tempdir().unwrap();
    let (src, out) = (file(d.path(), "a.mp4", 4), file(d.path(), "o.mp4", 3));
    let link = d.path().join("link.mp4");
    std::os::unix::fs::symlink(&src, &link).unwrap();
    let a = assess(&[done(&[&link], &[&out])], &World::default());
    assert_eq!(kept(&a, &link), Some(Keep::NotAFile));
}

#[cfg(unix)]
#[test]
fn a_name_with_a_line_break_cannot_be_listed_so_it_is_kept() {
    let d = tempfile::tempdir().unwrap();
    let out = file(d.path(), "o.mp4", 3);
    let odd = file(d.path(), "a\nb.mp4", 4);
    let a = assess(&[done(&[&odd], &[&out])], &World::default());
    assert_eq!(kept(&a, &odd), Some(Keep::Unlistable));
}

#[test]
fn unicode_and_spaces_survive_list_and_removal() {
    let d = tempfile::tempdir().unwrap();
    let out = file(d.path(), "ö out.mp4", 3);
    let src = file(d.path(), "Ünï cödé 日本 clip.mp4", 4);
    let a = assess(&[done(&[&src], &[&out])], &World::default());
    assert_eq!(paths(&a), vec![src.clone()]);
    let list = write_list(&a.candidates, d.path(), "ö out").unwrap();
    let text = fs::read_to_string(list).unwrap();
    assert_eq!(text, format!("{}\n", src.display()));
    let trash = Fake::default();
    let r = remove(&a.candidates, &[], &World::default(), &trash);
    assert_eq!(r[0].result, Removal::Trashed);
    assert!(!src.exists());
}

#[test]
fn the_list_has_one_absolute_path_per_line_and_never_overwrites() {
    let d = tempfile::tempdir().unwrap();
    let out = file(d.path(), "o.mp4", 3);
    let (s1, s2) = (file(d.path(), "a.mp4", 4), file(d.path(), "b.mp4", 4));
    let a = assess(&[done(&[&s1, &s2], &[&out])], &World::default());
    let l1 = write_list(&a.candidates, d.path(), "o").unwrap();
    assert_eq!(l1.file_name().unwrap(), "o-delete-list.txt");
    assert_eq!(
        fs::read_to_string(&l1).unwrap(),
        format!("{}\n{}\n", s1.display(), s2.display())
    );
    let l2 = write_list(&a.candidates, d.path(), "o").unwrap();
    let l3 = write_list(&a.candidates, d.path(), "o").unwrap();
    assert_eq!(l2.file_name().unwrap(), "o-delete-list (2).txt");
    assert_eq!(l3.file_name().unwrap(), "o-delete-list (3).txt");
    assert!(fs::read_to_string(&l1).unwrap().contains("a.mp4"));
    assert!(s1.exists() && s2.exists());
}

#[test]
fn a_relative_source_is_listed_absolute() {
    let d = tempfile::tempdir().unwrap();
    let cand = {
        let src = file(d.path(), "a.mp4", 4);
        let out = file(d.path(), "o.mp4", 3);
        assess(&[done(&[&src], &[&out])], &World::default()).candidates
    };
    let l = write_list(&cand, d.path(), "o").unwrap();
    assert!(Path::new(fs::read_to_string(l).unwrap().trim()).is_absolute());
}

#[test]
fn the_list_goes_next_to_the_first_output() {
    let outs = [
        PathBuf::from("/x/y/first.mp4"),
        PathBuf::from("/z/second.mp4"),
    ];
    assert_eq!(
        list_target(&outs),
        Some((PathBuf::from("/x/y"), "first".to_string()))
    );
    assert_eq!(list_target(&[]), None);
}

#[test]
fn a_list_that_cannot_be_written_reports_and_leaves_no_file() {
    let d = tempfile::tempdir().unwrap();
    let out = file(d.path(), "o.mp4", 3);
    let src = file(d.path(), "a.mp4", 4);
    let a = assess(&[done(&[&src], &[&out])], &World::default());
    assert!(write_list(&a.candidates, &d.path().join("nope"), "o").is_err());
    assert!(src.exists());
}

#[test]
fn removal_trashes_each_file_and_reports_per_file() {
    let d = tempfile::tempdir().unwrap();
    let out = file(d.path(), "o.mp4", 3);
    let (s1, s2) = (file(d.path(), "a.mp4", 4), file(d.path(), "b.mp4", 4));
    let a = assess(&[done(&[&s1, &s2], &[&out])], &World::default());
    let trash = Fake::default();
    let r = remove(&a.candidates, &[], &World::default(), &trash);
    assert!(r.iter().all(|r| r.result == Removal::Trashed));
    assert!(!s1.exists() && !s2.exists());
    assert!(out.exists());
    assert!(trash.deleted.lock().unwrap().is_empty());
}

#[test]
fn one_failure_does_not_stop_the_others() {
    let d = tempfile::tempdir().unwrap();
    let out = file(d.path(), "o.mp4", 3);
    let (s1, s2, s3) = (
        file(d.path(), "a.mp4", 4),
        file(d.path(), "b.mp4", 4),
        file(d.path(), "c.mp4", 4),
    );
    let a = assess(&[done(&[&s1, &s2, &s3], &[&out])], &World::default());
    let trash = Fake {
        fail: vec![s2.clone()],
        ..Fake::default()
    };
    let r = remove(&a.candidates, &[], &World::default(), &trash);
    assert_eq!(r[0].result, Removal::Trashed);
    assert!(matches!(r[1].result, Removal::Failed(_)));
    assert_eq!(r[2].result, Removal::Trashed);
    assert!(s2.exists() && !s1.exists() && !s3.exists());
}

/// Refuses every move to the trash, and does `meanwhile` to the file before it answers.
struct Refusing {
    available: Option<bool>,
    meanwhile: fn(&Path),
    undeletable: bool,
    deleted: Mutex<Vec<PathBuf>>,
}

impl Refusing {
    fn new(available: Option<bool>, meanwhile: fn(&Path)) -> Refusing {
        Refusing {
            available,
            meanwhile,
            undeletable: false,
            deleted: Mutex::default(),
        }
    }
}

impl Trasher for Refusing {
    fn available(&self, _: &Path) -> Option<bool> {
        self.available
    }

    fn trash(&self, path: &Path) -> io::Result<()> {
        (self.meanwhile)(path);
        Err(io::Error::other("refused"))
    }

    fn delete(&self, path: &Path) -> io::Result<()> {
        self.deleted.lock().unwrap().push(path.into());
        if self.undeletable {
            return Err(io::Error::other("cannot delete"));
        }
        fs::remove_file(path)
    }
}

/// The source after a removal that the trash refused, in its own temp folder.
fn refused(trash: &Refusing) -> (Removal, PathBuf, tempfile::TempDir) {
    let d = tempfile::tempdir().unwrap();
    let out = file(d.path(), "o.mp4", 3);
    let src = file(d.path(), "a.mp4", 4);
    let a = assess(&[done(&[&src], &[&out])], &World::default());
    let r = remove(&a.candidates, &[], &World::default(), trash);
    assert!(out.exists());
    (r[0].result.clone(), src, d)
}

#[test]
fn a_file_the_trash_refuses_is_deleted_and_says_so() {
    let trash = Refusing::new(Some(true), |_| {});
    let (result, src, _d) = refused(&trash);
    assert_eq!(result, Removal::Deleted);
    assert!(!src.exists());
    assert_eq!(*trash.deleted.lock().unwrap(), vec![src]);
}

#[test]
fn a_refused_file_that_cannot_be_deleted_either_is_failed() {
    let trash = Refusing {
        undeletable: true,
        ..Refusing::new(Some(true), |_| {})
    };
    let (result, src, _d) = refused(&trash);
    assert_eq!(result, Removal::Failed("cannot delete".into()));
    assert!(src.exists());
}

fn kept_after_refusal(meanwhile: fn(&Path), why: Keep) {
    for available in [Some(true), Some(false), None] {
        let trash = Refusing::new(available, meanwhile);
        let (result, _, _d) = refused(&trash);
        assert_eq!(result, Removal::Kept(why.clone()), "{available:?}");
        assert!(trash.deleted.lock().unwrap().is_empty(), "{available:?}");
    }
}

#[test]
fn a_file_resized_during_the_refused_move_is_not_deleted() {
    kept_after_refusal(
        |p| fs::write(p, b"longer content now").unwrap(),
        Keep::Changed,
    );
}

#[test]
fn a_file_rewritten_during_the_refused_move_is_not_deleted() {
    let later = |p: &Path| {
        let f = fs::File::options().write(true).open(p).unwrap();
        let t = f.metadata().unwrap().modified().unwrap();
        f.set_modified(t + std::time::Duration::from_secs(5))
            .unwrap();
    };
    kept_after_refusal(later, Keep::Changed);
}

#[test]
fn a_file_gone_during_the_refused_move_is_not_deleted() {
    kept_after_refusal(
        |p| fs::rename(p, p.with_extension("moved")).unwrap(),
        Keep::Missing,
    );
}

#[test]
fn what_took_the_files_place_during_the_refused_move_is_not_deleted() {
    let folder = |p: &Path| {
        fs::remove_file(p).unwrap();
        fs::create_dir(p).unwrap();
    };
    kept_after_refusal(folder, Keep::NotAFile);
}

#[test]
fn without_a_trash_the_file_is_deleted_and_says_so() {
    let d = tempfile::tempdir().unwrap();
    let out = file(d.path(), "o.mp4", 3);
    let src = file(d.path(), "a.mp4", 4);
    let a = assess(&[done(&[&src], &[&out])], &World::default());
    let trash = Fake {
        no_trash: true,
        ..Fake::default()
    };
    let r = remove(&a.candidates, &[], &World::default(), &trash);
    assert_eq!(r[0].result, Removal::Deleted);
    assert!(!src.exists());
    assert_eq!(trash.deleted.lock().unwrap().len(), 1);
}

/// Answers the dialog, then the removal.
struct Changing {
    answers: Mutex<Vec<Option<bool>>>,
    works: bool,
    tried: Mutex<usize>,
}

impl Trasher for Changing {
    fn available(&self, _: &Path) -> Option<bool> {
        self.answers.lock().unwrap().remove(0)
    }

    fn trash(&self, path: &Path) -> io::Result<()> {
        *self.tried.lock().unwrap() += 1;
        if !self.works {
            return Err(io::Error::other("refused"));
        }
        fs::remove_file(path)
    }

    fn delete(&self, path: &Path) -> io::Result<()> {
        fs::remove_file(path)
    }
}

/// The result, and whether the trash was tried.
fn removed(dialog: Option<bool>, now: Option<bool>, works: bool) -> (Removal, bool) {
    let d = tempfile::tempdir().unwrap();
    let out = file(d.path(), "o.mp4", 3);
    let src = file(d.path(), "a.mp4", 4);
    let a = assess(&[done(&[&src], &[&out])], &World::default());
    let trash = Changing {
        answers: Mutex::new(vec![dialog, now]),
        works,
        tried: Mutex::default(),
    };
    let permanent = if trash.available(&src) == Some(true) {
        vec![]
    } else {
        vec![src.clone()]
    };
    let r = remove(&a.candidates, &permanent, &World::default(), &trash);
    assert_eq!(src.exists(), matches!(r[0].result, Removal::Failed(_)));
    (r[0].result.clone(), *trash.tried.lock().unwrap() > 0)
}

#[test]
fn a_trash_the_dialog_promised_is_tried_whatever_the_check_says_now() {
    for now in [None, Some(false), Some(true)] {
        assert_eq!(removed(Some(true), now, true), (Removal::Trashed, true));
        assert_eq!(removed(Some(true), now, false), (Removal::Deleted, true));
    }
}

#[test]
fn a_failed_check_still_tries_the_trash() {
    for dialog in [None, Some(false)] {
        assert!(removed(dialog, None, true).1);
        assert_eq!(removed(dialog, None, false), (Removal::Deleted, true));
    }
}

#[test]
fn without_a_trash_as_the_dialog_said_nothing_is_tried() {
    for dialog in [None, Some(false)] {
        assert_eq!(
            removed(dialog, Some(false), true),
            (Removal::Deleted, false)
        );
    }
}

#[test]
fn a_failed_permanent_delete_is_reported() {
    let d = tempfile::tempdir().unwrap();
    let out = file(d.path(), "o.mp4", 3);
    let src = file(d.path(), "a.mp4", 4);
    let a = assess(&[done(&[&src], &[&out])], &World::default());
    let trash = Fake {
        no_trash: true,
        fail: vec![src.clone()],
        ..Fake::default()
    };
    let r = remove(&a.candidates, &[], &World::default(), &trash);
    assert!(matches!(r[0].result, Removal::Failed(_)));
    assert!(src.exists());
}

#[test]
fn a_file_changed_after_the_dialog_opened_is_kept() {
    let d = tempfile::tempdir().unwrap();
    let out = file(d.path(), "o.mp4", 3);
    let src = file(d.path(), "a.mp4", 4);
    let a = assess(&[done(&[&src], &[&out])], &World::default());
    fs::write(&src, b"longer content now").unwrap();
    let r = remove(&a.candidates, &[], &World::default(), &Fake::default());
    assert_eq!(r[0].result, Removal::Kept(Keep::Changed));
    assert!(src.exists());
}

#[test]
fn a_file_already_gone_is_reported_not_failed() {
    let d = tempfile::tempdir().unwrap();
    let out = file(d.path(), "o.mp4", 3);
    let src = file(d.path(), "a.mp4", 4);
    let a = assess(&[done(&[&src], &[&out])], &World::default());
    fs::remove_file(&src).unwrap();
    let r = remove(&a.candidates, &[], &World::default(), &Fake::default());
    assert_eq!(r[0].result, Removal::Kept(Keep::Missing));
}

#[test]
fn a_file_opened_while_the_dialog_waited_is_kept() {
    let d = tempfile::tempdir().unwrap();
    let out = file(d.path(), "o.mp4", 3);
    let src = file(d.path(), "a.mp4", 4);
    let a = assess(&[done(&[&src], &[&out])], &World::default());
    let now = World {
        open: vec![src.clone()],
        ..World::default()
    };
    let r = remove(&a.candidates, &[], &now, &Fake::default());
    assert_eq!(r[0].result, Removal::Kept(Keep::Open));
    assert!(src.exists());
}

#[cfg(unix)]
#[test]
fn a_read_only_file_is_still_a_candidate_and_goes_to_the_trash() {
    use std::os::unix::fs::PermissionsExt;
    let d = tempfile::tempdir().unwrap();
    let out = file(d.path(), "o.mp4", 3);
    let src = file(d.path(), "a.mp4", 4);
    fs::set_permissions(&src, fs::Permissions::from_mode(0o444)).unwrap();
    let a = assess(&[done(&[&src], &[&out])], &World::default());
    assert_eq!(paths(&a), vec![src.clone()]);
    let r = remove(&a.candidates, &[], &World::default(), &Fake::default());
    assert_eq!(r[0].result, Removal::Trashed);
}

#[test]
fn nothing_is_removed_when_nothing_is_confirmed() {
    let d = tempfile::tempdir().unwrap();
    let out = file(d.path(), "o.mp4", 3);
    let src = file(d.path(), "a.mp4", 4);
    let a = assess(&[done(&[&src], &[&out])], &World::default());
    let trash = Fake::default();
    drop(a);
    assert!(src.exists());
    assert!(trash.trashed.lock().unwrap().is_empty());
}

#[test]
#[ignore = "moves a file into the real trash"]
fn the_system_trash_takes_a_file_in_the_home_folder() {
    use sharpcut_engine::disposal::SystemTrash;
    let home = dirs::home_dir().unwrap();
    let src = home.join("sharpcut-disposal-test Ü.mp4");
    fs::write(&src, b"x").unwrap();
    let out = file(&home, "sharpcut-disposal-test-out.mp4", 3);
    let a = assess(&[done(&[&src], &[&out])], &World::default());
    assert_eq!(SystemTrash.available(&src), Some(true));
    let r = remove(&a.candidates, &[], &World::default(), &SystemTrash);
    fs::remove_file(out).unwrap();
    assert_eq!(r[0].result, Removal::Trashed, "{r:?}");
    assert!(!src.exists());
}

/// Run with XDG_DATA_HOME set to an empty folder, so the real trash stays out of it.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "needs SHARPCUT_TRASH_VOLUME, a writable folder on another volume"]
fn what_the_dialog_says_happens_on_another_volume() {
    use sharpcut_engine::disposal::SystemTrash;
    let data = std::path::PathBuf::from(std::env::var_os("XDG_DATA_HOME").unwrap());
    let volume = std::path::PathBuf::from(std::env::var_os("SHARPCUT_TRASH_VOLUME").unwrap());
    let src = volume.join("sharpcut disposal Ü.mp4");
    fs::write(&src, b"x").unwrap();
    let out = file(&volume, "sharpcut-disposal-out.mp4", 3);
    let a = assess(&[done(&[&src], &[&out])], &World::default());
    let available = SystemTrash.available(&src).unwrap();
    let permanent = if available { vec![] } else { vec![src.clone()] };
    let r = remove(&a.candidates, &permanent, &World::default(), &SystemTrash);
    fs::remove_file(out).unwrap();
    println!("available: {available}, {r:?}");
    let expected = if available {
        Removal::Trashed
    } else {
        Removal::Deleted
    };
    assert_eq!(r[0].result, expected);
    assert!(!src.exists());
    // Never copied across volumes.
    assert!(!data.join("Trash").exists());
}

/// Run with XDG_DATA_HOME set to an empty folder: on that volume, or elsewhere to try a link.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "needs SHARPCUT_TRASH_VOLUME, a writable folder on another volume"]
fn a_home_trash_on_another_volume_takes_its_files() {
    use sharpcut_engine::disposal::SystemTrash;
    let data = PathBuf::from(std::env::var_os("XDG_DATA_HOME").unwrap());
    let volume = PathBuf::from(std::env::var_os("SHARPCUT_TRASH_VOLUME").unwrap());
    if !data.starts_with(&volume) {
        let real = volume.join("linked trash");
        fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(real, data.join("Trash")).unwrap();
    }
    let src = file(&volume, "sharpcut home trash.mp4", 4);
    let out = file(&volume, "sharpcut-home-trash-out.mp4", 3);
    let a = assess(&[done(&[&src], &[&out])], &World::default());
    assert_eq!(SystemTrash.available(&src), Some(true));
    let r = remove(&a.candidates, &[], &World::default(), &SystemTrash);
    fs::remove_file(out).unwrap();
    assert_eq!(r[0].result, Removal::Trashed);
    assert!(data.join("Trash/files/sharpcut home trash.mp4").exists());
}
