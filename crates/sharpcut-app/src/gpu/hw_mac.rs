use std::ptr::NonNull;
use std::sync::Arc;

use ff::ffi;
use ffmpeg_next as ff;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_io_surface::IOSurfaceRef;
use objc2_metal::{
    MTLDevice, MTLPixelFormat, MTLTexture, MTLTextureDescriptor, MTLTextureType, MTLTextureUsage,
};
use slint::wgpu_30::wgpu;

use super::yuv::{Extent, YuvPass};
use super::{Gpu, Importer};

/// A reference-counted hardware frame, kept alive while the GPU may still read its IOSurface.
struct HeldFrame(NonNull<ffi::AVFrame>);

// SAFETY: the frame is only read, and its buffers are atomically reference counted.
unsafe impl Send for HeldFrame {}
unsafe impl Sync for HeldFrame {}

impl HeldFrame {
    fn new(frame: &ff::frame::Video) -> Option<HeldFrame> {
        // SAFETY: av_frame_ref takes its own references on the source frame's buffers.
        unsafe {
            let mut p = ffi::av_frame_alloc();
            if p.is_null() {
                return None;
            }
            if ffi::av_frame_ref(p, frame.as_ptr()) < 0 {
                ffi::av_frame_free(&mut p);
                return None;
            }
            NonNull::new(p).map(HeldFrame)
        }
    }

    fn pixel_buffer(&self) -> *const std::ffi::c_void {
        // SAFETY: for AV_PIX_FMT_VIDEOTOOLBOX, data[3] is a CVPixelBufferRef.
        unsafe { (*self.0.as_ptr()).data[3] as *const _ }
    }

    fn size(&self) -> (u32, u32) {
        unsafe {
            (
                (*self.0.as_ptr()).width as u32,
                (*self.0.as_ptr()).height as u32,
            )
        }
    }
}

impl Drop for HeldFrame {
    fn drop(&mut self) {
        let mut p = self.0.as_ptr();
        // SAFETY: p is the frame this wrapper allocated.
        unsafe { ffi::av_frame_free(&mut p) };
    }
}

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    fn CVPixelBufferGetIOSurface(buffer: *const std::ffi::c_void) -> *const IOSurfaceRef;
    fn CVPixelBufferGetPixelFormatType(buffer: *const std::ffi::c_void) -> u32;
}

const FMT_NV12_VIDEO: u32 = u32::from_be_bytes(*b"420v");
const FMT_P010_VIDEO: u32 = u32::from_be_bytes(*b"x420");
const FMT_NV12_FULL: u32 = u32::from_be_bytes(*b"420f");
const FMT_P010_FULL: u32 = u32::from_be_bytes(*b"xf20");

type PlaneFormat = (MTLPixelFormat, wgpu::TextureFormat);

/// Luma and chroma formats, whether the samples are 10-bit, and whether they are full range.
fn plane_formats(pix: u32) -> Result<(PlaneFormat, PlaneFormat, bool, bool), String> {
    let (ten_bit, full) = match pix {
        FMT_NV12_VIDEO => (false, false),
        FMT_P010_VIDEO => (true, false),
        FMT_NV12_FULL => (false, true),
        FMT_P010_FULL => (true, true),
        other => return Err(format!("unsupported pixel format {other:#x}")),
    };
    let (y, c) = if ten_bit {
        (
            (MTLPixelFormat::R16Unorm, wgpu::TextureFormat::R16Unorm),
            (MTLPixelFormat::RG16Unorm, wgpu::TextureFormat::Rg16Unorm),
        )
    } else {
        (
            (MTLPixelFormat::R8Unorm, wgpu::TextureFormat::R8Unorm),
            (MTLPixelFormat::RG8Unorm, wgpu::TextureFormat::Rg8Unorm),
        )
    };
    Ok((y, c, ten_bit, full))
}

/// 4:2:0 chroma plane size; odd luma sizes round up.
fn chroma_size((w, h): (u32, u32)) -> (u32, u32) {
    (w.div_ceil(2), h.div_ceil(2))
}

pub fn open_gpu() -> Result<Gpu, String> {
    open_gpu_on(wgpu::Backends::METAL)
}

pub fn open_gpu_on(backends: wgpu::Backends) -> Result<Gpu, String> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .map_err(|e| format!("no Metal adapter: {e}"))?;
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_features: wgpu::Features::TEXTURE_FORMAT_16BIT_NORM,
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

pub fn create_importer(gpu: &Gpu) -> Result<Box<dyn Importer>, String> {
    Ok(Box::new(MetalImporter::new(
        gpu.device.clone(),
        gpu.queue.clone(),
    )))
}

/// The imported plane textures alias the decoder's IOSurface: the frame must not be released
/// until wgpu drops them, or the GPU reads recycled memory.
struct MetalImporter {
    device: wgpu::Device,
    pass: YuvPass,
}

impl MetalImporter {
    fn new(device: wgpu::Device, queue: wgpu::Queue) -> MetalImporter {
        MetalImporter {
            pass: YuvPass::new(device.clone(), queue),
            device,
        }
    }

    fn plane(
        &self,
        mtl: &ProtocolObject<dyn MTLDevice>,
        surface: &IOSurfaceRef,
        held: &Arc<HeldFrame>,
        plane: usize,
        (mtl_fmt, fmt): (MTLPixelFormat, wgpu::TextureFormat),
        (w, h): (u32, u32),
    ) -> Option<wgpu::Texture> {
        let desc = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                mtl_fmt, w as usize, h as usize, false,
            )
        };
        desc.setUsage(MTLTextureUsage::ShaderRead);
        let raw: Retained<ProtocolObject<dyn MTLTexture>> =
            mtl.newTextureWithDescriptor_iosurface_plane(&desc, surface, plane)?;
        let keep = held.clone();
        // SAFETY: raw is a 2D single-mip texture of this format and size on wgpu's Metal device;
        // the drop callback keeps the decoded frame (and its IOSurface) alive until wgpu drops it.
        unsafe {
            let hal = wgpu::hal::metal::Device::texture_from_raw(
                raw,
                fmt,
                MTLTextureType::Type2D,
                1,
                1,
                wgpu::hal::CopyExtent {
                    width: w,
                    height: h,
                    depth: 1,
                },
                Some(Box::new(move || drop(keep))),
            );
            Some(
                self.device
                    .create_texture_from_hal::<wgpu::hal::api::Metal>(
                        hal,
                        &wgpu::TextureDescriptor {
                            label: None,
                            size: wgpu::Extent3d {
                                width: w,
                                height: h,
                                depth_or_array_layers: 1,
                            },
                            mip_level_count: 1,
                            sample_count: 1,
                            dimension: wgpu::TextureDimension::D2,
                            format: fmt,
                            usage: wgpu::TextureUsages::TEXTURE_BINDING,
                            view_formats: &[],
                        },
                        wgpu::TextureUses::RESOURCE,
                    ),
            )
        }
    }
}

impl Importer for MetalImporter {
    fn import(&self, frame: &ff::frame::Video) -> Result<wgpu::Texture, String> {
        let held = Arc::new(HeldFrame::new(frame).ok_or("av_frame_ref failed")?);
        let pb = held.pixel_buffer();
        if pb.is_null() {
            return Err("frame has no CVPixelBuffer".into());
        }
        // SAFETY: pb is a live CVPixelBuffer owned by the held frame.
        let (surface, pix) = unsafe {
            (
                CVPixelBufferGetIOSurface(pb),
                CVPixelBufferGetPixelFormatType(pb),
            )
        };
        if surface.is_null() {
            return Err("CVPixelBuffer is not IOSurface backed".into());
        }
        let (y, c, ten_bit, full) = plane_formats(pix)?;
        let (w, h) = held.size();
        let (offset, picture) = sharpcut_media::shown_area(frame);
        // SAFETY: the surface pointer was just checked and lives as long as the held frame.
        let surface = unsafe { &*surface };
        // SAFETY: the wgpu device is the Metal backend, whose hal device outlives this call.
        let hal =
            unsafe { self.device.as_hal::<wgpu::hal::api::Metal>() }.ok_or("not a Metal device")?;
        let mtl = hal.raw_device();
        let ytex = self
            .plane(mtl, surface, &held, 0, y, (w, h))
            .ok_or("IOSurface plane 0 import failed")?;
        let ctex = self
            .plane(mtl, surface, &held, 1, c, chroma_size((w, h)))
            .ok_or("IOSurface plane 1 import failed")?;
        let yv = ytex.create_view(&Default::default());
        let cv = ctex.create_view(&Default::default());
        Ok(self
            .pass
            .convert(
                &yv,
                &cv,
                ten_bit,
                full,
                sharpcut_media::frame_uses_bt709(frame),
                Extent {
                    texture: (w, h),
                    picture,
                    offset,
                },
            )
            .0)
    }
}

#[cfg(test)]
pub const ENC: super::testing::Encoders = super::testing::Encoders {
    h264: &["-c:v", "h264_videotoolbox", "-pix_fmt", "nv12"],
    hevc10: &[
        "-c:v",
        "hevc_videotoolbox",
        "-profile:v",
        "main10",
        "-pix_fmt",
        "p010le",
        "-tag:v",
        "hvc1",
    ],
    patches_8: &[
        "-c:v",
        "h264_videotoolbox",
        "-b:v",
        "40M",
        "-pix_fmt",
        "nv12",
    ],
    patches_10: &[
        "-c:v",
        "hevc_videotoolbox",
        "-profile:v",
        "main10",
        "-tag:v",
        "hvc1",
        "-b:v",
        "40M",
        "-pix_fmt",
        "p010le",
    ],
    sequence: &[
        "-c:v",
        "h264_videotoolbox",
        "-b:v",
        "40M",
        "-pix_fmt",
        "nv12",
        "-g",
        "1",
    ],
    ring_hint: 4,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn odd_sizes_round_the_chroma_plane_up() {
        assert_eq!(chroma_size((320, 240)), (160, 120));
        assert_eq!(chroma_size((321, 241)), (161, 121));
    }

    #[test]
    fn unknown_pixel_formats_are_rejected() {
        assert!(plane_formats(u32::from_be_bytes(*b"BGRA")).is_err());
        assert!(plane_formats(FMT_NV12_FULL).is_ok());
    }
}
