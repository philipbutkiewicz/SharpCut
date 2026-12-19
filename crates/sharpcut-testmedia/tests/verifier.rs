use sharpcut_testmedia::{
    Cont, Kind, assert_clean, assert_duration, counter_frame_yuv420, ffmpeg_bin, generate, inspect,
    read_counter_luma8, x264_or_skip,
};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::Command;

fn rejected(check: impl FnOnce()) -> bool {
    catch_unwind(AssertUnwindSafe(check)).is_err()
}

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn remux(src: &Path, dir: &Path, name: &str, args: &[&str]) -> PathBuf {
    let out = dir.join(name);
    let status = Command::new(ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(src)
        .args(args)
        .arg(&out)
        .status()
        .unwrap();
    assert!(status.success());
    out
}

fn patched(src: &Path, dir: &Path, name: &str, patch: impl FnOnce(&mut Vec<u8>)) -> PathBuf {
    let mut bytes = std::fs::read(src).unwrap();
    patch(&mut bytes);
    let out = dir.join(name);
    std::fs::write(&out, bytes).unwrap();
    out
}

fn assert_rejected(path: &Path) {
    let f = inspect(path);
    assert!(rejected(|| assert_clean(&f)), "{path:?} passed");
}

#[test]
fn green_below_the_counter_strip_is_unreadable() {
    let (w, h) = (320, 180);
    let mut frame = counter_frame_yuv420(7, w, h);
    frame[w * 130..w * 150].fill(0);
    assert_eq!(read_counter_luma8(&frame, w, w, h), None);
}

#[test]
fn output_without_video_frames_is_rejected() {
    if !x264_or_skip() {
        return;
    }
    let fx = generate(Kind::ClosedGop, Cont::Mp4);
    let dir = scratch();
    assert_rejected(&remux(
        &fx.path,
        dir.path(),
        "a.mp4",
        &["-vn", "-c:a", "copy"],
    ));
}

#[test]
fn broken_chroma_is_rejected() {
    if !x264_or_skip() {
        return;
    }
    let fx = generate(Kind::ClosedGop, Cont::Mp4);
    let dir = scratch();
    assert_rejected(&remux(
        &fx.path,
        dir.path(),
        "c.mp4",
        &["-vf", "lutyuv=u=0:v=0", "-c:v", "libx264", "-c:a", "copy"],
    ));
}

#[test]
fn truncated_mkv_is_rejected() {
    if !x264_or_skip() {
        return;
    }
    let fx = generate(Kind::ClosedGop, Cont::Mkv);
    let dir = scratch();
    assert_rejected(&patched(&fx.path, dir.path(), "t.mkv", |b| {
        b.truncate(b.len() / 2)
    }));
}

#[test]
fn missing_packets_are_rejected() {
    if !x264_or_skip() {
        return;
    }
    let fx = generate(Kind::ClosedGop, Cont::Mkv);
    let dir = scratch();
    assert_rejected(&remux(
        &fx.path,
        dir.path(),
        "d.mkv",
        &["-c", "copy", "-bsf:v", r"noise=drop=between(n\,100\,104)"],
    ));
}

#[test]
fn overwritten_ts_is_rejected() {
    if !x264_or_skip() {
        return;
    }
    let fx = generate(Kind::ClosedGop, Cont::Ts);
    let dir = scratch();
    assert_rejected(&patched(&fx.path, dir.path(), "o.ts", |b| {
        let (from, len) = (b.len() / 2, b.len() / 10);
        b[from..from + len].fill(0xa5);
    }));
}

#[test]
fn ts_cut_inside_a_packet_is_rejected() {
    if !x264_or_skip() {
        return;
    }
    let fx = generate(Kind::ClosedGop, Cont::Ts);
    let dir = scratch();
    assert_rejected(&patched(&fx.path, dir.path(), "m.ts", |b| {
        b.truncate(b.len() / 2 / 188 * 188 + 100)
    }));
}

#[test]
fn any_single_missing_video_packet_is_rejected() {
    if !x264_or_skip() {
        return;
    }
    let fx = generate(Kind::ClosedGop, Cont::Mkv);
    let dir = scratch();
    for n in 100..104 {
        let drop = format!(r"noise=drop=eq(n\,{n})");
        assert_rejected(&remux(
            &fx.path,
            dir.path(),
            &format!("{n}.mkv"),
            &["-c", "copy", "-bsf:v", &drop],
        ));
    }
}

#[test]
fn missing_audio_packets_are_rejected() {
    if !x264_or_skip() {
        return;
    }
    let fx = generate(Kind::ClosedGop, Cont::Mkv);
    let dir = scratch();
    assert_rejected(&remux(
        &fx.path,
        dir.path(),
        "a.mkv",
        &["-c", "copy", "-bsf:a", r"noise=drop=between(n\,100\,120)"],
    ));
}

#[test]
fn ts_cut_between_packets_fails_the_duration_check() {
    if !x264_or_skip() {
        return;
    }
    let fx = generate(Kind::ClosedGop, Cont::Ts);
    assert_duration(&inspect(&fx.path), 12_000_000);
    let dir = scratch();
    let cut = patched(&fx.path, dir.path(), "h.ts", |b| {
        b.truncate(b.len() / 2 / 188 * 188)
    });
    let f = inspect(&cut);
    assert!(rejected(|| assert_duration(&f, 12_000_000)));
}
