use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock, Weak};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    ClosedGop,
    OpenGopH264,
    OpenGopHevc,
    BFrames,
    Ntsc2997,
    Vfr,
    AudioOffset,
    Hdr10Hevc10,
    TwoAudio,
    SubtitleTrack,
    AttachedPicture,
    Interlaced,
    IntraOnly,
    /// 30 min, 1 keyframe per 10 s, 160x90
    LongSparse,
    Hd1080,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Cont {
    Mp4,
    Mov,
    Mkv,
    Ts,
}

impl Cont {
    fn ext(self) -> &'static str {
        match self {
            Cont::Mp4 => "mp4",
            Cont::Mov => "mov",
            Cont::Mkv => "mkv",
            Cont::Ts => "ts",
        }
    }
}

/// Keeps the backing temp dir alive while any clone exists.
#[derive(Clone)]
pub struct Fixture {
    pub path: PathBuf,
    _dir: Arc<tempfile::TempDir>,
}

const SECONDS: u32 = 12;
const BLOCKS: usize = 18;
const HI: u8 = 224;
const LO: u8 = 32;

/// `SHARPCUT_FFMPEG`, else `ffmpeg` on `PATH`.
pub fn ffmpeg_bin() -> &'static PathBuf {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        if let Some(p) = std::env::var_os("SHARPCUT_FFMPEG").filter(|p| !p.is_empty()) {
            let p = PathBuf::from(p);
            assert!(p.is_file(), "SHARPCUT_FFMPEG: no file at {}", p.display());
            return p;
        }
        on_path("ffmpeg").unwrap_or_else(|| {
            panic!("ffmpeg not found: set SHARPCUT_FFMPEG to the ffmpeg program or add it to PATH")
        })
    })
}

/// The `ffprobe` next to [`ffmpeg_bin`].
pub fn ffprobe_bin() -> &'static PathBuf {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let p = ffmpeg_bin().with_file_name(exe_name("ffprobe"));
        assert!(
            p.is_file(),
            "ffprobe not found at {}: it must be next to ffmpeg (SHARPCUT_FFMPEG or PATH)",
            p.display()
        );
        p
    })
}

fn exe_name(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

fn on_path(name: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .map(|d| d.join(exe_name(name)))
        .find(|p| p.is_file())
}

pub fn encoder_available(name: &str) -> bool {
    static LIST: OnceLock<String> = OnceLock::new();
    let list = LIST.get_or_init(|| {
        let out = Command::new(ffmpeg_bin())
            .args(["-hide_banner", "-encoders"])
            .output()
            .expect("run ffmpeg");
        String::from_utf8_lossy(&out.stdout).into_owned()
    });
    list.lines()
        .any(|l| l.split_whitespace().nth(1) == Some(name))
}

/// False means skip: libx264 is missing and `SHARPCUT_ALLOW_NO_X264=1`. Panics when it is missing otherwise.
pub fn x264_or_skip() -> bool {
    encoder_or_skip("libx264", "SHARPCUT_ALLOW_NO_X264")
}

/// Like [`x264_or_skip`], for libx265 and `SHARPCUT_ALLOW_NO_X265=1`.
pub fn x265_or_skip() -> bool {
    encoder_or_skip("libx265", "SHARPCUT_ALLOW_NO_X265")
}

fn encoder_or_skip(encoder: &str, opt_out: &str) -> bool {
    if encoder_available(encoder) {
        return true;
    }
    if std::env::var(opt_out).as_deref() == Ok("1") {
        // Not `eprintln!`: the test harness captures that for passing tests.
        let _ = writeln!(
            std::io::stderr(),
            "SKIPPED: {encoder} missing ({opt_out}=1)"
        );
        return false;
    }
    panic!("{encoder} is not available in ffmpeg; set {opt_out}=1 to skip");
}

/// Frame `n` as 8-bit yuv420p: two marker blocks then 16 counter bits in a strip across the top.
pub fn counter_frame_yuv420(n: u32, w: usize, h: usize) -> Vec<u8> {
    let mut y = vec![128u8; w * h];
    fill_strip(&mut y, n, w, h);
    let mut out = y;
    out.resize(w * h + 2 * (w / 2) * (h / 2), 128);
    out
}

fn strip_geometry(w: usize, h: usize) -> (usize, usize) {
    ((w / BLOCKS).max(1), (h / 4).max(2))
}

fn fill_strip(y: &mut [u8], n: u32, w: usize, h: usize) {
    let (bw, sh) = strip_geometry(w, h);
    for b in 0..BLOCKS {
        let v = match b {
            0 => HI,
            1 => LO,
            _ => {
                if (n >> (15 - (b - 2))) & 1 == 1 {
                    HI
                } else {
                    LO
                }
            }
        };
        for row in 0..sh {
            let o = row * w + b * bw;
            y[o..o + bw].fill(v);
        }
    }
}

struct Spec {
    w: usize,
    h: usize,
    /// input frame rate as num/den
    rate: (u32, u32),
    frames: u32,
    audio: Vec<u32>,
    audio_offset: Option<f32>,
    video_args: Vec<String>,
    fast: bool,
}

fn args(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

fn x264(params: &str) -> Vec<String> {
    args(&[
        "-c:v",
        "libx264",
        "-pix_fmt",
        "yuv420p",
        "-x264-params",
        params,
    ])
}

fn spec(kind: Kind) -> Spec {
    let mut s = Spec {
        w: 320,
        h: 180,
        rate: (30, 1),
        frames: 0,
        audio: vec![440],
        audio_offset: None,
        video_args: x264("keyint=30:min-keyint=30:scenecut=0:open-gop=0:bframes=2"),
        fast: false,
    };
    match kind {
        Kind::ClosedGop | Kind::SubtitleTrack | Kind::AttachedPicture => {}
        Kind::OpenGopH264 => {
            s.video_args =
                x264("keyint=30:min-keyint=30:scenecut=0:open-gop=1:bframes=3:b-adapt=0");
        }
        Kind::OpenGopHevc => {
            s.video_args = args(&[
                "-c:v",
                "libx265",
                "-pix_fmt",
                "yuv420p",
                "-x265-params",
                "keyint=30:min-keyint=30:scenecut=0:open-gop=1:bframes=3:b-adapt=0:log-level=error",
            ]);
        }
        Kind::BFrames => {
            s.video_args =
                x264("keyint=30:min-keyint=30:scenecut=0:open-gop=0:bframes=4:b-adapt=0");
        }
        Kind::Ntsc2997 => s.rate = (30000, 1001),
        Kind::Vfr => {
            s.video_args.extend(args(&[
                "-vf",
                "settb=1/1000,setpts='(N/30+0.01*mod(N,3))/TB'",
                "-enc_time_base",
                "1/1000",
                "-fps_mode",
                "passthrough",
            ]));
        }
        Kind::AudioOffset => s.audio_offset = Some(0.5),
        Kind::Hdr10Hevc10 => {
            s.video_args = args(&[
                "-c:v",
                "libx265",
                "-pix_fmt",
                "yuv420p10le",
                "-x265-params",
                "keyint=30:min-keyint=30:scenecut=0:log-level=error:hdr10=1:repeat-headers=1:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1):max-cll=1000,400",
            ]);
        }
        Kind::TwoAudio => s.audio = vec![440, 880],
        Kind::Interlaced => {
            s.video_args = x264("keyint=30:min-keyint=30:scenecut=0:open-gop=0:bframes=2:tff=1");
            s.video_args.extend(args(&["-vf", "setfield=tff"]));
        }
        Kind::IntraOnly => {
            s.video_args = args(&["-c:v", "mjpeg", "-pix_fmt", "yuvj420p", "-q:v", "3"]);
        }
        Kind::LongSparse => {
            s.w = 160;
            s.h = 90;
            s.rate = (10, 1);
            s.frames = 1800 * 10;
            s.audio.clear();
            s.fast = true;
            s.video_args = x264("keyint=100:min-keyint=100:scenecut=0:open-gop=0:bframes=0");
        }
        Kind::Hd1080 => {
            s.w = 1920;
            s.h = 1080;
            s.fast = true;
        }
    }
    if s.frames == 0 {
        s.frames = (s.rate.0 as u64 * SECONDS as u64 / s.rate.1 as u64) as u32;
    }
    s
}

pub fn generate(kind: Kind, cont: Cont) -> Fixture {
    type Slot = Arc<Mutex<Option<(PathBuf, Weak<tempfile::TempDir>)>>>;
    type Cache = Mutex<HashMap<(Kind, Cont), Slot>>;
    static CACHE: OnceLock<Cache> = OnceLock::new();
    // The map lock is dropped here so one slow fixture does not block the others.
    let slot = CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry((kind, cont))
        .or_default()
        .clone();
    let mut cached = slot.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((path, weak)) = cached.as_ref()
        && let Some(dir) = weak.upgrade()
    {
        return Fixture {
            path: path.clone(),
            _dir: dir,
        };
    }
    let dir = Arc::new(make_dir());
    let path = dir.path().join(format!("{kind:?}.{}", cont.ext()));
    build(kind, cont, dir.path(), &path);
    *cached = Some((path.clone(), Arc::downgrade(&dir)));
    Fixture { path, _dir: dir }
}

pub(crate) fn make_dir() -> tempfile::TempDir {
    let b = tempfile::Builder::new().prefix("sharpcut-fx-").tempdir_in(
        std::env::var_os("SHARPCUT_SCRATCH")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir),
    );
    let dir = b.expect("create fixture dir");
    assert!(
        dir.path().is_absolute(),
        "SHARPCUT_SCRATCH must be absolute"
    );
    dir
}

fn run(dir: &Path, args: &[String], what: &str) {
    let out = Command::new(ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()
        .expect("run ffmpeg");
    assert!(
        out.status.success(),
        "ffmpeg {what} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn build(kind: Kind, cont: Cont, dir: &Path, out: &Path) {
    let needs_x264 = !matches!(kind, Kind::IntraOnly);
    if needs_x264 && !matches!(kind, Kind::OpenGopHevc | Kind::Hdr10Hevc10) {
        assert!(
            encoder_available("libx264"),
            "libx264 is not available in ffmpeg"
        );
    }
    if matches!(kind, Kind::OpenGopHevc | Kind::Hdr10Hevc10) {
        assert!(encoder_available("libx265"), "libx265 is not available");
    }
    let sp = spec(kind);
    let mut a: Vec<String> = args(&[
        "-f",
        "rawvideo",
        "-pix_fmt",
        "yuv420p",
        "-s",
        &format!("{}x{}", sp.w, sp.h),
        "-framerate",
        &format!("{}/{}", sp.rate.0, sp.rate.1),
        "-i",
        "-",
    ]);
    let mut inputs = 1;
    let mut audio_in = Vec::new();
    for hz in &sp.audio {
        if let Some(off) = sp.audio_offset {
            a.extend(args(&["-itsoffset", &off.to_string()]));
        }
        a.extend(args(&[
            "-f",
            "lavfi",
            "-t",
            &SECONDS.to_string(),
            "-i",
            &format!("sine=frequency={hz}:sample_rate=48000"),
        ]));
        audio_in.push(inputs);
        inputs += 1;
    }
    let mut maps: Vec<String> = args(&["-map", "0:v"]);
    for i in &audio_in {
        maps.extend(args(&["-map", &format!("{i}:a")]));
    }
    let mut tail: Vec<String> = Vec::new();
    if !audio_in.is_empty() {
        tail.extend(args(&["-c:a", "aac", "-b:a", "96k"]));
    }
    match kind {
        Kind::SubtitleTrack => {
            let srt = dir.join("subs.srt");
            std::fs::write(
                &srt,
                "1\n00:00:01,000 --> 00:00:03,000\nHello\n\n2\n00:00:05,000 --> 00:00:07,000\nWorld\n",
            )
            .unwrap();
            a.extend(args(&["-i", "subs.srt"]));
            maps.extend(args(&["-map", &format!("{inputs}:s")]));
            let codec = match cont {
                Cont::Mp4 | Cont::Mov => "mov_text",
                Cont::Mkv => "srt",
                Cont::Ts => panic!("SubtitleTrack is not supported in ts"),
            };
            tail.extend(args(&["-c:s", codec]));
        }
        Kind::AttachedPicture => {
            let jpg = dir.join("cover.jpg");
            run(
                dir,
                &args(&[
                    "-f",
                    "lavfi",
                    "-i",
                    "color=c=blue:s=64x64",
                    "-frames:v",
                    "1",
                    jpg.to_str().unwrap(),
                ]),
                "cover",
            );
            match cont {
                Cont::Mp4 | Cont::Mov => {
                    a.extend(args(&["-i", "cover.jpg"]));
                    maps.extend(args(&["-map", &format!("{inputs}:v")]));
                    tail.extend(args(&[
                        "-c:v:1",
                        "mjpeg",
                        "-disposition:v:1",
                        "attached_pic",
                    ]));
                }
                Cont::Mkv => tail.extend(args(&[
                    "-attach",
                    "cover.jpg",
                    "-metadata:s:t:0",
                    "mimetype=image/jpeg",
                ])),
                Cont::Ts => panic!("AttachedPicture is not supported in ts"),
            }
        }
        _ => {}
    }
    a.extend(maps);
    a.extend(sp.video_args.iter().cloned());
    if sp.fast {
        a.extend(args(&["-preset", "ultrafast"]));
    }
    a.extend(tail);
    if cont == Cont::Mov {
        a.extend(args(&["-f", "mov"]));
    }
    a.push(out.to_str().unwrap().to_string());

    let mut child = Command::new(ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(&a)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn ffmpeg");
    let mut stdin = child.stdin.take().unwrap();
    let (w, h, frames) = (sp.w, sp.h, sp.frames);
    let feeder = std::thread::spawn(move || {
        let mut y = vec![128u8; w * h];
        let mut frame = vec![128u8; w * h + 2 * (w / 2) * (h / 2)];
        for n in 0..frames {
            fill_strip(&mut y, n & 0xffff, w, h);
            frame[..w * h].copy_from_slice(&y);
            if stdin.write_all(&frame).is_err() {
                break;
            }
        }
    });
    let output = child.wait_with_output().expect("wait ffmpeg");
    feeder.join().unwrap();
    assert!(
        output.status.success(),
        "ffmpeg generate {kind:?}/{cont:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
