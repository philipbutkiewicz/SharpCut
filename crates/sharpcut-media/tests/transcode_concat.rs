use std::path::{Path, PathBuf};
use std::process::Command;

use sharpcut_media::export::chapters::Chapter;
use sharpcut_media::export::join::JoinTrack;
use sharpcut_media::export::streams::{SourceStream, probe_streams};
use sharpcut_media::export::{Container, StreamType};
use sharpcut_media::transcode::*;
use sharpcut_media::{MediaError, Rational, Timestamp};
use sharpcut_testmedia::{
    Cont, Facts, Kind, assert_clean, ffmpeg_bin, ffprobe_bin, generate, inspect, x264_or_skip,
    x265_or_skip,
};

struct Dir(tempfile::TempDir);

impl Dir {
    fn new() -> Dir {
        Dir(tempfile::tempdir().unwrap())
    }
    fn file(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }
}

fn ffmpeg(dir: &Dir, args: &[&str]) {
    let out = Command::new(ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .current_dir(dir.0.path())
        .output()
        .expect("run ffmpeg");
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A part: `video` is a lavfi picture, `audio` a lavfi sound with its length.
fn part(dir: &Dir, name: &str, video: &str, audio: Option<&str>) -> PathBuf {
    let mut args = vec!["-f", "lavfi", "-i", video];
    if let Some(a) = audio {
        args.extend(["-f", "lavfi", "-i", a, "-c:a", "aac"]);
    }
    args.extend(["-c:v", "libx264", "-pix_fmt", "yuv420p", name]);
    ffmpeg(dir, &args);
    dir.file(name)
}

fn white(size: &str, rate: &str, seconds: f64) -> String {
    format!("color=c=white:s={size}:r={rate}:d={seconds}")
}

fn tone(hz: u32, seconds: f64) -> String {
    format!("sine=f={hz}:r=48000:d={seconds},volume=4")
}

fn aac() -> AudioTarget {
    AudioTarget::Encode {
        codec: AudioCodec::Aac,
        kbps: 128,
        channels: None,
        sample_rate: None,
    }
}

fn job(inputs: &[&Path], output: &Path) -> TranscodeJob {
    TranscodeJob {
        inputs: inputs
            .iter()
            .map(|p| InputSpec {
                path: p.into(),
                range: None,
            })
            .collect(),
        output: output.into(),
        container: Container::Mp4,
        video: VideoTarget {
            encoder: "libx264".into(),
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
        },
        audio: aac(),
        subtitles: true,
        chapters: Vec::new(),
        threads: 4,
        tracks: None,
        extras: None,
        planned: None,
    }
}

fn run(job: &TranscodeJob) -> TranscodeStats {
    transcode(job, &|_| {}, &|| false).expect("transcode")
}

fn ms(v: i64) -> Timestamp {
    Timestamp::new(v, Rational::new(1, 1000))
}

fn streams(path: &Path, kind: StreamType) -> Vec<SourceStream> {
    probe_streams(path)
        .unwrap()
        .into_iter()
        .filter(|s| s.kind == kind)
        .collect()
}

/// Mono samples of one audio track, on the picture's clock.
fn samples(path: &Path, track: usize) -> Vec<i16> {
    let map = format!("0:a:{track}");
    let out = Command::new(ffmpeg_bin())
        .args(["-loglevel", "error", "-i"])
        .arg(path)
        .args(["-map", &map, "-af", "aresample=async=1:first_pts=0"])
        .args(["-ac", "1", "-ar", "48000", "-f", "s16le", "-"])
        .output()
        .expect("run ffmpeg");
    out.stdout
        .as_chunks::<2>()
        .0
        .iter()
        .map(|s| i16::from_le_bytes(*s))
        .collect()
}

fn span(s: &[i16], from: f64, to: f64) -> &[i16] {
    &s[(from * 48_000.0) as usize..((to * 48_000.0) as usize).min(s.len())]
}

fn peak(s: &[i16]) -> u16 {
    s.iter().map(|v| v.unsigned_abs()).max().unwrap_or(0)
}

fn hz(s: &[i16]) -> f64 {
    let crossings = s.windows(2).filter(|w| (w[0] < 0) != (w[1] < 0)).count();
    crossings as f64 * 24_000.0 / s.len() as f64
}

/// Every frame's luma.
fn frames(path: &Path, w: usize, h: usize) -> Vec<Vec<u8>> {
    let out = Command::new(ffmpeg_bin())
        .args(["-loglevel", "error", "-i"])
        .arg(path)
        .args([
            "-fps_mode",
            "passthrough",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "gray",
            "-",
        ])
        .output()
        .expect("run ffmpeg");
    out.stdout.chunks(w * h).map(<[u8]>::to_vec).collect()
}

fn audio_end(f: &Facts) -> i64 {
    f.audio_end_us.unwrap()
}

#[test]
fn mixed_resolution_letterboxes() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let a = part(&dir, "a.mp4", &white("320x180", "30", 1.0), None);
    let b = part(&dir, "b.mp4", &white("160x120", "30", 1.0), None);
    let out = dir.file("out.mp4");
    assert_eq!(run(&job(&[&a, &b], &out)).frames, 60);
    let v = &streams(&out, StreamType::Video)[0];
    assert_eq!((v.width, v.height, v.display.sar), (320, 180, (1, 1)));
    let y = frames(&out, 320, 180);
    let px = |n: usize, x: usize, row: usize| y[n][row * 320 + x];
    assert!(px(10, 4, 4) > 200);
    // 4:3 in 16:9: bars 40 wide.
    for (x, row) in [(4, 4), (315, 4), (4, 175), (315, 175)] {
        assert!(px(45, x, row) < 40, "{x},{row}: {}", px(45, x, row));
    }
    assert!(px(45, 160, 90) > 200 && px(45, 46, 4) > 200);
}

#[test]
fn missing_audio_becomes_silence_of_video_length() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let a = part(
        &dir,
        "a.mp4",
        &white("160x90", "30", 2.0),
        Some(&tone(440, 2.0)),
    );
    let b = part(&dir, "b.mp4", &white("160x90", "30", 2.0), None);
    let out = dir.file("out.mp4");
    for inputs in [[&a, &b], [&b, &a]] {
        let mut j = job(&[inputs[0], inputs[1]], &out);
        // The first input's tracks are the default.
        if inputs[0] == &b {
            j.tracks = Some(vec![JoinTrack {
                kind: StreamType::Audio,
                sources: vec![None, Some(1)],
                tags_from: None,
            }]);
        }
        run(&j);
        let f = inspect(&out);
        assert_eq!(f.decode_errors, 0);
        assert!(
            (audio_end(&f) - 4_000_000).abs() <= 25_000,
            "{}",
            audio_end(&f)
        );
        let s = samples(&out, 0);
        let (loud, quiet) = if inputs[0] == &a {
            (0.0, 2.0)
        } else {
            (2.0, 0.0)
        };
        assert!(peak(span(&s, loud + 0.1, loud + 1.9)) > 4000);
        assert!(peak(span(&s, quiet + 0.1, quiet + 1.9)) < 100);
    }
}

#[test]
fn explicit_tracks_map_streams_across_inputs() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let two = |name: &str, first: u32, second: u32| {
        ffmpeg(
            &dir,
            &[
                "-f",
                "lavfi",
                "-i",
                &white("160x90", "30", 2.0),
                "-f",
                "lavfi",
                "-i",
                &tone(first, 2.0),
                "-f",
                "lavfi",
                "-i",
                &tone(second, 2.0),
                "-map",
                "0",
                "-map",
                "1",
                "-map",
                "2",
                "-c:v",
                "libx264",
                "-c:a",
                "aac",
                name,
            ],
        );
        dir.file(name)
    };
    let a = two("a.mkv", 400, 1000);
    let b = two("b.mkv", 1600, 2500);
    let out = dir.file("out.mp4");
    let track = |sources: [Option<usize>; 2]| JoinTrack {
        kind: StreamType::Audio,
        sources: sources.to_vec(),
        tags_from: None,
    };
    let mut j = job(&[&a, &b], &out);
    j.tracks = Some(vec![track([Some(2), Some(1)]), track([None, Some(2)])]);
    run(&j);
    assert_eq!(streams(&out, StreamType::Audio).len(), 2);
    let (first, second) = (samples(&out, 0), samples(&out, 1));
    for (s, from, want) in [
        (&first, 0.0, 1000.0),
        (&first, 2.0, 1600.0),
        (&second, 2.0, 2500.0),
    ] {
        let got = hz(span(s, from + 0.2, from + 1.8));
        assert!((got - want).abs() < want * 0.03, "{got} vs {want}");
    }
    assert!(peak(span(&second, 0.1, 1.9)) < 100);

    // By position: the unlisted second track of a later input is ignored.
    let one = part(
        &dir,
        "one.mkv",
        &white("160x90", "30", 2.0),
        Some(&tone(700, 2.0)),
    );
    run(&job(&[&one, &b], &out));
    assert_eq!(streams(&out, StreamType::Audio).len(), 1);
    let got = hz(span(&samples(&out, 0), 2.2, 3.8));
    assert!((got - 1600.0).abs() < 50.0, "{got}");

    j.tracks = Some(vec![track([Some(0), Some(1)])]);
    assert!(matches!(
        transcode(&j, &|_| {}, &|| false),
        Err(TranscodeError::Media(MediaError::Unsupported))
    ));
}

#[test]
fn thirty_parts_drift_under_one_audio_frame() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    // A flash and a beep at frame 15; audio runs past the picture.
    let a = part(
        &dir,
        "a.mp4",
        "color=c=black:s=160x90:r=30000/1001:d=1.001,\
         drawbox=color=white:t=fill:enable='eq(n,15)'",
        Some("aevalsrc='if(between(t,0.5005,0.53),sin(2*PI*1000*t),0)':s=48000:d=1.04"),
    );
    let out = dir.file("out.mp4");
    for audio in [aac(), AudioTarget::Copy] {
        let mut j = job(&[a.as_path(); 30], &out);
        j.audio = audio.clone();
        assert_eq!(run(&j).frames, 900);
        let pts = inspect(&out).video_pts_us;
        let flashes: Vec<i64> = frames(&out, 160, 90)
            .iter()
            .zip(&pts)
            .filter(|(y, _)| y[45 * 160 + 80] > 128)
            .map(|(_, t)| t - pts[0])
            .collect();
        assert_eq!(flashes.len(), 30, "{audio:?}");
        let s = samples(&out, 0);
        let mut beeps = Vec::new();
        let mut at = 0;
        while at < s.len() {
            if s[at].unsigned_abs() > 1000 {
                beeps.push(at as i64 * 1_000_000 / 48_000);
                at += 24_000;
            }
            at += 1;
        }
        assert_eq!(beeps.len(), 30, "{audio:?}");
        for (n, (f, b)) in flashes.iter().zip(&beeps).enumerate() {
            assert!((f - b).abs() <= 21_400, "{audio:?} part {n}: {f} vs {b}");
        }
    }
}

#[test]
fn mixed_frame_rates_become_cfr_with_expected_count() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let a = part(&dir, "a.mp4", &white("160x90", "30", 2.0), None);
    let b = part(&dir, "b.mkv", &white("160x90", "25", 2.0), None);
    let c = part(&dir, "c.mp4", &white("160x90", "60", 1.0), None);
    let out = dir.file("out.mp4");
    let mut j = job(&[&a, &b, &c], &out);
    j.video.fps = Some(Rational::new(30, 1));
    assert_eq!(run(&j).frames, 150);
    let f = inspect(&out);
    assert_eq!(f.video_pts_us.len(), 150);
    assert!(
        f.video_pts_us
            .windows(2)
            .all(|w| (w[1] - w[0] - 33_333).abs() <= 2)
    );

    // Without one, source timing is kept.
    j.video.fps = None;
    assert_eq!(run(&j).frames, 170);
    let f = inspect(&out);
    let last = *f.video_pts_us.last().unwrap();
    assert!(
        (last - f.video_pts_us[0] - 4_983_333).abs() <= 1000,
        "{last}"
    );
}

#[test]
fn short_audio_and_long_audio_parts_do_not_shift_the_next() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let video = white("160x90", "30", 2.0);
    let short = part(&dir, "a.mp4", &video, Some(&tone(440, 1.0)));
    let long = part(&dir, "b.mp4", &video, Some(&tone(440, 3.0)));
    let beep = part(
        &dir,
        "c.mp4",
        &video,
        Some("aevalsrc='if(between(t,0.5,0.6),sin(2*PI*1000*t),0)':s=48000:d=2"),
    );
    let out = dir.file("out.mp4");
    run(&job(&[&short, &long, &beep], &out));
    let f = inspect(&out);
    assert!((audio_end(&f) - 6_000_000).abs() <= 25_000);
    let s = samples(&out, 0);
    assert!(peak(span(&s, 1.1, 1.9)) < 100, "after the short part");
    assert!(peak(span(&s, 2.1, 3.9)) > 4000);
    assert!(peak(span(&s, 4.05, 4.45)) < 100, "the long part is trimmed");
    let onset = span(&s, 4.05, 5.0)
        .iter()
        .position(|v| v.unsigned_abs() > 1000)
        .unwrap();
    let at = 4.05 + onset as f64 / 48_000.0;
    assert!((at - 4.5).abs() < 0.0214, "{at}");
}

#[test]
fn chapters_at_join_times() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let a = part(
        &dir,
        "a.mp4",
        &white("160x90", "30", 2.0),
        Some(&tone(440, 2.3)),
    );
    let b = part(&dir, "b.mp4", &white("160x90", "25", 1.0), None);
    let out = dir.file("out.mp4");
    for fps in [None, Some(Rational::new(30, 1))] {
        let mut j = job(&[&a, &b, &a], &out);
        j.video.fps = fps;
        // Empty chapters, one per input: titles to be timed at the joins.
        j.chapters = ["a", "b", "c"]
            .map(|t| Chapter {
                start: ms(0),
                end: ms(0),
                title: t.into(),
            })
            .to_vec();
        run(&j);
        let got = inspect(&out).chapters;
        for (c, (start, end, title)) in got.iter().zip([
            (0, 2_000_000, "a"),
            (2_000_000, 3_000_000, "b"),
            (3_000_000, 5_000_000, "c"),
        ]) {
            assert_eq!(c.2, title);
            assert!((c.0 - start).abs() <= 2000, "{got:?}");
            assert!((c.1 - end).abs() <= 2000, "{got:?}");
        }
        assert_eq!(got.len(), 3);
    }
    let mut j = job(&[&a, &b], &out);
    j.chapters = [(0, 500, "x"), (500, 1500, "y")]
        .map(|(a, b, t)| Chapter {
            start: ms(a),
            end: ms(b),
            title: t.into(),
        })
        .to_vec();
    run(&j);
    let got = inspect(&out).chapters;
    assert_eq!(got.len(), 2);
    assert!(
        (got[1].0 - 500_000).abs() <= 2000 && got[1].2 == "y",
        "{got:?}"
    );
}

#[test]
fn copy_audio_with_different_rates_is_an_error() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let video = white("160x90", "30", 2.0);
    let a = part(&dir, "a.mp4", &video, Some(&tone(440, 2.0)));
    let b = part(&dir, "b.mp4", &video, Some("sine=r=44100:d=2"));
    let silent = part(&dir, "c.mp4", &video, None);
    let out = dir.file("out.mp4");
    for other in [&b, &silent] {
        let mut j = job(&[&a, other], &out);
        j.audio = AudioTarget::Copy;
        assert!(matches!(
            transcode(&j, &|_| {}, &|| false),
            Err(TranscodeError::Media(MediaError::Unsupported))
        ));
        assert!(!out.exists());
    }
    let mut j = job(&[&a, &a], &out);
    j.audio = AudioTarget::Copy;
    run(&j);
    let f = inspect(&out);
    assert_eq!(f.decode_errors, 0);
    assert!(
        (audio_end(&f) - 4_000_000).abs() <= 25_000,
        "{}",
        audio_end(&f)
    );

    // Encoded, the rate comes from the first.
    run(&job(&[&a, &b], &out));
    assert_eq!(streams(&out, StreamType::Audio)[0].sample_rate, 48_000);
    assert!((audio_end(&inspect(&out)) - 4_000_000).abs() <= 25_000);
}

#[test]
fn ranged_inputs_are_exact() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let a = generate(Kind::ClosedGop, Cont::Mp4);
    let b = generate(Kind::OpenGopH264, Cont::Mkv);
    let out = dir.file("out.mp4");
    for audio in [aac(), AudioTarget::Copy] {
        // Copy needs one set of parameters: the same file twice.
        let second = if audio == AudioTarget::Copy { &a } else { &b };
        let mut j = job(&[&a.path, &second.path], &out);
        j.audio = audio.clone();
        j.inputs[0].range = Some((ms(2500), ms(5000)));
        j.inputs[1].range = Some((ms(7000), ms(8000)));
        assert_eq!(run(&j).frames, 105, "{audio:?}");
        let f = inspect(&out);
        assert_clean(&f);
        let want: Vec<Option<u32>> = (75..150).chain(210..240).map(Some).collect();
        assert_eq!(f.frame_counters, want, "{audio:?}");
        let end = audio_end(&f);
        assert!((end - 3_500_000).abs() <= 45_000, "{audio:?}: {end}");
    }
}

#[test]
fn subtitles_follow_their_part_and_missing_ones_stay_empty() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let srt = "1\n00:00:00,500 --> 00:00:01,000\none\n\n2\n00:00:01,500 --> 00:00:03,000\ntwo\n\n";
    std::fs::write(dir.file("s.srt"), srt).unwrap();
    let plain = part(&dir, "p.mkv", &white("160x90", "30", 2.0), None);
    ffmpeg(
        &dir,
        &[
            "-i", "p.mkv", "-i", "s.srt", "-map", "0", "-map", "1", "-c", "copy", "s.mkv",
        ],
    );
    // The long cue is cut where the picture ends.
    let with = dir.file("s.mkv");
    let out = dir.file("out.mkv");
    let mut j = job(&[&with, &plain, &with], &out);
    j.container = Container::Mkv;
    run(&j);
    let video = inspect(&out).video_pts_us[0];
    let probe = Command::new(ffprobe_bin())
        .args(["-v", "error", "-select_streams", "s", "-show_entries"])
        .args(["packet=pts_time,duration_time", "-of", "csv=p=0"])
        .arg(&out)
        .output()
        .expect("run ffprobe");
    let cues: Vec<(i64, i64)> = String::from_utf8(probe.stdout)
        .unwrap()
        .lines()
        .map(|l| {
            let mut v = l
                .split(',')
                .map(|v| (v.parse::<f64>().unwrap() * 1e6) as i64);
            (v.next().unwrap() - video, v.next().unwrap())
        })
        .collect();
    let want = [
        (500_000, 500_000),
        (1_500_000, 500_000),
        (4_500_000, 500_000),
        (5_500_000, 500_000),
    ];
    assert_eq!(cues.len(), want.len(), "{cues:?}");
    for (got, want) in cues.iter().zip(want) {
        assert!((got.0 - want.0).abs() <= 25_000, "{cues:?}");
        assert!((got.1 - want.1).abs() <= 25_000, "{cues:?}");
    }
}

#[test]
fn mixed_hdr_and_sdr_convert_or_refuse() {
    if !x265_or_skip() || !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let hdr = generate(Kind::Hdr10Hevc10, Cont::Mp4);
    let sdr = generate(Kind::ClosedGop, Cont::Mp4);
    let out = dir.file("out.mkv");
    for (mode, first_hdr) in [
        (HdrMode::Keep, true),
        (HdrMode::Keep, false),
        (HdrMode::ToneMap, true),
        (HdrMode::ToneMap, false),
    ] {
        let mut inputs = [hdr.path.as_path(), sdr.path.as_path()];
        if !first_hdr {
            inputs.reverse();
        }
        let mut j = job(&inputs, &out);
        j.container = Container::Mkv;
        j.video.encoder = "libx265".into();
        j.video.hdr = mode;
        for i in &mut j.inputs {
            i.range = Some((ms(0), ms(1000)));
        }
        let _ = std::fs::remove_file(&out);
        let result = transcode(&j, &|_| {}, &|| false);
        if !can_tone_map() {
            assert!(matches!(result, Err(TranscodeError::ToneMapUnavailable)));
            assert!(!out.exists());
            continue;
        }
        result.unwrap_or_else(|e| panic!("{mode:?} {first_hdr}: {e:?}"));
        let v = &streams(&out, StreamType::Video)[0];
        if mode == HdrMode::Keep {
            assert!(v.hdr, "{first_hdr}");
            assert_eq!(v.pix_fmt, "yuv420p10le");
            let want = streams(&hdr.path, StreamType::Video)[0].display.color;
            assert_eq!(v.display.color, want, "PQ, BT.2020");
        } else {
            assert!(!v.hdr, "{first_hdr}");
            // An SDR first input keeps its own, possibly unsaid, tags.
            let sdr_tags = streams(&sdr.path, StreamType::Video)[0].display.color;
            let want = if first_hdr { 1 } else { sdr_tags[1] };
            assert_eq!(v.display.color[1], want, "{first_hdr}");
        }
        assert_eq!(inspect(&out).decode_errors, 0);
    }
}

#[test]
fn cancel_between_parts_stops() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let a = generate(Kind::ClosedGop, Cont::Mp4);
    let out = dir.file("out.mp4");
    let j = job(&[&a.path, &a.path], &out);
    let stop = std::sync::atomic::AtomicBool::new(false);
    let seen = std::sync::Mutex::new(0.0f32);
    let result = transcode(
        &j,
        &|p| {
            let mut seen = seen.lock().unwrap();
            assert!(p >= *seen, "progress goes back");
            *seen = p;
            if p > 0.6 {
                stop.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        },
        &|| stop.load(std::sync::atomic::Ordering::SeqCst),
    );
    assert!(matches!(
        result,
        Err(TranscodeError::Media(MediaError::Cancelled))
    ));
}

#[test]
fn two_pass_covers_every_part() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let a = part(
        &dir,
        "a.mp4",
        &white("160x90", "30", 1.0),
        Some(&tone(440, 1.0)),
    );
    let b = part(&dir, "b.mp4", &white("320x180", "25", 1.0), None);
    let out = dir.file("out.mp4");
    let mut j = job(&[&a, &b], &out);
    j.video.fps = Some(Rational::new(30, 1));
    j.video.rate = RateControl::Bitrate {
        kbps: 500,
        two_pass: true,
    };
    assert_eq!(run(&j).frames, 60);
    assert_eq!(inspect(&out).decode_errors, 0);
}

#[test]
fn two_pass_survives_a_child_process_started_mid_pass() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let a = part(&dir, "a.mp4", &white("160x90", "30", 1.0), None);
    let out = dir.file("out.mp4");
    let mut j = job(&[&a], &out);
    j.video.rate = RateControl::Bitrate {
        kbps: 500,
        two_pass: true,
    };
    // Lives until its stdin closes, holding whatever it inherited.
    let child = std::sync::Mutex::new(None);
    let spawn = |p: f32| {
        let mut child = child.lock().unwrap();
        if child.is_none() && p > 0.05 && p < 0.4 {
            let spawned = Command::new(ffmpeg_bin())
                .args(["-loglevel", "quiet", "-i", "pipe:0", "-f", "null", "-"])
                .stdin(std::process::Stdio::piped())
                .spawn();
            *child = Some(spawned.expect("run ffmpeg"));
        }
    };
    let result = transcode(&j, &spawn, &|| false);
    let mut child = child.into_inner().unwrap().expect("spawned in pass one");
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(result.expect("transcode").frames, 30);
}

#[test]
fn a_ranged_join_keeps_the_first_files_tags() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let a = part(&dir, "a.mkv", &white("160x90", "30", 2.0), None);
    let tagged = dir.file("t.mkv");
    ffmpeg(
        &dir,
        &[
            "-i",
            "a.mkv",
            "-c",
            "copy",
            "-metadata",
            "title=Film",
            "t.mkv",
        ],
    );
    let out = dir.file("out.mp4");
    let mut j = job(&[&tagged, &a], &out);
    j.inputs[0].range = Some((ms(0), ms(1000)));
    j.inputs[1].range = Some((ms(0), ms(1000)));
    run(&j);
    let tags = sharpcut_media::export::streams::probe_metadata(&out).unwrap();
    assert!(tags.contains(&("title".into(), "Film".into())), "{tags:?}");
}

#[test]
fn tone_mapped_h264_join_is_8bit_even_after_a_10bit_sdr_input() {
    if !x265_or_skip() || !x264_or_skip() || !can_tone_map() {
        return;
    }
    let dir = Dir::new();
    let hdr = generate(Kind::Hdr10Hevc10, Cont::Mp4);
    let args = "-f lavfi -i testsrc2=s=640x360:r=30:d=1 -c:v libx264 -preset ultrafast \
                -pix_fmt yuv420p10le deep.mp4";
    ffmpeg(&dir, &args.split_whitespace().collect::<Vec<_>>());
    let deep = dir.file("deep.mp4");
    let out = dir.file("out.mkv");
    let mut j = job(&[deep.as_path(), hdr.path.as_path()], &out);
    j.container = Container::Mkv;
    j.video.encoder = "libx264".into();
    j.video.hdr = HdrMode::ToneMap;
    j.audio = AudioTarget::Drop;
    for i in &mut j.inputs {
        i.range = Some((ms(0), ms(500)));
    }
    transcode(&j, &|_| {}, &|| false).unwrap();
    assert_eq!(streams(&out, StreamType::Video)[0].pix_fmt, "yuv420p");
}
