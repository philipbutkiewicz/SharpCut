use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ffmpeg_next as ff;
use slint::wgpu_30::wgpu;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_FENCE_FLAG_SHARED, D3D11_RESOURCE_MISC_SHARED,
    D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11CreateDevice, ID3D11Device, ID3D11Device5, ID3D11DeviceContext4,
    ID3D11Fence, ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Direct3D12::{ID3D12Fence, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_NV12, DXGI_FORMAT_P010, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4, IDXGIResource1,
};
use windows::core::Interface;

use super::yuv::{Extent, YuvPass};
use super::{Gpu, Importer, NoHardwareFrames};

/// GENERIC_ALL, which DXGI requires for NT handles of shared resources.
const SHARED_GENERIC_ALL: u32 = 0x1000_0000;
/// A slot is reused after its conversion; four covers the frames in flight with margin.
const RING: usize = 4;
/// A window drag can stall the Windows GPU queue for seconds: drop frames or audio runs dry.
const SLOT_WAIT: Duration = Duration::from_millis(250);

const HARDWARE_FRAMES: wgpu::Features = wgpu::Features::TEXTURE_FORMAT_16BIT_NORM
    .union(wgpu::Features::TEXTURE_FORMAT_NV12)
    .union(wgpu::Features::TEXTURE_FORMAT_P010);

/// One D3D11 device per process, for the first adapter; decoders hold raw references to it.
static SHARED: Mutex<Option<(u64, ID3D11Device)>> = Mutex::new(None);

pub fn open_gpu() -> Result<Gpu, String> {
    open_gpu_on(wgpu::Backends::DX12)
}

pub fn open_gpu_on(backends: wgpu::Backends) -> Result<Gpu, String> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .map_err(|e| format!("no DX12 adapter: {e}"))?;
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_features: HARDWARE_FRAMES & adapter.features(),
        required_limits: adapter.limits(),
        ..Default::default()
    }))
    .map_err(|e| format!("wgpu device: {e}"))?;
    Ok(Gpu {
        instance,
        adapter,
        device,
        queue,
    })
}

fn open_d3d11_on(gpu: &Gpu) -> Result<ID3D11Device, String> {
    // SAFETY: the hal device is the DX12 backend selected in open_gpu.
    let hal = unsafe { gpu.device.as_hal::<wgpu::hal::api::Dx12>() }.ok_or("not a DX12 device")?;
    // SAFETY: plain query on a live device.
    let luid = unsafe { hal.raw_device().GetAdapterLuid() };
    // SAFETY: factory and adapter calls on live objects with valid out pointers.
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory1().map_err(|e| e.to_string())?;
        let adapter: IDXGIAdapter = factory
            .EnumAdapterByLuid(luid)
            .map_err(|e| format!("adapter by LUID: {e}"))?;
        let mut dev = None;
        D3D11CreateDevice(
            &adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            None,
        )
        .map_err(|e| format!("D3D11CreateDevice: {e}"))?;
        let dev = dev.ok_or_else(|| "no D3D11 device".to_string())?;
        let multithread: ID3D11Multithread = dev
            .cast()
            .map_err(|e| format!("ID3D11Multithread unavailable: {e}"))?;
        // Decoder and importer use the immediate context from different threads.
        let _ = multithread.SetMultithreadProtected(true);
        Ok(dev)
    }
}

fn adapter_key(gpu: &Gpu) -> Result<u64, String> {
    // SAFETY: the hal device is the DX12 backend selected in open_gpu.
    let hal = unsafe { gpu.device.as_hal::<wgpu::hal::api::Dx12>() }.ok_or("not a DX12 device")?;
    // SAFETY: plain query on a live device.
    let luid = unsafe { hal.raw_device().GetAdapterLuid() };
    Ok(((luid.HighPart as u32 as u64) << 32) | luid.LowPart as u64)
}

/// A wgpu device on another adapter is an error: decoders and importers must share one.
fn shared_d3d11(gpu: &Gpu) -> Result<ID3D11Device, String> {
    let key = adapter_key(gpu)?;
    let mut slot = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    match &*slot {
        Some((k, d)) if *k == key => Ok(d.clone()),
        Some(_) => Err("the shared D3D11 device belongs to a different adapter".into()),
        None => {
            let d = open_d3d11_on(gpu)?;
            *slot = Some((key, d.clone()));
            Ok(d)
        }
    }
}

/// Where hardware frames cannot be drawn, video is decoded in software.
pub fn create_importer(gpu: &Gpu) -> Box<dyn Importer> {
    match create_d3d11_importer(gpu) {
        Ok(importer) => Box::new(importer),
        Err(error) => {
            eprintln!("no hardware video: {error}");
            sharpcut_media::hw::use_software_only();
            Box::new(NoHardwareFrames)
        }
    }
}

fn create_d3d11_importer(gpu: &Gpu) -> Result<D3d11Importer, String> {
    let missing = HARDWARE_FRAMES - gpu.device.features();
    if !missing.is_empty() {
        return Err(format!("adapter lacks {missing:?}"));
    }
    let d3d11 = shared_d3d11(gpu)?;
    let importer = D3d11Importer::new(gpu.device.clone(), gpu.queue.clone(), d3d11.clone())?;
    // SAFETY: SHARED keeps the device alive for the rest of the process.
    unsafe { sharpcut_media::hw::set_shared_d3d11_device(d3d11.as_raw()) }
        .map_err(|e| format!("register the shared D3D11 device: {e:?}"))?;
    Ok(importer)
}

#[cfg(test)]
pub fn no_zero_copy() -> Option<String> {
    open_gpu().and_then(|gpu| shared_d3d11(&gpu)).err()
}

struct Slot {
    d3d11: ID3D11Texture2D,
    tex: wgpu::Texture,
    last_use: Option<wgpu::SubmissionIndex>,
}

struct Ring {
    key: (u32, u32, DXGI_FORMAT),
    slots: Vec<Slot>,
    next: usize,
    stuck: bool,
}

struct D3d11Importer {
    device: wgpu::Device,
    d3d11: ID3D11Device,
    ctx: ID3D11DeviceContext4,
    fence11: ID3D11Fence,
    fence12: ID3D12Fence,
    fence_value: Mutex<u64>,
    pass: YuvPass,
    ring: Mutex<Option<Ring>>,
    /// The last import failed because the GPU did not finish in time.
    busy: AtomicBool,
}

// SAFETY: the device is multithread protected and the context is used only under the ring mutex.
unsafe impl Send for D3d11Importer {}
unsafe impl Sync for D3d11Importer {}

impl D3d11Importer {
    fn new(
        device: wgpu::Device,
        queue: wgpu::Queue,
        d3d11: ID3D11Device,
    ) -> Result<D3d11Importer, String> {
        // SAFETY: live devices and out pointers; the shared handle is closed after opening.
        let (ctx, fence11, fence12) = unsafe {
            let ctx = d3d11
                .GetImmediateContext()
                .map_err(|e| e.to_string())?
                .cast::<ID3D11DeviceContext4>()
                .map_err(|e| format!("ID3D11DeviceContext4: {e}"))?;
            let mut f11: Option<ID3D11Fence> = None;
            d3d11
                .cast::<ID3D11Device5>()
                .map_err(|e| format!("ID3D11Device5: {e}"))?
                .CreateFence(0, D3D11_FENCE_FLAG_SHARED, &mut f11)
                .map_err(|e| format!("CreateFence: {e}"))?;
            let fence11 = f11.ok_or("no fence")?;
            let handle = fence11
                .CreateSharedHandle(None, SHARED_GENERIC_ALL, None)
                .map_err(|e| format!("fence CreateSharedHandle: {e}"))?;
            let hal = device
                .as_hal::<wgpu::hal::api::Dx12>()
                .ok_or("not a DX12 device")?;
            let mut f12: Option<ID3D12Fence> = None;
            let r = hal.raw_device().OpenSharedHandle(handle, &mut f12);
            let _ = CloseHandle(handle);
            r.map_err(|e| format!("fence OpenSharedHandle: {e}"))?;
            (ctx, fence11, f12.ok_or("no shared fence")?)
        };
        Ok(D3d11Importer {
            pass: YuvPass::new(device.clone(), queue),
            device,
            d3d11,
            ctx,
            fence11,
            fence12,
            fence_value: Mutex::new(0),
            ring: Mutex::new(None),
            busy: AtomicBool::new(false),
        })
    }

    fn make_slot(&self, w: u32, h: u32, format: DXGI_FORMAT) -> Result<Slot, String> {
        let wgpu_format = if format == DXGI_FORMAT_P010 {
            wgpu::TextureFormat::P010
        } else {
            wgpu::TextureFormat::NV12
        };
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: (D3D11_RESOURCE_MISC_SHARED | D3D11_RESOURCE_MISC_SHARED_NTHANDLE).0 as u32,
        };
        // SAFETY: desc is fully initialised and the out pointer is a live local.
        let d3d11 = unsafe {
            let mut t = None;
            self.d3d11
                .CreateTexture2D(&desc, None, Some(&mut t))
                .map_err(|e| format!("CreateTexture2D: {e}"))?;
            t.ok_or("no texture")?
        };
        // SAFETY: the handle is closed after opening; the resource keeps the memory alive.
        let resource: ID3D12Resource = unsafe {
            let handle: HANDLE = d3d11
                .cast::<IDXGIResource1>()
                .map_err(|e| e.to_string())?
                .CreateSharedHandle(None, SHARED_GENERIC_ALL, None)
                .map_err(|e| format!("CreateSharedHandle: {e}"))?;
            let hal = self
                .device
                .as_hal::<wgpu::hal::api::Dx12>()
                .ok_or("not a DX12 device")?;
            let mut res: Option<ID3D12Resource> = None;
            let r = hal.raw_device().OpenSharedHandle(handle, &mut res);
            let _ = CloseHandle(handle);
            r.map_err(|e| format!("OpenSharedHandle: {e}"))?;
            res.ok_or("no shared resource")?
        };
        let size = wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        };
        // SAFETY: a single-mip 2D NV12 or P010 texture of this size on wgpu's device.
        let tex = unsafe {
            let hal = wgpu::hal::dx12::Device::texture_from_raw(
                resource,
                wgpu_format,
                wgpu::TextureDimension::D2,
                size,
                1,
                1,
            );
            self.device.create_texture_from_hal::<wgpu::hal::api::Dx12>(
                hal,
                &wgpu::TextureDescriptor {
                    label: None,
                    size,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu_format,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
                wgpu::TextureUses::RESOURCE,
            )
        };
        Ok(Slot {
            d3d11,
            tex,
            last_use: None,
        })
    }
}

impl Importer for D3d11Importer {
    fn busy(&self) -> bool {
        self.busy.load(Ordering::Relaxed)
    }

    fn import(&self, frame: &ff::frame::Video) -> Result<wgpu::Texture, String> {
        self.busy.store(false, Ordering::Relaxed);
        // SAFETY: for AV_PIX_FMT_D3D11, data[0] is an ID3D11Texture2D and data[1] its array slice.
        let (raw, slice) = unsafe {
            let f = &*frame.as_ptr();
            (f.data[0] as *mut c_void, f.data[1] as usize as u32)
        };
        // SAFETY: raw is the live decoder texture owned by the frame.
        let src = unsafe { ID3D11Texture2D::from_raw_borrowed(&raw) }
            .ok_or("frame has no D3D11 texture")?;
        // SAFETY: plain queries on the live texture.
        let (desc, src_dev) = unsafe {
            let mut d = D3D11_TEXTURE2D_DESC::default();
            src.GetDesc(&mut d);
            (d, src.GetDevice().map_err(|e| e.to_string())?)
        };
        if src_dev.as_raw() != self.d3d11.as_raw() {
            return Err("decoder is not on the shared D3D11 device".into());
        }
        let full = frame.color_range() == ff::color::Range::JPEG;
        let (w, h) = (frame.width(), frame.height());
        let (offset, picture) = sharpcut_media::shown_area(frame);
        let ten_bit = match desc.Format {
            f if f == DXGI_FORMAT_NV12 => false,
            f if f == DXGI_FORMAT_P010 => true,
            other => return Err(format!("unsupported decoder format {}", other.0)),
        };
        // NV12 and P010 textures and copy boxes must have even sides.
        let (tw, th) = (w.next_multiple_of(2), h.next_multiple_of(2));
        let mut guard = self.ring.lock().unwrap();
        let key = (tw, th, desc.Format);
        if guard.as_ref().is_none_or(|r| r.key != key) {
            let slots = (0..RING)
                .map(|_| self.make_slot(tw, th, desc.Format))
                .collect::<Result<Vec<_>, _>>()?;
            *guard = Some(Ring {
                key,
                slots,
                next: 0,
                stuck: false,
            });
        }
        let ring = guard.as_mut().unwrap();
        let i = ring.next;
        ring.next = (i + 1) % RING;
        let slot = &mut ring.slots[i];
        // Cleared only once the wait succeeds, so that a timed out slot is not overwritten later.
        if let Some(prev) = slot.last_use.clone() {
            let wait = if ring.stuck {
                Duration::ZERO
            } else {
                SLOT_WAIT
            };
            let done = self.device.poll(wgpu::PollType::Wait {
                submission_index: Some(prev),
                timeout: Some(wait),
            });
            ring.stuck = matches!(done, Err(wgpu::PollError::Timeout));
            self.busy.store(ring.stuck, Ordering::Relaxed);
            done.map_err(|e| format!("wait for a free slot: {e}"))?;
            slot.last_use = None;
        }
        let region = D3D11_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: tw,
            bottom: th,
            back: 1,
        };
        // SAFETY: both textures live on this device and the box lies inside both.
        unsafe {
            self.ctx.CopySubresourceRegion(
                &slot.d3d11,
                0,
                0,
                0,
                0,
                src,
                slice * desc.MipLevels.max(1),
                Some(&region),
            );
            let mut value = self.fence_value.lock().unwrap();
            *value += 1;
            self.ctx
                .Signal(&self.fence11, *value)
                .map_err(|e| format!("Signal: {e}"))?;
            self.ctx.Flush();
            let hal = self
                .device
                .as_hal::<wgpu::hal::api::Dx12>()
                .ok_or("not a DX12 device")?;
            hal.raw_queue()
                .Wait(&self.fence12, *value)
                .map_err(|e| format!("queue Wait: {e}"))?;
        }
        let (yf, cf) = if ten_bit {
            (
                wgpu::TextureFormat::R16Unorm,
                wgpu::TextureFormat::Rg16Unorm,
            )
        } else {
            (wgpu::TextureFormat::R8Unorm, wgpu::TextureFormat::Rg8Unorm)
        };
        let view = |format, aspect| {
            slot.tex.create_view(&wgpu::TextureViewDescriptor {
                format: Some(format),
                aspect,
                ..Default::default()
            })
        };
        let yv = view(yf, wgpu::TextureAspect::Plane0);
        let cv = view(cf, wgpu::TextureAspect::Plane1);
        let (out, submitted) = self.pass.convert(
            &yv,
            &cv,
            ten_bit,
            full,
            sharpcut_media::frame_uses_bt709(frame),
            Extent {
                texture: (tw, th),
                picture,
                offset,
            },
        );
        slot.last_use = Some(submitted);
        Ok(out)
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
    ring_hint: RING,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu::testing::{gpu_lock, skip};

    #[test]
    fn importers_share_one_d3d11_device() {
        if skip("importers_share_one_d3d11_device") {
            return;
        }
        let _g = gpu_lock();
        let gpu = open_gpu().unwrap();
        let a = shared_d3d11(&gpu).unwrap();
        create_d3d11_importer(&gpu).unwrap();
        create_d3d11_importer(&gpu).unwrap();
        let b = shared_d3d11(&gpu).unwrap();
        assert_eq!(a.as_raw(), b.as_raw());
    }
}
