use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use sharpcut_media::StreamKind;
use sharpcut_testmedia::{Cont, Kind, ffmpeg_bin, generate};

use super::*;

const S: i64 = 1_000_000;

fn ctx(media: &Path, cache: &Path) -> Ctx {
    Ctx {
        shared: Arc::default(),
        files: vec![FileData::new(media)],
        cache: Arc::new(PreviewCache::new(cache.into())),
        cancel: CancelToken::new(),
        config: PreviewConfig {
            thumbnails: true,
            waveform: true,
            cache_limit: 1 << 30,
        },
        track: None,
        spread_first: order::COARSE,
    }
}

fn clip(dir: &Path, seconds: u32, extra: &[&str]) -> PathBuf {
    let path = dir.join("m.mkv");
    let status = Command::new(ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args([
            "-f",
            "lavfi",
            "-i",
            &format!("testsrc2=size=640x360:rate=10:duration={seconds}"),
        ])
        .args([
            "-f",
            "lavfi",
            "-i",
            &format!("sine=frequency=440:duration={seconds}"),
        ])
        .args([
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "20",
            "-c:a",
            "aac",
        ])
        .args(extra)
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    path
}

#[test]
fn a_file_that_changed_under_the_thumbnail_plan_is_left_alone() {
    let fixture = generate(Kind::ClosedGop, Cont::Mp4);
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(&fixture.path, dir.path());
    let opened = open_file(&ctx, &ctx.files[0]).unwrap();
    let mut plan = thumbs::plan(&ctx, &ctx.files[0], 0, opened);
    *lock(&ctx.files[0].thumbs) = Thumbs::default();
    thumbs::fill(&ctx, &mut plan, usize::MAX);
}

#[test]
fn a_pass_for_the_old_audio_track_leaves_the_new_peaks_alone() {
    let fixture = generate(Kind::ClosedGop, Cont::Mp4);
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(&fixture.path, dir.path());
    let opened = open_file(&ctx, &ctx.files[0]).unwrap();
    let mut pass = wave::Pass::new(&ctx, 0, &opened).unwrap();
    {
        let mut w = lock(&ctx.files[0].wave);
        let len = w.peaks.as_ref().unwrap().len();
        w.track = Some(7);
        w.peaks = Some(Waveform::new(48_000, 100, len));
    }
    pass.finish(&ctx);
    pass.save(&ctx);
    let w = lock(&ctx.files[0].wave);
    assert!(!w.finished);
    let peaks = w.peaks.as_ref().unwrap();
    assert!((0..peaks.len()).all(|b| !peaks.has(b)));
    assert!(!dir.path().read_dir().unwrap().any(|_| true));
}

#[test]
fn a_cancelled_job_does_not_replace_the_peaks() {
    let fixture = generate(Kind::ClosedGop, Cont::Mp4);
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(&fixture.path, dir.path());
    let opened = open_file(&ctx, &ctx.files[0]).unwrap();
    ctx.cancel.cancel();
    assert!(wave::Pass::new(&ctx, 0, &opened).is_none());
    assert!(lock(&ctx.files[0].wave).peaks.is_none());
}

#[test]
fn a_read_error_keeps_only_what_was_decoded_in_blocks() {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), 120, &[]);
    let ctx = ctx(&path, &dir.path().join("cache"));
    let opened = open_file(&ctx, &ctx.files[0]).unwrap();
    let mut pass = wave::Pass::new(&ctx, 0, &opened).unwrap();
    FAIL_AFTER.set(Some(300));
    wave::by_blocks(&ctx, &mut pass);
    FAIL_AFTER.set(None);
    pass.save(&ctx);
    let w = lock(&ctx.files[0].wave);
    let peaks = w.peaks.as_ref().unwrap();
    assert!(!w.finished);
    assert!(peaks.has(100));
    assert!(!peaks.has(peaks.len() - 100));
}

#[test]
fn a_read_error_keeps_only_what_was_decoded_in_one_pass() {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), 120, &[]);
    let ctx = ctx(&path, &dir.path().join("cache"));
    let opened = open_file(&ctx, &ctx.files[0]).unwrap();
    let mut plan = thumbs::plan(&ctx, &ctx.files[0], 0, opened);
    FAIL_AFTER.set(Some(600));
    thumbs::read_through(&ctx, &mut plan);
    FAIL_AFTER.set(None);
    let frames = &lock(&ctx.files[0].thumbs).frames;
    assert!(frames[0].is_some());
    assert!(frames.last().unwrap().is_none());
    let w = lock(&ctx.files[0].wave);
    let peaks = w.peaks.as_ref().unwrap();
    assert!(!w.finished);
    assert!(!peaks.has(peaks.len() - 100));
}

#[test]
fn the_waveform_pass_reads_slowly_while_playing() {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), 20, &["-b:v", "4M", "-bsf:v", "noise=amount=50"]);
    let bytes = std::fs::metadata(&path).unwrap().len();
    let ctx = ctx(&path, &dir.path().join("cache"));
    let opened = open_file(&ctx, &ctx.files[0]).unwrap();
    let mut pass = wave::Pass::new(&ctx, 0, &opened).unwrap();
    ctx.shared.playing.store(true, Ordering::Relaxed);
    let began = Instant::now();
    wave::by_blocks(&ctx, &mut pass);
    let least = Duration::from_secs_f64(bytes as f64 / PLAYING_BYTES_PER_SEC as f64 * 0.7);
    assert!(
        began.elapsed() >= least,
        "{bytes} bytes in {:?}",
        began.elapsed()
    );
    assert!(lock(&ctx.files[0].wave).finished);
}

#[test]
fn packets_without_a_time_never_share_a_picture() {
    let at = |us| Some(Timestamp::new(us, MICROS));
    assert!(thumbs::same_picture(at(S), at(S)));
    assert!(!thumbs::same_picture(at(S), at(2 * S)));
    assert!(!thumbs::same_picture(None, None));
}

#[test]
fn long_files_are_saved_less_often() {
    assert_eq!(thumbs::save_interval(50), SAVE_EVERY);
    assert!(thumbs::save_interval(1440) >= SAVE_EVERY * 5);
}

#[test]
fn a_temporary_file_is_one_the_cache_can_evict() {
    let dir = tempfile::tempdir().unwrap();
    let cache = PreviewCache::new(dir.path().into());
    save_as(&cache, &dir.path().join("k.scpreview"), |tmp| {
        std::fs::write(tmp, [0u8; 8]).unwrap();
        assert_eq!(tmp.extension().unwrap(), "part");
        assert_eq!(cache.size(), 8);
        true
    });
}

/// With `noise`, AAC fills bands at random depending on where decoding began, so no one right
/// set of peaks exists.
fn varying_clip(dir: &Path, seconds: u32, container: &str, noise: bool) -> PathBuf {
    let sound = format!("aevalsrc=0.9*sin(2*PI*(200+t*7)*t)*abs(sin(t/3.7)):s=44100:d={seconds}");
    clip_with_sound(dir, seconds, container, &sound, noise)
}

fn clip_with_sound(dir: &Path, seconds: u32, container: &str, sound: &str, noise: bool) -> PathBuf {
    let path = dir.join(format!("v.{container}"));
    let status = Command::new(ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(["-f", "lavfi", "-i"])
        .arg(format!("testsrc2=size=320x180:rate=10:duration={seconds}"))
        .args(["-f", "lavfi", "-i", sound])
        .args(["-c:v", "libx264", "-preset", "ultrafast", "-g", "20"])
        .args(["-c:a", "aac", "-aac_pns", if noise { "1" } else { "0" }])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    path
}

fn peaks_of(ctx: &Ctx) -> Vec<Option<(i8, i8)>> {
    let w = lock(&ctx.files[0].wave);
    let p = w.peaks.as_ref().unwrap();
    (0..p.len())
        .map(|b| {
            p.has(b)
                .then(|| p.range(b, b + 1).map(|r| (r.min, r.max)).unwrap())
        })
        .collect()
}

fn sequential_peaks(path: &Path, cache: &Path) -> Vec<Option<(i8, i8)>> {
    let ctx = ctx(path, cache);
    let opened = open_file(&ctx, &ctx.files[0]).unwrap();
    let mut pass = wave::Pass::new(&ctx, 0, &opened).unwrap();
    let mut demuxer = Demuxer::open(path, None).unwrap();
    while let Ok(Some(packet)) = demuxer.read() {
        pass.packet(&ctx, packet);
    }
    pass.finish(&ctx);
    peaks_of(&ctx)
}

fn block_peaks(path: &Path, cache: &Path, workers: usize) -> Vec<Option<(i8, i8)>> {
    block_peaks_from(path, cache, workers, 0)
}

fn block_peaks_from(
    path: &Path,
    cache: &Path,
    workers: usize,
    playhead_us: i64,
) -> Vec<Option<(i8, i8)>> {
    let ctx = ctx(path, cache);
    lock(&ctx.shared.focus).playhead = (0, playhead_us);
    ctx.shared.max_workers.store(workers, Ordering::Relaxed);
    let opened = open_file(&ctx, &ctx.files[0]).unwrap();
    let mut pass = wave::Pass::new(&ctx, 0, &opened).unwrap();
    wave::by_blocks(&ctx, &mut pass);
    assert!(lock(&ctx.files[0].wave).finished);
    peaks_of(&ctx)
}

/// Matroska's millisecond times can move a restarted block's samples across a bin edge.
fn assert_same(a: &[Option<(i8, i8)>], b: &[Option<(i8, i8)>], exact: bool) {
    assert_eq!(a.len(), b.len());
    let off: Vec<usize> = (0..a.len()).filter(|&i| a[i] != b[i]).collect();
    if exact {
        assert!(
            off.is_empty(),
            "{} differ, from {:?}",
            off.len(),
            off.first()
        );
        return;
    }
    assert!(
        off.len() <= a.len() / 25,
        "{} of {} differ",
        off.len(),
        a.len()
    );
    for &i in &off {
        let (x, y) = (a[i].unwrap(), b[i].unwrap());
        assert!(
            (x.0 - y.0).abs() <= 16 && (x.1 - y.1).abs() <= 16,
            "{i}: {x:?} {y:?}"
        );
    }
}

fn far_off(a: &[Option<(i8, i8)>], b: &[Option<(i8, i8)>]) -> usize {
    assert!(a.len().abs_diff(b.len()) <= 3);
    a.iter()
        .zip(b)
        .filter(|(a, b)| {
            let (a, b) = (a.unwrap(), b.unwrap());
            a.0.abs_diff(b.0) > 40 || a.1.abs_diff(b.1) > 40
        })
        .count()
}

#[test]
fn blocks_make_the_peaks_of_one_sequential_read() {
    for container in ["mp4", "mkv"] {
        let dir = tempfile::tempdir().unwrap();
        let path = varying_clip(dir.path(), 95, container, false);
        let reference = sequential_peaks(&path, &dir.path().join("c1"));
        assert!(reference.iter().all(Option::is_some));
        let exact = container == "mp4";
        assert_same(
            &reference,
            &block_peaks(&path, &dir.path().join("c2"), 1),
            exact,
        );
        assert_same(
            &reference,
            &block_peaks(&path, &dir.path().join("c3"), 4),
            exact,
        );
    }
}

#[test]
fn peaks_do_not_depend_on_the_order_of_the_blocks() {
    for noise in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = varying_clip(dir.path(), 95, "mp4", noise);
        let sequential = sequential_peaks(&path, &dir.path().join("c"));
        let first = block_peaks(&path, &dir.path().join("first"), 1);
        if !noise {
            assert_same(&sequential, &first, true);
        }
        for block in 1..10 {
            let cache = dir.path().join(format!("b{block}"));
            let peaks = block_peaks_from(&path, &cache, 1, block * 10 * S);
            assert!(peaks == first, "noise {noise}, from block {block}");
        }
        for workers in [2, 4, 8] {
            let peaks = block_peaks(&path, &dir.path().join(format!("w{workers}")), workers);
            assert!(peaks == first, "noise {noise}, {workers} workers");
        }
        for (i, (a, b)) in sequential.iter().zip(&first).enumerate() {
            let (a, b) = (a.unwrap(), b.unwrap());
            assert!(
                (a.0 - b.0).abs() <= 1 && (a.1 - b.1).abs() <= 1,
                "{i}: {a:?} {b:?}"
            );
        }
    }
}

#[test]
fn a_loud_start_is_not_silent() {
    for container in ["mp4", "mkv"] {
        let dir = tempfile::tempdir().unwrap();
        let sound = "sine=frequency=440:sample_rate=44100:duration=12,volume=6";
        let path = clip_with_sound(dir.path(), 12, container, sound, false);
        let reference = sequential_peaks(&path, &dir.path().join("c1"));
        assert!(reference[0].unwrap().1 > 60, "{:?}", reference[0]);
        for (workers, playhead) in [(1, 0), (1, 11 * S), (4, 0)] {
            let cache = dir.path().join(format!("w{workers}-{playhead}"));
            let peaks = block_peaks_from(&path, &cache, workers, playhead);
            assert_eq!(
                reference[..3],
                peaks[..3],
                "{container}, {workers}, {playhead}"
            );
        }
    }
}

#[test]
fn silence_saved_for_sound_without_a_channel_layout_is_not_reused() {
    // The index of the short ones does not reach their end: read through in one pass.
    for (seconds, codec, by_blocks) in [
        (30, "pcm_s16le", true),
        (5, "pcm_s16le", false),
        (30, "adpcm_ms", true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = clip(dir.path(), seconds, &["-c:a", codec]);
        let ctx = ctx(&path, &dir.path().join("cache"));
        let opened = open_file(&ctx, &ctx.files[0]).unwrap();
        assert_eq!(opened.seekable, by_blocks);
        let bins = (opened.duration_us / 10_000) as usize;
        let mut old = Waveform::new(44_100, 100, bins);
        (0..bins).for_each(|b| old.add(b, Peak { min: 0, max: 0 }));
        std::fs::create_dir_all(ctx.cache.root()).unwrap();
        let name = format!("{}-a0.scwave", opened.key);
        old.write(&ctx.cache.root().join(name)).unwrap();
        thumbs::run(&ctx);
        wave::run(&ctx);
        assert!(lock(&ctx.files[0].wave).finished, "{seconds} {codec}");
        let loud = peaks_of(&ctx).iter().flatten().filter(|p| p.1 > 8).count();
        assert!(loud + 10 > bins, "{seconds} {codec}: {loud} of {bins}");
    }
}

/// A decoder's time error is in the sequential peaks too, so compare with uncompressed.
#[test]
fn peaks_are_where_the_sound_is_in_every_codec() {
    // On and off mid bin, so Matroska's millisecond rounding is no error.
    let sound = "aevalsrc=0.8*sin(2*PI*440*t)*lt(mod(t+0.005\\,0.5)\\,0.25):s=48000:d=35";
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("sound.wav");
    let picture = "testsrc2=size=160x90:rate=10:duration=35";
    let make = |args: &[&str], out: &Path| {
        let status = Command::new(ffmpeg_bin())
            .args(["-hide_banner", "-loglevel", "error", "-y"])
            .args(args)
            .arg(out)
            .status()
            .unwrap();
        assert!(status.success(), "{args:?}");
    };
    make(&["-f", "lavfi", "-i", sound], &wav);
    let with = |codec: &str, container: &str| {
        let path = dir.path().join(format!("{codec}.{container}"));
        make(
            &[
                "-f",
                "lavfi",
                "-i",
                picture,
                "-i",
                wav.to_str().unwrap(),
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-g",
                "20",
                "-b:a",
                "192k",
                "-c:a",
                codec,
            ],
            &path,
        );
        path
    };
    let pcm = with("pcm_s16le", "mov");
    let truth = sequential_peaks(&pcm, &dir.path().join("truth"));
    let mut wrong = Vec::new();
    for codec in ["libmp3lame", "libopus", "ac3", "aac"] {
        for container in ["mp4", "mkv"] {
            let path = with(codec, container);
            for workers in [0, 1, 4] {
                let cache = dir.path().join(format!("{codec}-{container}-{workers}"));
                let peaks = match workers {
                    0 => sequential_peaks(&path, &cache),
                    n => block_peaks(&path, &cache, n),
                };
                wrong.push((codec, container, workers, far_off(&truth, &peaks)));
            }
        }
    }
    assert!(wrong.iter().all(|w| w.3 == 0), "{wrong:?}");
}

#[cfg(unix)]
#[test]
fn a_file_replaced_during_the_pass_is_read_to_the_end() {
    for (container, replaced) in [("mp4", true), ("mkv", true), ("mkv", false), ("ts", true)] {
        let dir = tempfile::tempdir().unwrap();
        let path = varying_clip(dir.path(), 45, container, false);
        let reference = sequential_peaks(&path, &dir.path().join("c1"));
        let other = tempfile::tempdir().unwrap();
        let silence = "anullsrc=r=44100:cl=mono,atrim=duration=45";
        let other = clip_with_sound(other.path(), 45, container, silence, false);
        let ctx = ctx(&path, &dir.path().join("c2"));
        ctx.shared.max_workers.store(1, Ordering::Relaxed);
        ctx.shared.playing.store(true, Ordering::Relaxed);
        lock(&ctx.shared.focus).playhead = (0, 20 * S);
        std::thread::scope(|scope| {
            let ctx = &ctx;
            let worker = scope.spawn(move || {
                let opened = open_file(ctx, &ctx.files[0]).unwrap();
                let mut pass = wave::Pass::new(ctx, 0, &opened).unwrap();
                wave::by_blocks(ctx, &mut pass);
            });
            let began = Instant::now();
            let started = || {
                let begun = lock(&ctx.files[0].wave).peaks.is_some();
                begun && peaks_of(ctx).iter().any(Option::is_some)
            };
            while !started() {
                assert!(began.elapsed() < Duration::from_secs(60), "no peaks");
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(peaks_of(ctx)[0].is_none(), "the start was read already");
            std::fs::rename(&path, dir.path().join("moved")).unwrap();
            if replaced {
                std::fs::copy(&other, &path).unwrap();
            }
            ctx.shared.playing.store(false, Ordering::Relaxed);
            worker.join().unwrap();
        });
        let case = (container, replaced);
        assert!(lock(&ctx.files[0].wave).finished, "{case:?}");
        let peaks = peaks_of(&ctx);
        if container == "mp4" {
            assert_same(&reference, &peaks, true);
        }
        assert_eq!(far_off(&reference, &peaks), 0, "{case:?}");
    }
}

#[test]
fn the_start_is_not_opened_twice() {
    for container in ["mp4", "mkv", "ts"] {
        let dir = tempfile::tempdir().unwrap();
        let path = varying_clip(dir.path(), 25, container, false);
        OPENS.set(0);
        block_peaks(&path, &dir.path().join("c"), 1);
        assert_eq!(OPENS.get(), 1, "{container}");
    }
}

fn with_the_save_held(
    make: impl FnOnce(&Ctx, &Path, &mut wave::Pass) + Send,
    meanwhile: impl FnOnce(&Ctx),
) -> (bool, usize) {
    let dir = tempfile::tempdir().unwrap();
    let path = clip(dir.path(), 5, &[]);
    let cache = dir.path().join("cache");
    let ctx = ctx(&path, &cache);
    let (made, is_made) = std::sync::mpsc::channel();
    let (go, may_go) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let (ctx, path) = (&ctx, &path);
        let worker = scope.spawn(move || {
            let opened = open_file(ctx, &ctx.files[0]).unwrap();
            let mut pass = wave::Pass::new(ctx, 0, &opened).unwrap();
            made.send(()).unwrap();
            may_go.recv().unwrap();
            make(ctx, path, &mut pass);
        });
        is_made.recv().unwrap();
        // A save takes the key first.
        let saving = lock(&ctx.files[0].key);
        go.send(()).unwrap();
        let began = Instant::now();
        while peaks_of(ctx).contains(&None) {
            assert!(began.elapsed() < Duration::from_secs(60), "no peaks");
            std::thread::sleep(Duration::from_millis(1));
        }
        std::thread::sleep(Duration::from_millis(300));
        meanwhile(ctx);
        drop(saving);
        worker.join().unwrap();
    });
    let finished = lock(&ctx.files[0].wave).finished;
    (finished, cache.read_dir().unwrap().count())
}

fn in_one_pass(ctx: &Ctx, path: &Path, pass: &mut wave::Pass) {
    let mut demuxer = Demuxer::open(path, None).unwrap();
    while let Ok(Some(packet)) = demuxer.read() {
        pass.packet(ctx, packet);
    }
    pass.finish(ctx);
}

#[test]
fn peaks_are_finished_only_once_saved() {
    let unfinished = |ctx: &Ctx| {
        assert!(!lock(&ctx.files[0].wave).finished, "finished, not saved");
    };
    let blocks = with_the_save_held(|ctx, _, pass| wave::by_blocks(ctx, pass), unfinished);
    assert_eq!(blocks, (true, 1));
    assert_eq!(with_the_save_held(in_one_pass, unfinished), (true, 1));
}

#[test]
fn a_cancelled_pass_does_not_finish_the_peaks_of_the_next() {
    let switch = |ctx: &Ctx| {
        ctx.cancel.cancel();
        let mut w = lock(&ctx.files[0].wave);
        let len = w.peaks.as_ref().unwrap().len();
        w.peaks = Some(Waveform::new(44_100, 100, len));
    };
    let (blocks, _) = with_the_save_held(|ctx, _, pass| wave::by_blocks(ctx, pass), switch);
    let (one_pass, _) = with_the_save_held(in_one_pass, switch);
    assert_eq!((blocks, one_pass), (false, false));
}

#[test]
fn a_file_still_being_written_gets_its_peaks() {
    use std::io::Write;
    let void: &[u8] = &[0xec, 0x84, 0, 0, 0, 0];
    let free: &[u8] = b"\0\0\0\x08free";
    let null_packet = [&[0x47, 0x1f, 0xff, 0x10][..], &[0xff; 184]].concat();
    for (container, more) in [("mkv", void), ("mp4", free), ("ts", &null_packet)] {
        let dir = tempfile::tempdir().unwrap();
        let path = varying_clip(dir.path(), 45, container, false);
        let reference = sequential_peaks(&path, &dir.path().join("c"));
        for (workers, playhead) in [(1, 0), (1, 20 * S), (4, 20 * S)] {
            let case = (container, workers, playhead);
            let ctx = ctx(&path, &dir.path().join(format!("{workers}-{playhead}")));
            ctx.shared.max_workers.store(workers, Ordering::Relaxed);
            lock(&ctx.shared.focus).playhead = (0, playhead);
            let opened = open_file(&ctx, &ctx.files[0]).unwrap();
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap();
            file.write_all(more).unwrap();
            drop(file);
            let mut pass = wave::Pass::new(&ctx, 0, &opened).unwrap();
            wave::by_blocks(&ctx, &mut pass);
            let peaks = peaks_of(&ctx);
            let missing = peaks.iter().filter(|p| p.is_none()).count();
            assert_eq!(missing, 0, "{case:?}: of {}", peaks.len());
            assert!(lock(&ctx.files[0].wave).finished, "{case:?}");
            assert_eq!(far_off(&reference, &peaks), 0, "{case:?}");
        }
    }
}

#[test]
fn precaching_writes_what_an_open_reads_and_reports_a_file_it_cannot_use() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let media = clip(dir.path(), 5, &[]);
    assert!(precache(cache.clone(), &media, 1 << 30, &CancelToken::new()).is_some());
    let mut made: Vec<String> = std::fs::read_dir(&cache)
        .unwrap()
        .map(|e| {
            e.unwrap()
                .path()
                .extension()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    made.sort();
    assert_eq!(made, ["scpreview", "scwave"]);

    let junk = dir.path().join("junk.mp4");
    std::fs::write(&junk, b"not a video").unwrap();
    assert!(precache(cache.clone(), &junk, 1 << 30, &CancelToken::new()).is_none());
    let cancelled = CancelToken::new();
    cancelled.cancel();
    assert!(precache(cache, &media, 1 << 30, &cancelled).is_none());
}

#[test]
fn a_full_cache_keeps_what_is_still_in_use() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let open = clip(dir.path(), 5, &[]);
    let service_dir = cache.clone();
    let config = PreviewConfig {
        thumbnails: true,
        waveform: true,
        cache_limit: 1 << 30,
    };
    let mut service = PreviewService::new(service_dir, config);
    service.set_files(std::slice::from_ref(&open), None);
    let began = Instant::now();
    while service.workers() > 0 {
        assert!(began.elapsed() < Duration::from_secs(60), "never finished");
        std::thread::sleep(Duration::from_millis(10));
    }
    let held: Vec<_> = std::fs::read_dir(&cache)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(held.len(), 2);

    let other = dir.path().join("other.mkv");
    std::fs::copy(&open, &other).unwrap();
    let made = precache(cache.clone(), &other, 1, &CancelToken::new()).expect("cached");
    assert!(held.iter().all(|f| f.exists()), "the open project's");
    let kinds: Vec<_> = made.iter().filter_map(|f| f.extension()).collect();
    assert!(kinds.iter().any(|e| *e == "scwave"), "{made:?}");
    assert!(kinds.iter().any(|e| *e == "scpreview"), "{made:?}");
    trim(cache, 1);
    assert!(made.iter().all(|f| !f.exists()));
    assert!(held.iter().all(|f| f.exists()));
}

#[test]
fn a_file_let_go_during_another_eviction_does_not_stay() {
    let dir = tempfile::tempdir().unwrap();
    let cache = PreviewCache::new(dir.path().into());
    let done = AtomicBool::new(false);
    let left = std::thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                evict_unused(&cache, 1 << 30);
            }
        });
        let stays = |i: &u32| {
            let file = FileData::new(Path::new("video"));
            *lock(&file.key) = format!("job{i}");
            let made = dir.path().join(format!("job{i}.scpreview"));
            std::fs::write(&made, [0u8; 64]).unwrap();
            drop(file);
            trim(dir.path().into(), 1);
            made.exists()
        };
        let left = (0..300).filter(stays).count();
        done.store(true, Ordering::Relaxed);
        left
    });
    assert_eq!(left, 0, "of 300");
}

#[test]
fn two_evictions_at_once_remove_no_more_than_one() {
    let mut short = 0;
    for _ in 0..200 {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..20 {
            std::fs::write(dir.path().join(format!("{i}.scpreview")), [0u8; 100]).unwrap();
        }
        let cache = PreviewCache::new(dir.path().into());
        let together = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    together.wait();
                    evict_unused(&cache, 1000);
                });
            }
        });
        short += usize::from(cache.size() < 1000);
    }
    assert_eq!(short, 0, "of 200 removed too much");
}

/// Matroska steps back a little near its end.
fn steps_back(reads: &[u64]) -> usize {
    let far = |w: &&[u64]| w[1] + (1 << 20) < w[0];
    reads.windows(2).filter(far).count()
}

fn sound_packets(path: &Path) -> usize {
    let mut demuxer = Demuxer::open(path, None).unwrap();
    demuxer.keep_only(StreamKind::Audio);
    std::iter::from_fn(|| demuxer.read().unwrap())
        .filter(|p| p.kind == StreamKind::Audio)
        .count()
}

#[test]
fn precaching_reads_from_start_to_end() {
    for container in ["mp4", "mkv", "ts"] {
        let dir = tempfile::tempdir().unwrap();
        let path = varying_clip(dir.path(), 400, container, false);
        let ctx = precache::ctx(
            dir.path().join("cache"),
            &path,
            1 << 30,
            &CancelToken::new(),
        );
        ctx.shared.max_workers.store(4, Ordering::Relaxed);
        READS.take();
        thumbs::run(&ctx);
        let reads = READS.take();
        assert!(reads.len() >= 80, "{container}: {}", reads.len());
        assert_eq!(steps_back(&reads), 0, "{container}, thumbnails");
        wave::run(&ctx);
        let reads = READS.take();
        assert!(reads.len() >= sound_packets(&path), "{container}");
        assert_eq!(steps_back(&reads), 0, "{container}, waveform");
    }
}

#[test]
fn the_waveform_of_an_open_video_is_read_from_the_view_on_and_then_from_the_start() {
    for container in ["mp4", "mkv", "ts"] {
        let dir = tempfile::tempdir().unwrap();
        let path = varying_clip(dir.path(), 200, container, false);
        let ctx = ctx(&path, &dir.path().join("cache"));
        ctx.shared.max_workers.store(4, Ordering::Relaxed);
        *lock(&ctx.shared.focus) = Focus {
            view: vec![(0, 100 * S, 119 * S)],
            playhead: (0, 100 * S),
        };
        READS.take();
        wave::run(&ctx);
        let reads = READS.take();
        let first = reads[0] as f64 / std::fs::metadata(&path).unwrap().len() as f64;
        assert!((0.4..0.55).contains(&first), "{container}: {first}");
        assert!(reads.len() >= sound_packets(&path), "{container}");
        assert_eq!(steps_back(&reads), 1, "{container}");
        assert!(lock(&ctx.files[0].wave).finished, "{container}");
    }
}

#[test]
fn sound_that_ends_before_the_picture_is_read_once() {
    for container in ["mp4", "mkv", "ts"] {
        let dir = tempfile::tempdir().unwrap();
        let sound = "sine=frequency=440:sample_rate=44100:duration=60";
        let path = clip_with_sound(dir.path(), 600, container, sound, false);
        let ctx = ctx(&path, &dir.path().join("cache"));
        ctx.shared.max_workers.store(4, Ordering::Relaxed);
        READS.take();
        wave::run(&ctx);
        assert!(lock(&ctx.files[0].wave).finished, "{container}");
        let reads = READS.take();
        let bytes: u64 = reads.windows(2).map(|w| w[1].saturating_sub(w[0])).sum();
        let size = std::fs::metadata(&path).unwrap().len();
        assert!(bytes < size * 3 / 2, "{container}: {bytes} of {size}");
    }
}

#[test]
fn precaching_makes_the_same_files_as_an_open_video() {
    for container in ["mp4", "ts"] {
        let dir = tempfile::tempdir().unwrap();
        let path = varying_clip(dir.path(), 400, container, false);
        let made = precache(dir.path().join("a"), &path, 1 << 30, &CancelToken::new()).unwrap();
        assert_eq!(made.len(), 2, "{container}");
        let ctx = ctx(&path, &dir.path().join("b"));
        thumbs::run(&ctx);
        wave::run(&ctx);
        for file in made {
            let other = dir.path().join("b").join(file.file_name().unwrap());
            let same = std::fs::read(&file).unwrap() == std::fs::read(other).unwrap();
            assert!(same, "{container}: {file:?}");
        }
    }
}
