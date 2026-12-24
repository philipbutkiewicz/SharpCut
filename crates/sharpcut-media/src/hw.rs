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

/// How to enter H.264 at a keyframe that is no IDR picture, as in open groups and broadcasts. A
/// decoder that was in use and only flushed counts references differently from the GPU there, and
/// what follows comes out damaged, without an error: it takes a new one. The leading pictures,
/// which follow the keyframe but are shown before it, need the group before and are never shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenGroups {
    /// Not measured: as any other keyframe.
    Unknown,
    /// Without the leading pictures the references of later ones shift.
    KeepLeading,
    /// The same, but an intra refresh comes out worse from a new decoder and keeps the old one.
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
    /// Whether the decoder's surfaces come from a fixed pool of `EXTRA_HW_FRAMES` spare ones.
    /// Where they do not, holding many frames costs memory only.
    fn pooled(&self) -> bool {
        true
    }
    /// The decoder to open for hardware decoding.
    fn decoder(&self, id: ff::codec::Id) -> Option<ff::Codec> {
        ff::decoder::find(id)
    }
    /// Checked before opening, so that a refused stream gets a normal software decoder.
    fn accepts(&self, _device: &Device, _ctx: &ff::codec::context::Context) -> bool {
        true
    }
    /// Whether a stream refused while decoding is reported as `HwFailed`, so that the caller opens
    /// a software decoder. Otherwise the same decoder goes on in software, on one thread.
    fn reports_refusal(&self) -> bool {
        false
    }
    /// Whether the first picture after a seek waits for the packets that follow it.
    fn delays_pictures(&self) -> bool {
        false
    }
    fn open_groups(&self) -> OpenGroups {
        OpenGroups::Unknown
    }
    /// Whether the renderer can draw this frame as it is.
    fn renders(&self, _frame: &ff::frame::Video) -> bool {
        true
    }
}

pub fn surfaces_pooled() -> bool {
    backend().pooled()
}

pub fn backend() -> &'static dyn HwBackend {
    &platform::Native
}

/// Decoder surfaces the caller may hold on top of what the codec needs. Without
/// extras, a caller keeping hardware frames alive exhausts the pool and decode
/// fails. Must cover the largest number of frames held at once.
pub const EXTRA_HW_FRAMES: i32 = 32;

pub struct Device(*mut ffi::AVBufferRef);

// SAFETY: AVBufferRef is reference counted with atomic counts and the device is only read.
unsafe impl Send for Device {}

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
    let name = RENDERER.get().ok_or(MediaError::Decode)?.node.as_ptr();
    #[cfg(not(target_os = "linux"))]
    let name = std::ptr::null();
    let mut ptr = std::ptr::null_mut();
    // SAFETY: ptr is a valid out pointer; name is null or a static string, null options are allowed.
    let r = unsafe { ffi::av_hwdevice_ctx_create(&mut ptr, kind, name, std::ptr::null_mut(), 0) };
    if r < 0 {
        Err(MediaError::Decode)
    } else {
        Ok(Device(ptr))
    }
}

#[cfg(target_os = "linux")]
struct Renderer {
    node: std::ffi::CString,
    takes: Box<dyn Fn(&ff::frame::Video) -> bool + Send + Sync>,
}

#[cfg(target_os = "linux")]
static RENDERER: std::sync::OnceLock<Renderer> = std::sync::OnceLock::new();

/// Makes every decoder attached afterwards use the GPU behind this DRM render node, the one that
/// draws. Without a renderer, or when `takes` refuses the first frame of a stream, decoding is in
/// software: copying the frames to the CPU is slower. Call before any decoder is built.
///
/// The first renderer wins. A later one on the same node is a no-op, on another node an error.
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

/// For a renderer that could not draw a frame although it took the first one of its kind. Every
/// hardware decoder open now is then to be replaced, see `VideoDecoder::renderer_lost`.
pub fn renderer_failed() {
    RENDER_FAILURES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

pub(crate) fn render_failures() -> u64 {
    RENDER_FAILURES.load(std::sync::atomic::Ordering::Relaxed)
}

/// The DRM render nodes of this machine, the renderer's first. FFmpeg given no node stops at the
/// first one, even when its driver has no VAAPI: try each of these instead.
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
    // A stable sort, so the others keep their order.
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

/// Makes every decoder attached afterwards use this `ID3D11Device`, so the
/// renderer can read the decoded textures. Call before any decoder is built.
///
/// The first registration wins. Registering the same device again is a no-op
/// and safe from any thread; a different device, or null, is an error and
/// leaves the first one in place.
///
/// # Safety
/// `device` must be a valid `ID3D11Device` that the caller keeps alive for the
/// rest of the process. Each decoder takes its own reference with `AddRef`.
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
    // SAFETY: the registered device is a live COM object (caller contract of
    // `set_shared_d3d11_device`). Slot 1 of the IUnknown vtable is AddRef;
    // FFmpeg releases the reference when the device context is freed. FFmpeg
    // installs its default lock callbacks during init.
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

/// True when the stream can be decoded in hardware on this target. The
/// authoritative answer only exists once the first frame arrives.
pub fn supports(params: &ff::codec::Parameters) -> bool {
    let b = backend();
    let Some(kind) = b.device_type() else {
        return false;
    };
    pixel_format_ok(params) && codec_supports(params.id(), kind)
}

pub fn attach(ctx: &mut ff::codec::context::Context) -> Result<(), MediaError> {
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
        (*c).extra_hw_frames = EXTRA_HW_FRAMES;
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
    // The transfer copies pixels only: without the properties the colour range is lost, and
    // cropping on the left and top is still pending on a hardware frame.
    // SAFETY: both pointers come from live frames; the transfer allocates out's buffers.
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

    /// Falls back to the first (software) format when VideoToolbox is not
    /// offered, so the decoder can notice and drop to software.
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

    // FFmpeg's default get_format picks D3D11 and builds the frame pool itself,
    // and silently yields software frames when D3D11VA cannot decode the stream.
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

    #[link(name = "va")]
    unsafe extern "C" {
        fn vaMaxNumEntrypoints(display: *mut c_void) -> c_int;
        fn vaQueryConfigEntrypoints(
            display: *mut c_void,
            profile: c_int,
            entrypoints: *mut c_int,
            count: *mut c_int,
        ) -> c_int;
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum Match {
        /// A `VAProfile` (va.h).
        Profile(c_int),
        /// The container does not say which profile it is: FFmpeg finds out while decoding.
        Unknown,
        Never,
    }

    /// As FFmpeg matches them (`vaapi_profile_map`), without the HEVC extensions: those are
    /// other chroma formats and depths, which `pixel_format_ok` leaves out.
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
        /// The default AV1 decoder is libdav1d, which has no hardware support. FFmpeg's own has
        /// nothing else: without VAAPI it fails instead of decoding in software.
        fn decoder(&self, id: ff::codec::Id) -> Option<ff::Codec> {
            match id {
                ff::codec::Id::AV1 => ff::decoder::find_by_name("av1"),
                _ => ff::decoder::find(id),
            }
        }
        fn accepts(&self, device: &Device, ctx: &ff::codec::context::Context) -> bool {
            // SAFETY: the device was opened as VAAPI, so its context holds a live display. The
            // list has the room libva asks for.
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
                let mut list = vec![0; vaMaxNumEntrypoints(display).max(0) as usize];
                let mut count = 0;
                vaQueryConfigEntrypoints(display, profile, list.as_mut_ptr(), &mut count) == 0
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
        // The container did not say: only the stream can tell.
        let unknown = ffi::AV_PROFILE_UNKNOWN;
        assert_eq!(va_profile(AV_CODEC_ID_H264, unknown), Match::Unknown);
    }
}
