use std::path::{Path, PathBuf};
use std::process::Command;

use sharpcut_media::Rational;
use sharpcut_media::export::Container;
use sharpcut_media::transcode::*;
use sharpcut_testmedia::{ffmpeg_bin, inspect, x264_or_skip};

const W: usize = 320;
const H: usize = 240;

struct Dir(tempfile::TempDir);

impl Dir {
    fn new() -> Dir {
        Dir(tempfile::tempdir().unwrap())
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn ffmpeg(&self, args: &[&str]) -> (Vec<u8>, String) {
        let out = Command::new(ffmpeg_bin())
            .args(["-hide_banner", "-y"])
            .args(args)
            .current_dir(self.0.path())
            .output()
            .expect("run ffmpeg");
        let log = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(out.status.success(), "{args:?}: {log}");
        (out.stdout, log)
    }

    /// A lossless source from a lavfi graph.
    fn source(&self, name: &str, graph: &str) -> PathBuf {
        self.ffmpeg(&["-f", "lavfi", "-i", graph, "-c:v", "ffv1", name]);
        self.file(name)
    }

    /// A textured still with a box crossing it, `frames` pictures at `rate`.
    fn moving(&self, name: &str, rate: &str, frames: u32) -> PathBuf {
        let graph = format!(
            "mandelbrot=s={W}x{H}:r={rate},trim=end_frame=1,loop=-1:1,setpts=N/({rate})/TB[bg];\
             color=white:s=40x60:r={rate}[box];\
             [bg][box]overlay=x='20+mod(n*6,260)':y=90,format=yuv420p,setfield=prog,\
             trim=end_frame={frames}"
        );
        self.source(name, &graph)
    }

    fn filtered(&self, input: &Path, name: &str, vf: &str) -> PathBuf {
        let input = input.to_str().unwrap();
        self.ffmpeg(&["-i", input, "-vf", vf, "-c:v", "ffv1", name]);
        self.file(name)
    }

    /// Pictures flagged by a block comb detector.
    fn combed(&self, path: &Path) -> usize {
        let path = path.to_str().unwrap();
        let vf = "setfield=prog,fieldmatch=order=tff:mode=pc:combmatch=full,showinfo";
        let (_, log) = self.ffmpeg(&["-i", path, "-vf", vf, "-f", "null", "-"]);
        log.matches(" i:T").count() + log.matches(" i:B").count()
    }

    /// Lowest luma PSNR over pictures `range` of `b` against those `skip` later in `a`.
    fn psnr(&self, a: &Path, b: &Path, skip: usize, range: std::ops::Range<usize>) -> f64 {
        let (a, b) = (self.luma(a), self.luma(b));
        range
            .map(|i| {
                let mse = a[i + skip]
                    .iter()
                    .zip(&b[i])
                    .map(|(x, y)| (f64::from(*x) - f64::from(*y)).powi(2))
                    .sum::<f64>()
                    / b[i].len() as f64;
                10.0 * (255.0 * 255.0 / mse.max(1e-9)).log10()
            })
            .fold(f64::MAX, f64::min)
    }

    /// Y, U and V planes of every picture, 8-bit 4:2:0.
    fn planes(&self, path: &Path) -> Vec<[Vec<u8>; 3]> {
        let s = &inspect(path).streams[0];
        let (w, h) = (s.width as usize, s.height as usize);
        let path = path.to_str().unwrap();
        let (raw, _) = self.ffmpeg(&[
            "-i",
            path,
            "-map",
            "0:v:0",
            "-fps_mode",
            "passthrough",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "yuv420p",
            "-",
        ]);
        raw.chunks_exact(w * h * 3 / 2)
            .map(|f| {
                let (y, c) = f.split_at(w * h);
                let (u, v) = c.split_at(w * h / 4);
                [y.to_vec(), u.to_vec(), v.to_vec()]
            })
            .collect()
    }

    fn luma(&self, path: &Path) -> Vec<Vec<u8>> {
        self.planes(path)
            .into_iter()
            .map(|p| p.into_iter().next().unwrap())
            .collect()
    }
}

fn job(input: &Path, output: &Path, filters: Filters) -> TranscodeJob {
    TranscodeJob {
        inputs: vec![InputSpec {
            path: input.into(),
            range: None,
        }],
        output: output.into(),
        container: Container::Mkv,
        video: VideoTarget {
            encoder: "libx264".into(),
            size: None,
            fps: None,
            scaler: Scaler::Bicubic,
            speed: Speed::Fast,
            rate: RateControl::Quality(100),
            hdr: HdrMode::Keep,
            deinterlace: false,
            filters,
            auto_deinterlace: false,
            display: None,
            stretch: false,
        },
        audio: AudioTarget::Copy,
        subtitles: true,
        chapters: Vec::new(),
        threads: 4,
        tracks: None,
        extras: None,
        planned: None,
    }
}

fn encode(dir: &Dir, input: &Path, name: &str, filters: Filters) -> PathBuf {
    let out = dir.file(name);
    transcode(&job(input, &out, filters), &|_| {}, &|| false).expect("transcode");
    out
}

fn frames(path: &Path) -> usize {
    inspect(path).video_pts_us.len()
}

fn fps(path: &Path) -> f64 {
    let (n, d) = inspect(path).streams[0].avg_frame_rate;
    f64::from(n) / f64::from(d)
}

fn order(path: &Path) -> String {
    inspect(path).streams[0].field_order.clone()
}

fn size(path: &Path) -> (u32, u32) {
    let s = &inspect(path).streams[0];
    (s.width, s.height)
}

#[test]
fn detelecine_restores_film_frames() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let film = dir.moving("film.mkv", "24000/1001", 96);
    let tv = dir.filtered(&film, "tv.mkv", "telecine=pattern=23");
    assert_eq!(frames(&tv), 120);
    // FFmpeg's x86 pullup SIMD picks wrong frames.
    let methods: &[Detelecine] = if cfg!(target_arch = "x86_64") {
        &[Detelecine::FieldMatch]
    } else {
        &[Detelecine::Pullup, Detelecine::FieldMatch]
    };
    for &method in methods {
        let out = encode(
            &dir,
            &tv,
            "out.mkv",
            Filters {
                detelecine: Some(method),
                ..Filters::default()
            },
        );
        let n = frames(&out);
        assert!((93..=96).contains(&n), "{method:?}: {n}");
        assert!(
            (fps(&out) - 23.976).abs() < 0.3,
            "{method:?}: {}",
            fps(&out)
        );
        assert_eq!(dir.combed(&out), 0, "{method:?}");
        assert_eq!(order(&out), "progressive", "{method:?}");
        // pullup drops the first film frame.
        let skip = usize::from(method == Detelecine::Pullup);
        let psnr = dir.psnr(&film, &out, skip, 4..90);
        assert!(psnr > 35.0, "{method:?}: {psnr}");
        let pts = inspect(&out).video_pts_us;
        for i in [0, 45, 89] {
            let film_time = ((i + skip) as f64 * 1001.0 / 24000.0 * 1e6) as i64;
            let late = pts[i] - film_time;
            assert!(late.abs() < 90_000, "{method:?} frame {i}: {late}");
        }
    }
}

#[test]
fn decomb_touches_only_combed_pictures() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let fast = dir.moving("fast.mkv", "50", 100);
    let combed = dir.filtered(&fast, "combed.mkv", "interlace=lowpass=off,setfield=prog");
    let clean = dir.moving("clean.mkv", "25", 50);
    dir.ffmpeg(&[
        "-i",
        "clean.mkv",
        "-i",
        "combed.mkv",
        "-filter_complex",
        "[0][1]concat=n=2",
        "-c:v",
        "ffv1",
        "mix.mkv",
    ]);
    assert!(combed.exists() && clean.exists());
    let mix = dir.file("mix.mkv");
    assert_eq!(dir.combed(&mix), 50);
    let run = |combed_only, name| {
        let deinterlace = Some(Deinterlace {
            combed_only,
            ..Deinterlace::default()
        });
        encode(
            &dir,
            &mix,
            name,
            Filters {
                deinterlace,
                ..Filters::default()
            },
        )
    };
    let decomb = run(true, "decomb.mkv");
    let all = run(false, "all.mkv");
    assert_eq!(frames(&decomb), 100);
    assert_eq!(dir.combed(&decomb), 0);
    let kept = dir.psnr(&mix, &decomb, 0, 1..49);
    assert!(kept > 45.0, "progressive pictures changed: {kept}");
    let filtered = dir.psnr(&mix, &all, 0, 1..49);
    assert!(filtered < kept - 3.0, "{filtered} {kept}");

    // Bobbed, only the combed half doubles, and the length stays.
    let deinterlace = Some(Deinterlace {
        combed_only: true,
        bob: true,
        ..Deinterlace::default()
    });
    let filters = Filters {
        deinterlace,
        ..Filters::default()
    };
    let bob = encode(&dir, &mix, "bob.mkv", filters);
    let f = inspect(&bob);
    assert!((148..=151).contains(&frames(&bob)), "{}", frames(&bob));
    assert_eq!(f.decode_errors + f.dts_errors, 0);
    let length = f.video_end_us.unwrap() - f.first_video_pts_us.unwrap();
    assert!((length - 4_000_000).abs() < 50_000, "{length}");
    assert_eq!(dir.combed(&bob), 0);
}

#[test]
fn every_deinterlacer_sends_frames_or_fields() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let fast = dir.moving("fast.mkv", "50", 100);
    let woven = dir.filtered(&fast, "woven.mkv", "interlace=scan=tff:lowpass=off");
    for method in [
        DeinterlaceMethod::Yadif,
        DeinterlaceMethod::Bwdif,
        DeinterlaceMethod::W3fdif,
        DeinterlaceMethod::Estdif,
    ] {
        for bob in [false, true] {
            let deinterlace = Some(Deinterlace {
                method,
                bob,
                ..Deinterlace::default()
            });
            let out = encode(
                &dir,
                &woven,
                "out.mkv",
                Filters {
                    deinterlace,
                    ..Filters::default()
                },
            );
            let what = format!("{method:?} bob {bob}");
            assert_eq!(frames(&out), if bob { 100 } else { 50 }, "{what}");
            let rate = if bob { 50.0 } else { 25.0 };
            assert!((fps(&out) - rate).abs() < 0.5, "{what}: {}", fps(&out));
            assert_eq!(order(&out), "progressive", "{what}");
            assert_eq!(dir.combed(&out), 0, "{what}");
            let f = inspect(&out);
            assert_eq!(f.decode_errors + f.dts_errors, 0, "{what}");
            let end = f.video_end_us.unwrap() - f.first_video_pts_us.unwrap();
            assert!((end - 2_000_000).abs() < 50_000, "{what}: {end}");
            if bob {
                let psnr = dir.psnr(&fast, &out, 0, 2..98);
                assert!(psnr > 25.0, "{what}: {psnr}");
            }
        }
    }
}

#[test]
fn interlaced_output_has_the_asked_field_order() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let fast = dir.moving("fast.mkv", "50", 100);
    for (first, tag) in [(FieldOrder::Top, "t"), (FieldOrder::Bottom, "b")] {
        let filters = Filters {
            interlace: Some(first),
            ..Filters::default()
        };
        let out = encode(&dir, &fast, "out.mkv", filters);
        assert_eq!(frames(&out), 50, "{first:?}");
        assert!((fps(&out) - 25.0).abs() < 0.5);
        assert!(order(&out).starts_with(tag), "{first:?}: {}", order(&out));
        assert!(dir.combed(&out) > 45);
        // A wrong order judders: each field must come back where it was.
        let back = dir.filtered(&out, "back.mkv", "bwdif=mode=send_field");
        let psnr = dir.psnr(&fast, &back, 0, 2..98);
        assert!(psnr > 25.0, "{first:?}: {psnr}");

        // Interlaced already: only the order changes.
        let woven = dir.filtered(&fast, "woven.mkv", "interlace=scan=tff:lowpass=off");
        let again = encode(
            &dir,
            &woven,
            "again.mkv",
            Filters {
                interlace: Some(first),
                ..Filters::default()
            },
        );
        assert_eq!(frames(&again), 50);
        assert!(order(&again).starts_with(tag), "{}", order(&again));
    }
}

#[test]
fn a_flip_by_the_display_matrix_swaps_the_fields() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let fast = dir.moving("fast.mkv", "50", 100);
    let woven = dir.filtered(&fast, "woven.mkv", "interlace=scan=tff:lowpass=off");
    for (matrix, upright) in [
        (&["-display_rotation", "180"][..], "hflip,vflip"),
        (&["-display_rotation", "0", "-display_vflip"], "vflip"),
        (&["-display_rotation", "0", "-display_hflip"], "hflip"),
    ] {
        let turned = dir.file("turned.mkv");
        let status = Command::new(ffmpeg_bin())
            .args(["-v", "error", "-y"])
            .args(matrix)
            .arg("-i")
            .arg(&woven)
            .args(["-c", "copy"])
            .arg(&turned)
            .status()
            .unwrap();
        assert!(status.success());
        for (vflip, then) in [
            (false, upright.to_string()),
            (true, format!("{upright},vflip")),
        ] {
            let filters = Filters {
                vflip,
                ..Filters::default()
            };
            let out = encode(&dir, &turned, "out.mkv", filters);
            let back = dir.filtered(&out, "back.mkv", "bwdif=mode=send_field");
            let wanted = dir.filtered(&fast, "wanted.mkv", &then);
            let psnr = dir.psnr(&wanted, &back, 0, 2..98);
            // 40 dB in order, 23 with the fields swapped.
            assert!(psnr > 30.0, "{matrix:?} {vflip}: {psnr}");
        }
    }
}

#[test]
fn a_dvd_raster_turned_by_the_display_matrix_is_deinterlaced() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let fast = dir.moving("fast.mkv", "50", 100);
    let woven = dir.filtered(&fast, "woven.mkv", "interlace=scan=tff:lowpass=off");
    for (angle, kept) in [("0", true), ("180", true), ("90", false), ("270", false)] {
        let turned = dir.file("turned.mkv");
        let status = Command::new(ffmpeg_bin())
            .args(["-v", "error", "-y", "-display_rotation", angle, "-i"])
            .arg(&woven)
            .args(["-c", "copy"])
            .arg(&turned)
            .status()
            .unwrap();
        assert!(status.success());
        let out = dir.file("out.mpg");
        let mut j = job(&turned, &out, Filters::default());
        j.container = Container::MpegPs;
        j.video.encoder = "mpeg2video".into();
        j.video.size = Some(size(&woven));
        j.video.auto_deinterlace = true;
        transcode(&j, &|_| {}, &|| false).expect("transcode");
        let shown = Command::new(ffmpeg_bin())
            .args(["-hide_banner", "-i"])
            .arg(&out)
            .args(["-vf", "showinfo", "-frames:v", "5", "-f", "null", "-"])
            .output()
            .unwrap();
        let shown = String::from_utf8_lossy(&shown.stderr).into_owned();
        assert_eq!(shown.contains(" i:P "), !kept, "{angle}: {shown}");
    }
}

#[test]
fn slow_pictures_interlace_without_losing_any() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let src = dir.moving("p25.mkv", "25", 50);
    let filters = Filters {
        interlace: Some(FieldOrder::Top),
        ..Filters::default()
    };
    let out = encode(&dir, &src, "out.mkv", filters);
    assert_eq!(frames(&out), 50);
    assert!(order(&out).starts_with('t'), "{}", order(&out));
    assert_eq!(dir.combed(&out), 0);
}

#[test]
fn interlacing_needs_an_encoder_that_codes_fields() {
    let dir = Dir::new();
    let src = dir.moving("p25.mkv", "25", 10);
    for encoder in ["libx265", "libsvtav1", "libvpx-vp9", "dnxhd"] {
        let filters = Filters {
            interlace: Some(FieldOrder::Top),
            ..Filters::default()
        };
        let mut j = job(&src, &dir.file("out.mkv"), filters);
        j.video.encoder = encoder.into();
        assert!(
            matches!(
                transcode(&j, &|_| {}, &|| false),
                Err(TranscodeError::Encoder { .. })
            ),
            "{encoder}"
        );
    }
}

/// Luma 40, 90 above 140, 200.
fn quadrants(dir: &Dir, name: &str) -> PathBuf {
    dir.source(
        name,
        "color=s=160x120:r=25:d=0.4,format=yuv420p,\
         geq=lum='if(lt(X,W/2),if(lt(Y,H/2),40,140),if(lt(Y,H/2),90,200))':cb=128:cr=128",
    )
}

fn corners(dir: &Dir, path: &Path) -> [u8; 4] {
    let (w, h) = size(path);
    let (w, h) = (w as usize, h as usize);
    let y = &dir.luma(path)[0];
    let at = |x: usize, row: usize| {
        let v = y[row * w + x];
        *[40u8, 90, 140, 200]
            .iter()
            .min_by_key(|c| c.abs_diff(v))
            .unwrap()
    };
    [at(2, 2), at(w - 3, 2), at(2, h - 3), at(w - 3, h - 3)]
}

#[test]
fn rotate_flip_and_crop() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let src = quadrants(&dir, "q.mkv");
    let none = Filters::default();
    let cases = [
        (
            Filters {
                rotate: Rotate::Quarter,
                ..none.clone()
            },
            (120, 160),
            [140, 40, 200, 90],
        ),
        (
            Filters {
                rotate: Rotate::Half,
                ..none.clone()
            },
            (160, 120),
            [200, 140, 90, 40],
        ),
        (
            Filters {
                rotate: Rotate::ThreeQuarters,
                ..none.clone()
            },
            (120, 160),
            [90, 200, 40, 140],
        ),
        (
            Filters {
                hflip: true,
                ..none.clone()
            },
            (160, 120),
            [90, 40, 200, 140],
        ),
        (
            Filters {
                vflip: true,
                ..none.clone()
            },
            (160, 120),
            [140, 200, 40, 90],
        ),
        // Cropped after turning: the left of the turned picture goes.
        (
            Filters {
                rotate: Rotate::Quarter,
                crop: Crop {
                    left: 60,
                    ..Crop::default()
                },
                ..none.clone()
            },
            (60, 160),
            [40, 40, 90, 90],
        ),
        (
            Filters {
                crop: Crop {
                    left: 17,
                    right: 0,
                    top: 9,
                    bottom: 2,
                },
                ..none.clone()
            },
            (144, 110),
            [40, 90, 140, 200],
        ),
    ];
    for (filters, want_size, want) in cases {
        assert_eq!(filters.shape((160, 120)), want_size, "{filters:?}");
        let out = encode(&dir, &src, "out.mkv", filters.clone());
        assert_eq!(size(&out), want_size, "{filters:?}");
        assert_eq!(corners(&dir, &out), want, "{filters:?}");
    }
}

#[test]
fn cropping_everything_is_refused() {
    let dir = Dir::new();
    let src = quadrants(&dir, "q.mkv");
    let filters = Filters {
        crop: Crop {
            left: 80,
            right: 80,
            ..Crop::default()
        },
        ..Filters::default()
    };
    let j = job(&src, &dir.file("out.mkv"), filters);
    assert!(transcode(&j, &|_| {}, &|| false).is_err());
}

#[test]
fn grayscale_leaves_no_colour() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    for (name, format) in [("8.mkv", "yuv420p"), ("10.mkv", "yuv420p10le")] {
        let src = dir.source(
            name,
            &format!("testsrc2=s=320x240:r=25:d=0.4,format={format}"),
        );
        let out = encode(
            &dir,
            &src,
            "out.mkv",
            Filters {
                grayscale: true,
                ..Filters::default()
            },
        );
        let p = &dir.planes(&out)[0];
        for plane in &p[1..] {
            assert!(plane.iter().all(|&v| v.abs_diff(128) <= 2), "{format}");
        }
        assert!(p[0].iter().max() > Some(&200), "{format}");
    }
}

/// Mean step between horizontal neighbours.
fn roughness(plane: &[u8], width: usize) -> f64 {
    let steps = plane
        .chunks(width)
        .flat_map(|row| row.windows(2).map(|w| f64::from(w[0].abs_diff(w[1]))));
    steps.clone().sum::<f64>() / steps.count() as f64
}

#[test]
fn noise_sharpness_and_chroma_filters_change_the_picture() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let noisy = dir.source(
        "noisy.mkv",
        &format!("color=c=0x608040:s={W}x{H}:r=25:d=0.4,format=yuv420p,noise=alls=10:allf=t"),
    );
    let soft = dir.moving("soft.mkv", "25", 10);
    let measure = |src: &Path, filters: Filters, plane: usize| {
        let out = encode(&dir, src, "out.mkv", filters);
        let width = if plane == 0 { W } else { W / 2 };
        roughness(&dir.planes(&out)[5][plane], width)
    };
    let plain = measure(&noisy, Filters::default(), 0);
    for method in [DenoiseMethod::Hqdn3d, DenoiseMethod::Nlmeans] {
        let mut last = plain;
        for strength in [Strength::Light, Strength::Medium, Strength::Strong] {
            let denoise = Some(Denoise { method, strength });
            let filters = Filters {
                denoise,
                ..Filters::default()
            };
            let r = measure(&noisy, filters, 0);
            assert!(r < last * 1.02, "{method:?} {strength:?}: {r} {last}");
            last = r;
        }
        assert!(last < plain * 0.8, "{method:?}: {last} {plain}");
    }
    let chroma = measure(&noisy, Filters::default(), 1);
    let smooth = Filters {
        chroma_smooth: Some(Strength::Strong),
        ..Filters::default()
    };
    let r = measure(&noisy, smooth, 1);
    assert!(r < chroma * 0.8, "{r} {chroma}");

    let plain = measure(&soft, Filters::default(), 0);
    for method in [SharpenMethod::Unsharp, SharpenMethod::Cas] {
        let sharpen = Some(Sharpen {
            method,
            strength: Strength::Strong,
        });
        let filters = Filters {
            sharpen,
            ..Filters::default()
        };
        let r = measure(&soft, filters, 0);
        assert!(r > plain * 1.1, "{method:?}: {r} {plain}");
    }
}

#[test]
fn deblock_smooths_block_edges() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    dir.ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "color=s=320x240:r=25:d=0.4,format=yuv420p,\
         geq=lum='128+60*sin(X/23)+40*cos(Y/17)':cb=128:cr=128",
        "-c:v",
        "mpeg2video",
        "-qscale:v",
        "31",
        "blocky.mkv",
    ]);
    let src = dir.file("blocky.mkv");
    let edges = |filters: Filters| {
        let out = encode(&dir, &src, "out.mkv", filters);
        let y = &dir.luma(&out)[0];
        let step = |x: usize, row: usize| f64::from(y[row * W + x].abs_diff(y[row * W + x - 1]));
        (0..H)
            .flat_map(|row| (8..W).step_by(8).map(move |x| (x, row)))
            .map(|(x, row)| step(x, row))
            .sum::<f64>()
    };
    let plain = edges(Filters::default());
    let filtered = edges(Filters {
        deblock: Some(Strength::Strong),
        ..Filters::default()
    });
    assert!(filtered < plain * 0.9, "{filtered} {plain}");
}

/// Even lines at 60, odd at 180, flagged top first.
fn stripes(dir: &Dir) -> PathBuf {
    dir.source(
        "stripes.mkv",
        &format!(
            "color=s={W}x{H}:r=25:d=0.4,format=yuv420p,\
             geq=lum='if(mod(Y,2),180,60)':cb=128:cr=128,setfield=tff"
        ),
    )
}

fn field_luma(dir: &Dir, path: &Path) -> (u8, u8) {
    let (w, h) = size(path);
    let y = &dir.luma(path)[5];
    let row = |r: usize| y[r * w as usize + w as usize / 2];
    let mid = h as usize / 4 * 2;
    (row(mid), row(mid + 1))
}

#[test]
fn filtering_an_interlaced_picture_keeps_its_fields_apart() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let src = stripes(&dir);
    let filters = Filters {
        denoise: Some(Denoise {
            method: DenoiseMethod::Hqdn3d,
            strength: Strength::Strong,
        }),
        sharpen: Some(Sharpen {
            method: SharpenMethod::Unsharp,
            strength: Strength::Strong,
        }),
        deblock: Some(Strength::Strong),
        ..Filters::default()
    };
    let out = encode(&dir, &src, "out.mkv", filters);
    assert!(order(&out).starts_with('t'), "{}", order(&out));
    let (even, odd) = field_luma(&dir, &out);
    assert!(
        even.abs_diff(60) < 12 && odd.abs_diff(180) < 12,
        "{even} {odd}"
    );

    let flipped = Filters {
        vflip: true,
        crop: Crop {
            top: 6,
            ..Crop::default()
        },
        ..Filters::default()
    };
    let out = encode(&dir, &src, "flipped.mkv", flipped);
    assert!(order(&out).starts_with('b'), "{}", order(&out));
    assert_eq!(size(&out), (320, 236));
    let (even, odd) = field_luma(&dir, &out);
    assert!(even > 150 && odd < 90, "{even} {odd}");

    let turned = Filters {
        rotate: Rotate::Quarter,
        ..Filters::default()
    };
    let j = job(&src, &dir.file("turned.mkv"), turned);
    assert!(transcode(&j, &|_| {}, &|| false).is_err());
}

#[test]
fn filters_combine_with_scaling_and_interlacing() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let film = dir.moving("film.mkv", "24000/1001", 48);
    let tv = dir.filtered(&film, "tv.mkv", "telecine=pattern=23");
    let filters = Filters {
        detelecine: Some(Detelecine::FieldMatch),
        deinterlace: Some(Deinterlace {
            combed_only: true,
            ..Deinterlace::default()
        }),
        deblock: Some(Strength::Light),
        denoise: Some(Denoise {
            method: DenoiseMethod::Hqdn3d,
            strength: Strength::Light,
        }),
        chroma_smooth: Some(Strength::Light),
        sharpen: Some(Sharpen {
            method: SharpenMethod::Cas,
            strength: Strength::Light,
        }),
        crop: Crop {
            top: 8,
            bottom: 8,
            ..Crop::default()
        },
        rotate: Rotate::Quarter,
        hflip: true,
        vflip: false,
        grayscale: true,
        interlace: None,
    };
    let mut j = job(&tv, &dir.file("out.mkv"), filters);
    j.video.size = Some((112, 160));
    transcode(&j, &|_| {}, &|| false).expect("transcode");
    assert_eq!(size(&j.output), (112, 160));
    assert_eq!(frames(&j.output), 48);
}

#[test]
fn detelecine_drops_nothing_from_film_rate_input() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let film = dir.moving("film.mkv", "24000/1001", 48);
    for method in [Detelecine::Pullup, Detelecine::FieldMatch] {
        let filters = Filters {
            detelecine: Some(method),
            ..Filters::default()
        };
        let out = encode(&dir, &film, "out.mkv", filters);
        assert!(frames(&out) >= 46, "{method:?}: {}", frames(&out));
    }
}

#[test]
fn joined_inputs_are_each_filtered() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let fast = dir.moving("fast.mkv", "50", 50);
    let woven = dir.filtered(&fast, "woven.mkv", "interlace=scan=tff:lowpass=off");
    let filters = Filters {
        deinterlace: Some(Deinterlace {
            bob: true,
            ..Deinterlace::default()
        }),
        crop: Crop {
            left: 16,
            right: 16,
            ..Crop::default()
        },
        ..Filters::default()
    };
    let mut j = job(&woven, &dir.file("out.mkv"), filters);
    j.inputs.push(j.inputs[0].clone());
    let stats = transcode(&j, &|_| {}, &|| false).expect("transcode");
    assert_eq!(stats.frames, 100);
    assert_eq!(size(&j.output), (288, 240));
    assert!(
        (stats.duration_us - 2_000_000).abs() < 50_000,
        "{}",
        stats.duration_us
    );
    let f = inspect(&j.output);
    assert_eq!(f.decode_errors + f.dts_errors, 0);
}

/// The source picture each output picture is closest to.
fn matches(dir: &Dir, film: &Path, out: &Path) -> Vec<usize> {
    let (film, out) = (dir.luma(film), dir.luma(out));
    out.iter()
        .enumerate()
        .map(|(i, picture)| {
            (i.saturating_sub(3)..(i + 4).min(film.len()))
                .min_by_key(|&j| {
                    let pairs = picture.iter().zip(&film[j]);
                    pairs.map(|(a, b)| u64::from(a.abs_diff(*b))).sum::<u64>()
                })
                .unwrap()
        })
        .collect()
}

#[test]
fn field_rate_output_moves_on_every_picture() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    for (rate, num, den) in [("50", 50, 1), ("60000/1001", 60_000, 1001)] {
        let film = dir.moving("film.mkv", rate, 60);
        let woven = dir.filtered(&film, "woven.mkv", "interlace=scan=tff:lowpass=off");
        let bob = |flagged_only| Filters {
            deinterlace: Some(Deinterlace {
                bob: true,
                flagged_only,
                ..Deinterlace::default()
            }),
            ..Filters::default()
        };
        let fps = Some(Rational::new(num, den));
        let cases = [
            ("bob", bob(false), false, None),
            ("flagged bob", bob(true), false, None),
            ("flagged bob at rate", bob(true), false, fps),
            // What a preset with only the old flag and a field rate gets.
            ("flag at rate", Filters::default(), true, fps),
        ];
        let cases = cases
            .map(|(what, filters, deinterlace, fps)| (what, filters, deinterlace, false, fps))
            .into_iter()
            .chain([("preset at rate", Filters::default(), false, true, fps)]);
        for (what, filters, deinterlace, auto, fps) in cases {
            let mut j = job(&woven, &dir.file("out.mkv"), filters);
            j.video.deinterlace = deinterlace;
            j.video.auto_deinterlace = auto;
            j.video.fps = fps;
            transcode(&j, &|_| {}, &|| false).expect("transcode");
            let got = matches(&dir, &film, &j.output);
            assert!(got.len() >= 58, "{rate} {what}: {}", got.len());
            let want: Vec<usize> = (0..got.len()).collect();
            assert_eq!(got[1..57], want[1..57], "{rate} {what}");
            let want_fps = f64::from(num) / f64::from(den);
            let got_fps = self::fps(&j.output);
            assert!((got_fps - want_fps).abs() < 0.5, "{rate} {what}: {got_fps}");
        }
    }
}

#[test]
fn flagged_only_leaves_progressive_pictures_alone() {
    if !x264_or_skip() {
        return;
    }
    let dir = Dir::new();
    let src = dir.moving("p25.mkv", "25", 25);
    let filters = Filters {
        deinterlace: Some(Deinterlace {
            bob: true,
            flagged_only: true,
            ..Deinterlace::default()
        }),
        ..Filters::default()
    };
    let out = encode(&dir, &src, "out.mkv", filters);
    assert_eq!(frames(&out), 25);
    assert!(dir.psnr(&src, &out, 0, 0..25) > 45.0);
    // The old flag at a field rate must not interpolate a progressive source.
    let mut j = job(&src, &dir.file("rate.mkv"), Filters::default());
    j.video.deinterlace = true;
    j.video.fps = Some(Rational::new(25, 1));
    transcode(&j, &|_| {}, &|| false).expect("transcode");
    assert_eq!(frames(&j.output), 25);
}
