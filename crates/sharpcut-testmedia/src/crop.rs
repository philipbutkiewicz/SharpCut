use std::path::{Path, PathBuf};
use std::process::Command;

use ffmpeg_next as ff;

use crate::ffmpeg_bin;

/// Rows and columns a container cuts off.
#[derive(Clone, Copy, Debug)]
pub struct Cut {
    pub top: u32,
    pub bottom: u32,
    pub left: u32,
    pub right: u32,
}

pub const EVEN_CUT: Cut = Cut {
    top: 4,
    bottom: 6,
    left: 8,
    right: 10,
};

/// Two seconds of a grey picture of `size`, light on the left and dark on the right, inside a red
/// border that the container cuts off. The extension of `dst` picks the container.
pub fn cropped_clip(dst: &Path, size: (u32, u32), cut: Cut, codec: &[&str]) -> PathBuf {
    let (w, h) = (size.0 + cut.left + cut.right, size.1 + cut.top + cut.bottom);
    let half = size.0 / 2;
    // Drawn as it is encoded: converting afterwards would smear the border into the picture.
    let format = codec
        .iter()
        .skip_while(|a| **a != "-pix_fmt")
        .nth(1)
        .unwrap();
    let source = format!(
        "color=red:s={w}x{h}:r=25:d=2,format={format},\
         drawbox={}:{}:{half}:{}:0xc0c0c0:fill,drawbox={}:{}:{}:{}:0x404040:fill",
        cut.left,
        cut.top,
        size.1,
        cut.left + half,
        cut.top,
        size.0 - half,
        size.1,
    );
    let whole = dst.with_extension("whole.mkv");
    let status = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-y", "-f", "lavfi", "-i", &source])
        .args(codec)
        .arg(&whole)
        .status()
        .unwrap();
    assert!(status.success());
    set_crop(&whole, dst, cut);
    std::fs::remove_file(&whole).unwrap();
    dst.to_path_buf()
}

/// Copies `src` with a crop on its video, which the `ffmpeg` CLI has no option for.
pub fn set_crop(src: &Path, dst: &Path, cut: Cut) {
    ff::init().unwrap();
    let mut input = ff::format::input(src).unwrap();
    let mut out = ff::format::output(dst).unwrap();
    let mut bases = Vec::new();
    for s in input.streams() {
        let mut o = out
            .add_stream(ff::encoder::find(ff::codec::Id::None))
            .unwrap();
        o.set_parameters(s.parameters());
        // SAFETY: both streams belong to open contexts; the side data holds the 16 bytes written.
        unsafe {
            let (st, from) = (o.as_mut_ptr(), s.as_ptr());
            let p = (*st).codecpar;
            (*p).codec_tag = 0;
            (*st).time_base = (*from).time_base;
            (*st).avg_frame_rate = (*from).avg_frame_rate;
            (*st).sample_aspect_ratio = (*from).sample_aspect_ratio;
            if s.parameters().medium() == ff::media::Type::Video {
                let side = ff::ffi::av_packet_side_data_new(
                    &mut (*p).coded_side_data,
                    &mut (*p).nb_coded_side_data,
                    ff::ffi::AVPacketSideDataType::AV_PKT_DATA_FRAME_CROPPING,
                    16,
                    0,
                );
                let bytes: Vec<u8> = [cut.top, cut.bottom, cut.left, cut.right]
                    .iter()
                    .flat_map(|v| v.to_le_bytes())
                    .collect();
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), (*side).data, 16);
            }
        }
        bases.push(s.time_base());
    }
    out.write_header().unwrap();
    let to: Vec<_> = out.streams().map(|s| s.time_base()).collect();
    for (s, mut packet) in input.packets() {
        packet.rescale_ts(bases[s.index()], to[s.index()]);
        packet.set_position(-1);
        packet.write_interleaved(&mut out).unwrap();
    }
    out.write_trailer().unwrap();
}

/// Fails if any of the red border is left on an edge. `bytes` is the size of a pixel, red first.
pub fn assert_no_border(pixels: &[u8], (w, h): (u32, u32), bytes: usize, what: &str) {
    assert_eq!(pixels.len(), (w * h) as usize * bytes, "{what}");
    let edge = (0..w)
        .flat_map(|x| [(x, 0), (x, h - 1)])
        .chain((0..h).flat_map(|y| [(0, y), (w - 1, y)]));
    for (x, y) in edge {
        let i = (y * w + x) as usize * bytes;
        let [r, g, b] = [pixels[i], pixels[i + 1], pixels[i + 2]].map(i32::from);
        assert!(
            (r - g).abs() < 24 && (r - b).abs() < 24,
            "{what}: border at {x},{y} of {w}x{h}: {r} {g} {b}"
        );
    }
}

/// `assert_no_border` for an upright picture, whose light half must also end in the middle.
pub fn assert_uncut(pixels: &[u8], (w, h): (u32, u32), bytes: usize, what: &str) {
    assert_no_border(pixels, (w, h), bytes, what);
    let red = |x: u32| pixels[(h / 2 * w + x) as usize * bytes];
    let (light, dark) = (red(w / 2 - 3), red(w / 2 + 3));
    assert!(light > 160 && dark < 96, "{what}: shifted, {light} {dark}");
}
