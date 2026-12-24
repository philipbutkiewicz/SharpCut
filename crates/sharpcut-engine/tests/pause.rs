//! Pausing real work. One test per process at a time: it reads the CPU clock.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use sharpcut_engine::export::types::OnExists;
use sharpcut_engine::fs_detect::system_probe;
use sharpcut_engine::jobs::{JobId, JobSpec, JobState, Queue, QueueMsg, TaskReport};
use sharpcut_engine::naming::DEFAULT_TRANSCODE_TEMPLATE;
use sharpcut_engine::settings::Settings;
use sharpcut_engine::tools::detect::{self, DetectOptions};
use sharpcut_engine::tools::inspect::inspect;
use sharpcut_engine::tools::transcode::plan;
use sharpcut_engine::tools::{Destination, ToolEnv, ToolRequest, ToolSpec, TranscodeOptions};
use sharpcut_media::export::Container;
use sharpcut_media::remote;
use sharpcut_media::transcode::{EncoderInfo, Speed, VideoCodec};
use sharpcut_testmedia::net::Server;
use sharpcut_testmedia::{ffmpeg_bin, x264_or_skip};

static ALONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn alone() -> std::sync::MutexGuard<'static, ()> {
    ALONE.lock().unwrap_or_else(|e| e.into_inner())
}

fn source(dir: &Path, seconds: u32) -> PathBuf {
    let path = dir.join("in.mkv");
    let lavfi = format!("testsrc2=s=640x360:r=30:d={seconds}");
    let status = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-y", "-f", "lavfi", "-i", &lavfi])
        .args(["-c:v", "mpeg4", "-q:v", "3"])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    path
}

fn transcode(input: &Path, out: &Path, encoder: &str, hardware: bool) -> JobSpec {
    let inputs = [inspect(1, input, None).unwrap()];
    let request = ToolRequest {
        request_id: 1,
        inputs: vec![1],
        spec: ToolSpec::Transcode {
            options: TranscodeOptions {
                speed: Speed::Fast,
                encoder: Some(encoder.into()),
                container: Container::Mp4,
                ..Default::default()
            },
        },
        dest: Destination::Folder(out.to_path_buf()),
        template: DEFAULT_TRANSCODE_TEMPLATE.into(),
        on_exists: OnExists::AutoNumber,
        write_log: false,
        after: sharpcut_engine::settings::AfterMode::Keep,
    };
    let settings = Settings {
        hardware_encode: hardware,
        ..Default::default()
    };
    let encoders = [EncoderInfo {
        name: encoder.into(),
        codec: VideoCodec::H264,
        hardware,
        ten_bit: false,
        two_pass: !hardware,
    }];
    let probe = system_probe();
    let env = ToolEnv {
        settings: &settings,
        probe: &*probe,
        encoders: &encoders,
        now_ms: 0,
    };
    let mut planned = plan(&request, &inputs, &env);
    assert_eq!(planned.jobs.len(), 1, "{:?}", planned.preview.issues);
    planned.jobs.remove(0)
}

struct Rig {
    queue: Queue,
    msgs: Receiver<QueueMsg>,
}

impl Rig {
    fn new() -> Rig {
        let (tx, msgs) = channel();
        let queue = Queue::new(Arc::new(move |m| {
            let _ = tx.send(m);
        }));
        Rig { queue, msgs }
    }

    fn started(&mut self) {
        loop {
            let m = self.msgs.recv_timeout(Duration::from_secs(60)).unwrap();
            if let Some((id, report)) = self.queue.on_msg(m) {
                assert!(report.is_none(), "ended before it could be paused");
                let views = self.queue.views();
                let view = views.iter().find(|v| v.id == id).unwrap();
                if view.progress.as_ref().is_some_and(|p| p.fraction > 0.0) {
                    return;
                }
            }
        }
    }

    fn finished(&mut self) -> TaskReport {
        loop {
            let m = self.msgs.recv_timeout(Duration::from_secs(120)).unwrap();
            if let Some((_, Some(report))) = self.queue.on_msg(m) {
                return report;
            }
        }
    }

    fn quiet(&mut self, how_long: Duration) {
        let until = Instant::now() + how_long;
        while let Some(left) = until.checked_duration_since(Instant::now()) {
            if let Ok(m) = self.msgs.recv_timeout(left) {
                self.queue.on_msg(m);
            }
        }
    }

    fn state(&self, id: JobId) -> JobState {
        self.queue
            .views()
            .iter()
            .find(|v| v.id == id)
            .unwrap()
            .state
    }
}

#[cfg(unix)]
fn cpu_time() -> Duration {
    // SAFETY: an all zero rusage is valid and the call only writes into it.
    let used = unsafe {
        let mut used: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut used);
        used
    };
    let of = |t: libc::timeval| {
        Duration::from_secs(t.tv_sec as u64) + Duration::from_micros(t.tv_usec as u64)
    };
    of(used.ru_utime) + of(used.ru_stime)
}

/// CPU seconds used per second of a settled pause.
#[cfg(unix)]
fn load(rig: &mut Rig) -> f64 {
    rig.quiet(Duration::from_millis(1500));
    let before = cpu_time();
    rig.quiet(Duration::from_secs(2));
    (cpu_time() - before).as_secs_f64() / 2.0
}

/// One line per decoded frame and audio block.
fn frames(path: &Path) -> String {
    let out = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-f", "framemd5", "-"])
        .output()
        .unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout).unwrap()
}

fn listed(dir: &Path) -> usize {
    std::fs::read_dir(dir).unwrap().count()
}

#[test]
fn a_paused_transcode_rests_and_ends_with_the_same_output() {
    let _alone = alone();
    if !x264_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let input = source(dir.path(), 20);
    let (plain, paused) = (dir.path().join("plain"), dir.path().join("paused"));
    std::fs::create_dir_all(&plain).unwrap();
    std::fs::create_dir_all(&paused).unwrap();

    let mut rig = Rig::new();
    rig.queue.push(transcode(&input, &plain, "libx264", false));
    let reference = rig.finished().outputs.remove(0);

    let id = rig.queue.push(transcode(&input, &paused, "libx264", false));
    rig.started();
    rig.queue.pause(id);
    #[cfg(unix)]
    {
        let load = load(&mut rig);
        println!("CPU while paused: {:.1} % of one core", load * 100.0);
        assert!(load < 0.05, "{load}");
    }
    #[cfg(not(unix))]
    rig.quiet(Duration::from_secs(3));
    assert_eq!(rig.state(id), JobState::Paused);
    rig.queue.resume(id);
    let report = rig.finished();
    assert_eq!(report.error, None);
    assert_eq!(frames(&report.outputs[0]), frames(&reference));
}

#[test]
fn aborting_a_paused_transcode_leaves_nothing() {
    let _alone = alone();
    if !x264_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let input = source(dir.path(), 20);
    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    let mut rig = Rig::new();
    let id = rig.queue.push(transcode(&input, &out, "libx264", false));
    rig.started();
    rig.queue.pause(id);
    rig.quiet(Duration::from_millis(300));
    rig.queue.cancel(id);
    assert!(rig.finished().cancelled);
    assert_eq!(listed(&out), 0);
}

#[test]
fn signal_detection_pauses_too() {
    let _alone = alone();
    let dir = tempfile::tempdir().unwrap();
    let input = source(dir.path(), 120);
    let mut rig = Rig::new();
    let id = rig.queue.push(detect::job(input, DetectOptions::default()));
    rig.started();
    rig.queue.pause(id);
    #[cfg(unix)]
    assert!(load(&mut rig) < 0.05);
    assert_eq!(rig.state(id), JobState::Paused);
    rig.queue.resume(id);
    let report = rig.finished();
    assert!(report.error.is_none() && report.detected.is_some());
}

#[test]
fn a_url_input_survives_a_pause_longer_than_the_stall_timeout() {
    let _alone = alone();
    if !x264_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    remote::set_cache(dir.path().join("cache"), 1 << 30);
    remote::set_stall_timeout(Duration::from_secs(1));
    let server = Server::http();
    let data = std::fs::read(source(dir.path(), 20)).unwrap();
    server.put("/in.mkv", data);
    server
        .throttle_ms
        .store(3, std::sync::atomic::Ordering::SeqCst);
    let url = PathBuf::from(server.url("/in.mkv"));
    remote::open(&url, None).unwrap();
    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    let mut rig = Rig::new();
    let id = rig.queue.push(transcode(&url, &out, "libx264", false));
    rig.started();
    rig.queue.pause(id);
    rig.quiet(Duration::from_secs(4));
    rig.queue.resume(id);
    let report = rig.finished();
    assert_eq!(report.error, None);
    assert_eq!(report.outputs.len(), 1);
}

/// Hardware encoders must take up again after a long rest.
#[cfg(target_os = "macos")]
#[test]
fn videotoolbox_resumes_after_a_long_pause() {
    resumes_after_a_long_pause("h264_videotoolbox");
}

#[cfg(target_os = "linux")]
#[test]
fn vaapi_resumes_after_a_long_pause() {
    let found = sharpcut_media::transcode::detect_encoders(true);
    if !found.iter().any(|e| e.name == "h264_vaapi") {
        println!("SKIPPED: no h264_vaapi");
        return;
    }
    resumes_after_a_long_pause("h264_vaapi");
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn resumes_after_a_long_pause(encoder: &str) {
    let _alone = alone();
    let secs = std::env::var("SHARPCUT_PAUSE_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(5);
    let dir = tempfile::tempdir().unwrap();
    let input = source(dir.path(), 60);
    let mut rig = Rig::new();
    let job = transcode(&input, dir.path(), encoder, true);
    let id = rig.queue.push(job);
    rig.started();
    rig.queue.pause(id);
    rig.quiet(Duration::from_secs(secs));
    rig.queue.resume(id);
    let report = rig.finished();
    assert_eq!(report.error, None);
    assert_eq!(
        frames(&report.outputs[0])
            .lines()
            .filter(|l| l.starts_with("0,"))
            .count(),
        1800
    );
}
