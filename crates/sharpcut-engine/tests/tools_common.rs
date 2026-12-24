use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use sharpcut_engine::export::planner::StreamParams;
use sharpcut_engine::export::types::OnExists;
use sharpcut_engine::fs_detect::{VolumeInfo, VolumeProbe};
use sharpcut_engine::fs_profile::FsProfile;
use sharpcut_engine::jobs::Protected;
use sharpcut_engine::messages::MessageKey;
use sharpcut_engine::naming::{DEFAULT_MERGED_TEMPLATE, DEFAULT_TRANSCODE_TEMPLATE};
use sharpcut_engine::settings::Settings;
use sharpcut_engine::tools::common::{Writer, check_space, check_unchanged, plan_names};
use sharpcut_engine::tools::inspect::inspect;
use sharpcut_engine::tools::{
    Destination, InputInfo, InspectError, ToolEnv, ToolRequest, ToolSpec, TrackLayout,
};
use sharpcut_media::export::Container;
use sharpcut_media::remote::{self, Credentials};
use sharpcut_media::{MediaInfo, Rational, Timestamp};
use sharpcut_testmedia::net::Server;
use sharpcut_testmedia::{Cont, Kind, generate};

struct Probe {
    profile: FsProfile,
    free: u64,
}

impl VolumeProbe for Probe {
    fn probe(&self, _dir: &Path) -> io::Result<VolumeInfo> {
        Ok(VolumeInfo {
            profile: self.profile.clone(),
            label: "v".into(),
            read_only: false,
            free_bytes: self.free,
            total_bytes: 1 << 50,
            long_paths: false,
        })
    }
}

fn probe() -> Probe {
    Probe {
        profile: FsProfile::apfs(true),
        free: 1 << 40,
    }
}

fn env<'a>(settings: &'a Settings, probe: &'a Probe) -> ToolEnv<'a> {
    ToolEnv {
        settings,
        probe,
        encoders: &[],
        now_ms: 1_700_000_000_000,
    }
}

fn input(id: u64, path: impl Into<PathBuf>) -> InputInfo {
    let path = path.into();
    let meta = fs::metadata(&path).ok();
    InputInfo {
        id,
        name: path.file_name().unwrap().to_string_lossy().into_owned(),
        size: meta.as_ref().map_or(0, |m| m.len()),
        mtime_ms: meta.and_then(|m| m.modified().ok()).map_or(0, |t| {
            t.duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64
        }),
        path,
        stamp: None,
        media: MediaInfo {
            container: "mp4".into(),
            duration: None,
            start: Timestamp::new(0, Rational::new(1, 1000)),
            video: None,
            audio_streams: 0,
            audio_tracks: Vec::new(),
            subtitle_streams: 0,
            chapters: 0,
        },
        streams: Vec::new(),
        params: StreamParams::default(),
    }
}

fn request(template: &str, dest: Destination, merge: bool) -> ToolRequest {
    ToolRequest {
        request_id: 1,
        inputs: Vec::new(),
        spec: if merge {
            ToolSpec::Merge {
                container: Container::Mkv,
                reencode: None,
                chapters: false,
                layout: TrackLayout::KeepAll,
            }
        } else {
            ToolSpec::Remux {
                container: Container::Mp4,
                drop: BTreeMap::new(),
                skip: BTreeSet::new(),
            }
        },
        dest,
        template: template.into(),
        on_exists: OnExists::AutoNumber,
        write_log: false,
        after: sharpcut_engine::settings::AfterMode::Keep,
    }
}

fn file(dir: &Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(&p, b"source").unwrap();
    p
}

#[test]
fn default_names() {
    let d = tempfile::tempdir().unwrap();
    let (s, p) = (Settings::default(), probe());
    let a = input(1, file(d.path(), "a.mp4"));
    let b = input(2, file(d.path(), "b.mp4"));

    let req = request(DEFAULT_TRANSCODE_TEMPLATE, Destination::NextToSource, false);
    let out = plan_names(&[&a], &[&a], &req, "mp4", &env(&s, &p)).unwrap();
    assert_eq!(out, [d.path().join("a-transcoded.mp4")]);

    let req = request(DEFAULT_MERGED_TEMPLATE, Destination::NextToSource, true);
    let out = plan_names(&[&a, &b], &[&a, &b], &req, "mkv", &env(&s, &p)).unwrap();
    assert_eq!(out, [d.path().join("a-merged-1700000000000.mkv")]);
}

#[test]
fn url_without_folder_blocks() {
    let (s, p) = (Settings::default(), probe());
    let url = input(7, "http://host/dir/clip.mp4");
    let req = request(DEFAULT_TRANSCODE_TEMPLATE, Destination::NextToSource, false);
    let err = plan_names(&[&url], &[&url], &req, "mp4", &env(&s, &p)).unwrap_err();
    assert_eq!(err.message, MessageKey::ToolNeedsFolder);
    assert_eq!((err.input, err.blocks), (Some(7), true));

    let d = tempfile::tempdir().unwrap();
    let req = request(
        DEFAULT_TRANSCODE_TEMPLATE,
        Destination::Folder(d.path().into()),
        false,
    );
    let out = plan_names(&[&url], &[&url], &req, "mp4", &env(&s, &p)).unwrap();
    assert_eq!(out, [d.path().join("clip-transcoded.mp4")]);
}

#[test]
fn output_equal_to_input_blocks() {
    let d = tempfile::tempdir().unwrap();
    let (s, p) = (Settings::default(), probe());
    let a = input(1, file(d.path(), "a.mp4"));
    for ext in ["mp4", "MP4"] {
        for on_exists in [OnExists::AutoNumber, OnExists::Overwrite] {
            let mut req = request("${FILENAME}${EXT}", Destination::NextToSource, false);
            req.on_exists = on_exists;
            let err = plan_names(&[&a], &[&a], &req, ext, &env(&s, &p)).unwrap_err();
            assert_eq!(
                err.message,
                MessageKey::ToolOutputIsSource {
                    name: format!("a.{ext}")
                }
            );
            assert!(err.blocks);
        }
    }
}

#[test]
fn output_naming_another_input_blocks() {
    let d = tempfile::tempdir().unwrap();
    let (s, p) = (Settings::default(), probe());
    let a = input(1, file(d.path(), "a.mp4"));
    let b = input(2, file(d.path(), "a-transcoded.mp4"));
    let req = request(DEFAULT_TRANSCODE_TEMPLATE, Destination::NextToSource, false);
    let err = plan_names(&[&a, &b], &[&a, &b], &req, "mp4", &env(&s, &p)).unwrap_err();
    assert_eq!(err.input, Some(1));
}

#[test]
fn two_inputs_with_one_stem_get_distinct_names() {
    let d = tempfile::tempdir().unwrap();
    let out = tempfile::tempdir().unwrap();
    let (s, p) = (Settings::default(), probe());
    let a = input(1, file(d.path(), "x/a.mp4"));
    let b = input(2, file(d.path(), "y/A.mov"));
    let mut req = request(
        "${FILENAME}${EXT}",
        Destination::Folder(out.path().into()),
        false,
    );
    let want = [out.path().join("a.mkv"), out.path().join("A (1).mkv")];
    assert_eq!(
        plan_names(&[&a, &b], &[&a, &b], &req, ".mkv", &env(&s, &p)).unwrap(),
        want
    );

    file(out.path(), "a.mkv");
    // Only a disk that ignores case already holds "A.mkv".
    let second = if out.path().join("A.mkv").exists() {
        "A (2).mkv"
    } else {
        "A.mkv"
    };
    let got = plan_names(&[&a, &b], &[&a, &b], &req, "mkv", &env(&s, &p)).unwrap();
    assert_eq!(got, [out.path().join("a (1).mkv"), out.path().join(second)]);

    req.on_exists = OnExists::Overwrite;
    assert_eq!(
        plan_names(&[&a, &b], &[&a, &b], &req, "mkv", &env(&s, &p)).unwrap(),
        want
    );
}

#[test]
fn long_names_are_cut_to_the_volume_limit() {
    let d = tempfile::tempdir().unwrap();
    let (s, p) = (Settings::default(), probe());
    let a = input(1, file(d.path(), &format!("{}.mp4", "n".repeat(250))));
    let req = request(DEFAULT_TRANSCODE_TEMPLATE, Destination::NextToSource, false);
    let out = plan_names(&[&a, &a], &[&a, &a], &req, "mp4", &env(&s, &p)).unwrap();
    assert_ne!(out[0], out[1]);
    for o in out {
        assert!(o.file_name().unwrap().len() <= 255);
    }
}

#[test]
fn space_and_size_block_only_exact_estimates() {
    let d = tempfile::tempdir().unwrap();
    let s = Settings::default();
    let small = Probe {
        free: 1000,
        ..probe()
    };
    let fat = Probe {
        profile: FsProfile::fat32(),
        ..probe()
    };
    let outs = [(d.path().join("o.mp4"), 5u64 << 30)];
    for p in [&small, &fat] {
        let exact = check_space(&env(&s, p), &outs, false);
        assert!(!exact.is_empty() && exact.iter().all(|i| i.blocks));
        let rough = check_space(&env(&s, p), &outs, true);
        assert_eq!(rough.len(), 1);
        assert_eq!(rough[0].message, MessageKey::ToolEstimateTooLarge);
        assert!(!rough[0].blocks);
    }
    assert!(check_space(&env(&s, &probe()), &outs, false).is_empty());
}

#[test]
fn space_is_summed_over_folders_of_one_volume() {
    let d = tempfile::tempdir().unwrap();
    let s = Settings::default();
    let p = Probe {
        free: 100 << 20,
        ..probe()
    };
    let outs = [
        (d.path().join("x/o.mp4"), 60u64 << 20),
        (d.path().join("y/o.mp4"), 60u64 << 20),
    ];
    assert!(!check_space(&env(&s, &p), &outs, false).is_empty());
}

#[test]
fn commit_autonumbers_when_name_appeared_after_planning() {
    let d = tempfile::tempdir().unwrap();
    let planned = d.path().join("a.mp4");
    let mut w = Writer::default();
    let part = w.part(&planned).unwrap();
    fs::write(&part, b"new").unwrap();
    file(d.path(), "a.mp4");
    let got = w
        .commit(&planned, OnExists::AutoNumber, &Protected::default())
        .unwrap();
    assert_eq!(got, d.path().join("a (1).mp4"));
    assert_eq!(fs::read(&got).unwrap(), b"new");
    assert_eq!(fs::read(&planned).unwrap(), b"source");
    assert!(!part.exists());
}

#[test]
fn overwrite_refuses_protected_file() {
    let d = tempfile::tempdir().unwrap();
    let target = file(d.path(), "a.mp4");
    let protected = Protected::default();
    protected.set(vec![target.clone()]);
    let part;
    {
        let mut w = Writer::default();
        part = w.part(&target).unwrap();
        fs::write(&part, b"new").unwrap();
        let err = w
            .commit(&target, OnExists::Overwrite, &protected)
            .unwrap_err();
        assert_eq!(
            err,
            MessageKey::ToolOutputIsSource {
                name: "a.mp4".into()
            }
        );
    }
    assert_eq!(fs::read(&target).unwrap(), b"source");
    assert!(!part.exists());
}

#[test]
fn autonumber_skips_a_protected_name_that_is_missing() {
    let d = tempfile::tempdir().unwrap();
    let planned = d.path().join("a.mp4");
    let protected = Protected::default();
    protected.set(vec![planned.clone()]);
    let mut w = Writer::default();
    w.part(&planned).unwrap();
    let got = w
        .commit(&planned, OnExists::AutoNumber, &protected)
        .unwrap();
    assert_eq!(got, d.path().join("a (1).mp4"));
}

#[test]
fn changed_mtime_is_detected() {
    let d = tempfile::tempdir().unwrap();
    let path = file(d.path(), "a.mp4");
    let a = input(1, path.clone());
    assert_eq!(check_unchanged(&a), Ok(()));
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(3600))
        .unwrap();
    let name = "a.mp4".to_string();
    assert_eq!(
        check_unchanged(&a),
        Err(MessageKey::ToolInputChanged { name: name.clone() })
    );
    fs::remove_file(&path).unwrap();
    assert_eq!(
        check_unchanged(&a),
        Err(MessageKey::ToolInputUnreadable { name })
    );
}

#[test]
fn inspect_reads_headers_only() {
    for cont in [Cont::Mp4, Cont::Mkv] {
        let fx = generate(Kind::ClosedGop, cont);
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join(fx.path.file_name().unwrap());
        fs::copy(&fx.path, &path).unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(1 << 30)
            .unwrap();
        // Reading it all takes longer than this, whatever the speed of the computer.
        let started = Instant::now();
        io::copy(&mut fs::File::open(&path).unwrap(), &mut io::sink()).unwrap();
        let whole = started.elapsed();
        let runs = (0..3).map(|_| {
            let started = Instant::now();
            inspect(3, &path, None).unwrap();
            started.elapsed()
        });
        let took = runs.min().unwrap();
        assert!(took < whole / 2, "{cont:?}: {took:?} of {whole:?}");
        let info = inspect(3, &path, None).unwrap();
        assert_eq!((info.id, info.size), (3, 1 << 30));
        assert!(info.media.video.is_some());
        assert!(info.params.video.is_some());
        assert_eq!(info.params.audio.len(), info.media.audio_streams);
        assert!(info.stamp.is_none());
        assert_eq!(check_unchanged(&info), Ok(()));
    }
}

#[test]
fn inspect_refuses_what_is_not_media() {
    let d = tempfile::tempdir().unwrap();
    let err = inspect(1, &file(d.path(), "a.mp4"), None).unwrap_err();
    assert!(matches!(err, InspectError::Failed(_)));
}

#[test]
fn url_login_and_no_secrets() {
    let cache = tempfile::tempdir().unwrap();
    remote::set_cache(cache.path().to_path_buf(), 1 << 30);
    let server = Server::http();
    let fx = generate(Kind::ClosedGop, Cont::Mp4);
    server.put("/clip.mp4", fs::read(&fx.path).unwrap());
    server.require_login("me", "hunter2");
    let plain = server.url("/clip.mp4");
    let with_query = PathBuf::from(format!("{plain}?token=s3cret"));

    assert_eq!(
        inspect(1, &with_query, None).unwrap_err(),
        InspectError::Login { failed: false }
    );
    let wrong = Credentials::new("me".into(), "nope".into());
    assert_eq!(
        inspect(1, &with_query, Some(wrong)).unwrap_err(),
        InspectError::Login { failed: true }
    );
    let typed = PathBuf::from(
        with_query
            .to_str()
            .unwrap()
            .replace("://", "://me:hunter2@"),
    );
    let info = inspect(1, &typed, None).unwrap();
    assert_eq!(info.name, "clip.mp4");
    assert!(info.size > 0);
    let debug = format!("{info:?}");
    for secret in ["hunter2", "s3cret", "token"] {
        assert!(!debug.contains(secret), "{secret} in {debug}");
    }
    remote::release(&info.path);
}

#[test]
fn a_skipped_input_is_not_written_over() {
    let d = tempfile::tempdir().unwrap();
    let (s, p) = (Settings::default(), probe());
    let mkv = input(1, file(d.path(), "clip.mkv"));
    let skipped = input(2, file(d.path(), "clip.mp4"));
    let mut req = request("${FILENAME}${EXT}", Destination::NextToSource, false);
    req.on_exists = OnExists::Overwrite;
    let err = plan_names(&[&mkv], &[&mkv, &skipped], &req, "mp4", &env(&s, &p)).unwrap_err();
    assert_eq!(
        err.message,
        MessageKey::ToolOutputIsSource {
            name: "clip.mp4".into()
        }
    );
}

#[test]
fn overwrite_without_a_part_is_an_error() {
    let d = tempfile::tempdir().unwrap();
    let target = file(d.path(), "a.mp4");
    let mut w = Writer::default();
    assert!(
        w.commit(&target, OnExists::Overwrite, &Protected::default())
            .is_err()
    );
    assert_eq!(fs::read(&target).unwrap(), b"source");
}
