use std::sync::{Arc, Mutex};

use sharpcut_app::app::{AppDirs, AppHandle};
use sharpcut_app::bind::{bind_all, tools};
use sharpcut_app::{InputRow, InputsState, MainWindow, OptionsState};
use sharpcut_engine::MessageKey;
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::export::planner::{StreamParams, VideoParams};
use sharpcut_engine::player::{PresentedFrame, VideoSink};
use sharpcut_engine::session::UiCommand;
use sharpcut_engine::tools::{
    InputInfo, InspectError, ToolCommand, ToolEvent, ToolIssue, ToolPreview, TranscodeOptions,
};
use sharpcut_media::export::Container;
use sharpcut_media::transcode::{
    AudioCodec, AudioTarget, Crop, Deinterlace, DeinterlaceMethod, Denoise, DenoiseMethod,
    Detelecine, EncoderInfo, FieldOrder, Filters, HdrMode, RateControl, Rotate, Scaler, Sharpen,
    SharpenMethod, Speed, Strength, VideoCodec,
};
use sharpcut_media::{MediaInfo, Rational, Timestamp};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

struct NullSink;
impl VideoSink for NullSink {
    fn present(&self, _frame: PresentedFrame) {}
}

const MERGE: i32 = 0;
const TRANSCODE: i32 = 2;

struct Bound {
    win: MainWindow,
    app: AppHandle,
    sent: Arc<Mutex<Vec<ToolCommand>>>,
    _dir: tempfile::TempDir,
}

impl Bound {
    fn inputs(&self) -> InputsState<'_> {
        self.win.global::<InputsState>()
    }

    fn options(&self) -> OptionsState<'_> {
        self.win.global::<OptionsState>()
    }

    fn event(&self, event: ToolEvent) {
        tools::on_event(&self.win, &event);
    }

    fn take(&self) -> Vec<ToolCommand> {
        std::mem::take(&mut self.sent.lock().unwrap())
    }

    fn rows(&self) -> Vec<InputRow> {
        self.inputs().get_rows().iter().collect()
    }

    fn names(&self) -> Vec<String> {
        self.rows().iter().map(|r| r.name.to_string()).collect()
    }

    fn add(&self, paths: &[&str]) {
        let paths: Vec<SharedString> = paths.iter().map(|p| (*p).into()).collect();
        self.inputs()
            .invoke_add_paths(ModelRc::new(VecModel::from(paths)));
    }

    fn inspected(&self, row: usize, size: (u32, u32), hdr: bool) {
        let id = self.rows()[row].id as u64;
        let info = info(id, size, hdr);
        self.event(ToolEvent::Inspected(id, Ok(Box::new(info))));
    }

    /// The options as `get()` returns them.
    fn current(&self) -> TranscodeOptions {
        self.take();
        self.options().set_preset_name("probe".into());
        self.options().invoke_save_preset();
        match self.take().pop() {
            Some(ToolCommand::SavePreset(_, o)) => o,
            other => panic!("{other:?}"),
        }
    }

    fn choose(&self, field: &str, set: impl FnOnce(&OptionsState)) {
        set(&self.options());
        self.options().invoke_changed(field.into());
    }
}

fn info(id: u64, (width, height): (u32, u32), hdr: bool) -> InputInfo {
    InputInfo {
        id,
        path: "/v/a.mp4".into(),
        name: "a.mp4".into(),
        size: 1000,
        mtime_ms: 0,
        stamp: None,
        media: MediaInfo {
            container: "mov".into(),
            duration: Some(Timestamp::new(65_000_000, Rational::new(1, 1_000_000))),
            start: Timestamp::new(0, Rational::new(1, 1_000_000)),
            video: None,
            audio_streams: 0,
            audio_tracks: Vec::new(),
            subtitle_streams: 0,
            chapters: 0,
        },
        streams: Vec::new(),
        params: StreamParams {
            video: Some(VideoParams {
                stream: 0,
                codec: "h264".into(),
                width,
                height,
                pix_fmt: "yuv420p".into(),
                frame_rate: (30000, 1001),
                extradata: Vec::new(),
                hdr,
                display: Default::default(),
                encoder: Ok("libx264".into()),
                unsupported_in: Vec::new(),
            }),
            audio: Vec::new(),
            other: Vec::new(),
        },
    }
}

fn bound() -> Bound {
    thread_local!(static INIT: std::sync::Once = const { std::sync::Once::new() });
    INIT.with(|o| o.call_once(i_slint_backend_testing::init_no_event_loop));
    let win = MainWindow::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let app = AppHandle::start(
        AppDirs {
            config: dir.path().join("cfg"),
            data: dir.path().join("data"),
        },
        Arc::new(NullSink),
        Box::new(NullBackend::new()),
        Box::new(|_| {}),
    );
    let sent: Arc<Mutex<Vec<ToolCommand>>> = Arc::default();
    let log = sent.clone();
    app.set_tap(move |c| {
        if let UiCommand::Tools(c) = c {
            log.lock().unwrap().push(c.clone());
        }
    });
    bind_all(&win, &app);
    Bound {
        win,
        app,
        sent,
        _dir: dir,
    }
}

fn inspects(commands: &[ToolCommand]) -> Vec<(u64, String, Option<String>)> {
    commands
        .iter()
        .filter_map(|c| match c {
            ToolCommand::Inspect { id, path, login } => Some((
                *id,
                path.to_string_lossy().into_owned(),
                login.as_ref().map(|l| l.user.clone()),
            )),
            _ => None,
        })
        .collect()
}

fn forgotten(commands: &[ToolCommand]) -> Vec<u64> {
    commands
        .iter()
        .filter_map(|c| match c {
            ToolCommand::Forget(id) => Some(*id),
            _ => None,
        })
        .collect()
}

#[test]
fn login_row_resends_inspect_and_password_field_is_cleared() {
    let b = bound();
    b.inputs().invoke_open(MERGE);
    b.inputs().invoke_add_url("not an address".into());
    assert!(b.inputs().get_url_invalid());
    assert!(b.rows().is_empty());
    b.take();
    b.inputs()
        .invoke_add_url("https://host.example/dir/clip.mp4".into());
    let sent = inspects(&b.take());
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].2, None);
    assert_eq!(b.names(), ["clip.mp4"]);
    let id = sent[0].0;

    b.event(ToolEvent::Inspected(
        id,
        Err(InspectError::Login { failed: false }),
    ));
    assert_eq!(b.rows()[0].state, 2);
    assert_eq!(b.inputs().get_login_id(), id as i32);
    b.inputs().set_login_user("u".into());
    b.inputs().set_login_password("secret".into());
    b.inputs().invoke_submit_login();
    let again = inspects(&b.take());
    assert_eq!(again, [(id, sent[0].1.clone(), Some("u".into()))]);
    assert_eq!(b.inputs().get_login_password(), "");
    assert_eq!(b.inputs().get_login_user(), "");
    assert_eq!(b.rows()[0].state, 0);
    assert_eq!(b.inputs().get_login_id(), -1);

    b.event(ToolEvent::Inspected(
        id,
        Err(InspectError::Login { failed: true }),
    ));
    assert!(b.rows()[0].login_failed);
    b.inputs().set_login_password("typed".into());
    b.inputs().invoke_close();
    assert_eq!(b.inputs().get_login_password(), "");

    b.inputs().invoke_open(MERGE);
    b.take();
    b.inputs()
        .invoke_add_url("https://me:pw@host.example/x.mp4".into());
    let sent = inspects(&b.take());
    assert_eq!(sent[0].2.as_deref(), Some("me"));
    assert!(!sent[0].1.contains("pw"), "{}", sent[0].1);
    assert!(!b.rows()[0].address.contains("pw"));
    b.app.shutdown();
}

#[test]
fn confirm_row_resends_inspect_for_the_same_address_only() {
    let b = bound();
    b.inputs().invoke_open(MERGE);
    b.add(&["https://host.example/c.mp4"]);
    let id = inspects(&b.take())[0].0;
    b.event(ToolEvent::Inspected(id, Err(InspectError::Confirm)));
    assert_eq!(b.rows()[0].state, 3);
    b.inputs()
        .set_confirm_text("https://host.example/other.mp4".into());
    b.inputs().invoke_confirm();
    assert!(inspects(&b.take()).is_empty());
    assert!(b.inputs().get_confirm_invalid());
    b.inputs()
        .set_confirm_text("https://host.example/c.mp4?t=1".into());
    b.inputs().invoke_confirm();
    assert_eq!(inspects(&b.take())[0].0, id);
    assert_eq!(b.rows()[0].state, 0);
    b.app.shutdown();
}

#[test]
fn forget_sent_on_remove_and_close() {
    let b = bound();
    b.inputs().invoke_open(MERGE);
    b.add(&["/v/a.mp4", "/v/b.mp4", "/v/c.mp4"]);
    let ids: Vec<u64> = inspects(&b.take()).iter().map(|i| i.0).collect();
    assert_eq!(ids.len(), 3);

    b.inputs().invoke_remove(ids[1] as i32);
    assert_eq!(forgotten(&b.take()), [ids[1]]);
    assert_eq!(b.names(), ["a.mp4", "c.mp4"]);
    // A result that arrives late leaves nothing open.
    b.event(ToolEvent::Inspected(
        ids[1],
        Ok(Box::new(info(ids[1], (640, 360), false))),
    ));
    assert_eq!(forgotten(&b.take()), [ids[1]]);
    assert_eq!(b.names().len(), 2);

    b.inputs().invoke_close();
    assert_eq!(forgotten(&b.take()), [ids[0], ids[2]]);
    assert!(b.rows().is_empty());
    b.inputs().invoke_close();
    assert!(b.take().is_empty());

    b.inputs().invoke_open(MERGE);
    b.add(&["/v/a.mp4"]);
    let next = inspects(&b.take())[0].0;
    assert!(!ids.contains(&next));
    b.app.shutdown();
}

#[test]
fn reorder_changes_ids_order() {
    let b = bound();
    b.inputs().invoke_open(MERGE);
    assert!(b.inputs().get_reorderable());
    b.add(&["/v/a.mp4", "/v/b.mp4", "/v/c.mp4"]);
    let ids: Vec<i32> = b.rows().iter().map(|r| r.id).collect();
    b.inputs().invoke_move(0, 2);
    assert_eq!(
        b.rows().iter().map(|r| r.id).collect::<Vec<_>>(),
        [ids[1], ids[2], ids[0]]
    );
    b.inputs().invoke_move(2, 0);
    assert_eq!(b.names(), ["a.mp4", "b.mp4", "c.mp4"]);
    b.inputs().invoke_move(0, 9);
    b.inputs().invoke_move(-1, 0);
    assert_eq!(b.names(), ["a.mp4", "b.mp4", "c.mp4"]);

    b.inputs().invoke_open(TRANSCODE);
    assert!(!b.inputs().get_reorderable());
    assert!(b.rows().is_empty());
    b.add(&["/v/a.mp4", "/v/b.mp4"]);
    b.inputs().invoke_move(0, 1);
    assert_eq!(b.names(), ["a.mp4", "b.mp4"]);
    b.app.shutdown();
}

#[test]
fn rows_show_summary_failure_and_preview_issues() {
    let b = bound();
    b.inputs().invoke_open(MERGE);
    b.add(&["/v/a.mp4", "/v/b.mp4"]);
    assert_eq!(b.rows()[0].state, 0);
    b.inspected(0, (1920, 1080), false);
    let row = &b.rows()[0];
    assert_eq!(row.state, 1);
    assert!(!row.duration.is_empty());
    assert_eq!(row.size, "1920x1080");
    assert_eq!(row.video, "h264 29.97 fps");
    let id = b.rows()[1].id as u64;
    b.event(ToolEvent::Inspected(
        id,
        Err(InspectError::Failed(MessageKey::MediaOpen)),
    ));
    assert_eq!(b.rows()[1].state, 4);
    assert!(!b.rows()[1].error.is_empty());

    let first = b.rows()[0].id as u64;
    let preview = ToolPreview {
        issues: vec![ToolIssue {
            input: Some(first),
            message: MessageKey::ToolHdrMix,
            blocks: true,
        }],
        est_bytes: 1_500_000_000,
        rough: true,
        ..Default::default()
    };
    b.event(ToolEvent::Preview(preview));
    assert!(!b.rows()[0].issue.is_empty());
    assert!(b.rows()[0].blocks);
    assert_eq!(b.options().get_estimate(), "~1.5 GB");
    b.event(ToolEvent::Preview(ToolPreview::default()));
    assert_eq!(b.rows()[0].issue, "");
    assert_eq!(b.options().get_estimate(), "");
    b.app.shutdown();
}

#[test]
fn drops_are_taken_only_while_a_list_is_open() {
    let b = bound();
    let paths = || ModelRc::new(VecModel::from(vec![SharedString::from("/v/a.mp4")]));
    assert!(!b.inputs().invoke_drop_files(paths()));
    b.inputs().invoke_open(MERGE);
    assert!(b.inputs().invoke_drop_files(paths()));
    assert_eq!(b.names(), ["a.mp4"]);
    b.inputs().invoke_close();
    assert!(!b.inputs().invoke_drop_files(paths()));
    b.app.shutdown();
}

fn codecs(b: &Bound) -> (Vec<String>, Vec<String>) {
    let list = |m: ModelRc<SharedString>| m.iter().map(|s| s.to_string()).collect();
    (
        list(b.options().get_codecs()),
        list(b.options().get_audio_codecs()),
    )
}

#[test]
fn container_change_narrows_codecs() {
    let b = bound();
    b.inputs().invoke_open(TRANSCODE);
    assert!(matches!(b.take()[..], [ToolCommand::DetectEncoders]));
    assert_eq!(
        codecs(&b).0,
        ["H.264", "HEVC", "AV1", "VP9", "MPEG-4", "MJPEG"]
    );
    b.choose("audio-mode", |o| o.set_audio_mode(1));
    assert!(!b.options().get_codec_changed());

    b.choose("container", |o| o.set_container(3));
    assert_eq!(
        codecs(&b),
        (
            vec!["VP9".into(), "AV1".into()],
            vec!["Opus".into(), "Vorbis".into()]
        )
    );
    let o = b.current();
    assert_eq!((o.container, o.codec), (Container::WebM, VideoCodec::Vp9));
    assert!(matches!(
        o.audio,
        AudioTarget::Encode {
            codec: AudioCodec::Opus,
            ..
        }
    ));
    assert!(b.options().get_codec_changed());
    assert!(b.options().get_audio_changed());

    b.choose("codec", |o| o.set_codec(1));
    assert_eq!(b.current().codec, VideoCodec::Av1);
    assert!(!b.options().get_codec_changed());

    b.choose("container", |o| o.set_container(2));
    assert_eq!(b.current().codec, VideoCodec::Av1);
    assert!(!b.options().get_codec_changed());
    b.app.shutdown();
}

#[test]
fn aspect_lock_keeps_ratio() {
    let b = bound();
    b.inputs().invoke_open(TRANSCODE);
    b.add(&["/v/a.mp4"]);
    b.inspected(0, (1920, 800), false);
    assert_eq!(b.current().size, None);
    b.choose("size", |o| o.set_size(6));
    assert!(b.options().get_aspect_lock());
    assert_eq!(b.current().size, Some((1920, 800)));
    b.choose("width", |o| o.set_width_text("960".into()));
    assert_eq!(b.options().get_height_text(), "400");
    for partial in ["1", "14", "144", "1440"] {
        b.choose("width", |o| o.set_width_text(partial.into()));
    }
    assert_eq!(b.current().size, Some((1440, 600)));
    b.choose("height", |o| o.set_height_text("800".into()));
    assert_eq!(b.options().get_width_text(), "1920");
    b.choose("width", |o| o.set_width_text("".into()));
    assert_eq!(b.current().size, Some((1920, 800)));
    assert!(b.options().get_width_invalid());
    b.choose("width", |o| o.set_width_text("12x".into()));
    assert!(b.options().get_width_invalid());
    assert_eq!(b.current().size, Some((1920, 800)));
    b.choose("width", |o| o.set_width_text("960".into()));
    assert!(!b.options().get_width_invalid());
    b.choose("height", |o| o.set_height_text("1".into()));
    assert!(b.options().get_height_invalid());
    b.choose("height", |o| o.set_height_text("800".into()));
    assert!(!b.options().get_height_invalid());
    b.choose("aspect", |o| o.set_aspect_lock(false));
    b.choose("width", |o| o.set_width_text("640".into()));
    assert_eq!(b.current().size, Some((640, 800)));

    // Presets follow the first input's shape, the short side being the number.
    b.choose("size", |o| o.set_size(4));
    assert_eq!(b.current().size, Some((1728, 720)));
    b.inputs().invoke_open(TRANSCODE);
    b.add(&["/v/p.mp4"]);
    b.inspected(0, (1080, 1920), false);
    assert_eq!(b.current().size, Some((720, 1280)));
    assert_eq!(b.current().short_side, Some(720));
    b.app.shutdown();
}

fn encoder(name: &str, codec: VideoCodec, hardware: bool) -> EncoderInfo {
    EncoderInfo {
        name: name.into(),
        codec,
        hardware,
        ten_bit: true,
        two_pass: !hardware,
    }
}

fn encoders(b: &Bound, tone_map: bool) {
    b.event(ToolEvent::Encoders {
        list: vec![
            encoder("libx264", VideoCodec::H264, false),
            encoder("h264_videotoolbox", VideoCodec::H264, true),
            encoder("libx265", VideoCodec::Hevc, false),
        ],
        tone_map,
    });
}

#[test]
fn preset_applies_all_fields() {
    let b = bound();
    b.inputs().invoke_open(TRANSCODE);
    encoders(&b, true);
    let preset = TranscodeOptions {
        container: Container::Mkv,
        codec: VideoCodec::Hevc,
        encoder: Some("libx265".into()),
        size: Some((1000, 500)),
        short_side: None,
        fps: Some(Rational::new(24000, 1001)),
        scaler: Scaler::Lanczos,
        speed: Speed::Slow,
        rate: RateControl::Bitrate {
            kbps: 4321,
            two_pass: true,
        },
        audio: AudioTarget::Encode {
            codec: AudioCodec::Flac,
            kbps: 200,
            channels: Some(2),
            sample_rate: Some(44100),
        },
        hdr: HdrMode::ToneMap,
        deinterlace: true,
        filters: Filters {
            grayscale: true,
            ..Filters::default()
        },
        ..TranscodeOptions::default()
    };
    b.event(ToolEvent::Presets(vec![
        ("plain".into(), TranscodeOptions::default()),
        ("mine".into(), preset.clone()),
    ]));
    b.choose("preset", |o| o.set_preset(1));
    let got = b.current();
    assert_eq!(format!("{got:?}"), format!("{preset:?}"));
    assert_eq!(b.options().get_bitrate_text(), "4321");
    assert_eq!(b.options().get_width_text(), "1000");

    b.choose("preset", |o| o.set_preset(0));
    let got = b.current();
    assert_eq!(
        format!("{got:?}"),
        format!("{:?}", TranscodeOptions::default())
    );

    b.choose("preset", |o| o.set_preset(1));
    b.take();
    b.options().invoke_delete_preset();
    assert!(matches!(&b.take()[..], [ToolCommand::DeletePreset(n)] if n == "mine"));
    b.choose("deinterlace", |o| o.set_deinterlace(false));
    assert_eq!(b.options().get_preset(), -1);
    b.app.shutdown();
}

#[test]
fn encoders_quality_two_pass_and_hdr() {
    let b = bound();
    b.inputs().invoke_open(TRANSCODE);
    encoders(&b, false);
    let labels: Vec<String> = b.options().get_encoders().iter().map(Into::into).collect();
    assert_eq!(
        labels,
        [
            "Automatic",
            "libx264 (Software)",
            "h264_videotoolbox (Hardware)"
        ]
    );
    b.choose("quality", |o| o.set_quality(50.4));
    assert_eq!(b.current().rate, RateControl::Quality(50));
    assert_eq!(b.options().get_quality_text(), "50");
    assert_eq!(b.options().get_quality_detail(), "libx264: 31");

    b.choose("rate-mode", |o| o.set_rate_mode(1));
    for bad in ["0", "fast", ""] {
        b.choose("bitrate", |o| o.set_bitrate_text(bad.into()));
        assert!(b.options().get_bitrate_invalid(), "{bad:?}");
    }
    b.choose("bitrate", |o| o.set_bitrate_text("8000".into()));
    assert!(!b.options().get_bitrate_invalid());
    assert!(b.options().get_two_pass_supported());
    b.choose("two-pass", |o| o.set_two_pass(true));
    b.choose("encoder", |o| o.set_encoder(2));
    assert!(!b.options().get_two_pass_supported());
    assert_eq!(
        b.current().rate,
        RateControl::Bitrate {
            kbps: 8000,
            two_pass: false
        }
    );
    assert_eq!(b.current().encoder.as_deref(), Some("h264_videotoolbox"));

    b.choose("codec", |o| o.set_codec(3));
    assert_eq!(b.current().encoder, None);
    assert!(!b.options().get_encoder_missing().is_empty());

    assert!(!b.options().get_has_hdr());
    b.add(&["/v/h.mp4"]);
    b.inspected(0, (3840, 2160), true);
    assert!(b.options().get_has_hdr());
    assert!(!b.options().get_tone_map_available());
    b.inputs().invoke_close();
    assert!(!b.options().get_has_hdr());
    b.app.shutdown();
}

#[test]
fn built_in_presets_are_listed_applied_and_kept() {
    let b = bound();
    b.inputs().invoke_open(TRANSCODE);
    encoders(&b, true);
    b.add(&["/v/a.mp4"]);
    b.inspected(0, (1920, 800), false);
    b.event(ToolEvent::Presets(vec![(
        "mine".into(),
        TranscodeOptions::default(),
    )]));
    let rows: Vec<_> = b.options().get_presets().iter().collect();
    assert_eq!(b.options().get_own_presets(), 1);
    assert_eq!(
        (rows[0].heading.as_str(), rows[0].text.as_str()),
        ("My presets", "mine")
    );
    assert_eq!(rows[1].heading, "H.264 Everyday");
    assert_eq!(rows[1].text, "1080p (Recommended)");

    b.choose("preset", |o| o.set_preset(1));
    let got = b.current();
    assert_eq!((got.short_side, got.size), (Some(1080), Some((2592, 1080))));
    assert_eq!(b.options().get_preset_name(), "probe");
    b.choose("preset", |o| o.set_preset(1));
    assert_eq!(b.options().get_preset_name(), "");

    let dvd = rows.iter().position(|r| r.text == "PAL DVD 4:3").unwrap();
    b.choose("preset", |o| o.set_preset(dvd as i32));
    assert_eq!(b.options().get_preset(), dvd as i32);
    assert_eq!(b.options().get_container(), 5);
    let got = b.current();
    assert_eq!((got.size, got.short_side), (Some((720, 576)), None));
    assert_eq!(got.display, Some((4, 3)));
    b.app.shutdown();
}

const FIELD_MATCH: i32 = 2;

#[test]
fn filter_controls_set_the_options() {
    let b = bound();
    b.inputs().invoke_open(TRANSCODE);
    encoders(&b, true);
    assert!(!b.options().get_filters_open());
    assert_eq!(b.options().get_filters_count(), 0);
    assert_eq!(b.current().filters, Filters::default());

    b.choose("detelecine", |o| o.set_detelecine(FIELD_MATCH));
    b.choose("deblock", |o| o.set_deblock(1));
    b.choose("chroma-smooth", |o| o.set_chroma_smooth(3));
    b.choose("denoise", |o| o.set_denoise(2));
    b.choose("denoise-strength", |o| o.set_denoise_strength(2));
    b.choose("sharpen", |o| o.set_sharpen(2));
    b.choose("sharpen-strength", |o| o.set_sharpen_strength(0));
    b.choose("crop-left", |o| o.set_crop_left_text("2".into()));
    b.choose("crop-right", |o| o.set_crop_right_text("4".into()));
    b.choose("crop-top", |o| o.set_crop_top_text("6".into()));
    b.choose("crop-bottom", |o| o.set_crop_bottom_text("8".into()));
    b.choose("rotate", |o| o.set_rotate(3));
    b.choose("hflip", |o| o.set_hflip(true));
    b.choose("vflip", |o| o.set_vflip(true));
    b.choose("grayscale", |o| o.set_grayscale(true));
    b.choose("interlace", |o| o.set_interlace(2));
    assert_eq!(
        b.current().filters,
        Filters {
            detelecine: Some(Detelecine::FieldMatch),
            deinterlace: None,
            deblock: Some(Strength::Light),
            denoise: Some(Denoise {
                method: DenoiseMethod::Nlmeans,
                strength: Strength::Strong,
            }),
            chroma_smooth: Some(Strength::Strong),
            sharpen: Some(Sharpen {
                method: SharpenMethod::Cas,
                strength: Strength::Light,
            }),
            crop: Crop {
                left: 2,
                right: 4,
                top: 6,
                bottom: 8,
            },
            rotate: Rotate::ThreeQuarters,
            hflip: true,
            vflip: true,
            grayscale: true,
            interlace: Some(FieldOrder::Bottom),
        }
    );
    assert_eq!(b.options().get_filters_count(), 11);

    // The strength is remembered while the filter is off.
    b.choose("denoise", |o| o.set_denoise(0));
    assert_eq!(b.current().filters.denoise, None);
    b.choose("denoise", |o| o.set_denoise(1));
    assert_eq!(
        b.current().filters.denoise,
        Some(Denoise {
            method: DenoiseMethod::Hqdn3d,
            strength: Strength::Strong,
        })
    );
    b.choose("crop-left", |o| o.set_crop_left_text("".into()));
    b.choose("crop-right", |o| o.set_crop_right_text("x".into()));
    let crop = b.current().filters.crop;
    assert_eq!((crop.left, crop.right), (0, 4));
    b.app.shutdown();
}

#[test]
fn preset_shows_its_filters() {
    let b = bound();
    b.inputs().invoke_open(TRANSCODE);
    encoders(&b, true);
    let filters = Filters {
        detelecine: Some(Detelecine::FieldMatch),
        deinterlace: Some(Deinterlace {
            method: DeinterlaceMethod::Estdif,
            bob: true,
            combed_only: true,
            flagged_only: false,
        }),
        deblock: Some(Strength::Strong),
        denoise: Some(Denoise {
            method: DenoiseMethod::Hqdn3d,
            strength: Strength::Light,
        }),
        chroma_smooth: Some(Strength::Medium),
        sharpen: Some(Sharpen {
            method: SharpenMethod::Unsharp,
            strength: Strength::Strong,
        }),
        crop: Crop {
            left: 10,
            right: 12,
            top: 14,
            bottom: 16,
        },
        rotate: Rotate::Half,
        hflip: true,
        vflip: false,
        grayscale: true,
        interlace: Some(FieldOrder::Top),
    };
    let preset = TranscodeOptions {
        filters,
        ..TranscodeOptions::default()
    };
    b.event(ToolEvent::Presets(vec![("mine".into(), preset.clone())]));
    b.choose("preset", |o| o.set_preset(0));
    let o = b.options();
    assert!(o.get_deinterlace());
    assert_eq!(o.get_detelecine(), FIELD_MATCH);
    assert_eq!(
        (
            o.get_deint_method(),
            o.get_deint_rate(),
            o.get_deint_which()
        ),
        (3, 1, 2)
    );
    assert_eq!((o.get_deblock(), o.get_chroma_smooth()), (3, 2));
    assert_eq!((o.get_denoise(), o.get_denoise_strength()), (1, 0));
    assert_eq!((o.get_sharpen(), o.get_sharpen_strength()), (1, 2));
    assert_eq!(o.get_crop_left_text(), "10");
    assert_eq!(o.get_crop_right_text(), "12");
    assert_eq!(o.get_crop_top_text(), "14");
    assert_eq!(o.get_crop_bottom_text(), "16");
    assert_eq!(o.get_rotate(), 2);
    assert!(o.get_hflip() && !o.get_vflip() && o.get_grayscale());
    assert_eq!(o.get_interlace(), 1);
    assert_eq!(format!("{:?}", b.current()), format!("{preset:?}"));
    b.app.shutdown();
}

#[test]
fn deinterlace_checkbox_and_its_details_agree() {
    let b = bound();
    b.inputs().invoke_open(TRANSCODE);
    encoders(&b, true);
    b.add(&["/v/a.mp4"]);
    b.inspected(0, (720, 480), false);

    b.choose("deinterlace", |o| o.set_deinterlace(true));
    let got = b.current();
    assert!(got.deinterlace);
    assert_eq!(got.filters.deinterlace, None);
    assert_eq!(b.options().get_deint_rate(), 0);

    b.choose("deint-method", |o| o.set_deint_method(1));
    assert_eq!(
        b.current().filters.deinterlace,
        Some(Deinterlace {
            method: DeinterlaceMethod::Yadif,
            ..Deinterlace::default()
        })
    );
    b.choose("deint-which", |o| o.set_deint_which(1));
    let d = b.current().filters.deinterlace.unwrap();
    assert!(d.flagged_only && !d.combed_only);
    b.choose("deinterlace", |o| o.set_deinterlace(false));
    let got = b.current();
    assert!(!got.deinterlace);
    assert_eq!(got.filters.deinterlace, None);

    // At twice the source rate the plain checkbox sends one picture per field;
    // changing a detail must not undo that.
    b.choose("frame-rate", |o| o.set_frame_rate(7));
    b.choose("deinterlace", |o| o.set_deinterlace(true));
    assert_eq!(b.options().get_deint_rate(), 1);
    b.choose("deint-method", |o| o.set_deint_method(2));
    assert!(b.current().filters.deinterlace.unwrap().bob);
    b.app.shutdown();
}

#[test]
fn interlace_is_only_for_encoders_that_code_fields() {
    let b = bound();
    b.inputs().invoke_open(TRANSCODE);
    encoders(&b, true);
    assert!(b.options().get_has_interlace());
    b.choose("interlace", |o| o.set_interlace(1));
    assert_eq!(b.current().filters.interlace, Some(FieldOrder::Top));
    b.choose("encoder", |o| o.set_encoder(2));
    assert!(!b.options().get_has_interlace());
    assert_eq!(b.current().filters.interlace, None);
    assert_eq!(b.options().get_filters_count(), 0);
    b.choose("encoder", |o| o.set_encoder(1));
    assert_eq!(b.current().filters.interlace, Some(FieldOrder::Top));
    b.app.shutdown();
}

#[test]
fn turning_and_cropping_shape_a_preset_size() {
    let b = bound();
    b.inputs().invoke_open(TRANSCODE);
    b.add(&["/v/a.mp4"]);
    b.inspected(0, (1920, 1080), false);
    b.choose("size", |o| o.set_size(4));
    assert_eq!(b.current().size, Some((1280, 720)));
    b.choose("rotate", |o| o.set_rotate(1));
    assert_eq!(b.current().size, Some((720, 1280)));
    b.choose("rotate", |o| o.set_rotate(0));
    b.choose("crop-left", |o| o.set_crop_left_text("240".into()));
    b.choose("crop-right", |o| o.set_crop_right_text("240".into()));
    assert_eq!(b.current().size, Some((960, 720)));
    b.app.shutdown();
}
