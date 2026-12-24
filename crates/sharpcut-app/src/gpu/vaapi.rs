//! Zero-copy import of VAAPI frames: one Vulkan image per plane of the surface's dma-buf.

use std::ffi::{CString, c_int};
use std::os::fd::{AsRawFd, BorrowedFd, IntoRawFd};
use std::ptr::NonNull;
use std::sync::{Arc, Weak};

use ash::{ext, khr, vk};
use ff::ffi;
use ffmpeg_next as ff;
use slint::wgpu_30::wgpu;
use wgpu::hal::api::Vulkan;

use super::yuv::{Extent, YuvPass};
use super::{Gpu, Importer};

const FEATURES: wgpu::Features =
    wgpu::Features::TEXTURE_FORMAT_16BIT_NORM.union(wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF);
const FOREIGN: &std::ffi::CStr = ext::queue_family_foreign::NAME;

const DRM_R8: u32 = u32::from_le_bytes(*b"R8  ");
const DRM_GR88: u32 = u32::from_le_bytes(*b"GR88");
const DRM_R16: u32 = u32::from_le_bytes(*b"R16 ");
const DRM_GR1616: u32 = u32::from_le_bytes(*b"GR32");

/// The DRM render node of the adapter. A software adapter has none, even when it offers the
/// dma-buf extensions (llvmpipe does).
fn render_node(adapter: &wgpu::Adapter) -> Option<CString> {
    // SAFETY: plain queries on a live physical device.
    unsafe {
        let hal = adapter.as_hal::<Vulkan>()?;
        let caps = hal.physical_device_capabilities();
        if !caps.supports_extension(ext::physical_device_drm::NAME) {
            return None;
        }
        let mut drm = vk::PhysicalDeviceDrmPropertiesEXT::default();
        let mut props = vk::PhysicalDeviceProperties2::default().push_next(&mut drm);
        hal.shared_instance()
            .raw_instance()
            .get_physical_device_properties2(hal.raw_physical_device(), &mut props);
        (drm.has_render != 0)
            .then(|| CString::new(format!("/dev/dri/renderD{}", drm.render_minor)).unwrap())
    }
}

/// Opens the device with what the importer needs. `None` when the adapter lacks some of it.
pub fn open_device(adapter: &wgpu::Adapter) -> Option<(wgpu::Device, wgpu::Queue)> {
    if !adapter.features().contains(FEATURES) {
        return None;
    }
    render_node(adapter)?;
    let desc = wgpu::DeviceDescriptor {
        required_features: FEATURES,
        required_limits: adapter.limits(),
        ..Default::default()
    };
    // SAFETY: the callback only adds an extension the adapter was checked to support, and the
    // descriptor is the one the device was opened with.
    unsafe {
        let hal = adapter.as_hal::<Vulkan>()?;
        if !hal
            .physical_device_capabilities()
            .supports_extension(FOREIGN)
        {
            return None;
        }
        let open = hal
            .open_with_callback(
                desc.required_features,
                &desc.required_limits,
                &desc.memory_hints,
                Some(Box::new(|args| args.extensions.push(FOREIGN))),
            )
            .ok()?;
        adapter.create_device_from_hal(open, &desc).ok()
    }
}

/// Registers the GPU with the decoders. `None` when it cannot decode what it draws: they then
/// decode in software.
pub fn create_importer(gpu: &Gpu) -> Option<VaapiImporter> {
    // SAFETY: plain query on a live device.
    let opened_here = unsafe {
        gpu.device
            .as_hal::<Vulkan>()?
            .enabled_device_extensions()
            .contains(&FOREIGN)
    };
    if !opened_here {
        return None;
    }
    let node = render_node(&gpu.adapter)?;
    if !vaapi_opens(&node) {
        return None;
    }
    let shared = Arc::new(Shared::new(gpu)?);
    // Weak: the registration lives as long as the process, and must not keep the GPU open at exit.
    let weak: Weak<Shared> = Arc::downgrade(&shared);
    sharpcut_media::hw::set_renderer(node, move |frame| {
        let Some(shared) = weak.upgrade() else {
            return true;
        };
        shared
            .planes(frame, Area::of(frame))
            .inspect_err(|e| eprintln!("video is decoded in software: {e}"))
            .is_ok()
    })
    .ok()?;
    Some(VaapiImporter(shared))
}

/// NVIDIA's driver has no VAAPI.
fn vaapi_opens(node: &CString) -> bool {
    let mut device = std::ptr::null_mut();
    // SAFETY: valid out pointer and node name; the reference is dropped again.
    unsafe {
        let kind = ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI;
        let r =
            ffi::av_hwdevice_ctx_create(&mut device, kind, node.as_ptr(), std::ptr::null_mut(), 0);
        ffi::av_buffer_unref(&mut device);
        r >= 0
    }
}

/// A reference-counted frame. The decoder writes its surface again once no reference is left.
struct HeldFrame(NonNull<ffi::AVFrame>);

// SAFETY: the frame is only read, and its buffers are atomically reference counted.
unsafe impl Send for HeldFrame {}
unsafe impl Sync for HeldFrame {}

impl HeldFrame {
    fn new(frame: &ff::frame::Video) -> Option<HeldFrame> {
        // SAFETY: the clone takes its own references on the source frame's buffers.
        NonNull::new(unsafe { ffi::av_frame_clone(frame.as_ptr()) }).map(HeldFrame)
    }
}

impl Drop for HeldFrame {
    fn drop(&mut self) {
        let mut p = self.0.as_ptr();
        // SAFETY: p is the frame this wrapper allocated.
        unsafe { ffi::av_frame_free(&mut p) };
    }
}

/// The dma-buf view of a surface. Dropping it closes the descriptors.
struct DrmFrame(ff::frame::Video);

impl DrmFrame {
    fn new(frame: &ff::frame::Video) -> Result<DrmFrame, String> {
        // With READ FFmpeg calls vaSyncSurface first. Nothing else waits for the decoder: the
        // GPU would read a surface that is still being written.
        const READ: c_int = 1;
        let mut out = ff::frame::Video::empty();
        // SAFETY: both frames are live, and the format tells the call what to map to.
        let r = unsafe {
            (*out.as_mut_ptr()).format = ffi::AVPixelFormat::AV_PIX_FMT_DRM_PRIME as c_int;
            ffi::av_hwframe_map(out.as_mut_ptr(), frame.as_ptr(), READ)
        };
        if r < 0 {
            return Err(format!("export the surface: {}", ff::Error::from(r)));
        }
        Ok(DrmFrame(out))
    }

    fn descriptor(&self) -> &ffi::AVDRMFrameDescriptor {
        // SAFETY: for AV_PIX_FMT_DRM_PRIME, data[0] is a descriptor that lives as long as the frame.
        unsafe { &*((*self.0.as_ptr()).data[0] as *const ffi::AVDRMFrameDescriptor) }
    }
}

/// One plane of a surface as the driver laid it out.
struct Plane<'a> {
    fd: BorrowedFd<'a>,
    modifier: u64,
    layouts: Vec<vk::SubresourceLayout>,
}

fn plane(desc: &ffi::AVDRMFrameDescriptor, layer: usize) -> Result<Plane<'_>, String> {
    let l = &desc.layers[layer];
    let parts = &l.planes[..l.nb_planes as usize];
    let object = parts.first().ok_or("empty layer")?.object_index;
    if parts.iter().any(|p| p.object_index != object) {
        return Err("a plane spread over several buffers".into());
    }
    let o = &desc.objects[object as usize];
    Ok(Plane {
        // SAFETY: the descriptor stays open as long as the frame `desc` borrows from.
        fd: unsafe { BorrowedFd::borrow_raw(o.fd) },
        modifier: o.format_modifier,
        layouts: parts
            .iter()
            .map(|p| vk::SubresourceLayout {
                offset: p.offset as u64,
                row_pitch: p.pitch as u64,
                ..Default::default()
            })
            .collect(),
    })
}

/// The part of a surface that is the picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Area {
    left: u32,
    top: u32,
    width: u32,
    height: u32,
}

impl Area {
    fn of(frame: &ff::frame::Video) -> Area {
        let ((left, top), (width, height)) = sharpcut_media::shown_area(frame);
        Area {
            left,
            top,
            width,
            height,
        }
    }

    /// Even, for whole chroma samples. Not the size of the surface: filtering would blend the
    /// rows and columns past the picture into its edge.
    fn textures(&self) -> (u32, u32) {
        (
            (self.left + self.width).next_multiple_of(2),
            (self.top + self.height).next_multiple_of(2),
        )
    }
}

/// An imported image. Goes only when wgpu is done with it, and the frame with it.
struct Import {
    device: ash::Device,
    image: vk::Image,
    memory: vk::DeviceMemory,
    _frame: Arc<HeldFrame>,
}

impl Drop for Import {
    fn drop(&mut self) {
        // SAFETY: wgpu drops its texture after the last use, and before the device.
        unsafe {
            self.device.destroy_image(self.image, None);
            self.device.free_memory(self.memory, None);
        }
    }
}

struct PlaneTextures {
    luma: wgpu::Texture,
    chroma: wgpu::Texture,
    ten_bit: bool,
    /// Has to run before the textures are sampled.
    acquire: wgpu::CommandBuffer,
}

pub struct VaapiImporter(Arc<Shared>);

struct Shared {
    device: wgpu::Device,
    instance: ash::Instance,
    physical: vk::PhysicalDevice,
    raw: ash::Device,
    memory_fd: khr::external_memory_fd::Device,
    family: u32,
    pass: YuvPass,
}

impl Shared {
    fn new(gpu: &Gpu) -> Option<Shared> {
        // SAFETY: the handles are kept no longer than the wgpu device, which this holds too.
        let (instance, physical, raw, family) = unsafe {
            let hal = gpu.device.as_hal::<Vulkan>()?;
            (
                hal.shared_instance().raw_instance().clone(),
                hal.raw_physical_device(),
                hal.raw_device().clone(),
                hal.queue_family_index(),
            )
        };
        Some(Shared {
            device: gpu.device.clone(),
            memory_fd: khr::external_memory_fd::Device::new(&instance, &raw),
            instance,
            physical,
            raw,
            family,
            pass: YuvPass::new(gpu.device.clone(), gpu.queue.clone()),
        })
    }

    /// The planes as textures that alias the decoder's surface.
    fn planes(&self, frame: &ff::frame::Video, area: Area) -> Result<PlaneTextures, String> {
        use wgpu::TextureFormat as T;
        let mapped = DrmFrame::new(frame)?;
        let desc = mapped.descriptor();
        let formats: Vec<u32> = desc.layers[..desc.nb_layers as usize]
            .iter()
            .map(|l| l.format)
            .collect();
        let (ten_bit, luma, chroma) = match formats[..] {
            [DRM_R8, DRM_GR88] => (false, T::R8Unorm, T::Rg8Unorm),
            [DRM_R16, DRM_GR1616] => (true, T::R16Unorm, T::Rg16Unorm),
            _ => return Err(format!("unsupported surface layers {formats:x?}")),
        };
        let held = Arc::new(HeldFrame::new(frame).ok_or("out of memory")?);
        let (w, h) = area.textures();
        let (luma, y) = self.texture(luma, (w, h), &plane(desc, 0)?, &held)?;
        let (chroma, c) = self.texture(chroma, (w / 2, h / 2), &plane(desc, 1)?, &held)?;
        Ok(PlaneTextures {
            luma,
            chroma,
            ten_bit,
            acquire: self.acquire([y, c]),
        })
    }

    fn texture(
        &self,
        format: wgpu::TextureFormat,
        (width, height): (u32, u32),
        plane: &Plane,
        held: &Arc<HeldFrame>,
    ) -> Result<(wgpu::Texture, vk::Image), String> {
        let import = self.import_image(format, (width, height), plane, held)?;
        let image = import.image;
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let hal_desc = wgpu::hal::TextureDescriptor {
            label: None,
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUses::RESOURCE,
            memory_flags: wgpu::hal::MemoryFlags::empty(),
            view_formats: vec![],
        };
        let desc = wgpu::TextureDescriptor {
            label: None,
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        };
        // SAFETY: the image matches both descriptors, the callback frees it, and `acquire` puts
        // it into the layout of RESOURCE before the first use.
        let texture = unsafe {
            let hal = self
                .device
                .as_hal::<Vulkan>()
                .ok_or("not a Vulkan device")?
                .texture_from_raw(
                    image,
                    &hal_desc,
                    Some(Box::new(move || drop(import))),
                    wgpu::hal::vulkan::TextureMemory::External,
                );
            self.device
                .create_texture_from_hal::<Vulkan>(hal, &desc, wgpu::TextureUses::RESOURCE)
        };
        Ok((texture, image))
    }

    fn import_image(
        &self,
        format: wgpu::TextureFormat,
        (width, height): (u32, u32),
        plane: &Plane,
        held: &Arc<HeldFrame>,
    ) -> Result<Import, String> {
        const HANDLE: vk::ExternalMemoryHandleTypeFlags =
            vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT;
        const TILING: vk::ImageTiling = vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT;
        const USAGE: vk::ImageUsageFlags = vk::ImageUsageFlags::SAMPLED;
        let format = match format {
            wgpu::TextureFormat::R8Unorm => vk::Format::R8_UNORM,
            wgpu::TextureFormat::Rg8Unorm => vk::Format::R8G8_UNORM,
            wgpu::TextureFormat::R16Unorm => vk::Format::R16_UNORM,
            wgpu::TextureFormat::Rg16Unorm => vk::Format::R16G16_UNORM,
            other => return Err(format!("unsupported plane format {other:?}")),
        };

        let mut modifier = vk::PhysicalDeviceImageDrmFormatModifierInfoEXT::default()
            .drm_format_modifier(plane.modifier)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        let mut external = vk::PhysicalDeviceExternalImageFormatInfo::default().handle_type(HANDLE);
        let query = vk::PhysicalDeviceImageFormatInfo2::default()
            .format(format)
            .ty(vk::ImageType::TYPE_2D)
            .tiling(TILING)
            .usage(USAGE)
            .push_next(&mut modifier)
            .push_next(&mut external);
        let mut external = vk::ExternalImageFormatProperties::default();
        let mut found = vk::ImageFormatProperties2::default().push_next(&mut external);
        // SAFETY: the instance and the query chain are live.
        unsafe {
            self.instance.get_physical_device_image_format_properties2(
                self.physical,
                &query,
                &mut found,
            )
        }
        .map_err(|e| format!("{format:?} with modifier {:#x}: {e}", plane.modifier))?;
        let most = found.image_format_properties.max_extent;
        let importable = external
            .external_memory_properties
            .external_memory_features
            .contains(vk::ExternalMemoryFeatureFlags::IMPORTABLE);
        if !importable || width > most.width || height > most.height {
            return Err(format!(
                "{format:?} with modifier {:#x} cannot be imported at {width}x{height}",
                plane.modifier
            ));
        }

        // vkCreateImage must not be asked with another number, such as without a compression plane.
        let planes = self.plane_count(format, plane.modifier);
        if planes != Some(plane.layouts.len() as u32) {
            return Err(format!(
                "{format:?} with modifier {:#x} has {} planes, Vulkan expects {planes:?}",
                plane.modifier,
                plane.layouts.len()
            ));
        }

        let mut external = vk::ExternalMemoryImageCreateInfo::default().handle_types(HANDLE);
        let mut layout = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
            .drm_format_modifier(plane.modifier)
            .plane_layouts(&plane.layouts);
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(vk::Extent3D {
                width,
                height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(TILING)
            .usage(USAGE)
            .push_next(&mut external)
            .push_next(&mut layout);
        // SAFETY: the modifier was just checked for this format and usage.
        let image = unsafe { self.raw.create_image(&info, None) }
            .map_err(|e| format!("vkCreateImage: {e}"))?;
        match self.import_memory(image, plane.fd, HANDLE) {
            Ok(memory) => Ok(Import {
                device: self.raw.clone(),
                image,
                memory,
                _frame: held.clone(),
            }),
            Err(e) => {
                // SAFETY: nothing uses the new image yet.
                unsafe { self.raw.destroy_image(image, None) };
                Err(e)
            }
        }
    }

    fn plane_count(&self, format: vk::Format, modifier: u64) -> Option<u32> {
        // SAFETY: the instance is live. The first call gives the length, the second fills a list
        // of that length.
        let list = unsafe {
            let query = |list: &mut vk::DrmFormatModifierPropertiesListEXT| {
                let mut props = vk::FormatProperties2::default().push_next(list);
                self.instance.get_physical_device_format_properties2(
                    self.physical,
                    format,
                    &mut props,
                );
            };
            let mut count = vk::DrmFormatModifierPropertiesListEXT::default();
            query(&mut count);
            let len = count.drm_format_modifier_count as usize;
            let mut list = vec![vk::DrmFormatModifierPropertiesEXT::default(); len];
            let mut filled = vk::DrmFormatModifierPropertiesListEXT::default()
                .drm_format_modifier_properties(&mut list);
            query(&mut filled);
            list
        };
        list.iter()
            .find(|m| m.drm_format_modifier == modifier)
            .map(|m| m.drm_format_modifier_plane_count)
    }

    fn import_memory(
        &self,
        image: vk::Image,
        fd: BorrowedFd,
        handle: vk::ExternalMemoryHandleTypeFlags,
    ) -> Result<vk::DeviceMemory, String> {
        // SAFETY: the image and the descriptor are live.
        let (need, have, usable) = unsafe {
            let mut props = vk::MemoryFdPropertiesKHR::default();
            self.memory_fd
                .get_memory_fd_properties(handle, fd.as_raw_fd(), &mut props)
                .map_err(|e| format!("vkGetMemoryFdPropertiesKHR: {e}"))?;
            (
                self.raw.get_image_memory_requirements(image),
                libc::lseek(fd.as_raw_fd(), 0, libc::SEEK_END),
                props.memory_type_bits,
            )
        };
        // The driver does not check this, and the GPU would read past the buffer.
        if u64::try_from(have).is_ok_and(|have| need.size > have) {
            return Err(format!(
                "the image needs {} bytes of a {have} byte buffer",
                need.size
            ));
        }
        let types = need.memory_type_bits & usable;
        if types == 0 {
            return Err("no memory type fits the buffer".into());
        }
        let fd = fd.try_clone_to_owned().map_err(|e| format!("dup: {e}"))?;
        let raw_fd = fd.into_raw_fd();
        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
        let mut import = vk::ImportMemoryFdInfoKHR::default()
            .handle_type(handle)
            .fd(raw_fd);
        let info = vk::MemoryAllocateInfo::default()
            .allocation_size(need.size)
            .memory_type_index(types.trailing_zeros())
            .push_next(&mut import)
            .push_next(&mut dedicated);
        // SAFETY: the driver owns the descriptor only once the allocation succeeded, so it is
        // closed here otherwise. The memory is bound once, to the image it was allocated for.
        unsafe {
            let memory = self.raw.allocate_memory(&info, None).map_err(|e| {
                libc::close(raw_fd);
                format!("vkAllocateMemory: {e}")
            })?;
            self.raw.bind_image_memory(image, memory, 0).map_err(|e| {
                self.raw.free_memory(memory, None);
                format!("vkBindImageMemory: {e}")
            })?;
            Ok(memory)
        }
    }

    /// Takes the images over from the video decoder. wgpu has no such barrier, and it does not
    /// allow raw commands in an encoder it records into itself.
    fn acquire(&self, images: [vk::Image; 2]) -> wgpu::CommandBuffer {
        let barriers = images.map(|image| {
            vk::ImageMemoryBarrier::default()
                .image(image)
                .subresource_range(vk::ImageSubresourceRange {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    base_mip_level: 0,
                    level_count: 1,
                    base_array_layer: 0,
                    layer_count: 1,
                })
                .old_layout(vk::ImageLayout::GENERAL)
                .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT)
                .dst_queue_family_index(self.family)
                .dst_access_mask(vk::AccessFlags::SHADER_READ)
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        // SAFETY: the command buffer is recording, and the images outlive the submission: the
        // conversion submitted with it uses their textures.
        unsafe {
            encoder.as_hal_mut::<Vulkan, _, _>(|hal| {
                if let Some(hal) = hal {
                    self.raw.cmd_pipeline_barrier(
                        hal.raw_handle(),
                        vk::PipelineStageFlags::ALL_COMMANDS,
                        vk::PipelineStageFlags::FRAGMENT_SHADER,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &barriers,
                    );
                }
            });
        }
        encoder.finish()
    }

    fn convert(
        &self,
        frame: &ff::frame::Video,
        area: Area,
        planes: PlaneTextures,
    ) -> wgpu::Texture {
        let view = |t: &wgpu::Texture| t.create_view(&Default::default());
        let (out, _) = self.pass.convert_after(
            &view(&planes.luma),
            &view(&planes.chroma),
            planes.ten_bit,
            frame.color_range() == ff::color::Range::JPEG,
            sharpcut_media::frame_uses_bt709(frame),
            (
                Extent {
                    texture: area.textures(),
                    picture: (area.width, area.height),
                    offset: (area.left, area.top),
                },
                Some(planes.acquire),
            ),
        );
        out
    }
}

impl VaapiImporter {
    fn draw(&self, frame: &ff::frame::Video) -> Result<wgpu::Texture, String> {
        if frame.format() != ff::format::Pixel::VAAPI {
            return Err(format!("not a VAAPI frame: {:?}", frame.format()));
        }
        let area = Area::of(frame);
        let planes = self.0.planes(frame, area)?;
        Ok(self.0.convert(frame, area, planes))
    }
}

impl Importer for VaapiImporter {
    fn import(&self, frame: &ff::frame::Video) -> Result<wgpu::Texture, String> {
        self.draw(frame).inspect_err(|e| {
            eprintln!("video is decoded in software: {e}");
            sharpcut_media::hw::renderer_failed();
        })
    }
}

#[cfg(test)]
mod tests {
    use sharpcut_media::{Demuxer, HwFrame, HwPreference, StreamKind, VideoDecoder, VideoPicture};

    use super::super::testing::*;
    use super::*;
    use crate::gpu::{native::ENC, open_gpu, open_gpu_on};

    fn frames(clip: &std::path::Path, n: usize) -> (VideoDecoder, Vec<HwFrame>) {
        let mut demux = Demuxer::open(clip, None).unwrap();
        let tb = demux.info().video.as_ref().unwrap().time_base;
        let mut dec = VideoDecoder::new(demux.video_parameters(), tb, HwPreference::Auto).unwrap();
        let mut out = Vec::new();
        while out.len() < n {
            let p = demux.read().unwrap().unwrap();
            if p.kind != StreamKind::Video {
                continue;
            }
            dec.send(p).unwrap();
            while let Some(f) = dec.receive().unwrap() {
                match f.picture {
                    VideoPicture::Hardware(f) => out.push(f),
                    VideoPicture::Rgba { .. } => panic!("expected a hardware frame"),
                }
            }
        }
        (dec, out)
    }

    fn references(frame: &HwFrame) -> i32 {
        // SAFETY: a VAAPI frame has its surface in buf[0].
        unsafe { ffi::av_buffer_get_ref_count((*frame.as_ffmpeg().as_ptr()).buf[0]) }
    }

    #[test]
    fn a_frame_is_held_until_the_gpu_is_done_with_its_planes() {
        if skip("a_frame_is_held_until_the_gpu_is_done_with_its_planes") {
            return;
        }
        let _lock = gpu_lock();
        let dir = tempfile::tempdir().unwrap();
        let clip = make_clip(dir.path(), "a.mp4", ENC.h264);
        let gpu = open_gpu().unwrap();
        let importer = create_importer(&gpu).unwrap();
        let (dec, frames) = frames(&clip, 4);
        drop(dec);
        let frame = &frames[0];
        let before = references(frame);
        let area = Area::of(frame.as_ffmpeg());
        let planes = importer.0.planes(frame.as_ffmpeg(), area).unwrap();
        assert_eq!(references(frame), before + 1, "one hold for both planes");
        let out = importer.0.convert(frame.as_ffmpeg(), area, planes);
        gpu.device
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
        assert_eq!(references(frame), before, "the picture shown holds nothing");
        drop(out);
    }

    #[test]
    fn a_plane_the_modifier_does_not_have_is_refused() {
        if skip("a_plane_the_modifier_does_not_have_is_refused") {
            return;
        }
        let _lock = gpu_lock();
        let dir = tempfile::tempdir().unwrap();
        let clip = make_clip(dir.path(), "a.mp4", ENC.h264);
        let gpu = open_gpu().unwrap();
        let importer = create_importer(&gpu).unwrap();
        let (_dec, frames) = frames(&clip, 1);
        let frame = frames[0].as_ffmpeg();
        let mapped = DrmFrame::new(frame).unwrap();
        let held = Arc::new(HeldFrame::new(frame).unwrap());
        let mut luma = plane(mapped.descriptor(), 0).unwrap();
        let import = |plane: &Plane| {
            let format = wgpu::TextureFormat::R8Unorm;
            let image = importer.0.import_image(format, (320, 240), plane, &held);
            image.map(drop)
        };
        import(&luma).unwrap();
        luma.layouts.push(luma.layouts[0]);
        let error = import(&luma).unwrap_err();
        assert!(error.contains("has 2 planes"), "{error}");
    }

    #[test]
    fn a_failed_import_costs_the_decoder_its_renderer() {
        if skip("a_failed_import_costs_the_decoder_its_renderer") {
            return;
        }
        let _lock = gpu_lock();
        let dir = tempfile::tempdir().unwrap();
        let clip = make_clip(dir.path(), "a.mp4", ENC.h264);
        let gpu = open_gpu().unwrap();
        let importer = create_importer(&gpu).unwrap();
        let (dec, _) = frames(&clip, 1);
        assert!(!dec.renderer_lost());
        let other = ff::frame::Video::new(ff::format::Pixel::NV12, 64, 64);
        assert!(importer.import(&other).is_err());
        assert!(dec.renderer_lost());
        let (later, _) = frames(&clip, 1);
        assert!(
            !later.renderer_lost(),
            "a decoder opened since gets its chance"
        );
    }

    #[test]
    fn a_software_adapter_shares_no_memory_with_a_decoder() {
        let Ok(gpu) = open_gpu_on(wgpu::Backends::VULKAN) else {
            eprintln!("SKIPPED a_software_adapter_shares_no_memory_with_a_decoder: no Vulkan");
            return;
        };
        let adapters = pollster::block_on(gpu.instance.enumerate_adapters(wgpu::Backends::VULKAN));
        for adapter in adapters {
            let info = adapter.get_info();
            let software = info.device_type == wgpu::DeviceType::Cpu;
            eprintln!("{}: render node {:?}", info.name, render_node(&adapter));
            if software {
                assert!(render_node(&adapter).is_none(), "{}", info.name);
                assert!(open_device(&adapter).is_none(), "{}", info.name);
            }
        }
    }

    #[test]
    fn cropping_on_the_left_and_top_moves_the_picture() {
        let mut frame = ff::frame::Video::new(ff::format::Pixel::NV12, 1920, 1080);
        // SAFETY: plain field writes to a live frame.
        unsafe {
            (*frame.as_mut_ptr()).crop_left = 32;
            (*frame.as_mut_ptr()).crop_top = 9;
        }
        let area = Area::of(&frame);
        assert_eq!((area.width, area.height), (1888, 1071));
        assert_eq!(area.textures(), (1920, 1080));
    }
}
