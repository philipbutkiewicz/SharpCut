#[path = "../../sharpcut-media/tests/support/mod.rs"]
mod samples;
mod support;

use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::process::Command as Process;
use std::thread::sleep;
use std::time::{Duration, Instant};

use sharpcut_engine::previews::{PreviewConfig, PreviewService};
use sharpcut_media::remote;
use sharpcut_media::thumb::decode_jpeg;
use sharpcut_testmedia::{Cont, Kind, generate};

/// Workers are detached, so wait for them or they write into a deleted folder.
struct Service(PreviewService);

impl Service {
    fn new(cache: PathBuf, config: PreviewConfig) -> Service {
        Service(PreviewService::new(cache, config))
    }
}

impl Deref for Service {
    type Target = PreviewService;

    fn deref(&self) -> &PreviewService {
        &self.0
    }
}

impl DerefMut for Service {
    fn deref_mut(&mut self) -> &mut PreviewService {
        &mut self.0
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.0.set_files(&[], None);
        let end = Instant::now() + Duration::from_secs(60);
        while self.0.workers() != 0 && Instant::now() < end {
            sleep(Duration::from_millis(10));
        }
    }
}

const ON: PreviewConfig = PreviewConfig {
    thumbnails: true,
    waveform: true,
    cache_limit: 1 << 30,
};
const S: i64 = 1_000_000;

fn wait(what: &str, mut ready: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(60);
    while !ready() {
        assert!(Instant::now() < end, "{what}");
        sleep(Duration::from_millis(10));
    }
}

fn complete(s: &PreviewService, file: usize) -> bool {
    let (made, wanted) = s.thumbnail_progress(file);
    wanted > 0 && made == wanted && s.waveform_finished(file)
}

fn idle(s: &PreviewService) {
    wait("workers to finish", || s.workers() == 0);
}

fn ffmpeg(args: &[&str], out: &Path) {
    let status = Process::new(samples::ffmpeg())
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .arg(out)
        .status()
        .unwrap();
    assert!(status.success());
}

/// Ten minutes with sound: long enough that work is still running when a test acts.
fn long(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=640x360:rate=10:duration=600",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=600",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "20",
            "-c:a",
            "aac",
        ],
        &path,
    );
    path
}

fn without_cues(path: &Path) {
    let bytes = std::fs::read(path).unwrap();
    let at = bytes
        .windows(4)
        .rposition(|w| w == [0x1c, 0x53, 0xbb, 0x6b])
        .unwrap();
    std::fs::write(path, &bytes[..at]).unwrap();
}

#[test]
fn every_container_gets_thumbnails_and_peaks_and_a_cache() {
    for cont in [Cont::Mp4, Cont::Mov, Cont::Mkv, Cont::Ts] {
        let fixture = generate(Kind::ClosedGop, cont);
        let dir = tempfile::tempdir().unwrap();
        let media_before = std::fs::read_dir(fixture.path.parent().unwrap())
            .unwrap()
            .count();
        let mut s = Service::new(dir.path().into(), ON);
        s.set_files(std::slice::from_ref(&fixture.path), None);
        wait("previews", || complete(&s, 0));
        idle(&s);
        let jpeg = s.thumbnail(0, 6 * S).unwrap();
        let (w, h, _) = decode_jpeg(&jpeg).unwrap();
        assert_eq!((w, h), (256, 144), "{cont:?}");
        let p = s.peak(0, 2 * S, 3 * S).unwrap();
        assert!(p.max > 8 && p.min < -8, "{cont:?} {p:?}");
        let mut ext: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| {
                e.unwrap()
                    .path()
                    .extension()
                    .unwrap()
                    .to_string_lossy()
                    .into()
            })
            .collect();
        ext.sort();
        assert_eq!(ext, ["scpreview", "scwave"], "{cont:?}");
        assert_eq!(
            std::fs::read_dir(fixture.path.parent().unwrap())
                .unwrap()
                .count(),
            media_before,
            "nothing next to the media"
        );
    }
}

#[test]
fn a_second_open_reads_the_cache() {
    let fixture = generate(Kind::ClosedGop, Cont::Mp4);
    let dir = tempfile::tempdir().unwrap();
    let files = [fixture.path.clone()];
    let mut s = Service::new(dir.path().into(), ON);
    s.set_files(&files, None);
    wait("previews", || complete(&s, 0));
    idle(&s);
    let first = s.thumbnail(0, 0).unwrap();
    let written = |ext: &str| {
        std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.extension().unwrap() == ext)
            .map(|p| std::fs::read(p).unwrap())
            .unwrap()
    };
    let (pictures, peaks) = (written("scpreview"), written("scwave"));
    s.close();
    let mut s = Service::new(dir.path().into(), ON);
    s.set_files(&files, None);
    wait("cached previews", || complete(&s, 0));
    idle(&s);
    assert_eq!(s.thumbnail(0, 0).unwrap(), first);
    assert_eq!(written("scpreview"), pictures);
    assert_eq!(written("scwave"), peaks);
}

/// Both files are the same size and age, as when an update starts to honour the crop.
#[test]
fn a_crop_has_its_own_cached_pictures() {
    use sharpcut_testmedia::{EVEN_CUT, assert_uncut, cropped_clip};
    let media = tempfile::tempdir().unwrap();
    let codec = ["-c:v", "libx264", "-crf", "4", "-pix_fmt", "yuv420p"];
    let path = cropped_clip(&media.path().join("a.mp4"), (320, 180), EVEN_CUT, &codec);
    let dir = tempfile::tempdir().unwrap();
    let mut s = Service::new(dir.path().into(), ON);
    s.set_files(&[path], None);
    wait("a picture", || s.thumbnail(0, 0).is_some());
    let (w, h, rgba) = decode_jpeg(&s.thumbnail(0, 0).unwrap()).unwrap();
    assert_uncut(&rgba, (w, h), 4, "thumbnail");
    idle(&s);
    let named = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap());
    assert!(named.into_iter().any(|n| n.contains("c4-6-8-10")));
}

#[test]
fn late_audio_in_matroska_keeps_its_place() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("late.mkv");
    ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "smptebars=size=640x360:rate=25:duration=200",
            "-itsoffset",
            "40",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=300:duration=160",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "50",
            "-c:a",
            "aac",
        ],
        &path,
    );
    let mut s = Service::new(dir.path().join("cache"), ON);
    s.set_files(std::slice::from_ref(&path), None);
    wait("previews", || complete(&s, 0));
    assert_eq!(s.peak(0, 0, 39 * S).unwrap().max, 0);
    assert!(s.peak(0, 41 * S, 42 * S).unwrap().max > 8);
    assert!(s.peak(0, 195 * S, 196 * S).unwrap().max > 8);
}

#[test]
fn audio_that_starts_late_shows_silence_before_it() {
    let fixture = generate(Kind::AudioOffset, Cont::Mp4);
    let dir = tempfile::tempdir().unwrap();
    let mut s = Service::new(dir.path().into(), ON);
    s.set_files(std::slice::from_ref(&fixture.path), None);
    wait("previews", || complete(&s, 0));
    assert_eq!(s.peak(0, 0, 300_000).unwrap().max, 0);
    assert!(s.peak(0, 700_000, S).unwrap().max > 8);
}

#[test]
fn each_audio_track_has_its_own_peaks_and_a_file_without_audio_has_none() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("two.mp4");
    ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x90:rate=25:duration=8",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=8",
            "-f",
            "lavfi",
            "-i",
            "anullsrc=duration=8",
            "-map",
            "0",
            "-map",
            "1",
            "-map",
            "2",
            "-t",
            "8",
            "-c:v",
            "libx264",
            "-c:a",
            "aac",
        ],
        &path,
    );
    let cache = dir.path().join("cache");
    let mut s = Service::new(cache.clone(), ON);
    s.set_files(std::slice::from_ref(&path), Some(1));
    wait("silent track", || complete(&s, 0));
    assert_eq!(s.peak(0, S, 2 * S).unwrap().max, 0);
    s.set_files(std::slice::from_ref(&path), Some(0));
    wait("tone track", || {
        s.waveform_finished(0) && s.peak(0, S, 2 * S).is_some_and(|p| p.max > 8)
    });
    idle(&s);
    let waves = std::fs::read_dir(&cache)
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .path()
                .extension()
                .is_some_and(|x| x == "scwave")
        })
        .count();
    assert_eq!(waves, 2);

    let mute = generate(Kind::LongSparse, Cont::Mp4);
    s.set_files(std::slice::from_ref(&mute.path), None);
    wait("no audio", || complete(&s, 0));
    assert_eq!(s.peak(0, 0, S), None);
}

#[test]
fn the_first_pass_covers_the_whole_file_long_before_the_end() {
    let dir = tempfile::tempdir().unwrap();
    let path = long(dir.path(), "long.mp4");
    let mut s = Service::new(dir.path().join("cache"), ON);
    let began = Instant::now();
    s.set_files(std::slice::from_ref(&path), None);
    wait("a picture at both ends", || s.thumbnail_progress(0).0 >= 48);
    eprintln!(
        "48 pictures over 10 minutes after {:?}; {:?} made",
        began.elapsed(),
        s.thumbnail_progress(0)
    );
    assert!(s.thumbnail(0, 599 * S).is_some());
}

#[test]
fn calls_return_at_once_and_close_stops_the_workers() {
    let dir = tempfile::tempdir().unwrap();
    let a = long(dir.path(), "a.mp4");
    let b = generate(Kind::ClosedGop, Cont::Mp4);
    let mut s = Service::new(dir.path().join("cache"), ON);
    let quick = |what: &str, t: Instant| {
        assert!(
            t.elapsed() < Duration::from_millis(20),
            "{what}: {:?}",
            t.elapsed()
        );
    };
    let t = Instant::now();
    s.set_files(std::slice::from_ref(&a), None);
    quick("open", t);
    wait("work", || s.thumbnail_progress(0).0 > 0);
    for i in 0..200 {
        let t = Instant::now();
        s.activity();
        s.set_focus(vec![(0, i * S, (i + 10) * S)], (0, i * S));
        s.thumbnail(0, i * S);
        s.peak(0, i * S, (i + 1) * S);
        s.revision();
        quick("scrub", t);
    }
    let t = Instant::now();
    s.set_files(std::slice::from_ref(&b.path), None);
    quick("open another", t);
    let t = Instant::now();
    s.close();
    quick("close", t);
    wait("workers", || s.workers() == 0);
    assert!(
        t.elapsed() < Duration::from_millis(500),
        "{:?}",
        t.elapsed()
    );
}

#[test]
fn work_waits_while_the_user_seeks_and_while_held() {
    let dir = tempfile::tempdir().unwrap();
    let path = long(dir.path(), "a.mp4");
    let mut s = Service::new(dir.path().join("cache"), ON);
    s.set_hold(true);
    s.set_files(std::slice::from_ref(&path), None);
    sleep(Duration::from_millis(400));
    assert_eq!(s.thumbnail_progress(0).0, 0);
    s.set_hold(false);
    wait("work", || s.thumbnail_progress(0).0 > 0);
    s.activity();
    sleep(Duration::from_millis(100));
    let at = s.revision();
    for _ in 0..5 {
        sleep(Duration::from_millis(50));
        s.activity();
    }
    assert!(
        s.revision() - at <= 2,
        "made {} while seeking",
        s.revision() - at
    );
}

#[test]
fn a_file_without_an_index_is_read_once_and_not_while_playing() {
    let dir = tempfile::tempdir().unwrap();
    let path = long(dir.path(), "a.mkv");
    without_cues(&path);
    let mut s = Service::new(dir.path().join("cache"), ON);
    s.set_playing(true);
    s.set_files(std::slice::from_ref(&path), None);
    sleep(Duration::from_millis(800));
    assert_eq!(s.thumbnail_progress(0).0, 0);
    s.set_playing(false);
    wait("previews", || complete(&s, 0));
    assert!(s.thumbnail(0, 599 * S).is_some());
    assert!(s.peak(0, 598 * S, 599 * S).unwrap().max > 8);
}

#[test]
fn switching_previews_off_stops_them_and_clear_empties_the_cache() {
    let fixture = generate(Kind::ClosedGop, Cont::Mp4);
    let dir = tempfile::tempdir().unwrap();
    let off = PreviewConfig {
        thumbnails: false,
        waveform: false,
        ..ON
    };
    let mut s = Service::new(dir.path().into(), off);
    s.set_files(std::slice::from_ref(&fixture.path), None);
    assert_eq!(s.workers(), 0);
    s.set_config(ON);
    wait("previews", || complete(&s, 0));
    idle(&s);
    s.clear_cache();
    wait("cleared", || {
        std::fs::read_dir(dir.path()).unwrap().count() == 0
    });
}

#[test]
fn peaks_appear_first_where_the_user_looks() {
    for name in ["a.mp4", "a.mkv"] {
        let dir = tempfile::tempdir().unwrap();
        let path = long(dir.path(), name);
        let mut s = Service::new(dir.path().join("cache"), ON);
        s.set_hold(true);
        s.set_files(std::slice::from_ref(&path), None);
        s.set_focus(vec![(0, 500 * S, 520 * S)], (0, 500 * S));
        s.set_hold(false);
        wait("peaks in view", || s.peak(0, 505 * S, 506 * S).is_some());
        assert_eq!(s.peak(0, 100 * S, 101 * S), None, "{name}");
        wait("all", || complete(&s, 0));
        assert!(s.peak(0, 505 * S, 506 * S).unwrap().max > 8);
        assert!(s.peak(0, 100 * S, 101 * S).unwrap().max > 8);
    }
}

#[test]
fn a_url_is_never_read_for_previews() {
    let fixture = generate(Kind::ClosedGop, Cont::Mp4);
    let server = sharpcut_testmedia::net::Server::http();
    server
        .state
        .put("/a.mp4", std::fs::read(&fixture.path).unwrap());
    let cache = tempfile::tempdir().unwrap();
    remote::set_cache(cache.path().to_path_buf(), 1 << 30);
    let url = remote::parse_url(&server.url("/a.mp4")).unwrap().0;
    remote::open(&url, None).unwrap();
    let before = server.state.requests().len();
    let dir = tempfile::tempdir().unwrap();
    let mut s = Service::new(dir.path().into(), ON);
    s.set_files(&[url.clone(), fixture.path.clone()], None);
    wait("the local file", || complete(&s, 1));
    idle(&s);
    assert_eq!(s.thumbnail_progress(0), (0, 0));
    assert!(s.peak(0, 0, S).is_none());
    assert_eq!(server.state.requests().len(), before);
    remote::release(&url);
}
