use ffmpeg_next as ff;
use slint::wgpu_30::wgpu;

static GPU_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Tests share process-global GPU and decoder state, so each one holds this while it runs.
pub fn gpu_lock() -> std::sync::MutexGuard<'static, ()> {
    GPU_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// True on a Linux machine whose GPU cannot decode and draw the same frames, such as a container.
pub fn skip(name: &str) -> bool {
    #[cfg(target_os = "linux")]
    if let Some(reason) = super::native::no_zero_copy() {
        eprintln!("SKIPPED {name}: {reason}");
        return true;
    }
    let _ = name;
    false
}

fn run_ffmpeg(input: &[&str], codec_args: &[&str], out: &std::path::Path) {
    let ok = std::process::Command::new(sharpcut_testmedia::ffmpeg_bin())
        .args(["-v", "error", "-y"])
        .args(input)
        .args(codec_args)
        .arg(out)
        .status()
        .unwrap()
        .success();
    assert!(ok);
}

pub fn make_clip(dir: &std::path::Path, name: &str, codec_args: &[&str]) -> std::path::PathBuf {
    make_clip_of(dir, name, "320x240", codec_args)
}

pub fn make_clip_of(
    dir: &std::path::Path,
    name: &str,
    size: &str,
    codec_args: &[&str],
) -> std::path::PathBuf {
    let path = dir.join(name);
    let source = format!("testsrc2=size={size}:rate=30");
    run_ffmpeg(
        &["-f", "lavfi", "-i", &source, "-t", "1"],
        codec_args,
        &path,
    );
    path
}

pub fn read_back(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    tex: &wgpu::Texture,
    w: u32,
    h: u32,
) -> Vec<u8> {
    let row = (w * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: (row * h) as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        tex.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buf,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row),
                rows_per_image: Some(h),
            },
        },
        wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
    );
    queue.submit([enc.finish()]);
    buf.slice(..).map_async(wgpu::MapMode::Read, |r| r.unwrap());
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    let mapped = buf.slice(..).get_mapped_range().unwrap();
    let rows = mapped.chunks(row as usize);
    rows.flat_map(|r| &r[..(w * 4) as usize]).copied().collect()
}

pub fn reference_rgba(f: &ff::frame::Video, ten_bit: bool) -> Vec<u8> {
    let [rv, gu, gv, bu] = matrix(sharpcut_media::uses_bt709(f.height()));
    let (w, h) = (f.width() as usize, f.height() as usize);
    let (ys, cs) = (f.stride(0), f.stride(1));
    let sample = |plane: &[u8], stride: usize, x: usize, y: usize| -> f32 {
        if ten_bit {
            let i = y * stride + x * 2;
            (u16::from_le_bytes([plane[i], plane[i + 1]]) >> 6) as f32
        } else {
            plane[y * stride + x] as f32
        }
    };
    let (yo, yr, co, cr) = if ten_bit {
        (64.0, 876.0, 512.0, 896.0)
    } else {
        (16.0, 219.0, 128.0, 224.0)
    };
    let mut out = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            let yy = (sample(f.data(0), ys, x, y) - yo) / yr;
            let cb = (sample(f.data(1), cs, (x / 2) * 2, y / 2) - co) / cr;
            let crr = (sample(f.data(1), cs, (x / 2) * 2 + 1, y / 2) - co) / cr;
            let rgb = [yy + rv * crr, yy - gu * cb - gv * crr, yy + bu * cb];
            out.extend(rgb.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8));
            out.push(255);
        }
    }
    out
}

fn matrix(bt709: bool) -> [f32; 4] {
    if bt709 {
        [1.5748, 0.1873, 0.4681, 1.8556]
    } else {
        [1.402, 0.3441, 0.7141, 1.772]
    }
}

/// Video-range 8-bit Y, Cb, Cr to RGB.
fn ycc_to_rgb([y, cb, cr]: [u8; 3], bt709: bool) -> [u8; 3] {
    let [rv, gu, gv, bu] = matrix(bt709);
    let yy = (y as f32 - 16.0) / 219.0;
    let (cb, cr) = ((cb as f32 - 128.0) / 224.0, (cr as f32 - 128.0) / 224.0);
    [yy + rv * cr, yy - gu * cb - gv * cr, yy + bu * cb]
        .map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)
}

/// Full-range 8-bit Y, Cb, Cr to RGB.
fn full_to_rgb([y, cb, cr]: [u8; 3], bt709: bool) -> [u8; 3] {
    let [rv, gu, gv, bu] = matrix(bt709);
    let yy = y as f32 / 255.0;
    let (cb, cr) = ((cb as f32 - 128.0) / 255.0, (cr as f32 - 128.0) / 255.0);
    [yy + rv * cr, yy - gu * cb - gv * cr, yy + bu * cb]
        .map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)
}

/// Edge pixels differ because the shader filters chroma bilinearly and the reference does not.
const P99_LIMIT: u8 = 48;

pub fn assert_matches_reference(got: &[u8], want: &[u8]) {
    let mean_err: f64 = got
        .iter()
        .zip(want)
        .map(|(a, b)| (*a as f64 - *b as f64).abs())
        .sum::<f64>()
        / want.len() as f64;
    let mut errs: Vec<u8> = got.iter().zip(want).map(|(a, b)| a.abs_diff(*b)).collect();
    errs.sort_unstable();
    let p99 = errs[errs.len() * 99 / 100];
    assert!(mean_err < 3.0, "mean abs error {mean_err}");
    assert!(p99 <= P99_LIMIT, "p99 abs error {p99}");
}

const PATCHES: [[u8; 3]; 6] = [
    [63, 102, 240],
    [173, 42, 26],
    [32, 240, 118],
    [126, 128, 128],
    [16, 128, 128],
    [235, 128, 128],
];

pub const W: usize = 320;
pub const H: usize = 240;

fn sample_bytes(ten_bit: bool, v: u8) -> Vec<u8> {
    if ten_bit {
        ((v as u16 * 4) << 6).to_le_bytes().to_vec()
    } else {
        vec![v]
    }
}

fn encode_raw(
    dir: &std::path::Path,
    name: &str,
    (w, h): (usize, usize),
    ten_bit: bool,
    full: bool,
    enc: &[&str],
    raw_bytes: Vec<u8>,
) -> std::path::PathBuf {
    let raw = dir.join(format!("{name}.raw"));
    std::fs::write(&raw, raw_bytes).unwrap();
    let out = dir.join(format!("{name}.mp4"));
    let raw = raw.to_string_lossy().into_owned();
    let range: &[&str] = if full { &["-color_range", "pc"] } else { &[] };
    let pix = if ten_bit { "p010le" } else { "nv12" };
    let size = format!("{w}x{h}");
    let mut input = range.to_vec();
    input.extend([
        "-f", "rawvideo", "-pix_fmt", pix, "-s", &size, "-r", "30", "-i", &raw,
    ]);
    run_ffmpeg(&input, &[enc, range].concat(), &out);
    out
}

pub fn patch_clip(
    dir: &std::path::Path,
    size: (usize, usize),
    ten_bit: bool,
    full: bool,
    enc: &[&str],
) -> std::path::PathBuf {
    let (w, h) = size;
    let band = h / PATCHES.len();
    let mut frame = Vec::new();
    for y in 0..h {
        for _ in 0..w {
            frame.extend(sample_bytes(ten_bit, PATCHES[(y / band).min(5)][0]));
        }
    }
    for y in 0..h / 2 {
        for _ in 0..w / 2 {
            let c = PATCHES[(y * 2 / band).min(5)];
            frame.extend(sample_bytes(ten_bit, c[1]));
            frame.extend(sample_bytes(ten_bit, c[2]));
        }
    }
    encode_raw(dir, "patches", size, ten_bit, full, enc, frame.repeat(10))
}

/// Checks the centre of each band against the colour the given matrix produces.
pub fn check_patches_with(got: &[u8], size: (usize, usize), bt709: bool) -> Result<(), String> {
    check(got, size, |ycc| ycc_to_rgb(ycc, bt709))
}

fn check(
    got: &[u8],
    (w, h): (usize, usize),
    rgb: impl Fn([u8; 3]) -> [u8; 3],
) -> Result<(), String> {
    let band = h / PATCHES.len();
    for (i, ycc) in PATCHES.iter().enumerate() {
        let want = rgb(*ycc);
        let at = ((i * band + band / 2) * w + w / 2) * 4;
        for c in 0..3 {
            if got[at + c].abs_diff(want[c]) > 5 {
                return Err(format!(
                    "patch {i} channel {c}: got {:?} want {want:?}",
                    &got[at..at + 3]
                ));
            }
        }
    }
    Ok(())
}

pub fn assert_full_range_patches(got: &[u8], size: (usize, usize)) {
    let bt709 = sharpcut_media::uses_bt709(size.1 as u32);
    check(got, size, |ycc| full_to_rgb(ycc, bt709)).unwrap();
}

pub fn assert_patches(got: &[u8], size: (usize, usize)) {
    let bt709 = sharpcut_media::uses_bt709(size.1 as u32);
    check_patches_with(got, size, bt709).unwrap();
}

pub fn sequence_clip(
    dir: &std::path::Path,
    ten_bit: bool,
    enc: &[&str],
    n: usize,
) -> std::path::PathBuf {
    let mut raw_bytes = Vec::new();
    for i in 0..n {
        let [y, cb, cr] = PATCHES[i % PATCHES.len()];
        for _ in 0..W * H {
            raw_bytes.extend(sample_bytes(ten_bit, y));
        }
        for _ in 0..W / 2 * H / 2 {
            raw_bytes.extend(sample_bytes(ten_bit, cb));
            raw_bytes.extend(sample_bytes(ten_bit, cr));
        }
    }
    encode_raw(dir, "sequence", (W, H), ten_bit, false, enc, raw_bytes)
}

pub fn assert_solid_frame(got: &[u8], i: usize) {
    let want = ycc_to_rgb(
        PATCHES[i % PATCHES.len()],
        sharpcut_media::uses_bt709(H as u32),
    );
    for (x, y) in [(160, 120), (20, 20), (300, 220)] {
        let at = (y * W + x) * 4;
        for c in 0..3 {
            assert!(
                got[at + c].abs_diff(want[c]) <= 5,
                "frame {i} at ({x},{y}) channel {c}: got {:?} want {want:?}",
                &got[at..at + 3]
            );
        }
    }
}

pub struct Encoders {
    pub h264: &'static [&'static str],
    pub hevc10: &'static [&'static str],
    pub patches_8: &'static [&'static str],
    pub patches_10: &'static [&'static str],
    pub sequence: &'static [&'static str],
    pub ring_hint: usize,
}
