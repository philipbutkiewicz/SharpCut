use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use ffmpeg_next as ff;
use sharpcut_media::export::Container;
use sharpcut_media::export::streams::{Beside, SourceStream, probe_metadata, probe_streams};
use sharpcut_media::export::{StreamType, chapters::Chapter};
use sharpcut_media::transcode::*;
use sharpcut_media::{MediaError, Rational, Timestamp};
use sharpcut_testmedia::{
    Cont, Facts, Kind, alpha_clip, assert_clean, assert_frames, ffmpeg_bin, generate,
    hevc_alpha_clip, inspect, spatial_clip, x264_or_skip, x265_or_skip,
};

fn target(encoder: &str) -> VideoTarget {
    VideoTarget {
        encoder: encoder.into(),
        size: None,
        fps: None,
        scaler: Scaler::Bicubic,
        speed: Speed::Fast,
        rate: RateControl::Quality(70),
        hdr: HdrMode::Keep,
        deinterlace: false,
        filters: Default::default(),
        auto_deinterlace: false,
        display: None,
        stretch: false,
    }
}

fn job(input: &Path, output: &Path, container: Container) -> TranscodeJob {
    TranscodeJob {
        inputs: vec![InputSpec {
            path: input.into(),
            range: None,
        }],
        output: output.into(),
        container,
        video: target("libx264"),
        audio: AudioTarget::Copy,
        subtitles: true,
        chapters: Vec::new(),
        threads: 4,
        tracks: None,
        extras: None,
        planned: None,
    }
}

fn ms(v: i64) -> Timestamp {
    Timestamp::new(v, Rational::new(1, 1000))
}

fn run(job: &TranscodeJob) -> TranscodeStats {
    transcode(job, &|_| {}, &|| false).expect("transcode")
}

fn ffmpeg(dir: &Path, args: &str) {
    run_ffmpeg(dir, None, args);
}

/// `input` comes first and may have spaces in its path, unlike `args`.
fn ffmpeg_on(dir: &Path, input: &Path, args: &str) {
    run_ffmpeg(dir, Some(input), args);
}

fn run_ffmpeg(dir: &Path, input: Option<&Path>, args: &str) {
    let out = Command::new(ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(input.iter().flat_map(|p| ["-i".as_ref(), p.as_os_str()]))
        .args(args.split_whitespace())
        .current_dir(dir)
        .output()
        .expect("run ffmpeg");
    assert!(
        out.status.success(),
        "{args}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn video(path: &Path) -> SourceStream {
    probe_streams(path)
        .unwrap()
        .into_iter()
        .find(|s| s.kind == StreamType::Video)
        .unwrap()
}

fn luma(path: &Path) -> (usize, usize, Vec<u8>) {
    let s = video(path);
    let (w, h) = (s.width as usize, s.height as usize);
    let out = Command::new(ffmpeg_bin())
        .args(["-loglevel", "error", "-noautorotate", "-i"])
        .arg(path)
        .args(["-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "gray", "-"])
        .output()
        .expect("run ffmpeg");
    assert_eq!(out.stdout.len(), w * h);
    (w, h, out.stdout)
}

/// Payload bytes and (pts, duration) in microseconds of every packet of one stream.
fn packets(path: &Path, medium: ff::media::Type) -> (u64, Vec<(i64, i64)>) {
    let mut input = ff::format::input(path).unwrap();
    let (index, tb) = {
        let s = input.streams().best(medium).unwrap();
        (s.index(), s.time_base())
    };
    let us = |v: i64| v * 1_000_000 * i64::from(tb.numerator()) / i64::from(tb.denominator());
    let mut bytes = 0;
    let mut times = Vec::new();
    for (s, p) in input.packets() {
        if s.index() == index {
            bytes += p.size() as u64;
            times.push((us(p.pts().unwrap()), us(p.duration())));
        }
    }
    (bytes, times)
}

fn relative(f: &Facts) -> Vec<i64> {
    let first = f.video_pts_us[0];
    f.video_pts_us.iter().map(|t| t - first).collect()
}

/// Every fixture's audio is 48 kHz.
fn audio_start(f: &Facts) -> i64 {
    f.audio_end_us.unwrap() - f.audio_samples as i64 * 1_000_000 / 48_000
}

struct Dir(tempfile::TempDir);

impl Dir {
    fn new() -> Dir {
        Dir(tempfile::tempdir().unwrap())
    }
    fn file(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }
    fn path(&self) -> &Path {
        self.0.path()
    }
}

#[test]
fn exact_range_has_exact_frame_count() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    for (kind, cont) in [
        (Kind::ClosedGop, Cont::Mp4),
        (Kind::OpenGopH264, Cont::Mkv),
        (Kind::BFrames, Cont::Ts),
    ] {
        let src = generate(kind, cont);
        let out = dir.file(&format!("{kind:?}.mp4"));
        let mut j = job(&src.path, &out, Container::Mp4);
        j.inputs[0].range = Some((ms(2500), ms(5000)));
        let stats = run(&j);
        assert_eq!(stats.frames, 75, "{kind:?}");
        let f = inspect(&out);
        assert_clean(&f);
        assert_frames(&f, 75..150);
        assert_eq!(f.video_pts_us[0], 0, "{kind:?}");
        let audio = audio_start(&f);
        assert!(audio.abs() <= 21_400, "{kind:?}: audio starts at {audio}");
        let end = f.audio_end_us.unwrap();
        assert!(
            (end - 2_500_000).abs() <= 45_000,
            "{kind:?}: audio end {end}"
        );
    }
}

#[test]
fn a_range_start_between_frames_begins_with_the_next_frame() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let src = generate(Kind::ClosedGop, Cont::Mp4);
    let out = dir.file("out.mkv");
    let mut j = job(&src.path, &out, Container::Mkv);
    j.inputs[0].range = Some((ms(1010), ms(1500)));
    j.audio = AudioTarget::Encode {
        codec: AudioCodec::Aac,
        kbps: 128,
        channels: None,
        sample_rate: None,
    };
    run(&j);
    let f = inspect(&out);
    assert_frames(&f, 31..45);
}

#[test]
fn vfr_timestamps_preserved_within_1ms() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let src = generate(Kind::Vfr, Cont::Mp4);
    let want = relative(&inspect(&src.path));
    for (container, name) in [(Container::Mp4, "a.mp4"), (Container::Mkv, "a.mkv")] {
        let out = dir.file(name);
        run(&job(&src.path, &out, container));
        let got = relative(&inspect(&out));
        assert_eq!(got.len(), want.len(), "{name}");
        for (a, b) in got.iter().zip(&want) {
            assert!((a - b).abs() <= 1000, "{name}: {a} vs {b}");
        }
    }
}

#[test]
fn ntsc_300_frames_stay_300() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let src = generate(Kind::Ntsc2997, Cont::Mp4);
    for fps in [None, Some(Rational::new(30000, 1001))] {
        let out = dir.file("out.mp4");
        let mut j = job(&src.path, &out, Container::Mp4);
        j.inputs[0].range = Some((ms(0), Timestamp::new(300 * 1001, Rational::new(1, 30000))));
        j.video.fps = fps;
        assert_eq!(run(&j).frames, 300, "{fps:?}");
        let f = inspect(&out);
        assert_frames(&f, 0..300);
        let last = *f.video_pts_us.last().unwrap();
        assert!((last - 299 * 1001 * 1_000_000 / 30000).abs() <= 1000);
    }
}

#[test]
fn a_set_frame_rate_gives_a_constant_one() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let src = generate(Kind::ClosedGop, Cont::Mp4);
    let out = dir.file("out.mp4");
    let mut j = job(&src.path, &out, Container::Mp4);
    j.video.fps = Some(Rational::new(15, 1));
    assert_eq!(run(&j).frames, 180);
    let f = inspect(&out);
    assert!(
        relative(&f)
            .windows(2)
            .all(|w| (w[1] - w[0] - 66_667).abs() <= 2)
    );
}

#[test]
fn rotated_90_source_is_upright_and_untagged() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    ffmpeg(
        dir.path(),
        "-f lavfi -i color=c=black:s=320x180:r=30:d=1,drawbox=x=0:y=0:w=40:h=40:color=white:t=fill \
         -c:v libx264 -pix_fmt yuv420p base.mp4",
    );
    ffmpeg(
        dir.path(),
        "-display_rotation 90 -i base.mp4 -c copy rotated.mp4",
    );
    let out = dir.file("out.mp4");
    run(&job(&dir.file("rotated.mp4"), &out, Container::Mp4));
    let s = video(&out);
    assert_eq!((s.width, s.height), (180, 320));
    assert_eq!(s.display.rotation, [1 << 16, 0, 0, 1 << 16]);
    let (w, h, y) = luma(&out);
    // Turned counter-clockwise, the top left corner lands bottom left.
    assert!(y[(h - 20) * w + 20] > 180, "bottom left");
    assert!(y[20 * w + 20] < 60, "top left");
    assert!(y[(h - 20) * w + w - 20] < 60, "bottom right");
}

#[test]
fn anamorphic_scaled_keeps_display_aspect() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    ffmpeg(
        dir.path(),
        "-f lavfi -i color=c=white:s=720x576:r=25:d=1,setsar=64/45 -c:v libx264 -pix_fmt yuv420p pal.mp4",
    );
    let out = dir.file("out.mp4");
    run(&job(&dir.file("pal.mp4"), &out, Container::Mp4));
    let s = video(&out);
    assert_eq!((s.width, s.height, s.display.sar), (720, 576, (64, 45)));

    let mut j = job(&dir.file("pal.mp4"), &out, Container::Mp4);
    j.video.size = Some((640, 640));
    run(&j);
    let s = video(&out);
    assert_eq!((s.width, s.height, s.display.sar), (640, 640, (1, 1)));
    let (w, _, y) = luma(&out);
    // 16:9 in a square box: rows 140..500.
    assert!(y[130 * w + 320] < 40 && y[510 * w + 320] < 40);
    assert!(y[150 * w + 4] > 200 && y[490 * w + 635] > 200);
}

#[test]
fn odd_sizes_are_padded_not_cropped() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    ffmpeg(
        dir.path(),
        "-f lavfi -i color=c=white:s=321x181:r=25:d=1,format=yuv444p -c:v libx264 odd.mp4",
    );
    let out = dir.file("out.mp4");
    run(&job(&dir.file("odd.mp4"), &out, Container::Mp4));
    let s = video(&out);
    assert_eq!((s.width, s.height), (322, 182));
    let (w, _, y) = luma(&out);
    assert!(y[180 * w + 320] > 200);
}

#[test]
fn resolution_change_mid_stream_does_not_fail() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let part = |size: &str, offset: u32, name: &str| {
        ffmpeg(
            dir.path(),
            &format!(
                "-f lavfi -i testsrc2=s={size}:r=30:d=2 -c:v libx264 -pix_fmt yuv420p \
                 -output_ts_offset {offset} {name}"
            ),
        );
        std::fs::read(dir.file(name)).unwrap()
    };
    let mut bytes = part("320x180", 0, "a.ts");
    bytes.extend(part("640x480", 2, "b.ts"));
    std::fs::write(dir.file("both.ts"), bytes).unwrap();
    let out = dir.file("out.mp4");
    let stats = run(&job(&dir.file("both.ts"), &out, Container::Mp4));
    assert_eq!(stats.frames, 120);
    let s = video(&out);
    assert_eq!((s.width, s.height), (320, 180));
    assert_eq!(inspect(&out).decode_errors, 0);
}

#[test]
fn hdr_keep_retains_tags_and_10bit() {
    if !x265_or_skip() {
        return;
    }
    let dir = Dir::new();
    let src = generate(Kind::Hdr10Hevc10, Cont::Mp4);
    let out = dir.file("out.mkv");
    let before = video(&src.path);
    for e in detect_encoders(true)
        .into_iter()
        .filter(|e| e.codec == VideoCodec::Hevc && e.ten_bit)
    {
        let mut j = job(&src.path, &out, Container::Mkv);
        j.video.encoder = e.name.clone();
        run(&j);
        let after = video(&out);
        assert_eq!(after.pix_fmt, "yuv420p10le", "{}", e.name);
        assert_eq!(after.display.color, before.display.color, "{}", e.name);
        let f = inspect(&out);
        let hdr = f.hdr.clone().expect("HDR side data");
        assert!(hdr.mastering_display, "{}", e.name);
        assert_eq!(hdr.content_light, Some((1000, 400)), "{}", e.name);
        assert!(after.hdr);
        assert_eq!(f.decode_errors, 0, "{}", e.name);
    }
}

#[test]
fn tonemap_output_is_bt709_or_unavailable() {
    if !x265_or_skip() || !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let src = generate(Kind::Hdr10Hevc10, Cont::Mp4);
    let out = dir.file("out.mp4");
    let mut j = job(&src.path, &out, Container::Mp4);
    j.video.hdr = HdrMode::ToneMap;
    let result = transcode(&j, &|_| {}, &|| false);
    if !can_tone_map() {
        assert!(matches!(result, Err(TranscodeError::ToneMapUnavailable)));
        assert!(!out.exists());
        return;
    }
    result.unwrap();
    let s = video(&out);
    // Limited range, BT.709 throughout.
    assert_eq!(s.display.color, [1, 1, 1, 1]);
    assert!(!s.hdr);
    assert_eq!(s.pix_fmt, "yuv420p");
    assert!(inspect(&out).hdr.is_none());
}

fn noisy(dir: &Dir) -> PathBuf {
    ffmpeg(
        dir.path(),
        "-f lavfi -i testsrc2=s=640x360:r=30:d=8,noise=alls=20:allf=t -c:v libx264 -preset ultrafast \
         -crf 12 -pix_fmt yuv420p noisy.mp4",
    );
    dir.file("noisy.mp4")
}

/// Held by the tests that count the statistics folders.
static STATS: Mutex<()> = Mutex::new(());

fn stats_dirs() -> usize {
    let prefix = format!("sharpcut-pass-{}-", std::process::id());
    std::fs::read_dir(std::env::temp_dir())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
        .count()
}

/// Not on Windows: a program another test starts meanwhile holds the encoder's files open, and
/// they stay.
fn assert_no_stats() {
    if !cfg!(windows) {
        assert_eq!(stats_dirs(), 0);
    }
}

#[test]
fn two_pass_hits_bitrate_within_10pct_and_removes_stats() {
    if !x264_or_skip() {
        return;
    }
    let _stats = STATS.lock().unwrap_or_else(|e| e.into_inner());
    let dir = Dir::new();
    let src = noisy(&dir);
    for encoder in detect_encoders(false).into_iter().filter(|e| e.two_pass) {
        let out = dir.file("out.mkv");
        let mut j = job(&src, &out, Container::Mkv);
        j.video.encoder = encoder.name.clone();
        j.video.rate = RateControl::Bitrate {
            kbps: 900,
            two_pass: true,
        };
        let seen = Mutex::new(Vec::new());
        transcode(&j, &|p| seen.lock().unwrap().push(p), &|| false)
            .unwrap_or_else(|e| panic!("{}: {e:?}", encoder.name));
        let kbps = packets(&out, ff::media::Type::Video).0 as f64 * 8.0 / 8.0 / 1000.0;
        assert!((kbps - 900.0).abs() < 90.0, "{}: {kbps} kbps", encoder.name);
        let seen = seen.into_inner().unwrap();
        assert!(seen.windows(2).all(|w| w[1] >= w[0]), "progress goes back");
        assert!(seen.iter().any(|p| *p > 0.2 && *p < 0.5), "first pass");
        assert!(seen.iter().any(|p| *p > 0.6 && *p < 1.0), "second pass");
        assert_eq!(*seen.last().unwrap(), 1.0);
    }
    assert_no_stats();
}

#[test]
fn cancel_mid_encode_returns_under_1s() {
    if !x264_or_skip() {
        return;
    }
    let _stats = STATS.lock().unwrap_or_else(|e| e.into_inner());
    let dir = Dir::new();
    let src = generate(Kind::Hd1080, Cont::Mp4);
    for two_pass in [false, true] {
        let out = dir.file("out.mp4");
        let mut j = job(&src.path, &out, Container::Mp4);
        j.video.speed = Speed::Slow;
        if two_pass {
            j.video.rate = RateControl::Bitrate {
                kbps: 4000,
                two_pass,
            };
        }
        let stop = AtomicBool::new(false);
        let at = Mutex::new(None);
        let result = transcode(
            &j,
            &|p| {
                if p > 0.2 && !stop.swap(true, Ordering::SeqCst) {
                    *at.lock().unwrap() = Some(Instant::now());
                }
            },
            &|| stop.load(Ordering::SeqCst),
        );
        let took = at.lock().unwrap().expect("cancel requested").elapsed();
        assert!(matches!(
            result,
            Err(TranscodeError::Media(MediaError::Cancelled))
        ));
        assert!(took.as_millis() < 1000, "{took:?}");
    }
    assert_no_stats();
}

#[test]
fn missing_encoder_names_it() {
    let dir = Dir::new();
    let src = generate(Kind::ClosedGop, Cont::Mp4);
    let out = dir.file("out.mp4");
    let mut j = job(&src.path, &out, Container::Mp4);
    j.video.encoder = "h264_nothing".into();
    match transcode(&j, &|_| {}, &|| false) {
        Err(TranscodeError::Encoder { name, .. }) => assert_eq!(name, "h264_nothing"),
        other => panic!("{other:?}"),
    }
    assert!(!out.exists());
}

/// When the tone is first heard, counted from the first picture.
fn sound_after_picture(path: &Path) -> i64 {
    let out = Command::new(ffmpeg_bin())
        .args(["-loglevel", "error", "-copyts", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-af", "aresample=async=1:first_pts=0"])
        .args(["-ac", "1", "-f", "s16le", "-"])
        .output()
        .expect("run ffmpeg");
    let at = out
        .stdout
        .as_chunks::<2>()
        .0
        .iter()
        .position(|s| i16::from_le_bytes(*s).unsigned_abs() > 1000)
        .expect("a tone");
    at as i64 * 1_000_000 / 48_000 - inspect(path).video_pts_us[0]
}

#[test]
fn av_start_offset_within_one_audio_frame() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let aac = AudioTarget::Encode {
        codec: AudioCodec::Aac,
        kbps: 128,
        channels: None,
        sample_rate: None,
    };
    for cont in [Cont::Mp4, Cont::Mkv, Cont::Ts] {
        let src = generate(Kind::AudioOffset, cont);
        let want = sound_after_picture(&src.path);
        for audio in [AudioTarget::Copy, aac.clone()] {
            for (container, name) in [(Container::Mp4, "o.mp4"), (Container::Mkv, "o.mkv")] {
                let out = dir.file(name);
                let mut j = job(&src.path, &out, container);
                j.audio = audio.clone();
                run(&j);
                let got = sound_after_picture(&out);
                assert!(
                    (got - want).abs() <= 21_400,
                    "{cont:?} {name} {audio:?}: {got} vs {want}"
                );
                assert_eq!(inspect(&out).decode_errors, 0);
            }
        }
    }
}

#[test]
fn every_audio_codec_encodes() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let src = generate(Kind::TwoAudio, Cont::Mkv);
    for (codec, name, channels, rate) in [
        (AudioCodec::Aac, "aac", None, None),
        (AudioCodec::Opus, "opus", Some(2), Some(44_100)),
        (AudioCodec::Mp3, "mp3", None, Some(32_000)),
        (AudioCodec::Ac3, "ac3", None, None),
        (AudioCodec::Flac, "flac", None, None),
    ] {
        let out = dir.file("out.mkv");
        let mut j = job(&src.path, &out, Container::Mkv);
        j.audio = AudioTarget::Encode {
            codec,
            kbps: 128,
            channels,
            sample_rate: rate,
        };
        run(&j);
        let audio: Vec<_> = probe_streams(&out)
            .unwrap()
            .into_iter()
            .filter(|s| s.kind == StreamType::Audio)
            .collect();
        assert_eq!(audio.len(), 2, "{name}");
        assert!(audio[0].codec.starts_with(name), "{}", audio[0].codec);
        assert_eq!(
            audio[0].channels,
            u32::from(channels.unwrap_or(1)),
            "{name}"
        );
        let end = inspect(&out).audio_end_us.unwrap();
        assert!((end - 12_000_000).abs() < 100_000, "{name}: {end}");
    }
}

#[test]
fn dropped_audio_is_left_out() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let src = generate(Kind::ClosedGop, Cont::Mp4);
    let out = dir.file("out.mp4");
    let mut j = job(&src.path, &out, Container::Mp4);
    j.audio = AudioTarget::Drop;
    run(&j);
    assert_eq!(probe_streams(&out).unwrap().len(), 1);
}

#[test]
fn subtitles_are_shifted_and_clipped_to_the_range() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let src = generate(Kind::SubtitleTrack, Cont::Mkv);
    let out = dir.file("out.mkv");
    let mut j = job(&src.path, &out, Container::Mkv);
    j.inputs[0].range = Some((ms(2000), ms(6000)));
    run(&j);
    let video = inspect(&out).video_pts_us[0];
    let (_, cues) = packets(&out, ff::media::Type::Subtitle);
    assert_eq!(cues.len(), 2, "{cues:?}");
    for ((start, len), want) in cues.iter().zip([0, 3_000_000]) {
        // Matroska moves every stream by the video's reorder delay.
        assert!((start - video - want).abs() <= 25_000, "{cues:?} {video}");
        assert!((len - 1_000_000).abs() <= 25_000, "{cues:?}");
    }
    j.subtitles = false;
    run(&j);
    assert!(
        probe_streams(&out)
            .unwrap()
            .iter()
            .all(|s| s.kind != StreamType::Subtitle)
    );
}

#[test]
fn whole_file_keeps_chapters_and_languages() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let src = generate(Kind::TwoAudio, Cont::Mkv);
    std::fs::write(
        dir.file("meta.txt"),
        ";FFMETADATA1\ntitle=Film\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=4000\ntitle=One\n\
         [CHAPTER]\nTIMEBASE=1/1000\nSTART=4000\nEND=12000\ntitle=Two\n",
    )
    .unwrap();
    ffmpeg_on(
        dir.path(),
        &src.path,
        "-i meta.txt -map 0 -map_metadata 1 -map_chapters 1 -c copy \
         -metadata:s:a:0 language=pol -metadata:s:a:1 language=jpn tagged.mkv",
    );
    let out = dir.file("out.mp4");
    run(&job(&dir.file("tagged.mkv"), &out, Container::Mp4));
    let f = inspect(&out);
    let titles: Vec<&str> = f.chapters.iter().map(|c| c.2.as_str()).collect();
    assert_eq!(titles, ["One", "Two"]);
    assert!((f.chapters[1].0 - 4_000_000).abs() <= 2000);
    let languages: Vec<String> = probe_streams(&out)
        .unwrap()
        .iter()
        .filter(|s| s.kind == StreamType::Audio)
        .flat_map(|s| s.metadata.iter())
        .filter(|(k, _)| k == "language")
        .map(|(_, v)| v.clone())
        .collect();
    assert_eq!(languages, ["pol", "jpn"]);
    let title = probe_metadata(&out).unwrap();
    assert!(
        title.contains(&("title".into(), "Film".into())),
        "{title:?}"
    );

    // A range has its own chapters, from the job.
    let mut j = job(&dir.file("tagged.mkv"), &out, Container::Mp4);
    j.inputs[0].range = Some((ms(1000), ms(3000)));
    j.chapters = vec![Chapter {
        start: ms(0),
        end: ms(2000),
        title: "Cut".into(),
    }];
    run(&j);
    let titles: Vec<String> = inspect(&out).chapters.into_iter().map(|c| c.2).collect();
    assert_eq!(titles, ["Cut"]);
    let tags = probe_metadata(&out).unwrap();
    assert!(tags.contains(&("title".into(), "Film".into())), "{tags:?}");
}

#[test]
fn only_the_listed_attachments_are_carried() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let src = generate(Kind::ClosedGop, Cont::Mkv);
    std::fs::write(dir.file("a.ttf"), [7u8; 300]).unwrap();
    std::fs::write(dir.file("b.ttf"), [8u8; 300]).unwrap();
    ffmpeg_on(
        dir.path(),
        &src.path,
        "-map 0 -c copy -attach a.ttf -attach b.ttf -metadata:s:t mimetype=font/ttf two.mkv",
    );
    let input = dir.file("two.mkv");
    let fonts: Vec<usize> = probe_streams(&input)
        .unwrap()
        .iter()
        .filter(|s| s.kind == StreamType::Attachment)
        .map(|s| s.index)
        .collect();
    assert_eq!(fonts.len(), 2);
    let out = dir.file("out.mkv");
    let carried = |extras: Option<Vec<usize>>| {
        let mut j = job(&input, &out, Container::Mkv);
        j.extras = extras;
        run(&j);
        probe_streams(&out)
            .unwrap()
            .iter()
            .filter(|s| s.kind == StreamType::Attachment)
            .count()
    };
    assert_eq!(carried(None), 2);
    assert_eq!(carried(Some(vec![fonts[1]])), 1);
    assert_eq!(carried(Some(Vec::new())), 0);
}

#[test]
fn a_codec_the_container_cannot_hold_is_refused() {
    let dir = Dir::new();
    let src = generate(Kind::ClosedGop, Cont::Mp4);
    let out = dir.file("out.webm");
    let j = job(&src.path, &out, Container::WebM);
    assert!(matches!(
        transcode(&j, &|_| {}, &|| false),
        Err(TranscodeError::Media(MediaError::Unsupported))
    ));
}

#[test]
fn interlaced_stays_interlaced_unless_deinterlaced() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let src = generate(Kind::Interlaced, Cont::Mkv);
    let order = |p: &Path| inspect(p).streams[0].field_order.clone();
    let out = dir.file("out.mkv");
    let mut j = job(&src.path, &out, Container::Mkv);
    run(&j);
    assert!(
        ["tt", "tb"].contains(&order(&out).as_str()),
        "{}",
        order(&out)
    );
    j.video.deinterlace = true;
    assert_eq!(run(&j).frames, 360);
    assert_eq!(order(&out), "progressive");
}

#[test]
fn every_encoder_returns_every_frame() {
    let dir = Dir::new();
    let src = generate(Kind::ClosedGop, Cont::Mp4);
    for e in detect_encoders(true) {
        // Matroska holds no GIF.
        let (out, container) = match e.codec {
            VideoCodec::Gif => (dir.file("out.gif"), Container::Gif),
            _ => (dir.file("out.mkv"), Container::Mkv),
        };
        let mut j = job(&src.path, &out, container);
        if container == Container::Gif {
            j.audio = AudioTarget::Drop;
        }
        // DNxHR starts at 256x120.
        if e.codec == VideoCodec::DnxHr {
            j.video.size = Some((320, 180));
        }
        j.video.encoder = e.name.clone();
        j.video.fps = None;
        match transcode(&j, &|_| {}, &|| false) {
            Ok(stats) => assert_eq!(stats.frames, 360, "{}", e.name),
            Err(err) => panic!("{}: {err:?}", e.name),
        }
        let f = inspect(&out);
        assert_eq!(f.video_pts_us.len(), 360, "{}", e.name);
        assert_eq!(f.decode_errors, 0, "{}", e.name);
    }
}

#[test]
fn flac_keeps_24_bits() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    for (codec, name) in [
        ("pcm_s24le", "pcm.mkv"),
        ("flac -sample_fmt s32", "flac.mkv"),
    ] {
        let src = dir.file(name);
        // A level below the 16-bit step: gone if the low bits are cut.
        ffmpeg(
            dir.0.path(),
            &format!(
                "-f lavfi -i color=s=160x90:r=30:d=1 -f lavfi -i aevalsrc=0.000012:s=48000:d=1 \
                 -c:v libx264 -c:a {codec} {name}"
            ),
        );
        let out = dir.file("out.mkv");
        let mut j = job(&src, &out, Container::Mkv);
        j.audio = AudioTarget::Encode {
            codec: AudioCodec::Flac,
            kbps: 0,
            channels: None,
            sample_rate: None,
        };
        run(&j);
        let got = Command::new(ffmpeg_bin())
            .args(["-v", "error", "-i"])
            .arg(&out)
            .args(["-map", "0:a:0", "-f", "s32le", "-"])
            .output()
            .unwrap()
            .stdout;
        let sample = i32::from_le_bytes(got[got.len() / 2 / 4 * 4..][..4].try_into().unwrap());
        assert!(sample > 0 && sample < 1 << 16, "{name}: {sample}");
    }
}

#[test]
fn a_clock_jumping_forward_is_refused() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let part = |offset: u32, name: &str| {
        ffmpeg(
            dir.path(),
            &format!(
                "-f lavfi -i testsrc2=s=320x180:r=30:d=2 -f lavfi -i sine=d=2 -c:v libx264 \
                 -pix_fmt yuv420p -c:a aac -output_ts_offset {offset} {name}"
            ),
        );
        std::fs::read(dir.file(name)).unwrap()
    };
    let mut bytes = part(0, "a.ts");
    bytes.extend(part(7200, "b.ts"));
    std::fs::write(dir.file("jump.ts"), bytes).unwrap();
    for audio in [
        AudioTarget::Copy,
        AudioTarget::Encode {
            codec: AudioCodec::Aac,
            kbps: 128,
            channels: None,
            sample_rate: None,
        },
    ] {
        let mut j = job(&dir.file("jump.ts"), &dir.file("out.mp4"), Container::Mp4);
        j.audio = audio;
        let got = transcode(&j, &|_| {}, &|| false);
        assert!(
            matches!(
                got,
                Err(TranscodeError::Media(MediaError::ClockRestart { input: 0 }))
            ),
            "{:?}",
            got.err()
        );
    }
}

/// libx265 refuses to open with more than 16 threads, ProRes and MJPEG with more than 64.
#[test]
fn many_processors_do_not_stop_a_software_encoder() {
    if !x264_or_skip() || !x265_or_skip() {
        return;
    }
    let d = Dir::new();
    let src = d.file("src.mkv");
    ffmpeg(
        d.path(),
        "-f lavfi -i testsrc2=size=320x180:rate=25 -t 1 -c:v libx264 src.mkv",
    );
    for threads in [22, 126, 254] {
        for (encoder, container) in [
            ("libx264", Container::Mp4),
            ("libx265", Container::Mp4),
            ("libsvtav1", Container::Mkv),
            ("libvpx-vp9", Container::Mkv),
            ("prores_ks", Container::Mov),
            ("mjpeg", Container::Mkv),
            ("mpeg4", Container::Mkv),
            ("ffv1", Container::Mkv),
        ] {
            let out = d.file(&format!("{encoder}-{threads}"));
            let mut job = job(&src, &out, container);
            job.video = target(encoder);
            job.threads = threads;
            let done = transcode(&job, &|_| {}, &|| false);
            assert!(done.is_ok(), "{encoder} with {threads}: {done:?}");
        }
    }
}

const GIF: &str = "-vf split[a][b];[a]palettegen[p];[b][p]paletteuse";

#[test]
fn what_a_stream_has_beside_its_picture_is_found() {
    let dir = tempfile::tempdir().unwrap();
    let clip = |name: &str, alpha: f32, args: &str| alpha_clip(&dir.path().join(name), alpha, args);
    let of = |path: &Path| video(path).beside;
    let alpha = |format: &str| Beside::Alpha(format.into());

    let spatial = spatial_clip(dir.path());
    assert_eq!(of(&spatial), Beside::Undecoded);
    for name in ["s.mkv", "s.ts", "s.mp4"] {
        let copy = dir.path().join(name);
        ffmpeg_on(dir.path(), &spatial, &format!("-c copy {name}"));
        assert_eq!(of(&copy), Beside::Undecoded, "{name}");
    }
    assert_eq!(of(&hevc_alpha_clip(dir.path())), Beside::Undecoded);
    for (codec, name) in [("libvpx", "8.webm"), ("libvpx-vp9", "9.mkv")] {
        let args = format!("-c:v {codec} -auto-alt-ref 0 -pix_fmt yuva420p");
        assert_eq!(of(&clip(name, 0.5, &args)), Beside::Undecoded, "{name}");
    }
    let prores = "-c:v prores_ks -profile:v 4 -pix_fmt";
    let deep = clip("a.mov", 0.5, &format!("{prores} yuva444p10le"));
    assert!(matches!(of(&deep), Beside::Alpha(_)));
    let raw = clip("r.mov", 0.5, "-c:v qtrle -pix_fmt argb");
    assert_eq!(of(&raw), alpha("argb"));
    assert_eq!(of(&clip("a.gif", 0.0, GIF)), alpha("bgra"));

    for (name, args) in [
        ("o.gif", GIF),
        ("o.webm", "-c:v libvpx-vp9 -pix_fmt yuv420p"),
        ("o.mov", &format!("{prores} yuv444p10le")),
        ("pal.mov", "-c:v png -pix_fmt pal8"),
        ("o.mp4", "-c:v mpeg4"),
    ] {
        assert_eq!(of(&clip(name, 1.0, args)), Beside::Nothing, "{name}");
    }
    if x265_or_skip() {
        let plain = clip("o265.mp4", 1.0, "-c:v libx265 -pix_fmt yuv420p");
        assert_eq!(of(&plain), Beside::Nothing);
    }
}

/// The mean alpha of the first picture, 0 to 255.
fn mean_alpha(path: &Path) -> u32 {
    let out = Command::new(ffmpeg_bin())
        .args(["-loglevel", "error", "-i"])
        .arg(path)
        .args(["-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgba", "-"])
        .output()
        .unwrap();
    let alpha: Vec<u32> = out.stdout.chunks(4).map(|p| p[3].into()).collect();
    alpha.iter().sum::<u32>() / alpha.len() as u32
}

/// `keeps_alpha` against what really comes out.
#[test]
fn alpha_is_kept_where_it_is_said_to_be() {
    let dir = tempfile::tempdir().unwrap();
    let clip = |name: &str, alpha: f32, args: &str| alpha_clip(&dir.path().join(name), alpha, args);
    let sources = [
        clip("a.mkv", 0.5, "-c:v ffv1 -pix_fmt yuva420p"),
        clip(
            "p.mov",
            0.5,
            "-c:v prores_ks -profile:v 4 -pix_fmt yuva444p10le",
        ),
        clip("q.mov", 0.5, "-c:v qtrle -pix_fmt argb"),
        clip("n.mov", 0.5, "-c:v png -pix_fmt rgba"),
        clip("g.gif", 0.0, GIF),
    ];
    let filters = |set: fn(&mut Filters)| {
        let mut f = Filters::default();
        set(&mut f);
        f
    };
    let deinterlace = |method, combed_only| Deinterlace {
        method,
        combed_only,
        ..Default::default()
    };
    let denoise = |method| Denoise {
        method,
        strength: Strength::Medium,
    };
    let sharpen = |method| Sharpen {
        method,
        strength: Strength::Medium,
    };
    let mut all = vec![
        Filters::default(),
        filters(|f| f.detelecine = Some(Detelecine::Pullup)),
        filters(|f| f.detelecine = Some(Detelecine::FieldMatch)),
        filters(|f| f.deblock = Some(Strength::Medium)),
        filters(|f| f.chroma_smooth = Some(Strength::Medium)),
        filters(|f| f.rotate = Rotate::Quarter),
        filters(|f| f.rotate = Rotate::Half),
        filters(|f| f.grayscale = true),
        filters(|f| f.crop.left = 16),
    ];
    let with = |set: &dyn Fn(&mut Filters)| {
        let mut f = Filters::default();
        set(&mut f);
        f
    };
    use DeinterlaceMethod::*;
    for method in [Yadif, Bwdif, W3fdif, Estdif] {
        all.push(with(&|f| f.deinterlace = Some(deinterlace(method, false))));
        all.push(with(&|f| f.deinterlace = Some(deinterlace(method, true))));
    }
    for method in [DenoiseMethod::Hqdn3d, DenoiseMethod::Nlmeans] {
        all.push(with(&|f| f.denoise = Some(denoise(method))));
    }
    for method in [SharpenMethod::Unsharp, SharpenMethod::Cas] {
        all.push(with(&|f| f.sharpen = Some(sharpen(method))));
    }
    let mut wrong = Vec::new();
    for source in &sources {
        let Beside::Alpha(format) = video(source).beside else {
            panic!("{source:?}");
        };
        for (encoder, container, rate) in [
            ("ffv1", Container::Mkv, RateControl::Quality(70)),
            ("gif", Container::Gif, RateControl::Quality(70)),
            ("prores_ks", Container::Mov, RateControl::Profile(4)),
        ] {
            let tried = match encoder {
                "ffv1" => &all[..],
                _ => &all[..1],
            };
            // GIF knows only all or nothing, and may take half for either.
            if encoder == "gif" && !source.ends_with("g.gif") {
                continue;
            }
            for f in tried {
                let output = dir.path().join(format!("out.{}", container.ext()));
                let mut j = job(source, &output, container);
                j.audio = AudioTarget::Drop;
                j.video = VideoTarget {
                    filters: f.clone(),
                    rate,
                    ..target(encoder)
                };
                run(&j);
                let kept = mean_alpha(&output) < 250;
                if kept != keeps_alpha(&j.video, &format) {
                    wrong.push(format!("{encoder} {kept} {source:?} {f:?}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));

    // Not even an encoder with alpha gets what is not decoded.
    let vp9 = "-c:v libvpx-vp9 -auto-alt-ref 0 -pix_fmt yuva420p";
    for source in [hevc_alpha_clip(dir.path()), clip("v.webm", 0.5, vp9)] {
        let output = dir.path().join("undecoded.mkv");
        let mut j = job(&source, &output, Container::Mkv);
        j.video = target("ffv1");
        run(&j);
        assert_eq!(mean_alpha(&output), 255, "{source:?}");
    }
}
