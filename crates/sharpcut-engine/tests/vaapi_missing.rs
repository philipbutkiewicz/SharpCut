//! A machine whose VAAPI driver is gone. Alone in its process: the driver is
//! chosen by an environment variable.
#![cfg(target_os = "linux")]

use std::process::Command;

use sharpcut_engine::export::types::OnExists;
use sharpcut_engine::fs_detect::system_probe;
use sharpcut_engine::job::{CancelToken, JobCtx};
use sharpcut_engine::jobs::Protected;
use sharpcut_engine::messages::MessageKey;
use sharpcut_engine::naming::DEFAULT_TRANSCODE_TEMPLATE;
use sharpcut_engine::settings::Settings;
use sharpcut_engine::tools::inspect::inspect;
use sharpcut_engine::tools::transcode::plan;
use sharpcut_engine::tools::{Destination, ToolEnv, ToolRequest, ToolSpec, TranscodeOptions};
use sharpcut_media::transcode::{EncoderInfo, VideoCodec, detect_encoders};
use sharpcut_testmedia::{ffmpeg_bin, x264_or_skip};

#[test]
fn lists_no_vaapi_and_a_saved_choice_offers_software() {
    if !x264_or_skip() {
        return;
    }
    // SAFETY: the only test here, and no other thread runs yet.
    unsafe { std::env::set_var("LIBVA_DRIVER_NAME", "missing") };
    let mut encoders = detect_encoders(true);
    assert!(!encoders.iter().any(|e| e.name.ends_with("_vaapi")));

    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("a.mp4");
    let made = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-f", "lavfi", "-i", "testsrc2=d=1"])
        .arg(&input)
        .status()
        .unwrap();
    assert!(made.success());
    let inputs = [inspect(1, &input, None).unwrap()];
    // As if the driver went away after the list was made.
    encoders.push(EncoderInfo {
        name: "h264_vaapi".into(),
        codec: VideoCodec::H264,
        hardware: true,
        ten_bit: false,
        two_pass: false,
    });
    let settings = Settings::default();
    let request = ToolRequest {
        request_id: 1,
        inputs: vec![1],
        spec: ToolSpec::Transcode {
            options: TranscodeOptions {
                encoder: Some("h264_vaapi".into()),
                ..Default::default()
            },
        },
        dest: Destination::Folder(dir.path().into()),
        template: DEFAULT_TRANSCODE_TEMPLATE.into(),
        on_exists: OnExists::AutoNumber,
        write_log: false,
        after: sharpcut_engine::settings::AfterMode::Keep,
    };
    let probe = system_probe();
    let env = ToolEnv {
        settings: &settings,
        probe: &*probe,
        encoders: &encoders,
        now_ms: 0,
    };
    let mut planned = plan(&request, &inputs, &env);
    assert_eq!(planned.jobs.len(), 1, "{:?}", planned.preview.issues);
    let work = planned.jobs.remove(0).work;

    let ctx = || JobCtx::new(CancelToken::new(), Box::new(|_| {}));
    let retry = work.software_retry().expect("a software encoder");
    let report = work.run(&ctx(), &Protected::default());
    assert_eq!(
        report.error,
        Some(MessageKey::ToolEncoderFailed {
            encoder: "h264_vaapi".into()
        })
    );
    assert!(report.retry_software && report.outputs.is_empty());

    let report = retry.run(&ctx(), &Protected::default());
    assert_eq!(report.error, None);
    assert_eq!(report.outputs.len(), 1);
}
