//! Turning and cropping without re-encoding.

use std::path::{Path, PathBuf};
use std::process::Command;

use ffmpeg_next as ff;
use sharpcut_media::export::Container;
use sharpcut_media::export::remux::remux_reshaped;
use sharpcut_media::export::reshape::Reshape;
use sharpcut_media::export::spscrop::{CropGrid, crop_grid};
use sharpcut_media::export::streams::probe_streams;
use sharpcut_media::transcode::Rotate;
use sharpcut_media::{
    ContainerCrop, MediaError, SampledPicture, picture_at, probe, sample_pictures,
};
use sharpcut_testmedia::{ffmpeg_bin, ffprobe_bin, x264_or_skip, x265_or_skip};

fn output(program: &Path, args: &[&str]) -> Vec<u8> {
    let out = Command::new(program).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

fn run(dir: &Path, args: &[&str], out: &str) -> PathBuf {
    let out = dir.join(out);
    let args = [&["-v", "error", "-y"], args, &[out.to_str().unwrap()]].concat();
    output(ffmpeg_bin(), &args);
    out
}

/// Red, green, blue and white corners over moving detail in the middle.
fn corners((w, h): (u32, u32), format: &str) -> String {
    let (a, b) = (w / 8 * 2, h / 8 * 2);
    let (x, y) = (w - a, h - b);
    format!(
        "testsrc2=s={w}x{h}:r=25:d=0.4,format={format},drawbox=0:0:{a}:{b}:red:fill,\
         drawbox={x}:0:{a}:{b}:0x00ff00:fill,drawbox=0:{y}:{a}:{b}:blue:fill,\
         drawbox={x}:{y}:{a}:{b}:white:fill"
    )
}

fn clip(dir: &Path, name: &str, size: (u32, u32), format: &str, codec: &[&str]) -> PathBuf {
    let source = corners(size, format);
    let sound = ["-f", "lavfi", "-i", "sine=d=0.4", "-c:a", "aac"];
    let video = ["-f", "lavfi", "-i", &source, "-pix_fmt", format];
    run(
        dir,
        &[&video[..4], &sound, &video[4..], codec].concat(),
        name,
    )
}

fn go(src: &Path, out: &Path, c: Container, change: Reshape) -> Result<(), MediaError> {
    let video = probe(src)?.video.unwrap().index;
    let change = Some((video, change));
    let done = remux_reshaped(src, out, c, &[], change, &|_| {}, &|| false)?;
    assert!(!done.source_short, "{src:?} is whole");
    Ok(())
}

fn payloads(path: &Path) -> Vec<Vec<Vec<u8>>> {
    ff::init().unwrap();
    let mut ctx = ff::format::input(path).unwrap();
    let mut out = vec![Vec::new(); ctx.nb_streams() as usize];
    for (s, p) in ctx.packets() {
        out[s.index()].push(p.data().unwrap_or_default().to_vec());
    }
    out
}

/// Every picture as the ffmpeg CLI shows it, turned and cropped as the container says.
fn shown(path: &Path, filter: &str) -> Vec<u8> {
    let args = [
        "-v",
        "error",
        "-i",
        path.to_str().unwrap(),
        "-map",
        "0:v:0",
        "-vf",
        filter,
        "-fps_mode",
        "passthrough",
        "-f",
        "rawvideo",
        "-",
    ];
    let out = output(ffmpeg_bin(), &args);
    assert!(!out.is_empty(), "{}", path.display());
    out
}

/// As the app shows it.
fn first_picture(path: &Path) -> SampledPicture {
    let mut first = None;
    let whole = |w, h| (w, h);
    sample_pictures(path, 1000, &whole, &|| false, &mut |p| {
        first = Some(p);
        false
    })
    .unwrap_or_else(|e| panic!("{}: {e:?}", path.display()));
    first.unwrap()
}

/// Which corner has which colour, clockwise from the top left.
fn corner_names(p: &SampledPicture) -> String {
    let (w, h) = (p.width as usize, p.height as usize);
    [(2, 2), (w - 3, 2), (w - 3, h - 3), (2, h - 3)]
        .into_iter()
        .map(|(x, y)| {
            let i = (y * w + x) * 3;
            match [p.rgb[i], p.rgb[i + 1], p.rgb[i + 2]].map(|v| v > 128) {
                [true, false, false] => 'R',
                [false, true, false] => 'G',
                [false, false, true] => 'B',
                [true, true, true] => 'W',
                _ => '?',
            }
        })
        .collect()
}

const X264: &[&str] = &["-c:v", "libx264"];
const X265: &[&str] = &["-c:v", "libx265", "-x265-params", "log-level=error"];

#[test]
fn a_turn_changes_no_packet_and_adds_to_the_rotation() {
    if !x264_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let flat = clip(dir.path(), "flat.mkv", (320, 192), "yuv420p", X264);
    // Clockwise from the top left.
    let ring = ["RGWB", "BRGW", "WBRG", "GWBR"];
    for (ext, container) in [
        ("mp4", Container::Mp4),
        ("mov", Container::Mov),
        ("mkv", Container::Mkv),
    ] {
        for from in 0..4usize {
            // The CLI counts counterclockwise.
            let angle = format!("-{}", from * 90);
            let args = ["-display_rotation", &angle, "-i", flat.to_str().unwrap()];
            let src = run(
                dir.path(),
                &[&args[..], &["-c", "copy"]].concat(),
                &format!("{from}.{ext}"),
            );
            assert_eq!(corner_names(&picture_at(&src, 0).unwrap()), ring[from]);
            for (turn, by, filter) in [
                (Rotate::None, 0, "null"),
                (Rotate::Quarter, 1, "transpose=clock"),
                (Rotate::Half, 2, "hflip,vflip"),
                (Rotate::ThreeQuarters, 3, "transpose=cclock"),
            ] {
                let what = format!("{ext} {from} {turn:?}");
                let out = dir.path().join(format!("out.{ext}"));
                go(&src, &out, container, Reshape::Turn(turn)).unwrap();
                assert_eq!(payloads(&out), payloads(&src), "{what}");
                let to = (from + by) % 4;
                let video = probe(&out).unwrap().video.unwrap();
                assert_eq!(usize::from(video.rotation), to * 90, "{what}");
                let picture = picture_at(&out, 0).unwrap();
                assert_eq!(corner_names(&picture), ring[to], "{what}");
                assert!(shown(&out, "null") == shown(&src, filter), "{what}");
            }
        }
    }
}

#[test]
fn a_mirrored_picture_stays_mirrored() {
    if !x264_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let flat = clip(dir.path(), "flat.mkv", (320, 192), "yuv420p", X264);
    for (ext, container) in [("mp4", Container::Mp4), ("mkv", Container::Mkv)] {
        for angle in ["0", "90", "180"] {
            let args = [
                "-display_rotation",
                angle,
                "-display_hflip",
                "-i",
                flat.to_str().unwrap(),
                "-c",
                "copy",
            ];
            let src = run(dir.path(), &args, &format!("m.{ext}"));
            assert!(shown(&src, "null") != shown(&flat, "null"));
            let out = dir.path().join(format!("out.{ext}"));
            go(&src, &out, container, Reshape::Turn(Rotate::Quarter)).unwrap();
            assert!(
                shown(&out, "null") == shown(&src, "transpose=clock"),
                "{ext} {angle}"
            );
        }
    }
}

const CUT: ContainerCrop = ContainerCrop {
    top: 8,
    bottom: 20,
    left: 6,
    right: 14,
};

/// What fits into the video stream alone.
const FAR: ContainerCrop = ContainerCrop {
    top: 0,
    left: 0,
    ..CUT
};

#[test]
fn a_crop_cuts_the_same_pixels_as_a_filter() {
    if !x264_or_skip() || !x265_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let interlaced = [X264, &["-flags", "+ildct+ilme", "-vf", "setfield=tff"]].concat();
    for (name, format, codec, grid) in [
        ("p420", "yuv420p", X264, (2, 2)),
        ("p422", "yuv422p", X264, (2, 1)),
        ("p444", "yuv444p", X264, (1, 1)),
        ("p10", "yuv420p10le", X264, (2, 2)),
        ("i420", "yuv420p", &interlaced, (2, 4)),
        ("h420", "yuv420p", X265, (2, 2)),
        ("h422", "yuv422p10le", X265, (2, 1)),
        ("h10", "yuv420p10le", X265, (2, 2)),
    ] {
        // Not a multiple of 16, so that the source has a crop of its own.
        let src = clip(
            dir.path(),
            &format!("{name}.mkv"),
            (318, 180),
            format,
            codec,
        );
        let stream = &probe_streams(&src).unwrap()[0];
        let (x, y) = grid;
        let steps = CropGrid {
            x,
            y,
            ..Default::default()
        };
        assert_eq!(crop_grid(stream), Some(steps), "{name}");
        for (ext, container) in [
            ("mp4", Container::Mp4),
            ("mov", Container::Mov),
            ("mkv", Container::Mkv),
            ("ts", Container::MpegTs),
            ("m2ts", Container::M2ts),
            ("flv", Container::Flv),
            ("avi", Container::Avi),
        ] {
            let hevc = codec == X265;
            if container == Container::Avi && hevc {
                continue;
            }
            let what = format!("{name}.{ext}");
            // From a file of the same kind: each delimits its packets its own way.
            let mut args = vec!["-i", src.to_str().unwrap(), "-c", "copy"];
            if hevc && matches!(ext, "mp4" | "mov") {
                args.extend(["-tag:v", "hvc1"]);
            }
            if ext == "avi" {
                args.extend(["-bsf:v", "h264_mp4toannexb"]);
            }
            let own = run(dir.path(), &args, &format!("own-{what}"));
            let out = dir.path().join(format!("out-{what}"));
            let cut = if container.keeps_crop() { CUT } else { FAR };
            if cut == FAR {
                let refused = go(&own, &out, container, Reshape::Crop(CUT));
                assert!(matches!(refused, Err(MediaError::Unsupported)), "{what}");
            }
            go(&own, &out, container, Reshape::Crop(cut)).unwrap();
            let (left, top) = (cut.left, cut.top);
            let size = (318 - left - cut.right, 180 - top - cut.bottom);
            let filter = format!("crop={}:{}:{left}:{top}:exact=1", size.0, size.1);
            assert!(shown(&out, "null") == shown(&own, &filter), "{what}");
            let v = probe(&out).unwrap().video.unwrap();
            assert_eq!((v.width, v.height), size, "{what}");
            // A player that ignores the container's crop starts at the coded corner.
            let of = |path| crop_grid(&probe_streams(path).unwrap()[0]).unwrap();
            assert_eq!((of(&out).left, of(&out).top), (0, 0), "{what}");
            let (whole, p) = (first_picture(&own), first_picture(&out));
            assert_eq!((p.width, p.height), size, "{what}");
            // Away from the edge, where chroma is interpolated from other neighbours.
            for (px, py) in [(4, 4), (290, 4), (4, 140), (290, 140), (149, 76)] {
                let at = |p: &SampledPicture, x: u32, y: u32| {
                    let i = (y * p.width + x) as usize * 3;
                    p.rgb[i..i + 3].to_vec()
                };
                let (a, b) = (at(&p, px, py), at(&whole, px + left, py + top));
                let near = a.iter().zip(&b).all(|(a, b)| a.abs_diff(*b) < 6);
                assert!(near, "{what} {px},{py}: {a:?} {b:?}");
            }
        }
    }
}

#[test]
fn only_the_parameter_sets_change() {
    if !x264_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let src = clip(dir.path(), "a.mp4", (318, 180), "yuv420p", X264);
    let out = dir.path().join("out.mp4");
    go(&src, &out, Container::Mp4, Reshape::Crop(CUT)).unwrap();
    assert_eq!(payloads(&out), payloads(&src));
}

#[test]
fn the_parameter_sets_are_the_ones_ffmpegs_filters_write() {
    if !x264_or_skip() || !x265_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let interlaced = [X264, &["-flags", "+ildct+ilme", "-vf", "setfield=tff"]].concat();
    for (name, format, codec, crop) in [
        // On top of what hides the rest of 320x192, or 320x184 in HEVC.
        ("p420", "yuv420p", X264, "crop_right=16:crop_bottom=32"),
        ("p422", "yuv422p", X264, "crop_right=16:crop_bottom=32"),
        ("p10", "yuv420p10le", X264, "crop_right=16:crop_bottom=32"),
        (
            "i420",
            "yuv420p",
            &interlaced,
            "crop_right=16:crop_bottom=32",
        ),
        ("h420", "yuv420p", X265, "crop_right=16:crop_bottom=24"),
        ("h422", "yuv422p10le", X265, "crop_right=16:crop_bottom=24"),
    ] {
        let src = clip(
            dir.path(),
            &format!("{name}.mkv"),
            (318, 180),
            format,
            codec,
        );
        let ts = run(
            dir.path(),
            &["-i", src.to_str().unwrap(), "-c", "copy", "-map", "0:v"],
            "a.ts",
        );
        let out = dir.path().join("out.ts");
        go(&ts, &out, Container::MpegTs, Reshape::Crop(FAR)).unwrap();
        let hevc = codec == X265;
        let (raw, filter) = if hevc {
            ("hevc", "hevc_metadata")
        } else {
            ("h264", "h264_metadata")
        };
        let sps = |path: &Path, filter: &str| {
            let args = [
                "-i",
                path.to_str().unwrap(),
                "-c",
                "copy",
                "-bsf:v",
                filter,
                "-f",
                raw,
            ];
            let data = std::fs::read(run(dir.path(), &args, "raw")).unwrap();
            // Start codes have three bytes or four.
            let nals = data
                .windows(4)
                .enumerate()
                .filter(|(_, w)| w[..3] == [0, 0, 1]);
            let mut nals = nals.map(|(i, w)| (i + 3, w[3]));
            let is_sps = |h: u8| {
                if hevc {
                    h >> 1 & 0x3f == 33
                } else {
                    h & 0x1f == 7
                }
            };
            let from = nals.find(|n| is_sps(n.1)).unwrap().0;
            let mut to = nals.next().unwrap().0 - 3;
            while data[to - 1] == 0 {
                to -= 1;
            }
            data[from..to].to_vec()
        };
        let theirs = sps(&ts, &format!("{filter}={crop}"));
        assert_ne!(theirs, sps(&ts, "null"), "{name}");
        assert_eq!(sps(&out, "null"), theirs, "{name}");
    }
}

#[test]
fn a_crop_that_is_there_already_is_added_to() {
    if !x264_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let flat = clip(dir.path(), "flat.mkv", (320, 192), "yuv420p", X264);
    // The video itself hides 10 on the left and 4 at the top, more than any player looks at.
    let own = [
        "-c",
        "copy",
        "-bsf:v",
        "h264_metadata=crop_left=10:crop_top=4:crop_bottom=2",
    ];
    let args = [&["-i", flat.to_str().unwrap()], &own[..]].concat();
    // Through TS, so that the parameters follow.
    let ts = run(dir.path(), &args, "own.ts");
    let hides = run(
        dir.path(),
        &["-i", ts.to_str().unwrap(), "-c", "copy"],
        "own.mkv",
    );
    let grid = CropGrid {
        x: 2,
        y: 2,
        left: 10,
        top: 4,
    };
    assert_eq!(crop_grid(&probe_streams(&hides).unwrap()[0]), Some(grid));
    let boxed = sharpcut_testmedia::Cut {
        top: 11,
        bottom: 3,
        left: 5,
        right: 0,
    };
    for (ext, container) in [
        ("mp4", Container::Mp4),
        ("mov", Container::Mov),
        ("mkv", Container::Mkv),
    ] {
        for (whole, (left, top), size) in
            [(&flat, (0, 0), (320, 192)), (&hides, (10, 4), (310, 186))]
        {
            let src = dir.path().join(format!("c.{ext}"));
            sharpcut_testmedia::set_crop(whole, &src, boxed);
            let shown_size = (size.0 - 5, size.1 - 14);
            let v = probe(&src).unwrap().video.unwrap();
            assert_eq!((v.width, v.height), shown_size, "{ext}");
            // Twelve more on the right and nine at the bottom.
            let all = ContainerCrop {
                top: 11,
                bottom: 12,
                left: 5,
                right: 12,
            };
            let out = dir.path().join(format!("out.{ext}"));
            go(&src, &out, container, Reshape::Crop(all)).unwrap();
            let v = probe(&out).unwrap().video.unwrap();
            let (w, h) = (shown_size.0 - 12, shown_size.1 - 9);
            assert_eq!((v.width, v.height), (w, h), "{ext}");
            let hidden = ContainerCrop {
                left: 5 + left,
                top: 11 + top,
                ..Default::default()
            };
            assert_eq!(v.crop, hidden, "{ext}");
            let grid = crop_grid(&probe_streams(&out).unwrap()[0]).unwrap();
            assert_eq!((grid.left, grid.top), (0, 0), "{ext}");
            let p = first_picture(&out);
            assert_eq!((p.width, p.height), (w, h), "{ext}");
            let luma = |path: &Path, cut: &str| shown(path, &format!("{cut}format=gray"));
            let cut = format!("crop={w}:{h}:0:0:exact=1,");
            assert!(luma(&out, "") == luma(&src, &cut), "{ext}");
        }
    }
    // No container crop there: the old corner would show with the new size.
    let out = dir.path().join("out.ts");
    let refused = go(&ts, &out, Container::MpegTs, Reshape::Crop(FAR));
    assert!(
        matches!(refused, Err(MediaError::Unsupported)),
        "{refused:?}"
    );
}

/// The first file's video and then the second's, as one stream with the sets of both inside.
fn joined(dir: &Path, a: &Path, b: &Path, ext: &str) -> PathBuf {
    let mut list = String::new();
    for (i, path) in [a, b].into_iter().enumerate() {
        let args = ["-i", path.to_str().unwrap(), "-map", "0:v", "-c", "copy"];
        run(dir, &args, &format!("part{i}.{ext}"));
        list += &format!("file part{i}.{ext}\n");
    }
    let parts = dir.join("parts.txt");
    std::fs::write(&parts, list).unwrap();
    let args = ["-f", "concat", "-i", parts.to_str().unwrap(), "-c", "copy"];
    run(dir, &args, &format!("joined.{ext}"))
}

fn frame_sizes(path: &Path) -> Vec<String> {
    let args = [
        "-v",
        "error",
        "-select_streams",
        "v",
        "-show_entries",
        "frame=width,height",
        "-of",
        "csv=p=0",
        path.to_str().unwrap(),
    ];
    let out = String::from_utf8(output(ffprobe_bin(), &args)).unwrap();
    out.lines()
        .map(|l| l.trim_end_matches(',').to_string())
        .collect()
}

#[test]
fn a_stream_whose_picture_changes_size_loses_the_same_edges_throughout() {
    if !x264_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let a = clip(dir.path(), "a.mkv", (320, 192), "yuv420p", X264);
    let b = clip(dir.path(), "b.mkv", (318, 180), "yuv420p", X264);
    let sizes = |a: &str, b: &str| [vec![a.to_string(); 10], vec![b.to_string(); 10]].concat();
    let raw = |path: &Path| {
        let args = [
            "-v",
            "error",
            "-i",
            path.to_str().unwrap(),
            "-noautoscale",
            "-fps_mode",
            "passthrough",
            "-f",
            "rawvideo",
            "-",
        ];
        output(ffmpeg_bin(), &args)
    };
    let mut wanted = shown(&a, "crop=306:172:0:0");
    wanted.extend(shown(&b, "crop=304:160:0:0"));
    for (ext, container) in [("ts", Container::MpegTs), ("mp4", Container::Mp4)] {
        let src = joined(dir.path(), &a, &b, ext);
        assert_eq!(frame_sizes(&src), sizes("320,192", "318,180"), "{ext}");
        let out = dir.path().join(format!("out.{ext}"));
        go(&src, &out, container, Reshape::Crop(FAR)).unwrap();
        assert_eq!(frame_sizes(&out), sizes("306,172", "304,160"), "{ext}");
        assert!(raw(&out) == wanted, "{ext}");
    }

    // The second part is too small for this one.
    let c = clip(dir.path(), "c.mkv", (64, 48), "yuv420p", X264);
    let src = joined(dir.path(), &a, &c, "ts");
    let out = dir.path().join("out.ts");
    let deep = ContainerCrop {
        bottom: 60,
        ..Default::default()
    };
    let refused = go(&src, &out, Container::MpegTs, Reshape::Crop(deep));
    assert!(
        matches!(refused, Err(MediaError::Unsupported)),
        "{refused:?}"
    );
}

#[test]
fn untagged_hd_keeps_its_colours_below_720_rows() {
    if !x264_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let src = clip(dir.path(), "a.mp4", (1280, 720), "yuv420p", X264);
    let out = dir.path().join("out.mp4");
    let bars = ContainerCrop {
        top: 60,
        bottom: 60,
        ..Default::default()
    };
    go(&src, &out, Container::Mp4, Reshape::Crop(bars)).unwrap();
    let (a, b) = (picture_at(&src, 0).unwrap(), picture_at(&out, 0).unwrap());
    let at = |p: &SampledPicture, y: usize| p.rgb[(y * 1280 + 40) * 3..][..3].to_vec();
    assert_eq!(at(&a, 100), at(&b, 40));
}

#[test]
fn other_codecs_have_no_grid() {
    let dir = tempfile::tempdir().unwrap();
    for (name, codec) in [
        ("a.mkv", "mpeg4"),
        ("b.mkv", "libvpx-vp9"),
        ("c.mkv", "mpeg2video"),
    ] {
        let src = clip(dir.path(), name, (64, 48), "yuv420p", &["-c:v", codec]);
        assert_eq!(crop_grid(&probe_streams(&src).unwrap()[0]), None, "{codec}");
        let out = dir.path().join("out.mkv");
        let refused = go(&src, &out, Container::Mkv, Reshape::Crop(CUT));
        assert!(
            matches!(refused, Err(MediaError::Unsupported)),
            "{refused:?}"
        );
    }
}

fn matrix(path: &Path) -> Option<[i32; 9]> {
    use ff::ffi::{AVPacketSideDataType::AV_PKT_DATA_DISPLAYMATRIX, av_packet_side_data_get};
    let stream = &probe_streams(path).unwrap()[0];
    // SAFETY: the parameters own their side data; a display matrix is nine ints.
    unsafe {
        let p = &*stream.params.as_ptr();
        let side = av_packet_side_data_get(
            p.coded_side_data,
            p.nb_coded_side_data,
            AV_PKT_DATA_DISPLAYMATRIX,
        );
        side.as_ref()
            .map(|s| std::ptr::read_unaligned(s.data as *const [i32; 9]))
    }
}

#[test]
fn a_crop_moves_the_corner_of_a_turned_track_back() {
    if !x264_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let flat = clip(dir.path(), "flat.mkv", (320, 192), "yuv420p", X264);
    for (ext, container) in [("mp4", Container::Mp4), ("mov", Container::Mov)] {
        for angle in ["90", "180", "270"] {
            for flip in [&[][..], &["-display_hflip"]] {
                let what = format!("{ext} {angle} {flip:?}");
                let args = [&["-display_rotation", angle][..], flip].concat();
                let copy = ["-i", flat.to_str().unwrap(), "-c", "copy"];
                let bare = run(
                    dir.path(),
                    &[&args[..], &copy].concat(),
                    &format!("b.{ext}"),
                );
                // The CLI leaves the corner where it falls; a turn by nothing puts it right.
                let src = dir.path().join(format!("c.{ext}"));
                go(&bare, &src, container, Reshape::Turn(Rotate::None)).unwrap();
                let out = dir.path().join(format!("out.{ext}"));
                go(&src, &out, container, Reshape::Crop(CUT)).unwrap();
                for (path, w, h) in [(&src, 320, 192), (&out, 320 - 14, 192 - 20)] {
                    let m = matrix(path).unwrap();
                    let least = |a: i32, c: i32, t: i32| (a * w).min(0) + (c * h).min(0) + t;
                    let corner = (least(m[0], m[3], m[6]), least(m[1], m[4], m[7]));
                    assert_eq!(corner, (0, 0), "{what}: {m:?}");
                }
            }
        }
        // Without a rotation there is still none.
        let src = run(
            dir.path(),
            &["-i", flat.to_str().unwrap(), "-c", "copy"],
            &format!("f.{ext}"),
        );
        let out = dir.path().join(format!("out.{ext}"));
        go(&src, &out, container, Reshape::Crop(CUT)).unwrap();
        assert_eq!(matrix(&out), None);
    }
}

#[test]
fn a_crop_that_stops_fitting_the_grid_is_refused() {
    if !x264_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let interlaced = [X264, &["-flags", "+ildct+ilme", "-vf", "setfield=tff"]].concat();
    let a = clip(dir.path(), "a.mkv", (320, 192), "yuv420p", X264);
    let b = clip(dir.path(), "b.mkv", (320, 192), "yuv420p", &interlaced);
    let src = joined(dir.path(), &a, &b, "ts");
    let out = dir.path().join("out.ts");
    let rows = |bottom| {
        Reshape::Crop(ContainerCrop {
            bottom,
            ..Default::default()
        })
    };
    let refused = go(&src, &out, Container::MpegTs, rows(6));
    assert!(
        matches!(refused, Err(MediaError::Unsupported)),
        "{refused:?}"
    );
    go(&src, &out, Container::MpegTs, rows(8)).unwrap();
}
