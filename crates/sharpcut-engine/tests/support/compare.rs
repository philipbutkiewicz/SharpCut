#![allow(dead_code)]

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;

use sharpcut_testmedia::{ffmpeg_bin, ffprobe_bin};

pub fn output(command: &mut Command) -> String {
    let out = command.output().unwrap();
    let errors = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{errors}");
    String::from_utf8(out.stdout).unwrap()
}

fn hashes(framemd5: &str) -> Vec<String> {
    framemd5
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| l.rsplit(',').next().unwrap().trim().to_string())
        .collect()
}

pub fn frames(path: &Path) -> Vec<String> {
    hashes(&output(
        Command::new(ffmpeg_bin())
            .args(["-hide_banner", "-loglevel", "error", "-i"])
            .arg(path)
            .args(["-map", "0:v:0", "-fps_mode", "passthrough"])
            .args(["-f", "framemd5", "-"]),
    ))
}

/// Pictures as stored, whatever their size; none where nothing can be decoded.
pub fn sized_frames(path: &Path) -> Vec<String> {
    let out = Command::new(ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "quiet", "-i"])
        .arg(path)
        .args(["-map", "0:v:0", "-fps_mode", "passthrough"])
        .args(["-noautoscale", "-f", "framemd5", "-"])
        .output()
        .unwrap();
    hashes(&String::from_utf8(out.stdout).unwrap())
}

pub fn audio(path: &Path) -> Vec<String> {
    packets(path, "a:0")
}

pub fn packets(path: &Path, stream: &str) -> Vec<String> {
    output(
        Command::new(ffprobe_bin())
            .args(["-v", "error", "-select_streams", stream])
            .args(["-show_packets", "-show_data_hash", "md5"])
            .args(["-show_entries", "packet=data_hash", "-of", "csv=p=0"])
            .arg(path),
    )
    .lines()
    .filter_map(|l| l.split(',').next())
    .filter(|hash| !hash.is_empty())
    .map(String::from)
    .collect()
}

/// How often each of `all` is in `parts`; anything else in them fails.
pub fn uses(all: &[String], parts: &[Vec<String>]) -> Vec<usize> {
    let mut seen: HashMap<&String, usize> = all.iter().map(|h| (h, 0)).collect();
    assert_eq!(seen.len(), all.len(), "the source repeats itself");
    for h in parts.iter().flatten() {
        *seen
            .get_mut(h)
            .unwrap_or_else(|| panic!("{h} is not in the source")) += 1;
    }
    all.iter().map(|h| seen[h]).collect()
}

pub fn assert_once(all: &[String], parts: &[Vec<String>], what: &str) {
    let uses = uses(all, parts);
    let at =
        |n: fn(usize) -> bool| -> Vec<usize> { (0..uses.len()).filter(|&i| n(uses[i])).collect() };
    let (lost, repeated) = (at(|n| n == 0), at(|n| n > 1));
    assert!(
        lost.is_empty() && repeated.is_empty(),
        "{what}: lost {lost:?}, repeated {repeated:?}"
    );
}
