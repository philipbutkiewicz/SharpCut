use ffmpeg_next as ff;
use slint::wgpu_30::wgpu;

use super::{Gpu, Importer, vaapi};

/// For a GPU that cannot draw what VAAPI decodes. Every stream is then decoded in software, and
/// those pictures reach Slint as RGBA without an importer.
struct NoHardwareFrames;

impl Importer for NoHardwareFrames {
    fn import(&self, _: &ff::frame::Video) -> Result<wgpu::Texture, String> {
        Err("hardware frames are not supported on this platform".into())
    }
}

pub fn open_gpu() -> Result<Gpu, String> {
    open_gpu_on(wgpu::Backends::VULKAN)
}

pub fn open_gpu_on(backends: wgpu::Backends) -> Result<Gpu, String> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let mut adapters = pollster::block_on(instance.enumerate_adapters(backends));
    let types: Vec<_> = adapters.iter().map(|a| a.get_info().device_type).collect();
    let chosen = preferred(&types).ok_or("no Vulkan adapter was found")?;
    let adapter = adapters.swap_remove(chosen);
    let (device, queue) = match vaapi::open_device(&adapter) {
        Some(opened) => opened,
        None => pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            required_limits: adapter.limits(),
            ..Default::default()
        }))
        .map_err(|e| format!("wgpu device: {e}"))?,
    };
    // Debug builds of wgpu note each lock in a thread local. Without a first use here, before
    // Slint has its own, that one is gone when Slint drops the queue at exit, and the process aborts.
    let _ = device.poll(wgpu::PollType::Poll);
    Ok(Gpu {
        instance,
        adapter,
        device,
        queue,
    })
}

/// Draws with Mesa's software renderer when there is no other adapter.
pub fn allow_software_drawing(adapter: &wgpu::Adapter) {
    if needs_software_drawing(adapter.get_info().device_type) {
        // Slint refuses such an adapter without this, when selected and again for each window.
        // SAFETY: before the app starts threads of its own; those of the driver are idle.
        unsafe { std::env::set_var("SLINT_WGPU_CPU", "1") };
    }
}

fn needs_software_drawing(chosen: wgpu::DeviceType) -> bool {
    chosen == wgpu::DeviceType::Cpu
}

/// The first GPU listed. With Mesa's device-select layer that is normally the desktop's own; without
/// the layer the order means nothing. Mesa lists its software renderer as an adapter too.
fn preferred(types: &[wgpu::DeviceType]) -> Option<usize> {
    types
        .iter()
        .position(|t| *t != wgpu::DeviceType::Cpu)
        .or((!types.is_empty()).then_some(0))
}

pub fn create_importer(gpu: &Gpu) -> Result<Box<dyn Importer>, String> {
    Ok(match vaapi::create_importer(gpu) {
        Some(importer) => Box::new(importer),
        None => Box::new(NoHardwareFrames),
    })
}

/// Why frames are not shared with the decoder on this machine.
#[cfg(test)]
pub fn no_zero_copy() -> Option<String> {
    let gpu = match open_gpu() {
        Ok(gpu) => gpu,
        Err(error) => return Some(error),
    };
    match vaapi::create_importer(&gpu) {
        Some(_) => None,
        None => Some(format!("no VAAPI on {}", gpu.adapter.get_info().name)),
    }
}

#[cfg(test)]
pub const ENC: super::testing::Encoders = super::testing::Encoders {
    h264: &["-c:v", "libx264", "-pix_fmt", "yuv420p", "-crf", "18"],
    hevc10: &[
        "-c:v",
        "libx265",
        "-pix_fmt",
        "yuv420p10le",
        "-crf",
        "18",
        "-x265-params",
        "log-level=error",
        "-tag:v",
        "hvc1",
    ],
    patches_8: &["-c:v", "libx264", "-pix_fmt", "yuv420p", "-qp", "1"],
    patches_10: &[
        "-c:v",
        "libx265",
        "-pix_fmt",
        "yuv420p10le",
        "-crf",
        "2",
        "-x265-params",
        "log-level=error",
        "-tag:v",
        "hvc1",
    ],
    sequence: &[
        "-c:v", "libx264", "-pix_fmt", "yuv420p", "-qp", "1", "-g", "1",
    ],
    ring_hint: 4,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_adapter_is_an_error_that_names_vulkan() {
        let error = open_gpu_on(wgpu::Backends::empty()).err().unwrap();
        assert!(error.starts_with("no Vulkan adapter"), "{error}");
    }

    #[test]
    fn a_gpu_comes_before_the_software_renderer() {
        use wgpu::DeviceType::{Cpu, DiscreteGpu, IntegratedGpu};
        assert_eq!(preferred(&[Cpu, IntegratedGpu]), Some(1));
        assert_eq!(preferred(&[IntegratedGpu, DiscreteGpu, Cpu]), Some(0));
        assert_eq!(preferred(&[Cpu]), Some(0));
        assert_eq!(preferred(&[]), None);
    }

    #[test]
    fn only_a_machine_without_a_gpu_draws_in_software() {
        use wgpu::DeviceType::{Cpu, DiscreteGpu, IntegratedGpu, Other, VirtualGpu};
        let drawn_in_software = |types: &[wgpu::DeviceType]| {
            preferred(types).is_some_and(|i| needs_software_drawing(types[i]))
        };
        assert!(drawn_in_software(&[Cpu]));
        for gpu in [DiscreteGpu, IntegratedGpu, VirtualGpu, Other] {
            assert!(!drawn_in_software(&[Cpu, gpu]), "{gpu:?}");
        }
        assert!(!drawn_in_software(&[]));
    }

    #[test]
    fn pictures_may_be_as_large_as_the_gpu_allows() {
        let gpu = match open_gpu() {
            Ok(gpu) => gpu,
            Err(error) => {
                eprintln!("skipped: {error}");
                return;
            }
        };
        assert_eq!(gpu.device.limits(), gpu.adapter.limits());
    }

    // As Slint does: the device goes into a thread local, is used, and is dropped with the thread.
    // A failure here aborts the whole test run.
    #[test]
    fn a_device_may_be_dropped_while_its_thread_ends() {
        use std::cell::RefCell;
        thread_local!(static KEPT: RefCell<Option<Gpu>> = const { RefCell::new(None) });
        std::thread::spawn(|| match open_gpu() {
            Ok(gpu) => {
                let device = gpu.device.clone();
                KEPT.set(Some(gpu));
                let _ = device.poll(wgpu::PollType::Poll);
            }
            Err(error) => eprintln!("skipped: {error}"),
        })
        .join()
        .unwrap();
    }
}
