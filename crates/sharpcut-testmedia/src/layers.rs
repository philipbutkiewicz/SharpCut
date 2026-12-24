use std::path::{Path, PathBuf};
use std::process::Command;

use crate::ffmpeg_bin;

/// Ten pictures of HEVC with a left and a right eye. Made by AVAssetWriter, as FFmpeg writes none.
pub fn spatial_clip(dir: &Path) -> PathBuf {
    let path = dir.join("spatial.mov");
    std::fs::write(&path, include_bytes!("../fixtures/spatial.mov")).unwrap();
    path
}

/// Ten half transparent pictures of HEVC with an alpha layer, from `hevc_videotoolbox`.
pub fn hevc_alpha_clip(dir: &Path) -> PathBuf {
    let path = dir.join("alpha.mov");
    std::fs::write(&path, include_bytes!("../fixtures/alpha.mov")).unwrap();
    path
}

/// Ten pictures whose alpha is `alpha`, 0 to 1. `args` name the encoder and its pixel format.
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
