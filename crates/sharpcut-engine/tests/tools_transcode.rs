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
use sharpcut_engine::naming::DEFAULT_TRANSCODE_TEMPLATE;
use sharpcut_engine::settings::Settings;
use sharpcut_engine::tools::builtin;
use sharpcut_engine::tools::inspect::inspect;
use sharpcut_engine::tools::transcode::plan;
use sharpcut_engine::tools::{
    Destination, InputInfo, Planned, ToolEnv, ToolRequest, ToolSpec, TranscodeOptions,
};
use sharpcut_media::Timestamp;
use sharpcut_media::export::Container;
use sharpcut_media::export::streams::probe_streams;
use sharpcut_media::transcode::{
    AudioCodec, AudioTarget, Denoise, DenoiseMethod, Detelecine, EncoderInfo, Filters, HdrMode,
    RateControl, Rotate, Speed, Strength, VideoCodec, can_tone_map,
};
use sharpcut_testmedia::{
    Cont, Kind, alpha_clip, ffmpeg_bin, generate, hevc_alpha_clip, spatial_clip, x264_or_skip,
};

struct Volume(FsProfile);

impl VolumeProbe for Volume {
    fn probe(&self, _dir: &Path) -> io::Result<VolumeInfo> {
        Ok(VolumeInfo {
            profile: self.0.clone(),
            label: "v".into(),
            read_only: false,
            free_bytes: 1 << 40,
            total_bytes: 1 << 50,
            long_paths: false,
        })
    }
}

fn encoder(name: &str, codec: VideoCodec, hardware: bool, ten_bit: bool) -> EncoderInfo {
    EncoderInfo {
        name: name.into(),
        codec,
        hardware,
        ten_bit,
        two_pass: !hardware,
    }
}

fn encoders() -> Vec<EncoderInfo> {
    vec![
        encoder("h264_nvenc", VideoCodec::H264, true, false),
        encoder("h264_videotoolbox", VideoCodec::H264, true, false),
        encoder("h264_vaapi", VideoCodec::H264, true, false),
        encoder("libx264", VideoCodec::H264, false, false),
        encoder("libx265", VideoCodec::Hevc, false, true),
    ]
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

/// A one second copy of a fixture in `dir`, remuxed with `args`.
fn clip_of(kind: Kind, dir: &Path, name: &str, input_args: &[&str], args: &[&str]) -> PathBuf {
    let f = generate(kind, Cont::Mkv);
    let out = dir.join(name);
    let mut all = input_args.to_vec();
    all.extend(["-i", f.path.to_str().unwrap()]);
    all.extend_from_slice(args);
    all.extend(["-t", "1"]);
    run_ffmpeg(&all, &out);
    out
}

fn clip(dir: &Path, name: &str) -> PathBuf {
    clip_of(Kind::TwoAudio, dir, name, &[], &["-map", "0", "-c", "copy"])
}

fn open(id: u64, path: &Path) -> InputInfo {
    inspect(id, path, None).unwrap()
}

fn options() -> TranscodeOptions {
    TranscodeOptions {
        speed: Speed::Fast,
        ..Default::default()
    }
}

fn request(inputs: &[InputInfo], options: TranscodeOptions) -> ToolRequest {
    ToolRequest {
        request_id: 7,
        inputs: inputs.iter().map(|i| i.id).collect(),
        spec: ToolSpec::Transcode { options },
        dest: Destination::NextToSource,
        template: DEFAULT_TRANSCODE_TEMPLATE.into(),
        on_exists: OnExists::AutoNumber,
        write_log: false,
        after: sharpcut_engine::settings::AfterMode::Keep,
    }
}

fn planned_on(req: &ToolRequest, inputs: &[InputInfo], fs: FsProfile) -> Planned {
    let settings = Settings::default();
    let encoders = encoders();
    let probe = Volume(fs);
    let env = ToolEnv {
        settings: &settings,
        probe: &probe,
        encoders: &encoders,
        now_ms: 1_700_000_000_000,
    };
    plan(req, inputs, &env)
}

fn planned(inputs: &[InputInfo], options: TranscodeOptions) -> Planned {
    planned_on(&request(inputs, options), inputs, FsProfile::apfs(true))
}

fn issues(p: &Planned, blocks: bool) -> Vec<MessageKey> {
    p.preview
        .issues
        .iter()
        .filter(|i| i.blocks == blocks)
        .map(|i| i.message.clone())
        .collect()
}

fn one(p: Planned) -> JobSpec {
    assert!(issues(&p, true).is_empty(), "{:?}", p.preview.issues);
    assert_eq!(p.jobs.len(), 1);
    p.jobs.into_iter().next().unwrap()
}

fn run(job: JobSpec) -> TaskReport {
    let ctx = JobCtx::new(CancelToken::new(), Box::new(|_| {}));
    job.work.run(&ctx, &Protected::default())
}

fn names(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    out.sort();
    out
}

fn dropped(p: &Planned) -> Vec<(u64, usize)> {
    p.preview
        .dropped
        .iter()
        .map(|d| (d.input, d.stream))
        .collect()
}

#[test]
fn one_job_per_input_with_default_name() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let inputs = [
        open(1, &clip(d.path(), "a.mkv")),
        open(2, &clip(d.path(), "b.mkv")),
    ];
    let p = planned(&inputs, options());
    assert_eq!(p.preview.request_id, 7);
    assert_eq!(
        p.preview.outputs,
        [
            d.path().join("a-transcoded.mp4"),
            d.path().join("b-transcoded.mp4")
        ]
    );
    assert!(p.preview.est_bytes > 0 && p.preview.rough);
    assert!(p.preview.issues.is_empty(), "{:?}", p.preview.issues);
    assert!(p.preview.dropped.is_empty());
    assert_eq!(p.jobs.len(), 2);
    for (job, input) in p.jobs.iter().zip(&inputs) {
        assert_eq!(job.kind, JobKind::Transcode);
        assert_eq!(job.title, input.name);
        assert_eq!(job.inputs, [inputs[0].path.clone(), inputs[1].path.clone()]);
    }
}

#[cfg(target_os = "macos")]
#[test]
fn hardware_failure_offers_retry_and_retry_differs_only_in_encoder() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let inputs = [open(1, &clip(d.path(), "a.mkv"))];
    let o = TranscodeOptions {
        encoder: Some("h264_nvenc".into()),
        size: Some((160, 90)),
        ..options()
    };
    let job = one(planned(&inputs, o));
    let retry = job.work.software_retry().expect("a software encoder");
    let report = run(job);
    assert_eq!(
        report.error,
        Some(MessageKey::ToolEncoderFailed {
            encoder: "h264_nvenc".into()
        })
    );
    assert!(report.retry_software && report.outputs.is_empty());
    assert_eq!(names(d.path()), ["a.mkv"]);

    // A retry is not offered a further retry.
    assert!(retry.software_retry().is_none());
    let ctx = JobCtx::new(CancelToken::new(), Box::new(|_| {}));
    let report = retry.run(&ctx, &Protected::default());
    assert_eq!(report.error, None);
    assert_eq!(report.outputs, [d.path().join("a-transcoded.mp4")]);
    let streams = probe_streams(&report.outputs[0]).unwrap();
    let video = &streams[0];
    assert_eq!(
        (video.codec.as_str(), video.width, video.height),
        ("h264", 160, 90)
    );
    assert_eq!(streams.len(), 3);
}

#[test]
fn software_failure_offers_no_retry() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let inputs = [open(1, &clip(d.path(), "a.mkv"))];
    let settings = Settings::default();
    let encoders = [encoder("lib_absent", VideoCodec::H264, false, false)];
    let probe = Volume(FsProfile::apfs(true));
    let env = ToolEnv {
        settings: &settings,
        probe: &probe,
        encoders: &encoders,
        now_ms: 0,
    };
    let job = one(plan(&request(&inputs, options()), &inputs, &env));
    assert!(job.work.software_retry().is_none());
    let report = run(job);
    assert_eq!(
        report.error,
        Some(MessageKey::ToolEncoderFailed {
            encoder: "lib_absent".into()
        })
    );
    assert!(!report.retry_software);
    assert_eq!(names(d.path()), ["a.mkv"]);
}

#[test]
fn dropped_subtitle_is_listed_in_preview() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let srt = d.path().join("s.srt");
    fs::write(&srt, "1\n00:00:00,100 --> 00:00:00,900\nHello\n").unwrap();
    let source = clip_of(
        Kind::TwoAudio,
        d.path(),
        "a.mkv",
        &["-i", srt.to_str().unwrap()],
        &["-map", "1", "-map", "0", "-c", "copy"],
    );
    let inputs = [open(1, &source)];
    let sub = inputs[0]
        .streams
        .iter()
        .find(|s| s.codec == "subrip")
        .unwrap()
        .index;
    let mut req = request(&inputs, options());
    req.write_log = true;
    let p = planned_on(&req, &inputs, FsProfile::apfs(true));
    assert_eq!(dropped(&p), [(1, sub)]);
    assert_eq!(
        issues(&p, false),
        [MessageKey::ToolStreamDropped {
            name: "a.mkv".into(),
            stream: format!("#{sub} subrip")
        }]
    );
    let report = run(one(p));
    assert_eq!(report.error, None);
    assert_eq!(probe_streams(&report.outputs[0]).unwrap().len(), 3);
    let log = fs::read_to_string(d.path().join("a-transcoded.mp4.log")).unwrap();
    assert!(log.contains(&format!("Dropped: #{sub} (subrip)")), "{log}");
}

#[test]
fn extra_video_data_and_attachments_are_listed() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let font = d.path().join("f.ttf");
    fs::write(&font, b"font").unwrap();
    let source = clip_of(
        Kind::TwoAudio,
        d.path(),
        "a.mkv",
        &[],
        &[
            "-map",
            "0:v",
            "-map",
            "0:v",
            "-map",
            "0:a",
            "-c",
            "copy",
            "-attach",
            font.to_str().unwrap(),
            "-metadata:s:t",
            "mimetype=application/x-truetype-font",
        ],
    );
    let inputs = [open(1, &source)];
    let p = planned(&inputs, options());
    assert_eq!(dropped(&p), [(1, 1), (1, 4)]);
    let warnings = issues(&p, false);
    assert!(warnings.contains(&MessageKey::ToolStreamDropped {
        name: "a.mkv".into(),
        stream: "#1 h264".into()
    }));
    assert!(warnings.contains(&MessageKey::ToolNotCarried {
        name: "a.mkv".into()
    }));
    let report = run(one(p));
    assert_eq!(report.error, None);
    assert_eq!(probe_streams(&report.outputs[0]).unwrap().len(), 3);

    // MKV holds the font.
    let o = TranscodeOptions {
        container: Container::Mkv,
        ..options()
    };
    assert_eq!(dropped(&planned(&inputs, o)), [(1, 1)]);
}

#[test]
fn what_the_container_cannot_hold_blocks() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let flac = clip_of(
        Kind::TwoAudio,
        d.path(),
        "a.mkv",
        &[],
        &[
            "-map", "0:v", "-map", "0:a:0", "-c:v", "copy", "-c:a", "flac",
        ],
    );
    let inputs = [open(1, &flac)];
    let o = TranscodeOptions {
        container: Container::Mov,
        ..options()
    };
    let p = planned(&inputs, o.clone());
    assert!(p.jobs.is_empty());
    assert_eq!(
        issues(&p, true),
        [MessageKey::ToolStreamUnsupported {
            name: "a.mkv".into(),
            stream: "#1 flac".into(),
            container: "MOV".into()
        }]
    );
    let encoded = TranscodeOptions {
        audio: AudioTarget::Encode {
            codec: AudioCodec::Aac,
            kbps: 128,
            channels: None,
            sample_rate: None,
        },
        ..o
    };
    assert!(issues(&planned(&inputs, encoded), true).is_empty());

    let webm = TranscodeOptions {
        container: Container::WebM,
        audio: AudioTarget::Drop,
        ..options()
    };
    let p = planned(&inputs, webm);
    assert_eq!(
        issues(&p, true),
        [MessageKey::ToolStreamUnsupported {
            name: "a.mkv".into(),
            stream: "H.264".into(),
            container: "WEBM".into()
        }]
    );
    assert_eq!(dropped(&p), [(1, 1)]);
}

#[test]
fn missing_encoder_and_impossible_audio_or_passes_block() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let inputs = [open(1, &clip(d.path(), "a.mkv"))];
    let av1 = TranscodeOptions {
        codec: VideoCodec::Av1,
        ..options()
    };
    let p = planned(&inputs, av1);
    assert!(p.jobs.is_empty());
    assert_eq!(
        issues(&p, true),
        [MessageKey::ToolNoEncoder {
            codec: "AV1".into()
        }]
    );

    let two_pass = TranscodeOptions {
        encoder: Some("h264_nvenc".into()),
        rate: RateControl::Bitrate {
            kbps: 500,
            two_pass: true,
        },
        ..options()
    };
    assert_eq!(
        issues(&planned(&inputs, two_pass), true),
        [MessageKey::ToolNoTwoPass {
            encoder: "h264_nvenc".into()
        }]
    );

    let mut wide = [open(1, &clip(d.path(), "b.mkv"))];
    wide[0].params.audio[0].channels = 8;
    let mp3 = TranscodeOptions {
        audio: AudioTarget::Encode {
            codec: AudioCodec::Mp3,
            kbps: 128,
            channels: None,
            sample_rate: None,
        },
        ..options()
    };
    assert_eq!(
        issues(&planned(&wide, mp3), true),
        [MessageKey::ToolTooManyChannels {
            name: "b.mkv".into(),
            codec: "MP3".into()
        }]
    );

    let mut nine = [open(1, &clip(d.path(), "c.mkv"))];
    nine[0].params.audio[0].channels = 9;
    for (codec, label) in [
        (AudioCodec::Aac, "AAC"),
        (AudioCodec::Opus, "Opus"),
        (AudioCodec::Flac, "FLAC"),
    ] {
        let o = TranscodeOptions {
            audio: AudioTarget::Encode {
                codec,
                kbps: 128,
                channels: None,
                sample_rate: None,
            },
            ..options()
        };
        assert_eq!(
            issues(&planned(&nine, o), true),
            [MessageKey::ToolTooManyChannels {
                name: "c.mkv".into(),
                codec: label.into()
            }]
        );
    }

    let opus = TranscodeOptions {
        audio: AudioTarget::Encode {
            codec: AudioCodec::Opus,
            kbps: 128,
            channels: None,
            sample_rate: Some(44_100),
        },
        ..options()
    };
    assert_eq!(
        issues(&planned(&inputs, opus), false),
        [MessageKey::ToolAudioResampled {
            name: "a.mkv".into(),
            rate: 48_000
        }]
    );
}

#[test]
fn interlaced_video_its_container_turns_needs_deinterlace() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    for (angle, turned) in [("0", false), ("90", true), ("180", false), ("270", true)] {
        let source = clip_of(
            Kind::Interlaced,
            d.path(),
            "a.mkv",
            &["-display_rotation", angle],
            &["-map", "0", "-c", "copy"],
        );
        let inputs = [open(1, &source)];
        let wanted: Vec<_> = turned
            .then(|| MessageKey::ToolInterlaced {
                name: "a.mkv".into(),
            })
            .into_iter()
            .collect();
        let p = planned(&inputs, options());
        assert_eq!(issues(&p, true), wanted, "{angle}");
        assert_eq!(p.jobs.is_empty(), turned, "{angle}");
        let o = TranscodeOptions {
            deinterlace: true,
            ..options()
        };
        assert!(issues(&planned(&inputs, o), true).is_empty(), "{angle}");
    }
}

#[test]
fn interlaced_resize_needs_deinterlace() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let source = clip_of(
        Kind::Interlaced,
        d.path(),
        "a.mkv",
        &[],
        &["-map", "0", "-c", "copy"],
    );
    let inputs = [open(1, &source)];
    assert!(issues(&planned(&inputs, options()), true).is_empty());
    let o = TranscodeOptions {
        size: Some((160, 90)),
        ..options()
    };
    let p = planned(&inputs, o.clone());
    assert!(p.jobs.is_empty());
    assert_eq!(
        issues(&p, true),
        [MessageKey::ToolInterlaced {
            name: "a.mkv".into()
        }]
    );
    let o = TranscodeOptions {
        deinterlace: true,
        ..o
    };
    assert!(issues(&planned(&inputs, o), true).is_empty());
    let resized = TranscodeOptions {
        size: Some((160, 90)),
        ..options()
    };
    let detelecine = TranscodeOptions {
        filters: Filters {
            detelecine: Some(Detelecine::FieldMatch),
            ..Filters::default()
        },
        ..resized
    };
    assert!(issues(&planned(&inputs, detelecine), true).is_empty());
    let turned = TranscodeOptions {
        filters: Filters {
            rotate: Rotate::Quarter,
            ..Filters::default()
        },
        ..options()
    };
    assert_eq!(issues(&planned(&inputs, turned), true).len(), 1);
    // These have no interlaced coding and would code the fields as one picture.
    for name in ["h264_videotoolbox", "h264_vaapi"] {
        let o = TranscodeOptions {
            encoder: Some(name.into()),
            ..options()
        };
        assert_eq!(
            issues(&planned(&inputs, o.clone()), true),
            [MessageKey::ToolInterlaced {
                name: "a.mkv".into()
            }],
            "{name}"
        );
        let o = TranscodeOptions {
            deinterlace: true,
            ..o
        };
        assert!(issues(&planned(&inputs, o), true).is_empty(), "{name}");
    }
}

#[test]
fn hdr_handling_is_shown() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let hdr = clip_of(
        Kind::Hdr10Hevc10,
        d.path(),
        "h.mkv",
        &[],
        &["-map", "0", "-c", "copy"],
    );
    let inputs = [open(1, &hdr), open(2, &clip(d.path(), "s.mkv"))];
    let name = || "h.mkv".to_string();

    let keep = TranscodeOptions {
        codec: VideoCodec::Hevc,
        ..options()
    };
    let p = planned(&inputs, keep.clone());
    assert_eq!(issues(&p, false), [MessageKey::ToolHdrMix]);
    assert_eq!(p.jobs.len(), 2);

    let ts = TranscodeOptions {
        container: Container::MpegTs,
        ..keep.clone()
    };
    assert!(issues(&planned(&inputs[..1], ts), false).contains(&MessageKey::ExportHdrNotice));

    let h264 = planned(&inputs[..1], options());
    assert_eq!(
        issues(&h264, true),
        [MessageKey::ToolNoEncoder {
            codec: "10-bit H.264".into()
        }]
    );

    let tone = TranscodeOptions {
        hdr: HdrMode::ToneMap,
        ..options()
    };
    let p = planned(&inputs[..1], tone);
    if can_tone_map() {
        assert!(issues(&p, true).is_empty());
        assert_eq!(
            issues(&p, false),
            [
                MessageKey::ToolToneMapped { name: name() },
                MessageKey::ToolPixelFormat {
                    name: name(),
                    from: "yuv420p10le".into(),
                    to: "yuv420p".into()
                }
            ]
        );
    } else {
        assert!(p.jobs.is_empty());
        assert_eq!(issues(&p, true), [MessageKey::ToolToneMapUnavailable]);
    }
}

#[test]
fn tone_mapped_h264_is_announced_as_8bit() {
    if !x264_or_skip() || !can_tone_map() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let source = clip_of(Kind::Hdr10Hevc10, d.path(), "a.mkv", &[], &["-c", "copy"]);
    let inputs = [open(1, &source)];
    let deep = [encoder("libx264", VideoCodec::H264, false, true)];
    let tone = TranscodeOptions {
        hdr: HdrMode::ToneMap,
        ..options()
    };
    let settings = Settings::default();
    let probe = Volume(FsProfile::apfs(true));
    let env = ToolEnv {
        settings: &settings,
        probe: &probe,
        encoders: &deep,
        now_ms: 0,
    };
    let p = plan(&request(&inputs, tone), &inputs, &env);
    assert!(
        issues(&p, false).contains(&MessageKey::ToolPixelFormat {
            name: "a.mkv".into(),
            from: "yuv420p10le".into(),
            to: "yuv420p".into()
        }),
        "{:?}",
        issues(&p, false)
    );
}

#[test]
fn a_reduced_pixel_format_is_shown() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let source = clip_of(
        Kind::TwoAudio,
        d.path(),
        "a.mkv",
        &[],
        &[
            "-map", "0", "-c", "copy", "-c:v", "libx264", "-pix_fmt", "yuv444p",
        ],
    );
    let inputs = [open(1, &source)];
    assert_eq!(
        issues(&planned(&inputs, options()), false),
        [MessageKey::ToolPixelFormat {
            name: "a.mkv".into(),
            from: "yuv444p".into(),
            to: "yuv420p".into()
        }]
    );
}

#[test]
fn editing_codecs_name_the_format_they_make() {
    let d = tempfile::tempdir().unwrap();
    let encoders = [
        encoder("prores_ks", VideoCodec::ProRes, false, true),
        encoder("dnxhd", VideoCodec::DnxHr, false, true),
        encoder("ffv1", VideoCodec::Ffv1, false, true),
    ];
    let settings = Settings::default();
    let probe = Volume(FsProfile::apfs(true));
    let env = ToolEnv {
        settings: &settings,
        probe: &probe,
        encoders: &encoders,
        now_ms: 0,
    };
    for (codec, profile, from, to) in [
        (VideoCodec::ProRes, 3, "yuv422p10le", None),
        (VideoCodec::ProRes, 4, "yuv444p10le", None),
        (VideoCodec::ProRes, 3, "yuv420p", Some("yuv422p10le")),
        (VideoCodec::DnxHr, 3, "yuv422p", None),
        (VideoCodec::DnxHr, 4, "yuv422p10le", None),
        (VideoCodec::DnxHr, 3, "yuv422p10le", Some("yuv422p")),
        (VideoCodec::Ffv1, 0, "yuv444p10le", None),
        (VideoCodec::Ffv1, 0, "yuvj420p", None),
    ] {
        let source = d.path().join(format!("{from}.mkv"));
        let color = "color=gray:s=320x192:r=25:d=0.2";
        let kept = if from == "yuvj420p" { "mjpeg" } else { "ffv1" };
        run_ffmpeg(
            &["-f", "lavfi", "-i", color, "-pix_fmt", from, "-c:v", kept],
            &source,
        );
        let inputs = [open(1, &source)];
        assert_eq!(inputs[0].params.video.as_ref().unwrap().pix_fmt, from);
        let options = TranscodeOptions {
            container: Container::Mkv,
            codec,
            rate: RateControl::Profile(profile),
            ..options()
        };
        let p = plan(&request(&inputs, options), &inputs, &env);
        let wanted: Vec<_> = to
            .into_iter()
            .map(|to| MessageKey::ToolPixelFormat {
                name: inputs[0].name.clone(),
                from: from.into(),
                to: to.into(),
            })
            .collect();
        assert_eq!(issues(&p, false), wanted, "{codec:?} {profile} {from}");
        let out = &run(one(p)).outputs[0];
        let made = probe_streams(out).unwrap()[0]
            .pix_fmt
            .replace("yuvj", "yuv");
        // FFmpeg decodes every 4:4:4 ProRes as 12 bit.
        let made = made.replace("p12le", "p10le");
        assert_eq!(made, to.unwrap_or(from).replace("yuvj", "yuv"), "{codec:?}");
    }
}

#[test]
fn chapters_a_container_cannot_hold_are_warned() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let mut inputs = [open(1, &clip(d.path(), "a.mkv"))];
    inputs[0].media.chapters = 2;
    let o = TranscodeOptions {
        container: Container::MpegTs,
        ..options()
    };
    let warnings = issues(&planned(&inputs, o), false);
    assert!(warnings.contains(&MessageKey::ToolContainerLoses {
        name: "a.mkv".into(),
        container: "TS".into()
    }));
    assert!(warnings.contains(&MessageKey::ToolChaptersNotCarried {
        name: "a.mkv".into()
    }));
}

#[test]
fn rough_estimate_over_fat32_warns_bitrate_blocks() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let mut inputs = [open(1, &clip(d.path(), "a.mkv"))];
    inputs[0].media.duration = Some(Timestamp::new(200_000, sharpcut_media::Rational::new(1, 1)));
    let p = planned_on(&request(&inputs, options()), &inputs, FsProfile::fat32());
    assert_eq!(issues(&p, false), [MessageKey::ToolEstimateTooLarge]);
    assert!(p.preview.rough && p.jobs.len() == 1);

    let o = TranscodeOptions {
        rate: RateControl::Bitrate {
            kbps: 8000,
            two_pass: false,
        },
        ..options()
    };
    let p = planned_on(&request(&inputs, o), &inputs, FsProfile::fat32());
    assert!(!p.preview.rough && p.jobs.is_empty());
    assert!(matches!(
        issues(&p, true)[..],
        [MessageKey::FileTooLarge { .. }]
    ));
}

#[test]
fn cancelled_or_changed_leaves_nothing() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let source = clip(d.path(), "a.mkv");
    let inputs = [open(1, &source)];
    let job = one(planned(&inputs, options()));
    let token = CancelToken::new();
    token.cancel();
    let ctx = JobCtx::new(token, Box::new(|_| {}));
    let report = job.work.run(&ctx, &Protected::default());
    assert!(report.cancelled && report.error.is_none() && report.outputs.is_empty());

    let job = one(planned(&inputs, options()));
    let mut data = fs::read(&source).unwrap();
    data.push(0);
    fs::write(&source, data).unwrap();
    assert_eq!(
        run(job).error,
        Some(MessageKey::ToolInputChanged {
            name: "a.mkv".into()
        })
    );
    assert_eq!(names(d.path()), ["a.mkv"]);
}

/// An interlaced DVD-like source: anamorphic NTSC.
fn dvd_rip(dir: &Path) -> PathBuf {
    let out = dir.join("rip.mkv");
    run_ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=720x480:r=30000/1001:d=2,setsar=32/27",
            "-f",
            "lavfi",
            "-i",
            "sine=r=48000:d=2",
            "-vf",
            "tinterlace=interleave_top,fps=30000/1001,setfield=tff",
            "-c:v",
            "mpeg2video",
            "-flags",
            "+ildct+ilme",
            "-q:v",
            "3",
            "-c:a",
            "ac3",
        ],
        &out,
    );
    out
}

#[test]
fn a_dvd_job_keeps_the_fields_of_a_dvd_source() {
    let d = tempfile::tempdir().unwrap();
    let inputs = [open(1, &dvd_rip(d.path()))];
    let o = sharpcut_engine::tools::options::fit_to(Container::MpegPs, &options()).0;
    let report = run_with(&inputs, o, &[mpeg2()]);
    assert_eq!(report.error, None);
    let s = video_stream(&report.outputs[0]);
    assert_eq!((s.width, s.height, s.display.sar), (720, 480, (32, 27)));
    assert!(interlaced(&s));
}

fn mpeg2() -> EncoderInfo {
    encoder("mpeg2video", VideoCodec::Mpeg2, false, false)
}

fn run_with(inputs: &[InputInfo], o: TranscodeOptions, encoders: &[EncoderInfo]) -> TaskReport {
    let settings = Settings::default();
    let probe = Volume(FsProfile::apfs(true));
    let env = ToolEnv {
        settings: &settings,
        probe: &probe,
        encoders,
        now_ms: 1_700_000_000_000,
    };
    run(one(plan(&request(inputs, o), inputs, &env)))
}

fn video_stream(path: &Path) -> sharpcut_media::export::streams::SourceStream {
    probe_streams(path)
        .unwrap()
        .into_iter()
        .find(|s| s.kind == sharpcut_media::export::StreamType::Video)
        .unwrap()
}

fn interlaced(s: &sharpcut_media::export::streams::SourceStream) -> bool {
    let order = format!("{:?}", unsafe { (*s.params.as_ptr()).field_order });
    ["_TT", "_BB", "_TB", "_BT"]
        .iter()
        .any(|o| order.ends_with(o))
}

fn preset(name: &str) -> TranscodeOptions {
    let b = builtin::builtins().into_iter().find(|b| b.name == name);
    TranscodeOptions {
        speed: Speed::Fast,
        ..b.expect(name).options
    }
}

#[test]
fn an_interlaced_recording_is_deinterlaced_and_scaled() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let inputs = [open(1, &dvd_rip(d.path()))];
    assert!(interlaced(&video_stream(&inputs[0].path)));
    let report = run_with(&inputs, preset("720p 30"), &encoders());
    assert_eq!(report.error, None);
    let s = video_stream(&report.outputs[0]);
    // 720x480 at 32:27 is shown as 16:9.
    assert_eq!((s.width, s.height, s.display.sar), (1280, 720, (1, 1)));
    assert!(!interlaced(&s));
}

#[test]
fn an_anamorphic_source_keeps_its_shape() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let inputs = [open(1, &dvd_rip(d.path()))];
    let report = run_with(&inputs, preset("TV/DVD H.264"), &encoders());
    assert_eq!(report.error, None);
    let s = video_stream(&report.outputs[0]);
    assert_eq!((s.width, s.height, s.display.sar), (720, 480, (32, 27)));
    assert!(!interlaced(&s));
}

#[test]
fn a_slow_odd_sized_camera_keeps_its_rate() {
    if !x264_or_skip() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let source = d.path().join("cam.mkv");
    run_ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=356x290:r=10:d=3,format=rgb24,crop=355:289",
            "-c:v",
            "png",
        ],
        &source,
    );
    let inputs = [open(1, &source)];
    let report = run_with(&inputs, preset("CCTV H.264"), &encoders());
    assert_eq!(report.error, None);
    let out = &report.outputs[0];
    let s = video_stream(out);
    assert_eq!((s.width, s.height), (356, 290));
    assert_eq!(s.frame_rate.num, 10 * s.frame_rate.den);
    let again = open(2, out);
    let seconds = again.media.duration.unwrap().to_seconds();
    assert!((seconds - 3.0).abs() < 0.11, "{seconds}");
}

#[test]
fn editing_and_gif_presets_encode() {
    let d = tempfile::tempdir().unwrap();
    let inputs = [open(1, &dvd_rip(d.path()))];
    let encoders = [
        encoder("prores_ks", VideoCodec::ProRes, false, true),
        encoder("dnxhd", VideoCodec::DnxHr, false, true),
        encoder("ffv1", VideoCodec::Ffv1, false, true),
        encoder("gif", VideoCodec::Gif, false, false),
    ];
    for (name, codec) in [
        ("ProRes 422 HQ", "prores"),
        ("DNxHR SQ", "dnxhd"),
        ("FFV1 MKV", "ffv1"),
        ("GIF 480p", "gif"),
    ] {
        let report = run_with(&inputs, preset(name), &encoders);
        assert_eq!(report.error, None, "{name}");
        let s = video_stream(&report.outputs[0]);
        assert_eq!(s.codec, codec, "{name}");
        match name {
            // Nothing is scaled or deinterlaced.
            "FFV1 MKV" | "ProRes 422 HQ" => assert!(interlaced(&s), "{name}"),
            "GIF 480p" => assert_eq!((s.width, s.height), (854, 480)),
            _ => assert_eq!((s.width, s.height), (720, 480), "{name}"),
        }
    }
}

#[test]
fn interlaced_dnxhr_needs_deinterlace() {
    let d = tempfile::tempdir().unwrap();
    let inputs = [open(1, &dvd_rip(d.path()))];
    let o = TranscodeOptions {
        auto_deinterlace: false,
        ..preset("DNxHR HQ")
    };
    let settings = Settings::default();
    let probe = Volume(FsProfile::apfs(true));
    let encoders = [encoder("dnxhd", VideoCodec::DnxHr, false, true)];
    let env = ToolEnv {
        settings: &settings,
        probe: &probe,
        encoders: &encoders,
        now_ms: 1_700_000_000_000,
    };
    let p = plan(&request(&inputs, o), &inputs, &env);
    let interlaced = MessageKey::ToolInterlaced {
        name: "rip.mkv".into(),
    };
    assert!(
        issues(&p, true).contains(&interlaced),
        "{:?}",
        p.preview.issues
    );
}

#[test]
fn a_second_view_or_transparency_the_result_will_not_have_is_warned_about() {
    let d = tempfile::tempdir().unwrap();
    let alpha = |name: &str, alpha, args| alpha_clip(&d.path().join(name), alpha, args);
    let gif = "-vf split[a][b];[a]palettegen[p];[b][p]paletteuse";
    let vp9 = "-c:v libvpx-vp9 -auto-alt-ref 0 -pix_fmt";
    let prores = "-c:v prores_ks -profile:v 4 -pix_fmt yuva444p10le";
    // The source, and whether FFV1, ProRes 4444, GIF and MP4 lose something of it.
    let sources = [
        (spatial_clip(d.path()), [true; 4]),
        (hevc_alpha_clip(d.path()), [true; 4]),
        (alpha("9.webm", 0.5, &format!("{vp9} yuva420p")), [true; 4]),
        (alpha("p.mov", 0.5, prores), [false, true, false, true]),
        (alpha("a.gif", 0.0, gif), [false, true, false, true]),
        (alpha("o.gif", 1.0, gif), [false; 4]),
        (alpha("o.webm", 1.0, &format!("{vp9} yuv420p")), [false; 4]),
        (alpha("o.mp4", 1.0, "-c:v mpeg4"), [false; 4]),
    ];
    let targets = [
        (VideoCodec::Ffv1, Container::Mkv, 0),
        (VideoCodec::ProRes, Container::Mov, 4),
        (VideoCodec::Gif, Container::Gif, 0),
        (VideoCodec::Mpeg4, Container::Mp4, 0),
    ];
    let encoders = [
        encoder("ffv1", VideoCodec::Ffv1, false, true),
        encoder("prores_ks", VideoCodec::ProRes, false, true),
        encoder("gif", VideoCodec::Gif, false, false),
        encoder("mpeg4", VideoCodec::Mpeg4, false, false),
    ];
    let settings = Settings::default();
    let probe = Volume(FsProfile::apfs(true));
    let env = ToolEnv {
        settings: &settings,
        probe: &probe,
        encoders: &encoders,
        now_ms: 0,
    };
    let warned = |path: &Path, options: TranscodeOptions| {
        let inputs = [open(1, path)];
        let p = plan(&request(&inputs, options), &inputs, &env);
        assert!(!p.jobs.is_empty(), "{path:?} {:?}", p.preview.issues);
        let name = inputs[0].name.clone();
        issues(&p, false).contains(&MessageKey::ToolSecondViewLost { name })
    };
    let to = |(codec, container, profile): (VideoCodec, Container, u8)| TranscodeOptions {
        container,
        codec,
        audio: AudioTarget::Drop,
        rate: match codec {
            VideoCodec::ProRes => RateControl::Profile(profile),
            _ => RateControl::Quality(70),
        },
        ..options()
    };
    for (path, lost) in &sources {
        for (target, lost) in targets.into_iter().zip(lost) {
            assert_eq!(warned(path, to(target)), *lost, "{path:?} {:?}", target.0);
        }
    }
    // A filter on the way can drop it as well.
    let mut denoised = to(targets[0]);
    denoised.filters.denoise = Some(Denoise {
        method: DenoiseMethod::Hqdn3d,
        strength: Strength::Light,
    });
    assert!(warned(&d.path().join("p.mov"), denoised.clone()));
    assert!(!warned(&d.path().join("o.mp4"), denoised));
}
