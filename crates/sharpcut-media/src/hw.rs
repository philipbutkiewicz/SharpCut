use ff::ffi;
use ffmpeg_next as ff;

use crate::error::MediaError;

type GetFormat =
    unsafe extern "C" fn(*mut ffi::AVCodecContext, *const ffi::AVPixelFormat) -> ffi::AVPixelFormat;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HwFallback {
    Unsupported,
    DecodeError,
}

/// H.264 entry at a non-IDR keyframe. A flushed decoder counts references unlike the GPU
/// and damages the output silently: take a new one. Leading pictures are never shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenGroups {
    Unknown,
    /// Without the leading pictures the references of later ones shift.
    KeepLeading,
    /// As `KeepLeading`, but an intra refresh is worse from a new decoder: it keeps the old one.
    KeepLeadingOfWhole,
    /// Decoding the leading pictures fails for good.
    DropLeading,
}

pub trait HwBackend {
    fn device_type(&self) -> Option<ffi::AVHWDeviceType>;
    fn frame_format(&self) -> ff::format::Pixel;
    /// `None` keeps FFmpeg's default callback.
    fn get_format(&self) -> Option<GetFormat> {
        None
    }
    /// Surfaces come from a fixed pool of `EXTRA_HW_FRAMES` spares; else holding costs only RAM.
    fn pooled(&self) -> bool {
        true
    }
    /// The renderer cannot draw them, so they are always copied to memory.
    fn copies(&self) -> bool {
        false
    }
    fn decoder(&self, id: ff::codec::Id) -> Option<ff::Codec> {
        ff::decoder::find(id)
    }
    /// Checked before opening, so a refused stream gets a normal software decoder.
    fn accepts(&self, _device: &Device, _ctx: &ff::codec::context::Context) -> bool {
        true
    }
    /// Refused while decoding: true reports `HwFailed`, else the same decoder goes on in software.
    fn reports_refusal(&self) -> bool {
        false
    }
    fn delays_pictures(&self) -> bool {
        false
    }
    fn open_groups(&self) -> OpenGroups {
        OpenGroups::Unknown
    }
    fn renders(&self, _frame: &ff::frame::Video) -> bool {
        true
    }
}

pub fn surfaces_pooled() -> bool {
    backend().pooled()
}

pub fn backend() -> &'static dyn HwBackend {
    #[cfg(target_os = "linux")]
    if RENDERER.get().is_none() {
        return &platform::Nvdec;
    }
    &platform::Native
}

/// Must cover the most frames held at once, or the pool runs out and decode fails.
pub const EXTRA_HW_FRAMES: i32 = 32;

pub struct Device(*mut ffi::AVBufferRef);

// SAFETY: AVBufferRef is reference counted with atomic counts and the device is only read.
unsafe impl Send for Device {}
unsafe impl Sync for Device {}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: self.0 is the one reference this wrapper owns.
        unsafe { ffi::av_buffer_unref(&mut self.0) };
    }
}

fn open_device(kind: ffi::AVHWDeviceType) -> Result<Device, MediaError> {
    #[cfg(windows)]
    if let Some(device) = shared_d3d11() {
        return open_shared_d3d11(device);
    }
    #[cfg(target_os = "linux")]
    if kind == ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA {
        static CARD: std::sync::OnceLock<Option<Device>> = std::sync::OnceLock::new();
        return shared(&CARD, open_card);
    }
    #[cfg(target_os = "linux")]
    let name = RENDERER.get().ok_or(MediaError::Decode)?.node.as_ptr();
    #[cfg(not(target_os = "linux"))]
    let name = std::ptr::null();
    create_device(kind, name)
}

fn create_device(
    kind: ffi::AVHWDeviceType,
    name: *const std::ffi::c_char,
) -> Result<Device, MediaError> {
    let mut ptr = std::ptr::null_mut();
    // SAFETY: valid out pointer; `name` is null or a string, null options are allowed.
    let r = unsafe { ffi::av_hwdevice_ctx_create(&mut ptr, kind, name, std::ptr::null_mut(), 0) };
    if r < 0 {
        Err(MediaError::Decode)
    } else {
        Ok(Device(ptr))
    }
}

/// A failure is remembered too.
#[cfg(target_os = "linux")]
fn shared(
    slot: &std::sync::OnceLock<Option<Device>>,
    open: impl FnOnce() -> Result<Device, MediaError>,
) -> Result<Device, MediaError> {
    let device = slot.get_or_init(|| open().ok());
    let device = device.as_ref().ok_or(MediaError::Decode)?;
    // SAFETY: the slot keeps its reference for good.
    let new = unsafe { ffi::av_buffer_ref(device.0) };
    if new.is_null() {
        Err(MediaError::Decode)
    } else {
        Ok(Device(new))
    }
}

/// Without FFmpeg's error lines: most machines have no NVIDIA driver.
#[cfg(target_os = "linux")]
fn open_card() -> Result<Device, MediaError> {
    // SAFETY: the level is one atomic number.
    let level = unsafe { ffi::av_log_get_level() };
    unsafe { ffi::av_log_set_level(ffi::AV_LOG_QUIET) };
    let kind = ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA;
    let device = create_device(kind, std::ptr::null());
    unsafe { ffi::av_log_set_level(level) };
    device
}

#[cfg(target_os = "linux")]
struct Renderer {
    node: std::ffi::CString,
    takes: Box<dyn Fn(&ff::frame::Video) -> bool + Send + Sync>,
}

#[cfg(target_os = "linux")]
static RENDERER: std::sync::OnceLock<Renderer> = std::sync::OnceLock::new();

/// The DRM node that draws; without a renderer an NVIDIA card. Call before any decoder is built.
/// The first wins; the same node again is a no-op, another one an error.
#[cfg(target_os = "linux")]
pub fn set_renderer(
    node: std::ffi::CString,
    takes: impl Fn(&ff::frame::Video) -> bool + Send + Sync + 'static,
) -> Result<(), std::ffi::CString> {
    let first = RENDERER.get_or_init(|| Renderer {
        node: node.clone(),
        takes: Box::new(takes),
    });
    if first.node == node {
        Ok(())
    } else {
        Err(node)
    }
}

static RENDER_FAILURES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn renderer_failed() {
    RENDER_FAILURES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

pub(crate) fn render_failures() -> u64 {
    RENDER_FAILURES.load(std::sync::atomic::Ordering::Relaxed)
}

static SOFTWARE_ONLY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// For good, and for decoders built from now on: nothing can draw their hardware frames.
pub fn use_software_only() {
    SOFTWARE_ONLY.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// The renderer's first. FFmpeg given no node stops at the first one, even without VAAPI.
#[cfg(target_os = "linux")]
pub fn render_nodes() -> Vec<std::ffi::CString> {
    let found = std::fs::read_dir("/dev/dri").into_iter().flatten();
    let names = found.filter_map(|e| e.ok()?.file_name().into_string().ok());
    order_nodes(names, RENDERER.get().map(|r| r.node.clone()))
}

#[cfg(target_os = "linux")]
fn order_nodes(
    names: impl Iterator<Item = String>,
    first: Option<std::ffi::CString>,
) -> Vec<std::ffi::CString> {
    let mut numbers: Vec<u32> = names
        .filter_map(|n| n.strip_prefix("renderD")?.parse().ok())
        .collect();
    numbers.sort_unstable();
    let mut nodes: Vec<_> = numbers
        .into_iter()
        .map(|n| std::ffi::CString::new(format!("/dev/dri/renderD{n}")).unwrap())
        .collect();
    nodes.sort_by_key(|n| Some(n) != first.as_ref());
    nodes
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SharedDeviceError {
    NullDevice,
    OtherDeviceRegistered,
}

#[cfg(any(windows, test))]
fn register_device(slot: &mut Option<usize>, device: usize) -> Result<(), SharedDeviceError> {
    match *slot {
        _ if device == 0 => Err(SharedDeviceError::NullDevice),
        None => {
            *slot = Some(device);
            Ok(())
        }
        Some(current) if current == device => Ok(()),
        Some(_) => Err(SharedDeviceError::OtherDeviceRegistered),
    }
}

#[cfg(windows)]
static SHARED_D3D11: std::sync::Mutex<Option<usize>> = std::sync::Mutex::new(None);

/// First registration wins; the same device again is fine, another or null is an error.
///
/// # Safety
/// `device` must be a valid `ID3D11Device` kept alive for the rest of the process.
#[cfg(windows)]
pub unsafe fn set_shared_d3d11_device(
    device: *mut std::ffi::c_void,
) -> Result<(), SharedDeviceError> {
    register_device(&mut SHARED_D3D11.lock().unwrap(), device as usize)
}

#[cfg(windows)]
fn shared_d3d11() -> Option<*mut std::ffi::c_void> {
    SHARED_D3D11.lock().unwrap().map(|p| p as *mut _)
}

#[cfg(windows)]
fn open_shared_d3d11(device: *mut std::ffi::c_void) -> Result<Device, MediaError> {
    // SAFETY: live COM object per the caller contract; slot 1 is AddRef, FFmpeg releases it.
    unsafe {
        let buf = ffi::av_hwdevice_ctx_alloc(ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA);
        if buf.is_null() {
            return Err(MediaError::Decode);
        }
        let owner = Device(buf);
        let vtable =
            *(device as *const *const unsafe extern "system" fn(*mut std::ffi::c_void) -> u32);
        let add_ref = *vtable.add(1);
        add_ref(device);
        let hw = (*((*buf).data as *mut ffi::AVHWDeviceContext)).hwctx
            as *mut ffi::AVD3D11VADeviceContext;
        (*hw).device = device as *mut _;
        // FFmpeg installs its own lock callbacks in av_hwdevice_ctx_init.
        if ffi::av_hwdevice_ctx_init(buf) < 0 {
            return Err(MediaError::Decode);
        }
        Ok(owner)
    }
}

fn codec_supports(id: ff::codec::Id, kind: ffi::AVHWDeviceType) -> bool {
    let Some(codec) = backend().decoder(id) else {
        return false;
    };
    let mut i = 0;
    loop {
        // SAFETY: the codec pointer is valid and the call returns null past the last config.
        let cfg = unsafe { ffi::avcodec_get_hw_config(codec.as_ptr(), i) };
        if cfg.is_null() {
            return false;
        }
        // SAFETY: non-null configs point to static data.
        let (methods, device) = unsafe { ((*cfg).methods, (*cfg).device_type) };
        if methods & ffi::AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX as i32 != 0 && device == kind {
            return true;
        }
        i += 1;
    }
}

fn pixel_format_ok(params: &ff::codec::Parameters) -> bool {
    use ffi::AVPixelFormat::*;
    // SAFETY: plain field read of valid parameters.
    let format = unsafe { (*params.as_ptr()).format };
    format < 0
        || [
            AV_PIX_FMT_YUV420P,
            AV_PIX_FMT_YUVJ420P,
            AV_PIX_FMT_YUV420P10LE,
        ]
        .iter()
        .any(|f| *f as i32 == format)
}

/// The real answer only exists once the first frame arrives.
pub fn supports(params: &ff::codec::Parameters) -> bool {
    let b = backend();
    let Some(kind) = b.device_type() else {
        return false;
    };
    pixel_format_ok(params) && codec_supports(params.id(), kind)
}

pub fn attach(ctx: &mut ff::codec::context::Context) -> Result<(), MediaError> {
    if SOFTWARE_ONLY.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(MediaError::Decode);
    }
    let b = backend();
    let kind = b.device_type().ok_or(MediaError::Decode)?;
    let device = open_device(kind)?;
    if !b.accepts(&device, ctx) {
        return Err(MediaError::Decode);
    }
    // SAFETY: the context is not opened yet and takes its own reference to the device.
    unsafe {
        let c = ctx.as_mut_ptr();
        (*c).hw_device_ctx = ffi::av_buffer_ref(device.0);
        if !b.copies() {
            (*c).extra_hw_frames = EXTRA_HW_FRAMES;
        }
        if let Some(cb) = b.get_format() {
            (*c).get_format = Some(cb);
        }
    }
    Ok(())
}

pub fn is_hw_frame(frame: &ff::frame::Video) -> bool {
    backend().device_type().is_some() && frame.format() == backend().frame_format()
}

pub fn download(frame: &ff::frame::Video) -> Result<ff::frame::Video, MediaError> {
    let mut out = ff::frame::Video::empty();
    // The transfer copies pixels only: without props the colour range and pending crop are lost.
    // SAFETY: both frames are live; the transfer allocates `out`'s buffers.
    let ok = unsafe {
        ffi::av_hwframe_transfer_data(out.as_mut_ptr(), frame.as_ptr(), 0) >= 0
            && ffi::av_frame_copy_props(out.as_mut_ptr(), frame.as_ptr()) >= 0
            && ffi::av_frame_apply_cropping(out.as_mut_ptr(), crate::crop::UNALIGNED) >= 0
    };
    if ok {
        Ok(out)
    } else {
        Err(MediaError::HwFailed)
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;

    pub struct Native;

    /// Without VideoToolbox takes the first (software) format; the decoder notices and drops.
    unsafe extern "C" fn pick_format(
        _: *mut ffi::AVCodecContext,
        mut fmts: *const ffi::AVPixelFormat,
    ) -> ffi::AVPixelFormat {
        // SAFETY: ffmpeg passes a list terminated by AV_PIX_FMT_NONE.
        unsafe {
            let first = *fmts;
            while *fmts != ffi::AVPixelFormat::AV_PIX_FMT_NONE {
                if *fmts == ffi::AVPixelFormat::AV_PIX_FMT_VIDEOTOOLBOX {
                    return *fmts;
                }
                fmts = fmts.add(1);
            }
            first
        }
    }

    impl HwBackend for Native {
        fn device_type(&self) -> Option<ffi::AVHWDeviceType> {
            Some(ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VIDEOTOOLBOX)
        }
        fn frame_format(&self) -> ff::format::Pixel {
            ff::format::Pixel::VIDEOTOOLBOX
        }
        fn get_format(&self) -> Option<GetFormat> {
            Some(pick_format)
        }
        fn open_groups(&self) -> OpenGroups {
            OpenGroups::DropLeading
        }
        // VideoToolbox allocates a pixel buffer per frame.
        fn pooled(&self) -> bool {
            false
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::*;

    pub struct Native;

    // FFmpeg's get_format builds the D3D11 pool and silently gives software frames where
    // D3D11VA cannot decode the stream.
    impl HwBackend for Native {
        fn device_type(&self) -> Option<ffi::AVHWDeviceType> {
            Some(ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA)
        }
        fn frame_format(&self) -> ff::format::Pixel {
            ff::format::Pixel::D3D11
        }
        fn open_groups(&self) -> OpenGroups {
            OpenGroups::KeepLeadingOfWhole
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::ffi::{c_int, c_void};

    use super::*;

    pub struct Native;

    const VA_ENTRYPOINT_VLD: c_int = 1;

    type MaxNumEntrypoints = unsafe extern "C" fn(*mut c_void) -> c_int;
    type QueryConfigEntrypoints =
        unsafe extern "C" fn(*mut c_void, c_int, *mut c_int, *mut c_int) -> c_int;

    /// Not linked: the system may lack libva.
    fn libva() -> Option<(MaxNumEntrypoints, QueryConfigEntrypoints)> {
        // SAFETY: the names are valid, and the types are those of va.h.
        unsafe {
            let flags = libc::RTLD_LAZY | libc::RTLD_NOLOAD;
            let library = libc::dlopen(c"libva.so.2".as_ptr(), flags);
            if library.is_null() {
                return None;
            }
            let max = libc::dlsym(library, c"vaMaxNumEntrypoints".as_ptr());
            let query = libc::dlsym(library, c"vaQueryConfigEntrypoints".as_ptr());
            libc::dlclose(library);
            if max.is_null() || query.is_null() {
                return None;
            }
            Some((
                std::mem::transmute::<*mut c_void, MaxNumEntrypoints>(max),
                std::mem::transmute::<*mut c_void, QueryConfigEntrypoints>(query),
            ))
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum Match {
        /// A `VAProfile` (va.h).
        Profile(c_int),
        Unknown,
        Never,
    }

    /// As FFmpeg's `vaapi_profile_map`, minus HEVC extensions, which `pixel_format_ok` excludes.
    pub(super) fn va_profile(id: ffi::AVCodecID, profile: c_int) -> Match {
        use ffi::AVCodecID::*;
        Match::Profile(match (id, profile) {
            (AV_CODEC_ID_VP8, _) => 14,
            (AV_CODEC_ID_H263, _) => 11,
            (_, ffi::AV_PROFILE_UNKNOWN) => return Match::Unknown,
            (AV_CODEC_ID_H264, ffi::AV_PROFILE_H264_CONSTRAINED_BASELINE) => 13,
            (AV_CODEC_ID_H264, ffi::AV_PROFILE_H264_MAIN) => 6,
            (AV_CODEC_ID_H264, ffi::AV_PROFILE_H264_HIGH) => 7,
            (
                AV_CODEC_ID_H264,
                ffi::AV_PROFILE_H264_HIGH_10 | ffi::AV_PROFILE_H264_HIGH_10_INTRA,
            ) => 36,
            (
                AV_CODEC_ID_HEVC,
                ffi::AV_PROFILE_HEVC_MAIN | ffi::AV_PROFILE_HEVC_MAIN_STILL_PICTURE,
            ) => 17,
            (AV_CODEC_ID_HEVC, ffi::AV_PROFILE_HEVC_MAIN_10) => 18,
            (AV_CODEC_ID_VP9, ffi::AV_PROFILE_VP9_0) => 19,
            (AV_CODEC_ID_VP9, ffi::AV_PROFILE_VP9_2) => 21,
            (AV_CODEC_ID_AV1, ffi::AV_PROFILE_AV1_MAIN) => 32,
            (AV_CODEC_ID_MPEG2VIDEO, ffi::AV_PROFILE_MPEG2_SIMPLE) => 0,
            (AV_CODEC_ID_MPEG2VIDEO, ffi::AV_PROFILE_MPEG2_MAIN) => 1,
            (AV_CODEC_ID_MPEG4, ffi::AV_PROFILE_MPEG4_SIMPLE) => 2,
            (AV_CODEC_ID_MPEG4, ffi::AV_PROFILE_MPEG4_ADVANCED_SIMPLE) => 3,
            (AV_CODEC_ID_MPEG4, ffi::AV_PROFILE_MPEG4_MAIN) => 4,
            (AV_CODEC_ID_MJPEG, ffi::AV_PROFILE_MJPEG_HUFFMAN_BASELINE_DCT) => 12,
            (AV_CODEC_ID_WMV3 | AV_CODEC_ID_VC1, ffi::AV_PROFILE_VC1_SIMPLE) => 8,
            (AV_CODEC_ID_WMV3 | AV_CODEC_ID_VC1, ffi::AV_PROFILE_VC1_MAIN) => 9,
            (
                AV_CODEC_ID_WMV3 | AV_CODEC_ID_VC1,
                ffi::AV_PROFILE_VC1_COMPLEX | ffi::AV_PROFILE_VC1_ADVANCED,
            ) => 10,
            _ => return Match::Never,
        })
    }

    /// The default AV1 decoder (libdav1d) has no hardware; FFmpeg's own has no software fallback.
    fn find_decoder(id: ff::codec::Id) -> Option<ff::Codec> {
        match id {
            ff::codec::Id::AV1 => ff::decoder::find_by_name("av1"),
            _ => ff::decoder::find(id),
        }
    }

    // FFmpeg's default get_format picks VAAPI and builds the frame pool itself.
    impl HwBackend for Native {
        fn device_type(&self) -> Option<ffi::AVHWDeviceType> {
            Some(ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI)
        }
        fn frame_format(&self) -> ff::format::Pixel {
            ff::format::Pixel::VAAPI
        }
        // Surfaces are allocated on demand.
        fn pooled(&self) -> bool {
            false
        }
        fn decoder(&self, id: ff::codec::Id) -> Option<ff::Codec> {
            find_decoder(id)
        }
        fn accepts(&self, device: &Device, ctx: &ff::codec::context::Context) -> bool {
            // SAFETY: a VAAPI device holds a live display; the list has the room libva asks for.
            unsafe {
                let c = ctx.as_ptr();
                let profile = match va_profile((*c).codec_id, (*c).profile) {
                    Match::Profile(p) => p,
                    Match::Unknown => return true,
                    Match::Never => return false,
                };
                let hw = (*((*device.0).data as *const ffi::AVHWDeviceContext)).hwctx
                    as *const ffi::AVVAAPIDeviceContext;
                let display: *mut c_void = (*hw).display;
                let Some((max_entrypoints, query_entrypoints)) = libva() else {
                    return false;
                };
                let mut list = vec![0; max_entrypoints(display).max(0) as usize];
                let mut count = 0;
                query_entrypoints(display, profile, list.as_mut_ptr(), &mut count) == 0
                    && list
                        .iter()
                        .take(count as usize)
                        .any(|e| *e == VA_ENTRYPOINT_VLD)
            }
        }
        fn reports_refusal(&self) -> bool {
            true
        }
        fn delays_pictures(&self) -> bool {
            true
        }
        fn open_groups(&self) -> OpenGroups {
            OpenGroups::KeepLeading
        }
        fn renders(&self, frame: &ff::frame::Video) -> bool {
            RENDERER.get().is_some_and(|r| (r.takes)(frame))
        }
    }

    /// NVIDIA's driver has no VAAPI.
    pub struct Nvdec;

    impl HwBackend for Nvdec {
        fn device_type(&self) -> Option<ffi::AVHWDeviceType> {
            Some(ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA)
        }
        fn frame_format(&self) -> ff::format::Pixel {
            ff::format::Pixel::CUDA
        }
        fn copies(&self) -> bool {
            true
        }
        fn pooled(&self) -> bool {
            false
        }
        fn decoder(&self, id: ff::codec::Id) -> Option<ff::Codec> {
            find_decoder(id)
        }
        fn accepts(&self, _: &Device, ctx: &ff::codec::context::Context) -> bool {
            // FFmpeg rounds a CUDA frame's size up to even, and its chroma rows down.
            // SAFETY: plain field reads of a valid context.
            unsafe { (*ctx.as_ptr()).width % 2 == 0 && (*ctx.as_ptr()).height % 2 == 0 }
        }
        fn renders(&self, frame: &ff::frame::Video) -> bool {
            // Odd after the container's crop: the last chroma row would not be copied.
            frame.height().is_multiple_of(2)
        }
        fn reports_refusal(&self) -> bool {
            true
        }
        fn delays_pictures(&self) -> bool {
            true
        }
        fn open_groups(&self) -> OpenGroups {
            OpenGroups::KeepLeading
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
mod platform {
    use super::*;

    pub struct Native;

    impl HwBackend for Native {
        fn device_type(&self) -> Option<ffi::AVHWDeviceType> {
            None
        }
        fn frame_format(&self) -> ff::format::Pixel {
            ff::format::Pixel::None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn the_node_that_draws_comes_first_and_the_others_in_order() {
        let names = ["renderD130", "card0", "renderD128", "by-path", "renderD129"];
        let order = |first: Option<&std::ffi::CStr>| {
            order_nodes(names.iter().map(|n| n.to_string()), first.map(Into::into))
                .iter()
                .map(|n| n.to_str().unwrap()["/dev/dri/renderD".len()..].to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(order(None), ["128", "129", "130"]);
        assert_eq!(order(Some(c"/dev/dri/renderD129")), ["129", "128", "130"]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn vaapi_is_preferred_once_a_renderer_is_registered() {
        let now = || (backend().device_type(), backend().copies());
        let cuda = ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA;
        let vaapi = ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI;
        assert_eq!(now(), (Some(cuda), true));
        set_renderer(c"/dev/dri/none".into(), |_| true).unwrap();
        assert_eq!(now(), (Some(vaapi), false));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn nvdec_takes_no_odd_size() {
        let device = Device(std::ptr::null_mut());
        let mut ctx = ff::codec::context::Context::new();
        for (size, taken) in [((640, 480), true), ((853, 480), false), ((640, 479), false)] {
            // SAFETY: the context is valid and ours.
            unsafe { ((*ctx.as_mut_ptr()).width, (*ctx.as_mut_ptr()).height) = size };
            assert_eq!(platform::Nvdec.accepts(&device, &ctx), taken, "{size:?}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn nvdec_frames_cropped_to_an_odd_height_are_refused() {
        let mut frame = ff::frame::Video::empty();
        for (width, height, taken) in [(640, 480, true), (853, 480, true), (640, 479, false)] {
            frame.set_width(width);
            frame.set_height(height);
            assert_eq!(platform::Nvdec.renders(&frame), taken, "{width}x{height}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_device_that_does_not_open_is_tried_once() {
        let (slot, tries) = (std::sync::OnceLock::new(), std::cell::Cell::new(0));
        for _ in 0..3 {
            let device = shared(&slot, || {
                tries.set(tries.get() + 1);
                Err(MediaError::Decode)
            });
            assert!(device.is_err());
        }
        assert_eq!(tries.get(), 1);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn decoders_share_one_device() {
        let slot = std::sync::OnceLock::new();
        // SAFETY: the buffer stands for a device, which is never looked into.
        let open = || Ok(Device(unsafe { ffi::av_buffer_alloc(1) }));
        let first = shared(&slot, open).unwrap();
        let second = shared(&slot, || panic!("opened twice")).unwrap();
        // SAFETY: both references are live.
        unsafe {
            assert_eq!((*first.0).data, (*second.0).data);
            assert_eq!(ffi::av_buffer_get_ref_count(first.0), 3);
        }
    }

    #[test]
    fn shared_device_errors_name_their_cause() {
        let mut slot = None;
        assert_eq!(
            register_device(&mut slot, 0),
            Err(SharedDeviceError::NullDevice)
        );
        assert_eq!(register_device(&mut slot, 1), Ok(()));
        assert_eq!(register_device(&mut slot, 1), Ok(()));
        assert_eq!(
            register_device(&mut slot, 2),
            Err(SharedDeviceError::OtherDeviceRegistered)
        );
        assert_eq!(slot, Some(1));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_profile_vaapi_cannot_match_is_refused_at_once() {
        use ffi::AVCodecID::*;
        use platform::{Match, va_profile};
        assert_eq!(va_profile(AV_CODEC_ID_H264, 100), Match::Profile(7));
        // Baseline without the constraint, which FFmpeg does not try as constrained.
        assert_eq!(va_profile(AV_CODEC_ID_H264, 66), Match::Never);
        assert_eq!(va_profile(AV_CODEC_ID_CINEPAK, 0), Match::Never);
        let unknown = ffi::AV_PROFILE_UNKNOWN;
        assert_eq!(va_profile(AV_CODEC_ID_H264, unknown), Match::Unknown);
    }
}
