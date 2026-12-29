use std::path::{Path, PathBuf};
use std::process::Command;

use crate::ffmpeg_bin;

/// AVAssetWriter makes it, as FFmpeg writes no spatial video.
pub fn spatial_clip(dir: &Path) -> PathBuf {
    let path = dir.join("spatial.mov");
    std::fs::write(&path, include_bytes!("../fixtures/spatial.mov")).unwrap();
    path
}

pub fn hevc_alpha_clip(dir: &Path) -> PathBuf {
    let path = dir.join("alpha.mov");
    std::fs::write(&path, include_bytes!("../fixtures/alpha.mov")).unwrap();
    path
}

pub fn alpha_clip(path: &Path, alpha: f32, args: &str) -> PathBuf {
    let source = format!("testsrc2=s=320x240:r=25:d=0.4,format=rgba,colorchannelmixer=aa={alpha}");
    let status = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-y", "-f", "lavfi", "-i", &source])
        .args(args.split(' '))
        .arg(path)
        .status()
        .unwrap();
    assert!(status.success(), "{args}");
    path.to_path_buf()
}
