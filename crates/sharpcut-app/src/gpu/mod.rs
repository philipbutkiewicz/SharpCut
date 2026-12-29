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

pub trait Importer: Send + Sync {
    /// The texture may alias decoder memory until dropped, so the caller must bound how many it
    /// keeps, below `sharpcut_media::hw::EXTRA_HW_FRAMES`.
    fn import(&self, frame: &ff::frame::Video) -> Result<wgpu::Texture, String>;

    /// The last failure was the GPU not keeping up, so the same frame can work later.
    fn busy(&self) -> bool {
        false
    }

    /// The window cannot turn a picture, so it must come turned.
    fn needs_turned(&self) -> bool {
        false
    }
}

#[cfg(any(target_os = "linux", windows))]
struct NoHardwareFrames;

#[cfg(any(target_os = "linux", windows))]
impl Importer for NoHardwareFrames {
    fn import(&self, _: &ff::frame::Video) -> Result<wgpu::Texture, String> {
        Err("hardware frames are not supported on this machine".into())
    }
}

#[cfg(windows)]
struct SoftwareWindow;

#[cfg(windows)]
impl Importer for SoftwareWindow {
    fn import(&self, frame: &ff::frame::Video) -> Result<wgpu::Texture, String> {
        NoHardwareFrames.import(frame)
    }

    fn needs_turned(&self) -> bool {
        true
    }
}

#[cfg(windows)]
fn select_software_window(reason: &str) -> Result<std::sync::Arc<dyn Importer>, String> {
    eprintln!("drawn in software: {reason}");
    sharpcut_media::hw::use_software_only();
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .select()
        .map_err(|e| format!("select the software renderer: {e}"))?;
    Ok(std::sync::Arc::new(SoftwareWindow))
}

#[cfg(target_os = "linux")]
fn allow_software_drawing(adapter: &wgpu::Adapter) {
    if needs_software_drawing(adapter.get_info().device_type) {
        // Slint refuses such an adapter without this, on selection and for each window.
        // SAFETY: the app has no threads of its own yet, and the driver's are idle.
        unsafe { std::env::set_var("SLINT_WGPU_CPU", "1") };
    }
}

#[cfg(any(target_os = "linux", windows))]
fn needs_software_drawing(chosen: wgpu::DeviceType) -> bool {
    chosen == wgpu::DeviceType::Cpu
}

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

/// Call before creating any window.
pub fn select_backend(
    renderer: sharpcut_engine::settings::Renderer,
) -> Result<std::sync::Arc<dyn Importer>, String> {
    use slint::wgpu_30::WGPUConfiguration;
    let gpu = open_gpu_on(backends_for(renderer));
    #[cfg(windows)]
    match &gpu {
        Err(error) => return select_software_window(error),
        Ok(gpu) if needs_software_drawing(gpu.adapter.get_info().device_type) => {
            return select_software_window("no graphics card");
        }
        Ok(_) => {}
    }
    let gpu = gpu?;
    let importer = create_importer(&gpu);
    #[cfg(target_os = "linux")]
    allow_software_drawing(&gpu.adapter);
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
