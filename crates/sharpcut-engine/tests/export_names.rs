use std::io;
use std::path::{Path, PathBuf};

use sharpcut_engine::export::location::{check_destination, resolve_dir};
use sharpcut_engine::export::names::*;
use sharpcut_engine::export::types::{BlockerKind, ExportMode, OnExists, OutputLocation};
use sharpcut_engine::fs_detect::{VolumeInfo, VolumeProbe};
use sharpcut_engine::fs_profile::FsProfile;
use sharpcut_engine::messages::MessageKey;
use sharpcut_engine::naming::*;
use sharpcut_media::{Rational, Timestamp};

const TB: Rational = Rational::new(1, 1000);
const GIB: u64 = 1 << 30;

fn ms(v: i64) -> Timestamp {
    Timestamp::new(v, TB)
}

fn item(clip: &str, dir: &Path, from: i64, to: i64, number: usize, label: &str) -> NameItem {
    NameItem {
        clip_path: PathBuf::from(clip),
        dir: dir.to_path_buf(),
        info: SegNameInfo {
            from: ms(from),
            to: ms(to),
            number,
            total: 9,
            selected_number: number,
            label: label.into(),
        },
    }
}

fn inputs<'a>(mode: ExportMode, template: &'a str, items: &'a [NameItem]) -> NameInputs<'a> {
    NameInputs {
        mode,
        template,
        ext: ".mkv",
        items,
        epoch_ms: 1234,
        counter: ExportCounters::default(),
        protected: &[],
    }
}

fn strict(_: &Path) -> FsProfile {
    FsProfile::strictest()
}

struct FakeProbe(io::Result<VolumeInfo>);

impl VolumeProbe for FakeProbe {
    fn probe(&self, _: &Path) -> io::Result<VolumeInfo> {
        match &self.0 {
            Ok(v) => Ok(v.clone()),
            Err(e) => Err(io::Error::new(e.kind(), "x")),
        }
    }
}

fn vol(profile: FsProfile, free: u64, read_only: bool) -> FakeProbe {
    FakeProbe(Ok(VolumeInfo {
        profile,
        label: "Test".into(),
        read_only,
        free_bytes: free,
        total_bytes: 0,
        long_paths: false,
    }))
}

#[test]
fn separate_names_use_each_clips_own_filename() {
    let d = Path::new("/out");
    let items = [
        item("/a/alpha.mp4", d, 0, 1000, 1, "x"),
        item("/b/beta.mp4", d, 0, 1000, 2, "y"),
    ];
    let outs = name_outputs(
        &inputs(ExportMode::Separate, "${FILENAME}-${SEG_NUM}${EXT}", &items),
        &strict,
    )
    .unwrap();
    assert_eq!(outs[0].file_name, "alpha-01.mkv");
    assert_eq!(outs[1].file_name, "beta-02.mkv");
    assert_eq!(outs[1].path, d.join("beta-02.mkv"));
}

#[test]
fn seg_num_is_position_in_whole_list() {
    let d = Path::new("/out");
    let items = [
        item("/a/alpha.mp4", d, 0, 1000, 3, ""),
        item("/a/alpha.mp4", d, 0, 1000, 7, ""),
    ];
    let outs = name_outputs(
        &inputs(ExportMode::Separate, "${SEG_NUM_INT}${EXT}", &items),
        &strict,
    )
    .unwrap();
    let names: Vec<_> = outs.iter().map(|o| o.file_name.as_str()).collect();
    assert_eq!(names, ["3.mkv", "7.mkv"]);
}

#[test]
fn merge_label_is_list_of_names() {
    let d = Path::new("/out");
    let items = [
        item("/a/alpha.mp4", d, 0, 1000, 1, "intro"),
        item("/a/alpha.mp4", d, 2000, 3000, 2, "outro"),
    ];
    let outs = name_outputs(
        &inputs(ExportMode::Merge, "${FILENAME}-${SEG_LABEL}${EXT}", &items),
        &strict,
    )
    .unwrap();
    assert_eq!(outs.len(), 1);
    assert_eq!(outs[0].file_name, "alpha-intro, outro.mkv");
}

#[test]
fn duplicates_across_clips_in_same_dir_are_reported() {
    let d = Path::new("/out");
    let items = [
        item("/a/same.mp4", d, 0, 1000, 1, ""),
        item("/b/same.mp4", d, 0, 1000, 2, ""),
    ];
    let err = name_outputs(
        &inputs(ExportMode::Separate, "${FILENAME}-cut${EXT}", &items),
        &strict,
    )
    .unwrap_err();
    assert!(matches!(err, NamesError::DuplicateNames { names } if names.len() == 1));
}

#[test]
fn duplicates_in_different_dirs_are_fine() {
    let items = [
        item("/a/same.mp4", Path::new("/o1"), 0, 1000, 1, ""),
        item("/b/same.mp4", Path::new("/o2"), 0, 1000, 2, ""),
    ];
    let outs = name_outputs(
        &inputs(ExportMode::Separate, "${FILENAME}-cut${EXT}", &items),
        &strict,
    )
    .unwrap();
    assert_eq!(outs.len(), 2);
}

#[test]
fn case_insensitive_volume_duplicates_differ_only_by_case() {
    let d = Path::new("/out");
    let items = [
        item("/a/Same.mp4", d, 0, 1000, 1, ""),
        item("/b/same.mp4", d, 0, 1000, 2, ""),
    ];
    let t = "${FILENAME}-cut${EXT}";
    let err = name_outputs(&inputs(ExportMode::Separate, t, &items), &|_| {
        FsProfile::ntfs()
    });
    assert!(matches!(err, Err(NamesError::DuplicateNames { .. })));
    let ok = name_outputs(&inputs(ExportMode::Separate, t, &items), &|_| {
        FsProfile::ext4(false)
    });
    assert_eq!(ok.unwrap().len(), 2);
}

fn on_disk(dir: &Path, names: &[&str]) -> Vec<NamedOutput> {
    names
        .iter()
        .map(|n| {
            let path = dir.join(n);
            NamedOutput {
                collides: path.exists(),
                file_name: n.to_string(),
                path,
            }
        })
        .collect()
}

#[test]
fn autonumber_skips_existing_and_earlier_outputs() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.mkv"), b"x").unwrap();
    std::fs::write(dir.path().join("a (1).mkv"), b"x").unwrap();
    let mut outs = on_disk(dir.path(), &["a.mkv", "a (2).mkv"]);
    assert!(outs[0].collides && !outs[1].collides);
    resolve_collisions(&mut outs, OnExists::AutoNumber, &FsProfile::apfs(true), &[]);
    assert_eq!(outs[0].file_name, "a (3).mkv");
    assert_eq!(outs[0].path, dir.path().join("a (3).mkv"));
    assert!(!outs[0].collides);
    assert_eq!(outs[1].file_name, "a (2).mkv");
}

#[test]
fn overwrite_keeps_name_and_flags_collision() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.mkv"), b"x").unwrap();
    let mut outs = on_disk(dir.path(), &["a.mkv"]);
    resolve_collisions(&mut outs, OnExists::Overwrite, &FsProfile::apfs(true), &[]);
    assert_eq!(outs[0].file_name, "a.mkv");
    assert!(outs[0].collides);
}

#[test]
fn fat32_blocks_file_over_4gib_minus_one() {
    let p = vol(FsProfile::fat32(), 100 * GIB, false);
    let d = Path::new("/v");
    let (_, ok) = check_destination(&p, d, &[4 * GIB - 1], &["a.mkv".into()]);
    assert!(ok.iter().all(|b| b.kind != BlockerKind::FileTooLarge));
    let (info, bad) = check_destination(&p, d, &[4 * GIB], &["a.mkv".into()]);
    assert!(bad.iter().any(|b| b.kind == BlockerKind::FileTooLarge));
    assert_eq!(info.unwrap().max_file_bytes, Some(4 * GIB - 1));
}

#[test]
fn exfat_astral_chars_count_twice_in_name_limit() {
    let fs = FsProfile::exfat();
    let ok = format!("{}.mkv", "a".repeat(251));
    let astral = format!("{}.mkv", "\u{1F600}".repeat(126));
    assert!(fs.fits_name(&ok));
    assert!(!fs.fits_name(&astral));
    let d = Path::new("/out");
    let items = [item("/a/clip.mp4", d, 0, 1000, 1, &"\u{1F600}".repeat(200))];
    let outs = name_outputs(
        &inputs(ExportMode::Separate, "${SEG_LABEL}${EXT}", &items),
        &|_| FsProfile::exfat(),
    )
    .unwrap();
    assert!(fs.fits_name(&outs[0].file_name));
    assert!(outs[0].file_name.ends_with(".mkv"));
}

#[test]
fn windows_path_over_260_blocks_without_long_paths() {
    let p = vol(FsProfile::ntfs(), 100 * GIB, false);
    let dir = PathBuf::from(format!("C:/{}", "d".repeat(250)));
    let (_, b) = check_destination(&p, &dir, &[1], &["file.mkv".into()]);
    let hit = b
        .iter()
        .find(|b| b.kind == BlockerKind::PathTooLong)
        .unwrap();
    assert!(matches!(hit.message, MessageKey::PathTooLongUtf16 { .. }));
    let (_, ok) = check_destination(&p, Path::new("C:/short"), &[1], &["file.mkv".into()]);
    assert!(ok.is_empty());
}

#[test]
fn long_paths_lift_the_windows_limit_only() {
    let long = |profile: FsProfile| {
        let mut p = vol(profile, 100 * GIB, false);
        p.0.as_mut().unwrap().long_paths = true;
        p
    };
    let names = ["file.mkv".to_string()];
    let dir = PathBuf::from(format!("C:/{}", "d".repeat(250)));
    let (_, b) = check_destination(&long(FsProfile::ntfs()), &dir, &[1], &names);
    assert!(b.is_empty(), "{b:?}");

    let dir = PathBuf::from(format!("/{}", "d".repeat(1020)));
    let (_, b) = check_destination(&long(FsProfile::apfs(true)), &dir, &[1], &names);
    let hit = b
        .iter()
        .find(|b| b.kind == BlockerKind::PathTooLong)
        .unwrap();
    assert!(matches!(hit.message, MessageKey::PathTooLongBytes { .. }));
}

#[test]
fn read_only_dir_blocks_unless_working_folder() {
    let ro = vol(FsProfile::apfs(true), 100 * GIB, true);
    let src = resolve_dir(
        OutputLocation::NextToSource,
        None,
        Path::new("/ro/clip.mp4"),
    )
    .unwrap();
    assert_eq!(src, Path::new("/ro"));
    let (_, b) = check_destination(&ro, &src, &[1], &["a.mkv".into()]);
    assert!(b.iter().any(|b| b.kind == BlockerKind::ReadOnlyDestination));

    let rw = vol(FsProfile::apfs(true), 100 * GIB, false);
    let wf = resolve_dir(
        OutputLocation::WorkingFolder,
        Some(Path::new("/work")),
        Path::new("/ro/clip.mp4"),
    )
    .unwrap();
    assert_eq!(wf, Path::new("/work"));
    let (_, b) = check_destination(&rw, &wf, &[1], &["a.mkv".into()]);
    assert!(b.is_empty());
}

#[test]
fn working_folder_unset_blocks() {
    let e = resolve_dir(
        OutputLocation::WorkingFolder,
        None,
        Path::new("/a/clip.mp4"),
    );
    assert_eq!(e, Err(MessageKey::ExportWorkingFolderUnset));
}

#[test]
fn unreadable_destination_blocks() {
    let p = FakeProbe(Err(io::Error::from(io::ErrorKind::NotFound)));
    let (info, b) = check_destination(&p, Path::new("/nope"), &[1], &[]);
    assert!(info.is_none());
    assert_eq!(b[0].kind, BlockerKind::ReadOnlyDestination);
}

#[test]
fn free_space_below_estimate_blocks_with_named_sizes() {
    let p = vol(FsProfile::apfs(true), GIB, false);
    let d = Path::new("/v");
    let (_, b) = check_destination(&p, d, &[GIB], &["a.mkv".into()]);
    let hit = b
        .iter()
        .find(|b| b.kind == BlockerKind::NotEnoughSpace)
        .unwrap();
    match &hit.message {
        MessageKey::ExportNotEnoughSpace { needed, free } => {
            assert_eq!(free, "1.0 GiB");
            assert_eq!(needed, "1.0 GiB");
        }
        m => panic!("{m:?}"),
    }
    let (_, ok) = check_destination(&p, d, &[GIB / 2], &["a.mkv".into()]);
    assert!(ok.is_empty());
}

#[test]
fn invalid_template_returns_issue_with_span() {
    let d = Path::new("/out");
    let items = [item("/a/alpha.mp4", d, 0, 1000, 1, "")];
    let t = "ab${NOPE}${EXT}";
    let err = name_outputs(&inputs(ExportMode::Separate, t, &items), &strict).unwrap_err();
    match err {
        NamesError::Template(i) => {
            assert!(matches!(i.kind, TemplateIssueKind::UnknownVariable(_)));
            assert_eq!(&t[i.span], "${NOPE}");
        }
        e => panic!("{e:?}"),
    }
}

#[test]
fn v1_alias_template_still_renders() {
    let d = Path::new("/out");
    let items = [item("/a/alpha.mp4", d, 0, 1000, 1, "")];
    let outs = name_outputs(
        &inputs(ExportMode::Separate, "$(OriginalFn)-v1.$(Ext)", &items),
        &strict,
    );
    assert_eq!(outs.unwrap()[0].file_name, "alpha-v1.mkv");
}

fn named_from(
    dir: &Path,
    label: &str,
    protected: &[PathBuf],
    fs: FsProfile,
) -> Result<Vec<NamedOutput>, NamesError> {
    let clip = dir.join("a.mkv");
    let items = [item(clip.to_str().unwrap(), dir, 0, 1000, 1, label)];
    let mut inp = inputs(ExportMode::Separate, "${SEG_LABEL}${EXT}", &items);
    inp.protected = protected;
    name_outputs(&inp, &|_| fs.clone())
}

#[test]
fn output_never_equals_another_source_or_the_project_file() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    std::fs::write(d.join("b.mkv"), b"src").unwrap();
    let protected = [d.join("a.mkv"), d.join("b.mkv"), d.join("p.mkv")];
    for label in ["b", "p"] {
        let r = named_from(d, label, &protected, FsProfile::apfs(true));
        assert!(matches!(r, Err(NamesError::SameAsSource)), "{label}: {r:?}");
    }
    assert!(named_from(d, "c", &protected, FsProfile::apfs(true)).is_ok());
}

#[test]
fn source_match_ignores_case_only_on_insensitive_volumes() {
    let d = Path::new("/nowhere/x");
    let protected = [d.join("Source.mkv")];
    let r = named_from(d, "source", &protected, FsProfile::apfs(true));
    assert!(matches!(r, Err(NamesError::SameAsSource)), "{r:?}");
    assert!(named_from(d, "source", &protected, FsProfile::ext4(false)).is_ok());
}

#[cfg(unix)]
#[test]
fn source_match_sees_through_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real");
    std::fs::create_dir(&real).unwrap();
    std::fs::write(real.join("b.mkv"), b"src").unwrap();
    let alias = dir.path().join("alias");
    std::os::unix::fs::symlink(&real, &alias).unwrap();
    let r = named_from(&alias, "b", &[real.join("b.mkv")], FsProfile::apfs(true));
    assert!(matches!(r, Err(NamesError::SameAsSource)), "{r:?}");
    let link = real.join("l.mkv");
    std::os::unix::fs::symlink(real.join("b.mkv"), &link).unwrap();
    let r = named_from(&real, "l", &[link], FsProfile::apfs(true));
    assert!(matches!(r, Err(NamesError::SameAsSource)), "{r:?}");
}

#[test]
fn autonumber_never_lands_on_an_offline_source() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.mkv"), b"x").unwrap();
    let mut outs = on_disk(dir.path(), &["a.mkv"]);
    let protected = [dir.path().join("A (1).mkv")];
    resolve_collisions(
        &mut outs,
        OnExists::AutoNumber,
        &FsProfile::apfs(true),
        &protected,
    );
    assert_eq!(outs[0].file_name, "a (2).mkv");
}

#[cfg(unix)]
#[test]
fn duplicates_are_seen_through_two_spellings_of_a_folder() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real");
    std::fs::create_dir(&real).unwrap();
    let alias = dir.path().join("alias");
    std::os::unix::fs::symlink(&real, &alias).unwrap();
    let items = [
        item("/a/same.mp4", &real, 0, 1000, 1, ""),
        item("/b/same.mp4", &alias, 0, 1000, 2, ""),
    ];
    let r = name_outputs(
        &inputs(ExportMode::Separate, "${FILENAME}-cut${EXT}", &items),
        &strict,
    );
    assert!(matches!(r, Err(NamesError::DuplicateNames { .. })), "{r:?}");
}

#[test]
fn merge_label_skips_unnamed_segments() {
    let d = Path::new("/out");
    let items = [
        item("/a/alpha.mp4", d, 0, 1000, 1, ""),
        item("/a/alpha.mp4", d, 2000, 3000, 2, "outro"),
        item("/a/alpha.mp4", d, 4000, 5000, 3, ""),
    ];
    let outs = name_outputs(
        &inputs(ExportMode::Merge, "${FILENAME}-${SEG_LABEL}${EXT}", &items),
        &strict,
    )
    .unwrap();
    assert_eq!(outs[0].file_name, "alpha-outro.mkv");
}

#[test]
fn path_limit_counts_the_part_file() {
    let p = vol(FsProfile::ntfs(), 100 * GIB, false);
    // dir + "/a.mkv" is 260 units; the part name is longer than "a.mkv".
    let dir = PathBuf::from(format!("C:/{}", "d".repeat(251)));
    let (_, b) = check_destination(&p, &dir, &[1], &["a.mkv".into()]);
    assert!(
        b.iter().any(|b| b.kind == BlockerKind::PathTooLong),
        "{b:?}"
    );
}

#[cfg(unix)]
#[test]
fn a_dangling_link_counts_as_a_taken_name() {
    let dir = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(dir.path().join("gone"), dir.path().join("x.mkv")).unwrap();
    let items = [item("/a/a.mp4", dir.path(), 0, 1000, 1, "")];
    let outs = name_outputs(&inputs(ExportMode::Separate, "x${EXT}", &items), &strict).unwrap();
    assert!(outs[0].collides);
}
