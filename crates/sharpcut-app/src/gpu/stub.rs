use ffmpeg_next as ff;
use slint::wgpu_30::wgpu;

use super::{Gpu, Importer};

const UNSUPPORTED: &str = "unsupported on this platform";

struct Unsupported;

impl Importer for Unsupported {
    fn import(&self, _: &ff::frame::Video) -> Result<wgpu::Texture, String> {
        Err(UNSUPPORTED.into())
    }
}

pub fn open_gpu() -> Result<Gpu, String> {
    Err(UNSUPPORTED.into())
}

pub fn open_gpu_on(_: wgpu::Backends) -> Result<Gpu, String> {
    Err(UNSUPPORTED.into())
}

pub fn create_importer(_: &Gpu) -> Result<Box<dyn Importer>, String> {
    Ok(Box::new(Unsupported))
}

#[cfg(test)]
pub const ENC: super::testing::Encoders = super::testing::Encoders {
    h264: &[],
    hevc10: &[],
    patches_8: &[],
    patches_10: &[],
    sequence: &[],
    ring_hint: 1,
};
