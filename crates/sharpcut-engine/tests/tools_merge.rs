use std::collections::BTreeMap;
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use sharpcut_engine::export::types::OnExists;
use sharpcut_engine::fs_detect::{VolumeInfo, VolumeProbe};
use sharpcut_engine::fs_profile::FsProfile;
use sharpcut_engine::job::{CancelToken, JobCtx};
use sharpcut_engine::jobs::{JobKind, Protected, TaskReport};
use sharpcut_engine::messages::MessageKey;
use sharpcut_engine::settings::Settings;
use sharpcut_engine::tools::inspect::inspect;
use sharpcut_engine::tools::merge::plan;
use sharpcut_engine::tools::{
    Destination, InputInfo, OutputTrack, Planned, ToolEnv, ToolRequest, ToolSpec, TrackCell,
    TrackLayout, TranscodeOptions,
};
use sharpcut_media::export::{Container, StreamType};
use sharpcut_media::transcode::{AudioCodec, AudioTarget, VideoCodec, detect_encoders};
use sharpcut_testmedia::{Cont, Fixture, Kind, ffmpeg_bin, ffprobe_bin, generate, x264_or_skip};
use tempfile::TempDir;

struct Probe;

impl VolumeProbe for Probe {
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

fn ffmpeg(args: &[&str]) {
    let out = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-y"])
        .args(args)
        .output()
        .expect("run ffmpeg");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

struct Rig {
    dir: TempDir,
    video: Fixture,
}

/// Codec, language, extra encoder options.
type Audio<'a> = (&'a str, &'a str, &'a [&'a str]);

const AAC_ENG: Audio = ("aac", "eng", &[]);
const AAC_POL: Audio = ("aac", "pol", &[]);

impl Rig {
    fn new() -> Option<Rig> {
        x264_or_skip().then(|| Rig {
            dir: tempfile::tempdir().unwrap(),
            video: generate(Kind::ClosedGop, Cont::Mp4),
        })
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// 2 s of video (stream 0) and a sine per audio entry.
    fn clip(&self, name: &str, audio: &[Audio]) -> PathBuf {
        let out = self.path(name);
        let mut a: Vec<String> = ["-i", s(&self.video.path)].map(String::from).into();
        for i in 0..audio.len() {
            a.extend(["-f", "lavfi", "-i"].map(String::from));
            a.push(format!(
                "sine=frequency={}:sample_rate=48000:duration=2",
                440 * (i + 1)
            ));
        }
        a.extend(["-map", "0:v:0", "-c:v", "copy", "-frames:v", "60"].map(String::from));
        for (i, (codec, lang, opts)) in audio.iter().enumerate() {
            a.extend(["-map".into(), format!("{}:a", i + 1)]);
            a.extend([format!("-c:a:{i}"), codec.to_string()]);
            a.extend([format!("-metadata:s:a:{i}"), format!("language={lang}")]);
            a.extend(opts.iter().map(|o| o.to_string()));
        }
        a.push(s(&out).into());
        ffmpeg(&a.iter().map(String::as_str).collect::<Vec<_>>());
        out
    }
}

fn inputs(paths: &[PathBuf]) -> Vec<InputInfo> {
    paths
        .iter()
        .enumerate()
        .map(|(i, p)| inspect(i as u64 + 1, p, None).unwrap())
        .collect()
}

fn request(inputs: &[InputInfo], container: Container, layout: TrackLayout) -> ToolRequest {
    ToolRequest {
        request_id: 9,
        inputs: inputs.iter().map(|i| i.id).collect(),
        spec: ToolSpec::Merge {
            container,
            reencode: None,
            chapters: true,
            layout,
        },
        dest: Destination::NextToSource,
        template: "merged${EXT}".into(),
        on_exists: OnExists::AutoNumber,
        write_log: false,
        after: sharpcut_engine::settings::AfterMode::Keep,
    }
}

fn run_plan(req: &ToolRequest, inputs: &[InputInfo]) -> Planned {
    let settings = Settings::default();
    let env = ToolEnv {
        settings: &settings,
        probe: &Probe,
        encoders: &[],
        now_ms: 1_700_000_000_000,
    };
    plan(req, inputs, &env)
}

fn merged(inputs: &[InputInfo], container: Container, layout: TrackLayout) -> Planned {
    run_plan(&request(inputs, container, layout), inputs)
}

fn run(mut planned: Planned) -> TaskReport {
    let preview = &planned.preview;
    assert_eq!(planned.jobs.len(), 1, "{:?}", preview.issues);
    let job = planned.jobs.pop().unwrap();
    assert_eq!(job.kind, JobKind::Merge);
    let ctx = JobCtx::new(CancelToken::new(), Box::new(|_| {}));
    job.work.run(&ctx, &Protected::default())
}

fn done(planned: Planned) -> PathBuf {
    let report = run(planned);
    assert_eq!(report.error, None);
    report.outputs[0].clone()
}

fn blocking(p: &Planned) -> Vec<&MessageKey> {
    p.preview
        .issues
        .iter()
        .filter(|i| i.blocks)
        .map(|i| &i.message)
        .collect()
}

fn probe_lines(path: &Path, entries: &str, select: &str) -> Vec<String> {
    let out = Command::new(ffprobe_bin())
        .args(["-v", "error", "-select_streams", select, "-show_entries"])
        .args([entries, "-of", "csv=p=0"])
        .arg(path)
        .output()
        .expect("run ffprobe");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim_end_matches(',').to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

fn packet_hashes(path: &Path, select: &str) -> Vec<String> {
    let out = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-i", s(path), "-map", select])
        .args(["-c", "copy", "-f", "framemd5", "-"])
        .output()
        .expect("run ffmpeg");
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| l.rsplit(',').next().unwrap().trim().to_string())
        .collect()
}

fn cells(p: &Planned) -> Vec<Vec<TrackCell>> {
    p.preview.tracks.iter().map(|t| t.cells.clone()).collect()
}

fn languages(p: &Planned) -> Vec<&str> {
    p.preview
        .tracks
        .iter()
        .map(|t| t.language.as_deref().unwrap_or("-"))
        .collect()
}

fn file_hash(path: &Path) -> u64 {
    let mut h = DefaultHasher::new();
    fs::read(path).unwrap().hash(&mut h);
    h.finish()
}

use TrackCell::{Nothing, Silence, Stream};

#[test]
fn three_matching_files_merge_losslessly() {
    let Some(rig) = Rig::new() else { return };
    let paths = [
        rig.clip("a.mp4", &[AAC_ENG]),
        rig.clip("b.mp4", &[AAC_ENG]),
        rig.clip("c.mp4", &[AAC_ENG]),
    ];
    let before: Vec<u64> = paths.iter().map(|p| file_hash(p)).collect();
    let info = inputs(&paths);
    let mut req = request(&info, Container::Mp4, TrackLayout::Follow(1));
    req.write_log = true;
    let planned = run_plan(&req, &info);
    assert_eq!(blocking(&planned), Vec::<&MessageKey>::new());
    assert!(!planned.preview.tracks_differ && !planned.preview.can_reencode);
    assert_eq!(planned.preview.outputs, [rig.path("merged.mp4")]);
    let sum: u64 = info.iter().map(|i| i.size).sum();
    assert_eq!(planned.preview.est_bytes, sum);
    assert_eq!(planned.jobs[0].inputs, paths);

    let out = done(planned);
    let video: Vec<String> = paths.iter().flat_map(|p| packet_hashes(p, "0:v")).collect();
    assert_eq!(packet_hashes(&out, "0:v"), video);
    assert_eq!(
        probe_lines(&out, "chapter_tags=title", "v"),
        ["a", "b", "c"]
    );
    let after: Vec<u64> = paths.iter().map(|p| file_hash(p)).collect();
    assert_eq!(before, after);
    let log = fs::read_to_string(rig.path("merged.mp4.log")).unwrap();
    assert!(log.contains("a.mp4") && log.contains("c.mp4"), "{log}");
}

#[test]
fn video_mismatch_lists_file_and_difference_and_makes_no_job() {
    let Some(rig) = Rig::new() else { return };
    let a = rig.clip("a.mp4", &[AAC_ENG]);
    let small = rig.path("small.mp4");
    ffmpeg(&[
        "-i",
        s(&a),
        "-vf",
        "scale=160:90",
        "-c:v",
        "libx264",
        "-c:a",
        "copy",
        s(&small),
    ]);
    let info = inputs(&[a, small]);
    let planned = merged(&info, Container::Mp4, TrackLayout::Follow(1));
    assert!(planned.jobs.is_empty());
    assert!(planned.preview.can_reencode);
    let size = planned.preview.issues.iter().find(|i| {
        matches!(&i.message, MessageKey::ExportMergeVideo { clip, detail }
            if clip == "small.mp4" && detail.contains("160x90"))
    });
    let size = size.unwrap_or_else(|| panic!("{:?}", planned.preview.issues));
    assert_eq!((size.input, size.blocks), (Some(2), true));
}

#[test]
fn follow_first_drops_extra_and_fills_missing() {
    let Some(rig) = Rig::new() else { return };
    let info = inputs(&[
        rig.clip("a.mkv", &[AAC_ENG, AAC_POL]),
        rig.clip(
            "b.mkv",
            &[AAC_ENG, ("aac", "ger", &[]), ("aac", "fre", &[])],
        ),
        rig.clip("c.mkv", &[AAC_ENG]),
    ]);
    let planned = merged(&info, Container::Mkv, TrackLayout::Follow(1));
    // German has no Polish twin, so it is taken by order.
    assert_eq!(
        cells(&planned),
        [
            vec![Stream(1), Stream(1), Stream(1)],
            vec![Stream(2), Stream(2), Silence],
        ]
    );
    assert_eq!(languages(&planned), ["eng", "pol"]);
    let dropped: Vec<(u64, usize)> = planned
        .preview
        .dropped
        .iter()
        .map(|d| (d.input, d.stream))
        .collect();
    assert_eq!(dropped, [(2, 3)]);
    assert!(planned.preview.tracks_differ);
    assert!(!planned.preview.can_reencode);
    let out = done(planned);
    assert_eq!(probe_lines(&out, "stream=codec_name", "a").len(), 2);
}

#[test]
fn follow_second_file_uses_its_layout() {
    let Some(rig) = Rig::new() else { return };
    let info = inputs(&[
        rig.clip("a.mkv", &[AAC_ENG, AAC_POL]),
        rig.clip("b.mkv", &[AAC_POL]),
    ]);
    let planned = merged(&info, Container::Mkv, TrackLayout::Follow(2));
    assert_eq!(cells(&planned), [vec![Stream(2), Stream(1)]]);
    assert_eq!(languages(&planned), ["pol"]);
    assert_eq!(planned.preview.dropped[0].stream, 1);
    done(planned);
}

#[test]
fn source_chapters_that_get_lost_are_warned() {
    let Some(rig) = Rig::new() else { return };
    let plain = rig.clip("plain.mkv", &[AAC_ENG]);
    let meta = rig.path("chapters.txt");
    std::fs::write(
        &meta,
        ";FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=500\ntitle=One\n",
    )
    .unwrap();
    let chaptered = rig.path("b.mkv");
    ffmpeg(&[
        "-i",
        s(&plain),
        "-i",
        s(&meta),
        "-map",
        "0",
        "-map_chapters",
        "1",
        "-c",
        "copy",
        s(&chaptered),
    ]);
    let info = inputs(&[plain, chaptered]);
    let planned = merged(&info, Container::Mkv, TrackLayout::KeepAll);
    let warned: Vec<_> = planned
        .preview
        .issues
        .iter()
        .filter_map(|i| match &i.message {
            MessageKey::ToolChaptersNotCarried { name } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(warned, ["b.mkv"]);
}

#[test]
fn keep_all_makes_the_union_in_file_order() {
    let Some(rig) = Rig::new() else { return };
    let srt = rig.path("s.srt");
    fs::write(&srt, "1\n00:00:00,500 --> 00:00:01,500\nhi\n").unwrap();
    let plain = rig.clip("plain.mkv", &[AAC_POL]);
    let subbed = rig.path("b.mkv");
    ffmpeg(&[
        "-i",
        s(&plain),
        "-i",
        s(&srt),
        "-map",
        "0",
        "-map",
        "1",
        "-c",
        "copy",
        s(&subbed),
    ]);
    let info = inputs(&[rig.clip("a.mkv", &[AAC_ENG]), subbed]);
    let planned = merged(&info, Container::Mkv, TrackLayout::KeepAll);
    assert_eq!(
        cells(&planned),
        [
            vec![Stream(1), Silence],
            vec![Silence, Stream(1)],
            vec![Nothing, Stream(2)],
        ]
    );
    assert_eq!(languages(&planned)[..2], ["eng", "pol"]);
    assert_eq!(planned.preview.tracks[2].kind, StreamType::Subtitle);
    assert!(planned.preview.dropped.is_empty());
    let out = done(planned);
    assert_eq!(probe_lines(&out, "stream=codec_name", "a").len(), 2);
    assert_eq!(probe_lines(&out, "stream=codec_name", "s"), ["subrip"]);
}

fn track(sources: &[(u64, usize)]) -> OutputTrack {
    OutputTrack {
        kind: StreamType::Audio,
        sources: sources.iter().copied().collect::<BTreeMap<_, _>>(),
    }
}

#[test]
fn custom_maps_as_given() {
    let Some(rig) = Rig::new() else { return };
    let info = inputs(&[
        rig.clip("a.mkv", &[AAC_ENG, AAC_POL]),
        rig.clip("b.mkv", &[AAC_ENG, AAC_POL]),
    ]);
    let layout = TrackLayout::Custom(vec![track(&[(1, 2), (2, 1)])]);
    let planned = merged(&info, Container::Mkv, layout);
    assert_eq!(cells(&planned), [vec![Stream(2), Stream(1)]]);
    let dropped: Vec<(u64, usize)> = planned
        .preview
        .dropped
        .iter()
        .map(|d| (d.input, d.stream))
        .collect();
    assert_eq!(dropped, [(1, 1), (2, 2)]);
    done(planned);
}

#[test]
fn incompatible_custom_source_blocks() {
    let Some(rig) = Rig::new() else { return };
    let info = inputs(&[
        rig.clip("a.mkv", &[AAC_ENG]),
        rig.clip("b.mkv", &[("ac3", "eng", &[])]),
    ]);
    let layout = TrackLayout::Custom(vec![track(&[(1, 1), (2, 1)]), track(&[])]);
    let planned = merged(&info, Container::Mkv, layout);
    assert!(planned.jobs.is_empty());
    assert_eq!(
        blocking(&planned),
        [
            &MessageKey::ToolTrackIncompatible {
                name: "b.mkv".into(),
                stream: "#1".into()
            },
            &MessageKey::ToolTrackEmpty,
        ]
    );
}

#[test]
fn no_silence_encoder_blocks_and_other_layout_unblocks() {
    let Some(rig) = Rig::new() else { return };
    let vorbis: Audio = ("vorbis", "eng", &["-strict", "-2", "-ac", "2"]);
    let info = inputs(&[rig.clip("a.mkv", &[vorbis]), rig.clip("b.mkv", &[])]);
    let planned = merged(&info, Container::Mkv, TrackLayout::Follow(1));
    assert!(planned.jobs.is_empty());
    assert_eq!(
        blocking(&planned),
        [&MessageKey::ToolNoSilenceEncoder {
            codec: "vorbis".into()
        }]
    );
    assert!(planned.preview.can_reencode);
    done(merged(&info, Container::Mkv, TrackLayout::Follow(2)));
}

#[test]
fn audio_that_differs_in_profile_or_extradata_is_not_mixed() {
    let Some(rig) = Rig::new() else { return };
    let flac16: Audio = ("flac", "eng", &["-sample_fmt", "s16"]);
    let flac24: Audio = ("flac", "eng", &["-sample_fmt", "s32"]);
    let info = inputs(&[rig.clip("a.mkv", &[flac16]), rig.clip("b.mkv", &[flac24])]);
    let planned = merged(&info, Container::Mkv, TrackLayout::KeepAll);
    assert_eq!(
        cells(&planned),
        [vec![Stream(1), Silence], vec![Silence, Stream(1)]]
    );

    // Same settings, other content: only the checksum and length differ.
    let short = rig.path("short.mkv");
    ffmpeg(&[
        "-i",
        s(&rig.path("a.mkv")),
        "-c:v",
        "copy",
        "-c:a",
        "flac",
        "-sample_fmt",
        "s16",
        "-af",
        "volume=0.5,atrim=end=1.5",
        s(&short),
    ]);
    let info = inputs(&[rig.path("a.mkv"), short]);
    let planned = merged(&info, Container::Mkv, TrackLayout::KeepAll);
    assert_eq!(cells(&planned), [vec![Stream(1), Stream(1)]]);
}

#[test]
fn follow_fills_an_incompatible_track_and_offers_reencode() {
    let Some(rig) = Rig::new() else { return };
    let info = inputs(&[
        rig.clip("a.mkv", &[AAC_ENG]),
        rig.clip("b.mkv", &[("ac3", "eng", &[])]),
    ]);
    let planned = merged(&info, Container::Mkv, TrackLayout::Follow(1));
    assert_eq!(cells(&planned), [vec![Stream(1), Silence]]);
    assert_eq!(planned.preview.dropped[0].codec, "ac3");
    assert!(planned.preview.can_reencode);
    assert!(!planned.jobs.is_empty());
}

#[test]
fn a_track_the_container_cannot_hold_is_dropped_and_listed() {
    let Some(rig) = Rig::new() else { return };
    let flac: Audio = ("flac", "pol", &[]);
    let info = inputs(&[
        rig.clip("a.mkv", &[AAC_ENG, flac]),
        rig.clip("b.mkv", &[AAC_ENG, flac]),
    ]);
    let planned = merged(&info, Container::MpegTs, TrackLayout::Follow(1));
    assert_eq!(cells(&planned), [vec![Stream(1), Stream(1)]]);
    assert_eq!(planned.preview.dropped.len(), 2);
    assert!(planned.preview.issues.iter().any(|i| !i.blocks
        && i.message
            == MessageKey::ToolStreamDropped {
                name: "a.mkv".into(),
                stream: "#2".into()
            }));
    assert!(
        planned
            .preview
            .issues
            .iter()
            .any(|i| !i.blocks && matches!(i.message, MessageKey::ExportChaptersSkipped { .. }))
    );
    assert!(planned.preview.can_reencode);
    done(planned);
}

#[test]
fn attachments_are_listed_and_warned() {
    let Some(rig) = Rig::new() else { return };
    let plain = rig.clip("plain.mkv", &[AAC_ENG]);
    let font = rig.path("font.ttf");
    fs::write(&font, b"not really a font").unwrap();
    let attached = rig.path("a.mkv");
    ffmpeg(&[
        "-i",
        s(&plain),
        "-map",
        "0",
        "-c",
        "copy",
        "-attach",
        s(&font),
        "-metadata:s:t",
        "mimetype=application/x-truetype-font",
        s(&attached),
    ]);
    let info = inputs(&[attached, plain]);
    let planned = merged(&info, Container::Mkv, TrackLayout::Follow(1));
    assert_eq!(planned.preview.dropped.len(), 1);
    assert_eq!(planned.preview.dropped[0].kind, StreamType::Attachment);
    assert!(!planned.preview.tracks_differ);
    let warning = MessageKey::ToolNotCarried {
        name: "a.mkv".into(),
    };
    assert!(
        planned
            .preview
            .issues
            .iter()
            .any(|i| !i.blocks && i.message == warning)
    );
    let report = run(planned);
    assert!(report.warnings.contains(&warning));
}

#[test]
fn same_tracks_in_another_order_match_by_language() {
    let Some(rig) = Rig::new() else { return };
    let info = inputs(&[
        rig.clip("a.mkv", &[AAC_ENG, AAC_POL]),
        rig.clip("b.mkv", &[AAC_POL, AAC_ENG]),
    ]);
    for layout in [TrackLayout::Follow(1), TrackLayout::KeepAll] {
        let planned = merged(&info, Container::Mkv, layout);
        assert_eq!(
            cells(&planned),
            [vec![Stream(1), Stream(2)], vec![Stream(2), Stream(1)]]
        );
        assert!(!planned.preview.tracks_differ);
        assert!(planned.preview.dropped.is_empty());
    }
}

#[test]
fn cover_art_in_first_file_only_does_not_block() {
    let Some(rig) = Rig::new() else { return };
    let plain = rig.clip("plain.mp4", &[AAC_ENG]);
    let png = rig.path("cover.png");
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "color=red:s=64x64",
        "-frames:v",
        "1",
        s(&png),
    ]);
    let cover = rig.path("a.mp4");
    ffmpeg(&[
        "-i",
        s(&plain),
        "-i",
        s(&png),
        "-map",
        "0",
        "-map",
        "1",
        "-c",
        "copy",
        "-disposition:v:1",
        "attached_pic",
        s(&cover),
    ]);
    let info = inputs(&[cover, plain]);
    let planned = merged(&info, Container::Mp4, TrackLayout::Follow(1));
    assert_eq!(blocking(&planned), Vec::<&MessageKey>::new());
    assert!(planned.preview.dropped.is_empty());
    done(planned);
}

#[allow(non_snake_case)]
#[test]
fn one_input_blocks_with_ToolMergeNeedsTwo() {
    let Some(rig) = Rig::new() else { return };
    let info = inputs(&[rig.clip("a.mp4", &[AAC_ENG])]);
    let planned = merged(&info, Container::Mp4, TrackLayout::KeepAll);
    assert!(planned.jobs.is_empty());
    assert_eq!(blocking(&planned), [&MessageKey::ToolMergeNeedsTwo]);
}

#[test]
fn list_order_is_output_order() {
    let Some(rig) = Rig::new() else { return };
    let info = inputs(&[rig.clip("a.mp4", &[AAC_ENG]), rig.clip("b.mp4", &[AAC_ENG])]);
    let mut req = request(&info, Container::Mp4, TrackLayout::Follow(1));
    req.inputs = vec![2, 1];
    req.template = "${FILENAME}-merged${EXT}".into();
    let planned = run_plan(&req, &info);
    assert_eq!(planned.preview.outputs, [rig.path("b-merged.mp4")]);
    let out = done(planned);
    assert_eq!(probe_lines(&out, "chapter_tags=title", "v"), ["b", "a"]);
}

#[test]
fn a_listed_input_is_not_written_over() {
    let Some(rig) = Rig::new() else { return };
    let info = inputs(&[rig.clip("a.mp4", &[AAC_ENG]), rig.clip("b.mp4", &[AAC_ENG])]);
    let mut req = request(&info, Container::Mp4, TrackLayout::Follow(1));
    req.template = "b${EXT}".into();
    req.on_exists = OnExists::Overwrite;
    let planned = run_plan(&req, &info);
    assert!(planned.jobs.is_empty());
    assert_eq!(
        blocking(&planned),
        [&MessageKey::ToolOutputIsSource {
            name: "b.mp4".into()
        }]
    );
}

#[test]
fn an_input_changed_before_the_job_runs_fails_it() {
    let Some(rig) = Rig::new() else { return };
    let info = inputs(&[rig.clip("a.mp4", &[AAC_ENG]), rig.clip("b.mp4", &[AAC_ENG])]);
    let planned = merged(&info, Container::Mp4, TrackLayout::Follow(1));
    rig.clip("b.mp4", &[AAC_ENG, AAC_POL]);
    let report = run(planned);
    assert_eq!(
        report.error,
        Some(MessageKey::ToolInputChanged {
            name: "b.mp4".into()
        })
    );
    assert!(!rig.path("merged.mp4").exists());
    let parts = fs::read_dir(rig.dir.path())
        .unwrap()
        .filter(|e| s(&e.as_ref().unwrap().path()).ends_with(".part"))
        .count();
    assert_eq!(parts, 0);
}

#[test]
fn hidden_frames_name_the_file() {
    let Some(rig) = Rig::new() else { return };
    let a = rig.clip("a.mp4", &[AAC_ENG]);
    let trimmed = rig.path("trimmed.mp4");
    ffmpeg(&["-ss", "0.5", "-i", s(&a), "-c", "copy", s(&trimmed)]);
    let info = inputs(&[a, trimmed]);
    let planned = merged(&info, Container::Mp4, TrackLayout::Follow(1));
    assert!(planned.jobs.is_empty());
    assert_eq!(
        blocking(&planned),
        [&MessageKey::ToolHiddenFrames {
            name: "trimmed.mp4".into()
        }]
    );
}

#[test]
fn a_part_starting_on_an_open_gop_keyframe_blocks() {
    let Some(rig) = Rig::new() else { return };
    let whole = rig.path("whole.ts");
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc=s=320x180:r=30:d=4",
        "-c:v",
        "libx264",
        "-x264-params",
        "open-gop=1:keyint=30:min-keyint=30:scenecut=0:bframes=2",
        s(&whole),
    ]);
    let cut = rig.path("cut.ts");
    ffmpeg(&["-ss", "1", "-i", s(&whole), "-c", "copy", s(&cut)]);
    let info = inputs(&[whole.clone(), cut]);
    let planned = merged(&info, Container::Mkv, TrackLayout::Follow(1));
    assert!(planned.jobs.is_empty());
    assert!(planned.preview.can_reencode);
    assert!(
        blocking(&planned).contains(&&MessageKey::ExportMergeOpenGop {
            clip: "cut.ts".into()
        }),
        "{:?}",
        planned.preview.issues
    );
    // A first part may start there.
    let info = inputs(&[rig.path("cut.ts"), whole]);
    let planned = merged(&info, Container::Mkv, TrackLayout::Follow(1));
    assert!(
        !blocking(&planned)
            .iter()
            .any(|m| matches!(m, MessageKey::ExportMergeOpenGop { .. }))
    );
}

#[test]
fn a_part_starting_on_a_hevc_cra_blocks() {
    let Some(rig) = Rig::new() else { return };
    if !sharpcut_testmedia::x265_or_skip() {
        return;
    }
    let whole = rig.path("whole.ts");
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc=s=320x180:r=30:d=4",
        "-c:v",
        "libx265",
        "-pix_fmt",
        "yuv420p",
        "-x265-params",
        "open-gop=1:keyint=30:min-keyint=30:scenecut=0:bframes=3:b-adapt=0:log-level=error",
        s(&whole),
    ]);
    let cut = rig.path("cut.ts");
    ffmpeg(&["-ss", "1", "-i", s(&whole), "-c", "copy", s(&cut)]);
    let open = MessageKey::ExportMergeOpenGop {
        clip: "cut.ts".into(),
    };
    let info = inputs(&[whole.clone(), cut]);
    let planned = merged(&info, Container::Mkv, TrackLayout::Follow(1));
    assert!(
        blocking(&planned).contains(&&open),
        "{:?}",
        planned.preview.issues
    );
    // A second copy of a whole file starts cleanly.
    let info = inputs(&[whole.clone(), whole]);
    let planned = merged(&info, Container::Mkv, TrackLayout::Follow(1));
    assert!(
        blocking(&planned).is_empty(),
        "{:?}",
        planned.preview.issues
    );
}

#[test]
fn ass_styles_that_differ_are_warned() {
    let Some(rig) = Rig::new() else { return };
    let plain = rig.clip("plain.mkv", &[AAC_ENG]);
    let subbed = |name: &str, size: u32| {
        let ass = rig.path(&format!("{name}.ass"));
        std::fs::write(
            &ass,
            format!(
                "[Script Info]\nScriptType: v4.00+\n\n[V4+ Styles]\n\
                 Format: Name, Fontname, Fontsize, PrimaryColour\n\
                 Style: Default,Arial,{size},&H00FFFFFF\n\n[Events]\n\
                 Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
                 Dialogue: 0,0:00:00.10,0:00:01.00,Default,,0,0,0,,hi\n"
            ),
        )
        .unwrap();
        let out = rig.path(name);
        ffmpeg(&[
            "-i",
            s(&plain),
            "-i",
            s(&ass),
            "-map",
            "0",
            "-map",
            "1",
            "-c",
            "copy",
            s(&out),
        ]);
        out
    };
    let warned = |p: &Planned| -> Vec<String> {
        p.preview
            .issues
            .iter()
            .filter_map(|i| match &i.message {
                MessageKey::ToolSubtitleStyles { name } => Some(name.clone()),
                _ => None,
            })
            .collect()
    };
    let info = inputs(&[
        subbed("a.mkv", 20),
        subbed("b.mkv", 40),
        subbed("c.mkv", 20),
    ]);
    let planned = merged(&info, Container::Mkv, TrackLayout::Follow(1));
    assert_eq!(warned(&planned), ["b.mkv"]);
    assert!(blocking(&planned).is_empty());

    let same = inputs(&[subbed("d.mkv", 20), subbed("e.mkv", 20)]);
    assert!(warned(&merged(&same, Container::Mkv, TrackLayout::KeepAll)).is_empty());
}

#[test]
fn an_input_not_read_yet_blocks() {
    let Some(rig) = Rig::new() else { return };
    let info = inputs(&[rig.clip("a.mkv", &[AAC_ENG]), rig.clip("b.mkv", &[AAC_ENG])]);
    let mut req = request(&info, Container::Mkv, TrackLayout::KeepAll);
    req.inputs.push(77);
    let planned = run_plan(&req, &info);
    assert_eq!(blocking(&planned), [&MessageKey::ToolInputNotReady]);
    assert!(planned.jobs.is_empty());
}

// Re-encode to match.

impl Rig {
    /// H.264 of the given size and rate with one mono or stereo sine per `channels`.
    fn other(&self, name: &str, size: &str, rate: u32, channels: &[u32]) -> PathBuf {
        let out = self.path(name);
        let mut a: Vec<String> = ["-f", "lavfi", "-i"].map(String::from).into();
        a.push(format!("testsrc2=s={size}:r={rate}:d=1"));
        for _ in channels {
            a.extend(["-f", "lavfi", "-i"].map(String::from));
            a.push("sine=sample_rate=48000:duration=1".into());
        }
        a.extend(["-map", "0:v"].map(String::from));
        for (i, c) in channels.iter().enumerate() {
            a.extend(["-map".into(), format!("{}:a", i + 1)]);
            a.extend([format!("-ac:a:{i}"), c.to_string()]);
        }
        a.extend(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac"].map(String::from));
        a.push(s(&out).into());
        ffmpeg(&a.iter().map(String::as_str).collect::<Vec<_>>());
        out
    }
}

fn aac() -> AudioTarget {
    AudioTarget::Encode {
        codec: AudioCodec::Aac,
        kbps: 128,
        channels: None,
        sample_rate: None,
    }
}

fn options(audio: AudioTarget) -> TranscodeOptions {
    TranscodeOptions {
        audio,
        ..TranscodeOptions::default()
    }
}

fn reencoded(inputs: &[InputInfo], layout: TrackLayout, o: TranscodeOptions) -> Planned {
    let mut req = request(inputs, Container::Mp4, layout.clone());
    req.spec = ToolSpec::Merge {
        container: Container::Mp4,
        reencode: Some(o),
        chapters: true,
        layout,
    };
    let settings = Settings::default();
    let encoders = detect_encoders(false);
    let env = ToolEnv {
        settings: &settings,
        probe: &Probe,
        encoders: &encoders,
        now_ms: 0,
    };
    plan(&req, inputs, &env)
}

fn messages(p: &Planned) -> Vec<&MessageKey> {
    p.preview.issues.iter().map(|i| &i.message).collect()
}

#[test]
fn a_merge_into_ts_warns_about_a_container_crop() {
    let Some(rig) = Rig::new() else { return };
    let plain = [rig.clip("a.mkv", &[AAC_ENG]), rig.clip("b.mkv", &[AAC_ENG])];
    let cropped = [("c.mkv", &plain[0]), ("d.mkv", &plain[1])].map(|(name, from)| {
        let path = rig.path(name);
        sharpcut_testmedia::set_crop(from, &path, sharpcut_testmedia::EVEN_CUT);
        path
    });
    let count = |p: &Planned| {
        let is = |m: &&&MessageKey| matches!(m, MessageKey::ExportCropShows { .. });
        messages(p).iter().filter(is).count()
    };
    let info = inputs(&cropped);
    let layout = TrackLayout::Follow(1);
    assert_eq!(count(&merged(&info, Container::MpegTs, layout.clone())), 1);
    assert_eq!(count(&merged(&info, Container::Mkv, layout.clone())), 0);
    for container in [Container::Flv, Container::Asf, Container::Avi] {
        let planned = merged(&info, container, layout.clone());
        let said = MessageKey::ExportCropShows {
            container: container.label().into(),
        };
        assert_eq!(count(&planned), 1, "{container:?}");
        assert!(messages(&planned).contains(&&said), "{container:?}");
        // It joins as it is.
        assert!(!planned.preview.can_reencode, "{container:?}");
        assert_eq!(planned.jobs.len(), 1, "{container:?}");
    }
    let mut req = request(&info, Container::MpegTs, layout.clone());
    req.spec = ToolSpec::Merge {
        container: Container::MpegTs,
        reencode: Some(options(aac())),
        chapters: false,
        layout: layout.clone(),
    };
    assert_eq!(count(&run_plan(&req, &info)), 0);
    let info = inputs(&plain);
    assert_eq!(count(&merged(&info, Container::MpegTs, layout)), 0);
}

#[test]
fn a_merge_that_loses_the_rotation_needs_a_reencode() {
    let Some(rig) = Rig::new() else { return };
    let plain = [rig.clip("a.mp4", &[AAC_ENG]), rig.clip("b.mp4", &[AAC_ENG])];
    let turned = [("c.mp4", &plain[0]), ("d.mp4", &plain[1])].map(|(name, from)| {
        let path = rig.path(name);
        let args = ["-display_rotation", "90", "-i", s(from), "-c", "copy"];
        ffmpeg(&[&args[..], &[s(&path)]].concat());
        path
    });
    let (turned, plain) = (inputs(&turned), inputs(&plain));
    let layout = TrackLayout::Follow(1);
    for container in [
        Container::MpegTs,
        Container::M2ts,
        Container::Flv,
        Container::Avi,
        Container::Asf,
    ] {
        let planned = merged(&turned, container, layout.clone());
        let message = MessageKey::ToolShapeUnsupported {
            name: "c.mp4".into(),
            container: container.label().into(),
        };
        assert_eq!(blocking(&planned), [&message], "{container:?}");
        assert!(planned.preview.can_reencode && planned.jobs.is_empty());
        let planned = merged(&plain, container, layout.clone());
        assert_eq!(blocking(&planned), [&message; 0], "{container:?}");
    }
    for container in [Container::Mp4, Container::Mov, Container::Mkv] {
        let planned = merged(&turned, container, layout.clone());
        assert_eq!(blocking(&planned).len(), 0, "{container:?}");
    }
}

#[test]
fn chosen_layout_reaches_the_job() {
    let Some(rig) = Rig::new() else { return };
    let a = rig.clip("a.mp4", &[AAC_ENG]);
    let b = rig.clip("b.mp4", &[AAC_ENG, AAC_POL]);
    let files = inputs(&[a, b]);
    let custom = TrackLayout::Custom(vec![track(&[(2, 2)]), track(&[(1, 1), (2, 1)])]);
    let planned = reencoded(&files, custom, options(aac()));
    assert_eq!(
        cells(&planned),
        [vec![Silence, Stream(2)], vec![Stream(1), Stream(1)]]
    );
    let out = done(planned);
    assert_eq!(
        probe_lines(&out, "stream_tags=language", "a"),
        ["pol", "eng"]
    );
}

#[test]
fn interlaced_video_its_container_turns_needs_deinterlace() {
    let Some(r) = Rig::new() else { return };
    let source = generate(Kind::Interlaced, Cont::Mkv);
    for (angle, turned) in [("0", false), ("90", true), ("180", false), ("270", true)] {
        let clip = r.path("i.mkv");
        ffmpeg(&[
            "-display_rotation",
            angle,
            "-i",
            s(&source.path),
            "-map",
            "0:v",
            "-c",
            "copy",
            "-t",
            "1",
            s(&clip),
        ]);
        let two = inputs(&[clip.clone(), clip]);
        let blocks = |o| {
            let p = reencoded(&two, TrackLayout::KeepAll, o);
            let blocking = p.preview.issues.iter().filter(|i| i.blocks);
            let said: Vec<_> = blocking.map(|i| (i.input, i.message.clone())).collect();
            assert_eq!(p.jobs.is_empty(), !said.is_empty(), "{angle}");
            said
        };
        let message = MessageKey::ToolInterlaced {
            name: "i.mkv".into(),
        };
        let wanted = if turned {
            vec![(Some(1), message.clone()), (Some(2), message)]
        } else {
            Vec::new()
        };
        assert_eq!(blocks(TranscodeOptions::default()), wanted, "{angle}");
        let deinterlaced = TranscodeOptions {
            deinterlace: true,
            ..Default::default()
        };
        assert_eq!(blocks(deinterlaced), [], "{angle}");
    }
}

#[test]
fn never_reencodes_without_click() {
    let Some(rig) = Rig::new() else { return };
    let a = rig.clip("a.mp4", &[AAC_ENG]);
    let b = rig.other("b.mp4", "160x120", 25, &[1]);
    let files = inputs(&[a, b]);
    let planned = merged(&files, Container::Mp4, TrackLayout::Follow(1));
    assert!(planned.preview.can_reencode);
    assert!(planned.jobs.is_empty());
}

#[test]
fn match_target_comes_from_first_file() {
    let Some(rig) = Rig::new() else { return };
    let a = rig.other("a.mp4", "320x240", 30, &[1]);
    let b = rig.other("b.mp4", "160x120", 25, &[1]);
    let files = inputs(&[a, b]);
    let planned = reencoded(&files, TrackLayout::Follow(1), options(aac()));
    assert!(
        messages(&planned).contains(&&MessageKey::ToolMatchTarget {
            size: "320×240".into(),
            fps: "30".into()
        }),
        "{:?}",
        planned.preview.issues
    );
    let out = done(planned);
    assert_eq!(
        probe_lines(&out, "stream=width,height,avg_frame_rate", "v"),
        ["320,240,30/1"]
    );
}

#[test]
fn rules_and_fills_are_listed_before_start() {
    let Some(rig) = Rig::new() else { return };
    let a = rig.other("a.mp4", "320x240", 30, &[1]);
    let b = rig.other("b.mp4", "320x240", 30, &[2, 1]);
    let c = rig.other("c.mp4", "320x240", 30, &[]);
    let files = inputs(&[a, b, c]);
    let planned = reencoded(&files, TrackLayout::Follow(1), options(aac()));
    assert_eq!(blocking(&planned), Vec::<&MessageKey>::new());
    assert_eq!(cells(&planned), [vec![Stream(1), Stream(1), Silence]]);
    let dropped: Vec<_> = planned
        .preview
        .dropped
        .iter()
        .map(|d| (d.input, d.stream))
        .collect();
    assert_eq!(dropped, [(2, 2)]);
    let said = messages(&planned);
    assert!(said.contains(&&MessageKey::ToolMatchRules));
    assert!(said.contains(&&MessageKey::ToolDownmixed {
        name: "b.mp4".into(),
        channels: 1
    }));
    assert!(planned.preview.est_bytes > 0);
}

#[test]
fn audio_is_only_copied_when_all_of_it_matches() {
    let Some(rig) = Rig::new() else { return };
    let a = rig.clip("a.mp4", &[AAC_ENG]);
    let b = rig.clip("b.mp4", &[]);
    let files = inputs(&[a, b]);
    let planned = reencoded(&files, TrackLayout::Follow(1), options(AudioTarget::Copy));
    assert_eq!(
        blocking(&planned),
        [&MessageKey::ToolCopyMismatch {
            name: "b.mp4".into()
        }]
    );
    assert!(planned.jobs.is_empty());

    let c = rig.clip("c.mp4", &[AAC_ENG]);
    let files = inputs(&[rig.path("a.mp4"), c]);
    let planned = reencoded(&files, TrackLayout::Follow(1), options(AudioTarget::Copy));
    assert_eq!(blocking(&planned), Vec::<&MessageKey>::new());
}

#[test]
fn mismatched_files_merge_end_to_end() {
    let Some(rig) = Rig::new() else { return };
    let a = rig.clip("a.mp4", &[AAC_ENG]);
    let b = rig.other("b.mp4", "160x160", 25, &[]);
    let files = inputs(&[a, b]);
    let planned = reencoded(&files, TrackLayout::Follow(1), options(aac()));
    let out = done(planned);
    assert_eq!(probe_lines(&out, "stream=codec_name", "a"), ["aac"]);
    let titles: Vec<String> = probe_lines_of(&out, &["-show_chapters"])
        .iter()
        .map(|l| l.rsplit(',').next().unwrap().to_string())
        .collect();
    assert_eq!(titles, ["a", "b"]);
    let seconds: f64 = probe_lines_of(&out, &["-show_entries", "format=duration"])[0]
        .parse()
        .unwrap();
    assert!((seconds - 3.0).abs() < 0.2, "{seconds}");
}

fn probe_lines_of(path: &Path, args: &[&str]) -> Vec<String> {
    let out = Command::new(ffprobe_bin())
        .args(["-v", "error"])
        .args(args)
        .args(["-of", "csv=p=0"])
        .arg(path)
        .output()
        .expect("run ffprobe");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim_end_matches(',').to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

#[test]
fn matching_takes_the_real_frame_rate_of_a_variable_first_file() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("vfr.mp4");
    // Four frames at 50 fps, the rest at 25: r_frame_rate says 50.
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc=size=320x240:rate=50:duration=4",
        "-vf",
        "select='lt(n,4)+not(mod(n,2))'",
        "-fps_mode",
        "vfr",
        "-c:v",
        "libx264",
        "-pix_fmt",
        "yuv420p",
        s(&a),
    ]);
    let inputs = inputs(&[a.clone(), a]);
    assert_eq!(inputs[0].params.video.as_ref().unwrap().frame_rate, (50, 1));
    let mut req = request(&inputs, Container::Mkv, TrackLayout::KeepAll);
    let ToolSpec::Merge { reencode, .. } = &mut req.spec else {
        unreachable!()
    };
    *reencode = Some(TranscodeOptions {
        container: Container::Mkv,
        ..Default::default()
    });
    let planned = run_plan(&req, &inputs);
    let fps = planned
        .preview
        .issues
        .iter()
        .find_map(|i| match &i.message {
            MessageKey::ToolMatchTarget { fps, .. } => Some(fps.parse::<f64>().unwrap()),
            _ => None,
        })
        .expect("target shown");
    assert!((24.0..28.0).contains(&fps), "{fps}");
}

fn legacy_clip(dir: &Path, name: &str, video: &[&str], audio: &[&str], extra: &[&str]) -> PathBuf {
    let out = dir.join(name);
    let mut a: Vec<&str> = vec![
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=160x120:rate=25:duration=2",
        "-f",
        "lavfi",
        "-i",
        "sine=duration=2",
        "-shortest",
        "-g",
        "5",
        "-bf",
        "0",
    ];
    a.extend(video);
    a.extend(audio);
    a.extend(extra);
    a.push(s(&out));
    ffmpeg(&a);
    out
}

#[test]
fn files_of_an_older_container_merge_into_it() {
    if !x264_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mp3 = ["-c:a", "libmp3lame", "-ar", "44100"];
    let cases: [(&str, &[&str], &[&str], &str); 4] = [
        ("avi", &["-c:v", "mpeg4"], &mp3, "avi"),
        ("flv", &["-c:v", "flv"], &mp3, "flv"),
        ("wmv", &["-c:v", "wmv2"], &["-c:a", "wmav2"], "asf"),
        ("mpg", &["-c:v", "mpeg2video"], &["-c:a", "mp2"], "mpeg"),
    ];
    for (ext, video, audio, format) in cases {
        let paths = [
            legacy_clip(dir.path(), &format!("a.{ext}"), video, audio, &[]),
            legacy_clip(dir.path(), &format!("b.{ext}"), video, audio, &[]),
        ];
        let info = inputs(&paths);
        let resolved = sharpcut_engine::export::same_source::resolve_inputs(&info);
        assert_eq!(resolved.changed_from, None, "{ext}");
        let planned = merged(&info, resolved.container, TrackLayout::Follow(1));
        assert_eq!(blocking(&planned), Vec::<&MessageKey>::new(), "{ext}");
        let out = done(planned);
        assert_eq!(out.extension().unwrap(), resolved.container.ext());
        let found = sharpcut_media::probe(&out).unwrap();
        assert!(
            found.container.contains(format),
            "{ext}: {}",
            found.container
        );
        let frames: usize = paths.iter().map(|p| packet_hashes(p, "0:v").len()).sum();
        assert_eq!(packet_hashes(&out, "0:v").len(), frames, "{ext}");
    }
}

#[test]
fn a_reencoded_merge_names_the_files_that_lose_a_second_view_or_transparency() {
    let d = tempfile::tempdir().unwrap();
    let clip = |name: &str, format: &str| {
        let args = format!("-c:v ffv1 -pix_fmt {format}");
        sharpcut_testmedia::alpha_clip(&d.path().join(name), 0.5, &args)
    };
    let clear = clip("clear.mkv", "yuva420p");
    let plain = clip("plain.mkv", "yuv420p");
    let spatial = sharpcut_testmedia::spatial_clip(d.path());
    let lost = |paths: [&PathBuf; 2], codec: VideoCodec, reencode: bool| {
        let info = inputs(&paths.map(Clone::clone));
        let mut req = request(&info, Container::Mkv, TrackLayout::Follow(1));
        if let ToolSpec::Merge { reencode: r, .. } = &mut req.spec {
            *r = reencode.then(|| TranscodeOptions {
                codec,
                ..options(AudioTarget::Drop)
            });
        }
        let settings = Settings::default();
        let encoders = detect_encoders(false);
        let env = ToolEnv {
            settings: &settings,
            probe: &Probe,
            encoders: &encoders,
            now_ms: 0,
        };
        let p = plan(&req, &info, &env);
        (p.preview.issues.iter())
            .filter(|i| matches!(i.message, MessageKey::ToolSecondViewLost { .. }))
            .map(|i| (i.input.unwrap(), i.blocks))
            .collect::<Vec<_>>()
    };
    use VideoCodec::{Ffv1, Mpeg4};
    assert_eq!(lost([&plain, &clear], Mpeg4, true), [(2, false)]);
    assert_eq!(
        lost([&clear, &spatial], Mpeg4, true),
        [(1, false), (2, false)]
    );
    // The first file sets the pixel format.
    assert_eq!(lost([&clear, &plain], Ffv1, true), []);
    assert_eq!(lost([&plain, &clear], Ffv1, true), [(2, false)]);
    assert_eq!(lost([&clear, &spatial], Ffv1, true), [(2, false)]);
    assert_eq!(lost([&clear, &clear], Mpeg4, false), []);
}
