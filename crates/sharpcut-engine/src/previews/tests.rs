use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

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

fn varying_clip(dir: &Path, seconds: u32, container: &str) -> PathBuf {
    let path = dir.join(format!("v.{container}"));
    let status = Command::new(ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(["-f", "lavfi", "-i"])
        .arg(format!("testsrc2=size=320x180:rate=10:duration={seconds}"))
        .args(["-f", "lavfi", "-i"])
        .arg(format!(
            "aevalsrc=0.9*sin(2*PI*(200+t*7)*t)*abs(sin(t/3.7)):s=44100:d={seconds}"
        ))
        .args(["-c:v", "libx264", "-preset", "ultrafast", "-g", "20"])
        .args(["-c:a", "aac"])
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

/// The peaks of one sequential read through the file, as the first versions made them.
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
    let ctx = ctx(path, cache);
    ctx.shared.max_workers.store(workers, Ordering::Relaxed);
    let opened = open_file(&ctx, &ctx.files[0]).unwrap();
    let mut pass = wave::Pass::new(&ctx, 0, &opened).unwrap();
    wave::by_blocks(&ctx, &mut pass);
    assert!(lock(&ctx.files[0].wave).finished);
    peaks_of(&ctx)
}

/// Matroska times are whole milliseconds, so a block that restarts the decoder may place its
/// samples up to a millisecond off and move a crest across a bin edge.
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

#[test]
fn blocks_make_the_peaks_of_one_sequential_read() {
    for container in ["mp4", "mkv"] {
        let dir = tempfile::tempdir().unwrap();
        let path = varying_clip(dir.path(), 95, container);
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
fn workers_part_ways_in_the_longest_stretch_and_a_single_one_reads_on() {
    use wave::{BUSY, DONE, TODO, largest_run};
    let mut st = vec![TODO; 100];
    assert_eq!(largest_run(&st, 0, true), Some(50));
    assert_eq!(largest_run(&st, 0, false), Some(0));
    st[..10].fill(BUSY);
    st[10..20].fill(DONE);
    assert_eq!(largest_run(&st, 0, true), Some(60));
    assert_eq!(largest_run(&st, 40, false), Some(40));
    st[40..].fill(DONE);
    assert_eq!(largest_run(&st, 40, false), Some(20));
    st[20..40].fill(DONE);
    assert_eq!(largest_run(&st, 0, true), None);
    st[3] = TODO;
    assert_eq!(largest_run(&st, 50, true), Some(3));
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
