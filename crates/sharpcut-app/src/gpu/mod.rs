use ffmpeg_next as ff;
use slint::wgpu_30::wgpu;

mod presenter;
#[cfg(target_os = "linux")]
mod vaapi;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
mod yuv;

#[cfg_attr(target_os = "macos", path = "hw_mac.rs")]
#[cfg_attr(target_os = "windows", path = "hw_win.rs")]
#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows")),
    path = "hw_linux.rs"
)]
mod native;

#[cfg(test)]
mod testing;
#[cfg(test)]
mod tests;

pub use native::{create_importer, open_gpu, open_gpu_on};
pub use presenter::{FramePresenter, PresentError};

pub struct Gpu {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
}

/// Turns a decoder hardware frame into an RGBA wgpu texture without a CPU copy.
pub trait Importer: Send + Sync {
    /// The returned texture may alias decoder memory until it is dropped, so a
    /// caller must bound how many it keeps alive (`FramePresenter` holds at most
    /// three plus one in Slint, below `sharpcut_media::hw::EXTRA_HW_FRAMES`).
    fn import(&self, frame: &ff::frame::Video) -> Result<wgpu::Texture, String>;

    /// The last failure was the GPU not keeping up, so the same frame can work later.
    fn busy(&self) -> bool {
        false
    }
}

/// The wgpu backend for a setting. The zero-copy importers exist for one backend per platform,
/// so a renderer this platform lacks falls back to Automatic.
pub fn backends_for(renderer: sharpcut_engine::settings::Renderer) -> wgpu::Backends {
    use sharpcut_engine::settings::Renderer;
    let (native, backends) = if cfg!(target_os = "windows") {
        (Renderer::Dx12, wgpu::Backends::DX12)
    } else if cfg!(target_os = "macos") {
        (Renderer::Metal, wgpu::Backends::METAL)
    } else {
        (Renderer::Auto, wgpu::Backends::VULKAN)
    };
    if renderer != Renderer::Auto && renderer != native {
        eprintln!(
            "renderer {} is not available here, using automatic",
            renderer.as_str()
        );
    }
    backends
}

/// Opens the GPU, makes it Slint's renderer device and returns the importer
/// for it. Call before creating any window.
pub fn select_backend(
    renderer: sharpcut_engine::settings::Renderer,
) -> Result<std::sync::Arc<dyn Importer>, String> {
    use slint::wgpu_30::WGPUConfiguration;
    let gpu = open_gpu_on(backends_for(renderer))?;
    let importer = create_importer(&gpu)?;
    #[cfg(target_os = "linux")]
    native::allow_software_drawing(&gpu.adapter);
    let Gpu {
        instance,
        adapter,
        device,
        queue,
    } = gpu;
    slint::BackendSelector::new()
        .require_wgpu_30(WGPUConfiguration::Manual {
            instance,
            adapter,
            device,
            queue,
        })
        .select()
        .map_err(|e| format!("select wgpu backend: {e}"))?;
    Ok(importer.into())
}

#[cfg(test)]
mod backend_tests {
    use super::*;
    use sharpcut_engine::settings::Renderer;

    #[test]
    fn every_renderer_setting_gives_the_one_backend_of_this_platform() {
        let native = if cfg!(target_os = "windows") {
            wgpu::Backends::DX12
        } else if cfg!(target_os = "macos") {
            wgpu::Backends::METAL
        } else {
            wgpu::Backends::VULKAN
        };
        for renderer in [Renderer::Auto, Renderer::Metal, Renderer::Dx12] {
            assert_eq!(backends_for(renderer), native, "{renderer:?}");
        }
    }
}
