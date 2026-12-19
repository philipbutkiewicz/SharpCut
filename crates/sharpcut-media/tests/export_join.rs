use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

use ffmpeg_next as ff;
use sharpcut_media::export::join::{JoinJob, JoinTrack, join, silence_encoder};
use sharpcut_media::export::{Container, StreamType};
use sharpcut_media::{CodecParameters, MediaError};
use sharpcut_testmedia::{
    Cont, Fixture, Kind, encoder_available, ffmpeg_bin, generate, inspect, x264_or_skip,
};
use tempfile::TempDir;

struct Rig {
    dir: TempDir,
    video: Fixture,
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

    /// 2 s of counter video (stream 0) and one sine per audio entry: frequency and encoder options.
    fn clip(&self, name: &str, audio: &[(u32, &[&str])]) -> PathBuf {
        let out = self.path(name);
        let mut a: Vec<String> = ["-i", s(&self.video.path)].map(String::from).into();
        for (freq, _) in audio {
            a.extend(["-f", "lavfi", "-i"].map(String::from));
            a.push(format!(
                "sine=frequency={freq}:sample_rate=48000:duration=2"
            ));
        }
        a.extend(["-map", "0:v:0", "-c:v", "copy", "-frames:v", "60"].map(String::from));
        for (i, (_, opts)) in audio.iter().enumerate() {
            a.extend(["-map".into(), format!("{}:a", i + 1)]);
            for pair in opts.chunks(2) {
                a.extend([format!("{}:a:{i}", pair[0]), pair[1].to_string()]);
            }
        }
        a.push(s(&out).into());
        ffmpeg(&a.iter().map(String::as_str).collect::<Vec<_>>());
        out
    }
}

const AAC: &[&str] = &["-c", "aac"];

fn audio(sources: &[Option<usize>]) -> JoinTrack {
    JoinTrack {
        kind: StreamType::Audio,
        sources: sources.to_vec(),
        tags_from: None,
    }
}

fn job(inputs: &[PathBuf], output: PathBuf, tracks: Vec<JoinTrack>) -> JoinJob {
    let container = match output.extension().unwrap().to_str().unwrap() {
        "mkv" => Container::Mkv,
        "ts" => Container::MpegTs,
        _ => Container::Mp4,
    };
    JoinJob {
        inputs: inputs.to_vec(),
        output,
        container,
        tracks,
        chapters: Vec::new(),
    }
}

fn run(job: &JoinJob) {
    join(job, &|_| {}, &|| false).expect("join");
}

struct Pkt {
    stream: usize,
    /// Seconds.
    pts: f64,
    hash: u64,
}

fn packets(path: &Path) -> Vec<Pkt> {
    ff::init().unwrap();
    let mut ctx = ff::format::input(path).unwrap();
    let tbs: Vec<f64> = ctx.streams().map(|s| f64::from(s.time_base())).collect();
    ctx.packets()
        .map(|(s, p)| {
            let mut h = DefaultHasher::new();
            p.data().unwrap_or_default().hash(&mut h);
            Pkt {
                stream: s.index(),
                pts: p.pts().or(p.dts()).unwrap_or(0) as f64 * tbs[s.index()],
                hash: h.finish(),
            }
        })
        .collect()
}

fn stream(path: &Path, index: usize) -> Vec<Pkt> {
    packets(path)
        .into_iter()
        .filter(|p| p.stream == index)
        .collect()
}

/// Mono f32 at 48 kHz; panics when the decoder complains.
fn pcm(path: &Path, track: usize) -> Vec<f32> {
    let out = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-xerror", "-i", s(path), "-map"])
        .arg(format!("0:a:{track}"))
        .args(["-ac", "1", "-ar", "48000", "-f", "f32le", "-"])
        .output()
        .expect("run ffmpeg");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && err.is_empty(), "{path:?}: {err}");
    let (chunks, _) = out.stdout.as_chunks::<4>();
    chunks.iter().map(|c| f32::from_le_bytes(*c)).collect()
}

fn window(samples: &[f32], from: f64, to: f64) -> &[f32] {
    let at = |t: f64| ((t * 48000.0) as usize).min(samples.len());
    &samples[at(from)..at(to)]
}

fn peak(samples: &[f32]) -> f32 {
    assert!(!samples.is_empty());
    samples.iter().fold(0.0, |m, v| m.max(v.abs()))
}

fn frequency(samples: &[f32]) -> f64 {
    let rising = samples.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0);
    rising.count() as f64 * 48000.0 / samples.len() as f64
}

/// Every decoder is clean, 30 fps video is whole and audio is as long as it.
fn check_av(path: &Path, parts: u32) {
    let f = inspect(path);
    assert_eq!(f.decode_errors, 0, "{path:?}");
    assert_eq!(f.dts_errors, 0, "{path:?}");
    assert_eq!(f.frame_counters.len() as u32, parts * 60);
    let want: Vec<_> = (0..parts).flat_map(|_| 0..60).map(Some).collect();
    assert_eq!(f.frame_counters, want);
    let video = f.video_end_us.unwrap() - f.video_pts_us[0];
    assert!((video - parts as i64 * 2_000_000).abs() < 40_000, "{video}");
    let diff = f.audio_end_us.unwrap() - f.video_end_us.unwrap();
    assert!(diff.abs() < 50_000, "{path:?}: audio ends {diff} us off");
}

#[test]
fn source_packets_are_unchanged() {
    let Some(rig) = Rig::new() else { return };
    let inputs = [
        rig.clip("a.mp4", &[(440, AAC)]),
        rig.clip("b.mp4", &[(880, AAC)]),
    ];
    let out = rig.path("out.mp4");
    run(&job(&inputs, out.clone(), vec![audio(&[Some(1), Some(1)])]));

    let hashes = |p: &[Pkt]| p.iter().map(|p| p.hash).collect::<Vec<_>>();
    let video: Vec<u64> = inputs.iter().flat_map(|i| hashes(&stream(i, 0))).collect();
    assert_eq!(hashes(&stream(&out, 0)), video);

    let got = hashes(&stream(&out, 1));
    let mut at = 0;
    for input in &inputs {
        let src = hashes(&stream(input, 1));
        // At most a packet of priming and one past the video end are left out.
        let start = (0..2)
            .find(|&k| got.get(at) == Some(&src[k]))
            .expect("part starts");
        let n = src[start..]
            .iter()
            .zip(&got[at..])
            .take_while(|(a, b)| a == b)
            .count();
        assert!(start + n >= src.len() - 2, "{start} + {n} of {}", src.len());
        at += n;
    }
    assert_eq!(at, got.len(), "only source packets");
    check_av(&out, 2);
}

#[test]
fn missing_audio_is_silence_of_video_length() {
    let Some(rig) = Rig::new() else { return };
    let cases: [(&str, &str); 10] = [
        ("aac", "mp4"),
        ("aac", "mkv"),
        ("ac3", "mp4"),
        ("eac3", "mkv"),
        ("flac", "mkv"),
        ("pcm_s16le", "mkv"),
        ("libopus", "mkv"),
        ("libmp3lame", "mp4"),
        ("mp2", "mkv"),
        ("alac", "mp4"),
    ];
    for (codec, ext) in cases {
        if !encoder_available(codec) {
            continue;
        }
        let a = rig.clip(&format!("a-{codec}.{ext}"), &[(440, &["-c", codec])]);
        let none = rig.clip(&format!("v-{codec}.{ext}"), &[]);
        let out = rig.path(&format!("mid-{codec}.{ext}"));
        let inputs = [a.clone(), none.clone(), a.clone()];
        run(&job(
            &inputs,
            out.clone(),
            vec![audio(&[Some(1), None, Some(1)])],
        ));
        check_av(&out, 3);
        let samples = pcm(&out, 0);
        assert!(
            (samples.len() as f64 / 48000.0 - 6.0).abs() < 0.1,
            "{codec}"
        );
        assert!(peak(window(&samples, 2.2, 3.8)) < 0.001, "{codec}");
        assert!(peak(window(&samples, 0.2, 1.8)) > 0.05, "{codec}");
        assert!(peak(window(&samples, 4.2, 5.8)) > 0.05, "{codec}");

        let first = rig.path(&format!("first-{codec}.{ext}"));
        run(&job(
            &[none, a],
            first.clone(),
            vec![audio(&[None, Some(1)])],
        ));
        check_av(&first, 2);
        let samples = pcm(&first, 0);
        assert!(peak(window(&samples, 0.1, 1.8)) < 0.001, "{codec}");
        assert!(peak(window(&samples, 2.2, 3.8)) > 0.05, "{codec}");
    }
}

#[test]
fn surround_filler_keeps_the_layout() {
    let Some(rig) = Rig::new() else { return };
    let a = rig.clip("a.mkv", &[(440, &["-c", "ac3", "-ac", "6"])]);
    let none = rig.clip("v.mkv", &[]);
    let out = rig.path("out.mkv");
    run(&job(&[a, none], out.clone(), vec![audio(&[Some(1), None])]));
    check_av(&out, 2);
    pcm(&out, 0);
    assert_eq!(inspect(&out).streams[1].channels, 6);
}

/// TS carries AAC as ADTS with no extradata, MP4 as raw frames with it.
#[test]
fn aac_framing_follows_the_first_source() {
    let Some(rig) = Rig::new() else { return };
    let ts = rig.clip("a.ts", &[(440, AAC)]);
    let mp4 = rig.clip("b.mp4", &[(880, AAC)]);
    let none = rig.clip("v.mp4", &[]);
    // Video must share its parameters, so every input gives its audio to an MP4 picture.
    let as_ts = rig.clip("v.ts", &[]);
    for (inputs, ext) in [
        ([ts.clone(), as_ts.clone(), ts.clone()], "mp4"),
        ([ts.clone(), as_ts, ts.clone()], "ts"),
        ([mp4.clone(), none, mp4.clone()], "ts"),
    ] {
        let out = rig.path(&format!("out.{ext}"));
        run(&job(
            &inputs,
            out.clone(),
            vec![audio(&[Some(1), None, Some(1)])],
        ));
        check_av(&out, 3);
        assert!(peak(window(&pcm(&out, 0), 2.2, 3.8)) < 0.001);
    }
}

#[test]
fn silence_encoder_is_none_without_a_matching_encoder() {
    let Some(rig) = Rig::new() else { return };
    let input = rig.clip("a.mp4", &[(440, AAC)]);
    ff::init().unwrap();
    let ctx = ff::format::input(&input).unwrap();
    let aac: CodecParameters = ctx.stream(1).unwrap().parameters().clone();
    assert_eq!(silence_encoder(&aac).as_deref(), Some("aac"));

    let mut he = aac.clone();
    // SAFETY: `he` owns its parameters.
    unsafe { (*he.as_mut_ptr()).profile = ff::ffi::AV_PROFILE_AAC_HE };
    assert_eq!(silence_encoder(&he), None);

    let mut truehd = aac.clone();
    // SAFETY: as above.
    unsafe { (*truehd.as_mut_ptr()).codec_id = ff::ffi::AVCodecID::AV_CODEC_ID_TRUEHD };
    assert_eq!(silence_encoder(&truehd), None);

    assert_eq!(silence_encoder(&ctx.stream(0).unwrap().parameters()), None);
}

#[test]
fn unfillable_track_is_unsupported() {
    let Some(rig) = Rig::new() else { return };
    if !encoder_available("vorbis") {
        return;
    }
    let a = rig.clip(
        "a.mkv",
        &[(440, &["-c", "vorbis", "-strict", "-2", "-ac", "2"])],
    );
    let none = rig.clip("v.mkv", &[]);
    let job = job(
        &[a, none],
        rig.path("out.mkv"),
        vec![audio(&[Some(1), None])],
    );
    assert_eq!(join(&job, &|_| {}, &|| false), Err(MediaError::Unsupported));
}

#[test]
fn tracks_map_across_different_order() {
    let Some(rig) = Rig::new() else { return };
    let eng: &[&str] = &["-c", "aac", "-metadata:s", "language=eng"];
    let jpn: &[&str] = &["-c", "aac", "-metadata:s", "language=jpn"];
    let a = rig.clip("a.mp4", &[(440, eng), (1000, jpn)]);
    let b = rig.clip("b.mp4", &[(1000, jpn), (440, eng)]);
    let out = rig.path("out.mp4");
    run(&job(
        &[a, b],
        out.clone(),
        vec![audio(&[Some(1), Some(2)]), audio(&[Some(2), Some(1)])],
    ));
    for (track, hz, language) in [(0, 440.0, "eng"), (1, 1000.0, "jpn")] {
        let samples = pcm(&out, track);
        for (from, to) in [(0.2, 1.8), (2.2, 3.8)] {
            let got = frequency(window(&samples, from, to));
            assert!((got - hz).abs() < 10.0, "track {track}: {got}");
        }
        let ctx = ff::format::input(&out).unwrap();
        let stream = ctx.stream(track + 1).unwrap();
        assert_eq!(stream.metadata().get("language"), Some(language));
    }
}

#[test]
fn missing_subtitle_leaves_a_gap() {
    let Some(rig) = Rig::new() else { return };
    let srt = rig.path("a.srt");
    // The second cue runs past the video.
    std::fs::write(
        &srt,
        "1\n00:00:00,500 --> 00:00:01,000\none\n\n2\n00:00:01,500 --> 00:00:05,000\ntwo\n",
    )
    .unwrap();
    let plain = rig.clip("plain.mkv", &[]);
    let subbed = rig.path("subbed.mkv");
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
    let out = rig.path("out.mkv");
    run(&job(
        &[subbed.clone(), plain, subbed],
        out.clone(),
        vec![JoinTrack {
            kind: StreamType::Subtitle,
            sources: vec![Some(1), None, Some(1)],
            tags_from: None,
        }],
    ));
    let at: Vec<f64> = stream(&out, 1).iter().map(|p| p.pts).collect();
    let start = stream(&out, 0)
        .iter()
        .map(|p| p.pts)
        .fold(f64::MAX, f64::min);
    let want = [0.5, 1.5, 4.5, 5.5];
    assert_eq!(at.len(), want.len(), "{at:?}");
    for (a, w) in at.iter().zip(want) {
        assert!((a - start - w).abs() < 0.05, "{at:?}");
    }
    let mut ctx = ff::format::input(&out).unwrap();
    let cue_end = ctx
        .packets()
        .filter(|(s, _)| s.index() == 1)
        .map(|(_, p)| p.pts().unwrap() + p.duration())
        .nth(1)
        .unwrap();
    assert!(cue_end as f64 / 1000.0 - start <= 2.05, "{cue_end}");
}

#[test]
fn thirty_joins_keep_av_offset_under_40ms() {
    let Some(rig) = Rig::new() else { return };
    let a = rig.clip("a.mp4", &[(440, AAC)]);
    let out = rig.path("out.mp4");
    let inputs = vec![a.clone(); 30];
    run(&job(&inputs, out.clone(), vec![audio(&[Some(1); 30])]));
    check_av(&out, 30);

    let origin = |p: &Path| stream(p, 0).iter().map(|p| p.pts).fold(f64::MAX, f64::min);
    let (src, src_origin) = (stream(&a, 1), origin(&a));
    let (got, got_origin) = (stream(&out, 1), origin(&out));
    let mut next = 0;
    let mut part = 0;
    let mut worst = 0.0f64;
    for p in &got {
        let k = loop {
            match src[next..].iter().position(|s| s.hash == p.hash) {
                Some(n) if n < 4 => break next + n,
                _ => (next, part) = (0, part + 1),
            }
        };
        next = k + 1;
        let want = part as f64 * 2.0 + src[k].pts - src_origin;
        worst = worst.max((p.pts - got_origin - want).abs());
    }
    assert_eq!(part, 29);
    assert!(worst < 0.040, "{worst}");
    // A player that only counts samples stays in step too.
    let seconds = pcm(&out, 0).len() as f64 / 48000.0;
    assert!((seconds - 60.0).abs() < 0.08, "{seconds}");
}

#[test]
fn whole_open_gop_files_join_without_a_hole() {
    let Some(rig) = Rig::new() else { return };
    for cont in [Cont::Mp4, Cont::Mkv, Cont::Ts] {
        let a = generate(Kind::OpenGopH264, cont);
        let ext = a.path.extension().unwrap().to_str().unwrap();
        let out = rig.path(&format!("gop.{ext}"));
        let inputs = [a.path.clone(), a.path.clone()];
        run(&job(&inputs, out.clone(), vec![audio(&[Some(1); 2])]));
        let f = inspect(&out);
        assert_eq!((f.decode_errors, f.dts_errors), (0, 0), "{cont:?}");
        let want: Vec<_> = (0..2).flat_map(|_| 0..360).map(Some).collect();
        assert_eq!(f.frame_counters, want, "{cont:?}");
        let gaps = f.video_pts_us.windows(2).map(|w| w[1] - w[0]);
        assert!(gaps.clone().all(|g| (g - 33_333).abs() < 2_000), "{cont:?}");
    }
}

#[test]
fn chapters_at_join_times() {
    let Some(rig) = Rig::new() else { return };
    let a = rig.clip("a.mp4", &[(440, AAC)]);
    let out = rig.path("out.mp4");
    let mut job = job(
        &[a.clone(), a.clone(), a],
        out.clone(),
        vec![audio(&[Some(1); 3])],
    );
    job.chapters = ["one", "two", "three"].map(String::from).into();
    run(&job);
    let got = inspect(&out).chapters;
    assert_eq!(got.len(), 3);
    for (i, (start, end, title)) in got.iter().enumerate() {
        assert_eq!(title, &job.chapters[i]);
        assert!((start - i as i64 * 2_000_000).abs() < 2_000, "{got:?}");
        assert!((end - (i as i64 + 1) * 2_000_000).abs() < 2_000, "{got:?}");
    }
}

#[test]
fn cover_and_tags_come_from_the_first_input() {
    let Some(rig) = Rig::new() else { return };
    let plain = rig.clip("plain.mp4", &[]);
    let jpg = rig.path("c.jpg");
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "color=red:size=64x64",
        "-frames:v",
        "1",
        s(&jpg),
    ]);
    let covered = rig.path("covered.mp4");
    ffmpeg(&[
        "-i",
        s(&plain),
        "-i",
        s(&jpg),
        "-map",
        "0",
        "-map",
        "1",
        "-c",
        "copy",
        "-disposition:v:1",
        "attached_pic",
        "-metadata",
        "title=First",
        s(&covered),
    ]);
    let out = rig.path("out.mp4");
    run(&job(&[covered, plain], out.clone(), Vec::new()));
    let ctx = ff::format::input(&out).unwrap();
    assert_eq!(ctx.metadata().get("title"), Some("First"));
    let covers = ctx
        .streams()
        .filter(|s| {
            s.disposition()
                .contains(ff::format::stream::Disposition::ATTACHED_PIC)
        })
        .count();
    assert_eq!(covers, 1);
}

#[test]
fn cancel_returns_cancelled() {
    let Some(rig) = Rig::new() else { return };
    let a = rig.clip("a.mp4", &[(440, AAC)]);
    let job = job(
        &[a.clone(), a],
        rig.path("out.mp4"),
        vec![audio(&[Some(1); 2])],
    );
    let calls = AtomicU32::new(0);
    let cancel = || calls.fetch_add(1, Ordering::Relaxed) > 20;
    assert_eq!(join(&job, &|_| {}, &cancel), Err(MediaError::Cancelled));
}

#[test]
fn edit_list_hidden_frames_are_refused() {
    let Some(rig) = Rig::new() else { return };
    let a = rig.clip("a.mp4", &[(440, AAC)]);
    let trimmed = rig.path("t.mp4");
    ffmpeg(&["-ss", "0.5", "-i", s(&a), "-c", "copy", s(&trimmed)]);
    let job = job(
        &[a, trimmed],
        rig.path("out.mp4"),
        vec![audio(&[Some(1); 2])],
    );
    assert_eq!(
        join(&job, &|_| {}, &|| false),
        Err(MediaError::HiddenFrames { input: 1 })
    );
}

#[test]
fn a_clock_restart_inside_an_input_is_refused() {
    let Some(rig) = Rig::new() else { return };
    let a = rig.clip("a.ts", &[(440, AAC)]);
    let twice = rig.path("twice.ts");
    std::fs::write(&twice, std::fs::read(&a).unwrap().repeat(2)).unwrap();
    let job = job(&[a, twice], rig.path("out.ts"), vec![audio(&[Some(1); 2])]);
    assert_eq!(
        join(&job, &|_| {}, &|| false),
        Err(MediaError::ClockRestart { input: 1 })
    );
}
