use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use sharpcut_engine::export::types::OnExists;
use sharpcut_engine::fs_detect::{VolumeInfo, VolumeProbe};
use sharpcut_engine::fs_profile::FsProfile;
use sharpcut_engine::job::{CancelToken, JobCtx};
use sharpcut_engine::jobs::{JobKind, JobSpec, Protected, TaskReport};
use sharpcut_engine::messages::MessageKey;
use sharpcut_engine::settings::Settings;
use sharpcut_engine::tools::inspect::inspect;
use sharpcut_engine::tools::remux::plan;
use sharpcut_engine::tools::{
    Destination, InputInfo, Planned, ToolEnv, ToolIssue, ToolRequest, ToolSpec,
};
use sharpcut_media::export::streams::probe_streams;
use sharpcut_media::export::{Container, StreamType};
use sharpcut_media::remote;
use sharpcut_testmedia::net::Server;
use sharpcut_testmedia::{Cont, EVEN_CUT, Kind, ffmpeg_bin, generate, set_crop, x264_or_skip};

struct Roomy;

impl VolumeProbe for Roomy {
    fn probe(&self, _dir: &Path) -> io::Result<VolumeInfo> {
        Ok(VolumeInfo {
            profile: FsProfile::apfs(true),
            label: "v".into(),
            read_only: false,
            free_bytes: 1 << 40,
            total_bytes: 1 << 50,
            long_paths: false,
        })
    }
}

fn run_ffmpeg(args: &[&str], out: &Path) {
    let result = Command::new(ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .arg(out)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

/// A copy of the H.264 fixture in `dir`, with `args` applied by stream copy.
fn clip(dir: &Path, name: &str, input_args: &[&str], args: &[&str]) -> PathBuf {
    let f = generate(Kind::TwoAudio, Cont::Mkv);
    let out = dir.join(name);
    let mut all = input_args.to_vec();
    all.extend(["-i", f.path.to_str().unwrap()]);
    all.extend_from_slice(args);
    run_ffmpeg(&all, &out);
    out
}

/// H.264, two audio tracks and SRT subtitles, which MP4 cannot hold.
fn subtitled(dir: &Path, name: &str) -> PathBuf {
    let srt = dir.join("s.srt");
    fs::write(&srt, "1\n00:00:01,000 --> 00:00:03,000\nHello\n").unwrap();
    clip(
        dir,
        name,
        &["-i", srt.to_str().unwrap()],
        &["-map", "1", "-map", "0", "-c", "copy"],
    )
}

fn open(id: u64, path: &Path) -> InputInfo {
    inspect(id, path, None).unwrap()
}

fn request(inputs: &[InputInfo], container: Container, dest: Destination) -> ToolRequest {
    ToolRequest {
        request_id: 7,
        inputs: inputs.iter().map(|i| i.id).collect(),
        spec: ToolSpec::Remux {
            container,
            drop: BTreeMap::new(),
            skip: BTreeSet::new(),
        },
        dest,
        template: "${FILENAME}${EXT}".into(),
        on_exists: OnExists::AutoNumber,
        write_log: false,
        after: sharpcut_engine::settings::AfterMode::Keep,
    }
}

fn drop_stream(req: &mut ToolRequest, input: u64, stream: usize) {
    let ToolSpec::Remux { drop, .. } = &mut req.spec else {
        unreachable!()
    };
    drop.insert((input, stream), true);
}

fn skip(req: &mut ToolRequest, input: u64) {
    let ToolSpec::Remux { skip, .. } = &mut req.spec else {
        unreachable!()
    };
    skip.insert(input);
}

fn planned(req: &ToolRequest, inputs: &[InputInfo]) -> Planned {
    let settings = Settings::default();
    let env = ToolEnv {
        settings: &settings,
        probe: &Roomy,
        encoders: &[],
        now_ms: 1_700_000_000_000,
    };
    plan(req, inputs, &env)
}

fn blocking(p: &Planned) -> Vec<&ToolIssue> {
    p.preview.issues.iter().filter(|i| i.blocks).collect()
}

fn run(job: JobSpec) -> TaskReport {
    let ctx = JobCtx::new(CancelToken::new(), Box::new(|_| {}));
    job.work.run(&ctx, &Protected::default())
}

fn one(p: Planned) -> JobSpec {
    assert!(blocking(&p).is_empty(), "{:?}", p.preview.issues);
    assert_eq!(p.jobs.len(), 1);
    p.jobs.into_iter().next().unwrap()
}

fn names(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    out.sort();
    out
}

#[test]
fn unsupported_stream_blocks_until_dropped_or_skipped() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let inputs = [open(1, &subtitled(d.path(), "a.mkv"))];
    let sub = inputs[0]
        .streams
        .iter()
        .find(|s| s.codec == "subrip")
        .unwrap()
        .index;
    let mut req = request(&inputs, Container::Mp4, Destination::NextToSource);

    let p = planned(&req, &inputs);
    let want = MessageKey::ToolStreamUnsupported {
        name: "a.mkv".into(),
        stream: format!("#{sub} subrip"),
        container: "MP4".into(),
    };
    assert_eq!(
        blocking(&p),
        [&ToolIssue {
            input: Some(1),
            message: want,
            blocks: true
        }]
    );
    assert!(p.jobs.is_empty());
    let listed: Vec<_> = p
        .preview
        .dropped
        .iter()
        .map(|s| (s.input, s.stream))
        .collect();
    assert_eq!(listed, [(1, sub)]);

    let mut skipped = req.clone();
    skip(&mut skipped, 1);
    let p = planned(&skipped, &inputs);
    assert!(blocking(&p).is_empty() && p.jobs.is_empty());

    drop_stream(&mut req, 1, sub);
    let p = planned(&req, &inputs);
    assert_eq!(
        p.preview.issues,
        [ToolIssue {
            input: Some(1),
            message: MessageKey::ToolStreamDropped {
                name: "a.mkv".into(),
                stream: format!("#{sub} subrip")
            },
            blocks: false
        }]
    );
    let report = run(one(p));
    assert_eq!(report.error, None);
    assert_eq!(probe_streams(&report.outputs[0]).unwrap().len(), 3);
}

#[test]
fn skipped_file_makes_no_job() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let inputs = [
        open(
            1,
            &clip(d.path(), "a.mkv", &[], &["-map", "0", "-c", "copy"]),
        ),
        open(
            2,
            &clip(d.path(), "b.mkv", &[], &["-map", "0", "-c", "copy"]),
        ),
    ];
    let mut req = request(&inputs, Container::Mp4, Destination::NextToSource);
    skip(&mut req, 1);
    let p = planned(&req, &inputs);
    assert_eq!(p.preview.outputs, [d.path().join("b.mp4")]);
    assert_eq!(p.preview.est_bytes, inputs[1].size);
    let job = one(p);
    assert_eq!((job.kind, job.title.as_str()), (JobKind::Remux, "b.mkv"));
    // The skipped file stays protected while the job is pending.
    assert_eq!(job.inputs, [inputs[0].path.clone(), inputs[1].path.clone()]);
}

#[test]
fn skipped_source_is_never_written_over() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let inputs = [
        open(
            1,
            &clip(d.path(), "a.mkv", &[], &["-map", "0", "-c", "copy"]),
        ),
        open(
            2,
            &clip(d.path(), "a.mp4", &[], &["-map", "0", "-c", "copy"]),
        ),
    ];
    let mut req = request(&inputs, Container::Mp4, Destination::NextToSource);
    req.on_exists = OnExists::Overwrite;
    skip(&mut req, 2);
    let p = planned(&req, &inputs);
    assert!(p.jobs.is_empty());
    assert_eq!(
        blocking(&p)[0].message,
        MessageKey::ToolOutputIsSource {
            name: "a.mp4".into()
        }
    );
}

#[test]
fn same_container_output_name_equal_to_source_blocks() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let inputs = [open(
        1,
        &clip(d.path(), "a.mkv", &[], &["-map", "0", "-c", "copy"]),
    )];
    let req = request(&inputs, Container::Mkv, Destination::NextToSource);
    let p = planned(&req, &inputs);
    assert!(p.jobs.is_empty());
    assert_eq!(
        blocking(&p)[0].message,
        MessageKey::ToolOutputIsSource {
            name: "a.mkv".into()
        }
    );
}

#[test]
fn job_writes_next_to_source() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let source = clip(d.path(), "a.mkv", &[], &["-map", "0", "-c", "copy"]);
    let before = fs::read(&source).unwrap();
    let inputs = [open(1, &source)];
    let mut req = request(&inputs, Container::Mp4, Destination::NextToSource);
    req.write_log = true;
    let report = run(one(planned(&req, &inputs)));
    assert_eq!((report.error, report.cancelled), (None, false));
    assert_eq!(report.outputs, [d.path().join("a.mp4")]);
    assert_eq!(probe_streams(&report.outputs[0]).unwrap().len(), 3);
    assert_eq!(fs::read(&source).unwrap(), before);
    assert_eq!(names(d.path()), ["a.mkv", "a.mp4", "a.mp4.log"]);
    let log = fs::read_to_string(d.path().join("a.mp4.log")).unwrap();
    assert!(log.contains("Source:") && log.contains("a.mkv"), "{log}");
}

#[test]
fn cancelled_job_leaves_nothing() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let inputs = [open(
        1,
        &clip(d.path(), "a.mkv", &[], &["-map", "0", "-c", "copy"]),
    )];
    let req = request(&inputs, Container::Mp4, Destination::NextToSource);
    let job = one(planned(&req, &inputs));
    let token = CancelToken::new();
    token.cancel();
    let ctx = JobCtx::new(token, Box::new(|_| {}));
    let report = job.work.run(&ctx, &Protected::default());
    assert!(report.cancelled && report.error.is_none() && report.outputs.is_empty());
    assert_eq!(names(d.path()), ["a.mkv"]);
}

#[test]
#[allow(non_snake_case)]
fn changed_input_fails_with_ToolInputChanged() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let source = clip(d.path(), "a.mkv", &[], &["-map", "0", "-c", "copy"]);
    let inputs = [open(1, &source)];
    let req = request(&inputs, Container::Mp4, Destination::NextToSource);
    let job = one(planned(&req, &inputs));
    let mut data = fs::read(&source).unwrap();
    data.push(0);
    fs::write(&source, data).unwrap();
    let report = run(job);
    assert_eq!(
        report.error,
        Some(MessageKey::ToolInputChanged {
            name: "a.mkv".into()
        })
    );
    assert_eq!(names(d.path()), ["a.mkv"]);
}

#[test]
fn url_input_downloads_then_writes_to_folder() {
    if !x264_or_skip() {
        return;
    }
    let cache = tempfile::tempdir().unwrap();
    remote::set_cache(cache.path().to_path_buf(), 1 << 30);
    let d = tempfile::tempdir().unwrap();
    let server = Server::http();
    server.put(
        "/clip.mkv",
        fs::read(generate(Kind::TwoAudio, Cont::Mkv).path).unwrap(),
    );
    let inputs = [open(1, Path::new(&server.url("/clip.mkv")))];
    let req = request(&inputs, Container::Mp4, Destination::NextToSource);
    let p = planned(&req, &inputs);
    assert_eq!(blocking(&p)[0].message, MessageKey::ToolNeedsFolder);

    let req = request(
        &inputs,
        Container::Mp4,
        Destination::Folder(d.path().into()),
    );
    let report = run(one(planned(&req, &inputs)));
    assert_eq!(report.error, None);
    assert_eq!(report.outputs, [d.path().join("clip.mp4")]);
    assert_eq!(probe_streams(&report.outputs[0]).unwrap().len(), 3);
}

#[test]
fn chapter_track_of_an_mp4_is_not_a_stream_to_drop() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let meta = d.path().join("m.txt");
    fs::write(
        &meta,
        ";FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=4000\ntitle=One\n",
    )
    .unwrap();
    let source = clip(
        d.path(),
        "a.mp4",
        &["-f", "ffmetadata", "-i", meta.to_str().unwrap()],
        &["-map", "1", "-map_chapters", "0", "-c", "copy"],
    );
    let inputs = [open(1, &source)];
    assert!(inputs[0].streams.iter().any(|s| s.codec == "bin_data"));
    let req = request(&inputs, Container::Mkv, Destination::NextToSource);
    let p = planned(&req, &inputs);
    assert!(p.preview.dropped.is_empty());
    assert_eq!(run(one(p)).error, None);
}

#[test]
fn ts_warns_about_what_it_loses() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let inputs = [open(
        1,
        &clip(d.path(), "a.mkv", &[], &["-map", "0", "-c", "copy"]),
    )];
    let p = planned(
        &request(&inputs, Container::MpegTs, Destination::NextToSource),
        &inputs,
    );
    assert_eq!(
        p.preview.issues,
        [ToolIssue {
            input: Some(1),
            message: MessageKey::ToolContainerLoses {
                name: "a.mkv".into(),
                container: "TS".into()
            },
            blocks: false
        }]
    );
    assert_eq!(run(one(p)).error, None);
}

#[test]
fn ts_warns_about_a_container_crop_it_loses() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let plain = clip(d.path(), "plain.mkv", &[], &["-map", "0", "-c", "copy"]);
    let cropped = d.path().join("a.mkv");
    set_crop(&plain, &cropped, EVEN_CUT);
    let inputs = [open(1, &cropped), open(2, &plain)];
    let shows = |p: &Planned| {
        let of = |i: &&ToolIssue| matches!(i.message, MessageKey::ToolCropShows { .. });
        p.preview
            .issues
            .iter()
            .filter(of)
            .cloned()
            .collect::<Vec<_>>()
    };
    let mut req = request(&inputs, Container::MpegTs, Destination::NextToSource);
    let p = planned(&req, &inputs);
    assert_eq!(
        shows(&p),
        [ToolIssue {
            input: Some(1),
            message: MessageKey::ToolCropShows {
                name: "a.mkv".into(),
                container: "MPEG-TS".into()
            },
            blocks: false
        }]
    );
    assert!(blocking(&p).is_empty() && p.jobs.len() == 2);

    let video = inputs[0]
        .streams
        .iter()
        .find(|s| s.kind == StreamType::Video)
        .unwrap()
        .index;
    let mut without_video = req.clone();
    drop_stream(&mut without_video, 1, video);
    assert!(shows(&planned(&without_video, &inputs)).is_empty());
    skip(&mut req, 1);
    assert!(shows(&planned(&req, &inputs)).is_empty());

    let req = request(&inputs, Container::Mkv, Destination::NextToSource);
    assert!(shows(&planned(&req, &inputs)).is_empty());
    for container in [Container::Flv, Container::Asf, Container::Avi] {
        let req = request(&inputs, container, Destination::NextToSource);
        let said = shows(&planned(&req, &inputs));
        let message = MessageKey::ToolCropShows {
            name: "a.mkv".into(),
            container: container.label().into(),
        };
        assert_eq!(said.len(), 1, "{container:?}");
        assert_eq!(said[0].message, message);
    }

    // MPG takes no H.264.
    let mpeg2 = ["-map", "0:v", "-c:v", "mpeg2video"];
    let plain = clip(d.path(), "plain2.mkv", &[], &mpeg2);
    let cropped = d.path().join("m.mkv");
    set_crop(&plain, &cropped, EVEN_CUT);
    let inputs = [open(1, &cropped), open(2, &plain)];
    let req = request(&inputs, Container::MpegPs, Destination::NextToSource);
    let p = planned(&req, &inputs);
    let message = MessageKey::ToolCropShows {
        name: "m.mkv".into(),
        container: "MPG".into(),
    };
    assert_eq!(shows(&p).len(), 1);
    assert_eq!(shows(&p)[0].message, message);
    assert_eq!(p.jobs.len(), 2);
}

#[test]
fn ts_blocks_rotation_and_pixel_aspect_until_skipped() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let rotated = clip(
        d.path(),
        "r.mp4",
        &["-display_rotation", "90"],
        &["-map", "0", "-c", "copy"],
    );
    let wide = clip(
        d.path(),
        "w.mkv",
        &[],
        &["-map", "0", "-c", "copy", "-aspect", "4:3"],
    );
    for source in [rotated, wide] {
        let inputs = [open(1, &source)];
        let mut req = request(&inputs, Container::MpegTs, Destination::NextToSource);
        let p = planned(&req, &inputs);
        let name = inputs[0].name.clone();
        assert_eq!(
            blocking(&p)
                .iter()
                .map(|i| i.message.clone())
                .collect::<Vec<_>>(),
            [MessageKey::ToolShapeUnsupported {
                name,
                container: "TS".into()
            }]
        );
        assert!(p.jobs.is_empty());
        skip(&mut req, 1);
        assert!(blocking(&planned(&req, &inputs)).is_empty());
    }
}

#[test]
fn a_container_that_loses_the_rotation_blocks_until_skipped() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let plain = clip(d.path(), "p.mp4", &[], &["-map", "0:v", "-c", "copy"]);
    let turned = |name, args: &[&str]| {
        let args = [&["-map", "0:v"], args].concat();
        clip(d.path(), name, &["-display_rotation", "90"], &args)
    };
    let h264 = turned("a.mp4", &["-c", "copy"]);
    let mpeg2 = turned("b.mp4", &["-c:v", "mpeg2video", "-b:v", "1M"]);
    // Encoding applies a rotation, so it is stated after it.
    let again = d.path().join("c.mp4");
    let args = ["-display_rotation", "90", "-i", mpeg2.to_str().unwrap()];
    run_ffmpeg(&[&args[..], &["-c", "copy"]].concat(), &again);
    for (source, container, label) in [
        (&h264, Container::MpegTs, "TS"),
        (&h264, Container::M2ts, "M2TS"),
        (&h264, Container::Flv, "FLV"),
        (&h264, Container::Avi, "AVI"),
        (&h264, Container::Asf, "WMV"),
        (&again, Container::MpegPs, "MPG"),
    ] {
        let inputs = [open(1, source)];
        let mut req = request(&inputs, container, Destination::NextToSource);
        let p = planned(&req, &inputs);
        let said: Vec<_> = blocking(&p).iter().map(|i| i.message.clone()).collect();
        let message = MessageKey::ToolShapeUnsupported {
            name: inputs[0].name.clone(),
            container: label.into(),
        };
        assert_eq!(said, [message], "{container:?}");
        assert!(p.jobs.is_empty());
        skip(&mut req, 1);
        assert!(blocking(&planned(&req, &inputs)).is_empty());
    }
    for container in [Container::Mp4, Container::Mov, Container::Mkv] {
        let inputs = [open(1, &h264)];
        let req = request(&inputs, container, Destination::NextToSource);
        let p = planned(&req, &inputs);
        let shape = |i: &&ToolIssue| matches!(i.message, MessageKey::ToolShapeUnsupported { .. });
        assert_eq!(p.preview.issues.iter().filter(shape).count(), 0);
    }
    for container in [Container::M2ts, Container::Flv, Container::Avi] {
        let inputs = [open(1, &plain)];
        let req = request(&inputs, container, Destination::NextToSource);
        let p = planned(&req, &inputs);
        assert!(blocking(&p).is_empty(), "{container:?}");
        assert_eq!(run(one(p)).error, None, "{container:?}");
    }
}

/// Matroska holds a display size in whole pixels, which rounds the aspect.
#[test]
fn a_rounded_pixel_aspect_does_not_block() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let (disc, source) = (d.path().join("dvd.mpg"), d.path().join("dvd.mkv"));
    let picture = "testsrc2=s=720x480:r=30000/1001:d=0.5,setsar=32/27";
    let args = ["-f", "lavfi", "-i", picture, "-c:v", "mpeg2video"];
    run_ffmpeg(&args, &disc);
    let from = disc.to_str().unwrap();
    // FFmpeg 8.1.4 puts no packet without a time into Matroska.
    let rip = ["-fflags", "+genpts", "-i", from, "-c", "copy"];
    run_ffmpeg(&[&rip[..], &["-aspect", "853:480"]].concat(), &source);
    let inputs = [open(1, &source)];
    assert_eq!(inputs[0].streams[0].display.sar, (494, 417));
    for container in [Container::MpegTs, Container::M2ts, Container::MpegPs] {
        let req = request(&inputs, container, Destination::NextToSource);
        let p = planned(&req, &inputs);
        assert!(blocking(&p).is_empty(), "{container:?}");
        assert_eq!(run(one(p)).error, None, "{container:?}");
    }
}

#[test]
fn a_pixel_aspect_of_the_container_blocks_only_ts() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let args = ["-map", "0:v", "-c", "copy", "-aspect", "1:1"];
    let inputs = [open(1, &clip(d.path(), "w.mp4", &[], &args))];
    for container in [
        Container::MpegTs,
        Container::M2ts,
        Container::Flv,
        Container::Avi,
        Container::Asf,
        Container::Mkv,
    ] {
        let req = request(&inputs, container, Destination::NextToSource);
        let blocks = !blocking(&planned(&req, &inputs)).is_empty();
        assert_eq!(blocks, container == Container::MpegTs, "{container:?}");
    }
}

#[test]
fn ts_keeps_a_pixel_aspect_written_in_the_bitstream() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let source = clip(
        d.path(),
        "a.mkv",
        &[],
        &[
            "-t",
            "1",
            "-vf",
            "setsar=4/3",
            "-c:v",
            "libx264",
            "-c:a",
            "copy",
        ],
    );
    let inputs = [open(1, &source)];
    let req = request(&inputs, Container::MpegTs, Destination::NextToSource);
    assert_eq!(run(one(planned(&req, &inputs))).error, None);
}

#[test]
fn dropping_everything_blocks() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let inputs = [open(
        1,
        &clip(d.path(), "a.mkv", &[], &["-map", "0", "-c", "copy"]),
    )];
    let mut req = request(&inputs, Container::Mp4, Destination::NextToSource);
    for s in &inputs[0].streams {
        drop_stream(&mut req, 1, s.index);
    }
    let p = planned(&req, &inputs);
    assert!(p.jobs.is_empty());
    assert_eq!(blocking(&p)[0].message, MessageKey::MediaNoStreams);
}

#[cfg(target_os = "macos")]
#[test]
#[allow(non_snake_case)]
fn disk_full_maps_to_ExportDiskFull_and_removes_part() {
    if !x264_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("v.dmg");
    let mount = dir.path().join("m");
    fs::create_dir(&mount).unwrap();
    let (image, at) = (image.to_str().unwrap(), mount.to_str().unwrap());
    sharpcut_testmedia::hdiutil(&[
        "create", "-size", "8m", "-fs", "HFS+", "-volname", "scremux", "-layout", "NONE", image,
    ]);
    sharpcut_testmedia::hdiutil(&["attach", "-nobrowse", "-mountpoint", at, image]);
    struct Detach(PathBuf);
    impl Drop for Detach {
        fn drop(&mut self) {
            let _ = Command::new("hdiutil")
                .args(["detach", "-force"])
                .arg(&self.0)
                .output();
        }
    }
    let _detach = Detach(mount.clone());

    let inputs = [open(
        1,
        &clip(dir.path(), "a.mkv", &[], &["-map", "0", "-c", "copy"]),
    )];
    let req = request(&inputs, Container::Mp4, Destination::Folder(mount.clone()));
    let job = one(planned(&req, &inputs));
    let filler = mount.join("filler");
    let mut f = fs::File::create(&filler).unwrap();
    for size in [1 << 20, 1 << 16, 1 << 12] {
        let chunk = vec![1u8; size];
        while io::Write::write_all(&mut f, &chunk)
            .and_then(|()| f.sync_data())
            .is_ok()
        {}
    }
    let len = f.metadata().unwrap().len();
    f.set_len(len - (64 * 1024)).unwrap();
    drop(f);
    assert!(inputs[0].size > 128 * 1024);

    let report = run(job);
    assert_eq!(report.error, Some(MessageKey::ExportDiskFull));
    assert!(report.outputs.is_empty());
    assert!(
        !names(&mount)
            .iter()
            .any(|n| n.ends_with(".part") || n.ends_with(".mp4")),
        "{:?}",
        names(&mount)
    );
}
