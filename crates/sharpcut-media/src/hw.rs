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

pub trait HwBackend {
    fn device_type(&self) -> Option<ffi::AVHWDeviceType>;
    fn frame_format(&self) -> ff::format::Pixel;
    /// `None` keeps FFmpeg's default callback.
    fn get_format(&self) -> Option<GetFormat> {
        None
    }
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
    let mut ptr = std::ptr::null_mut();
    // SAFETY: ptr is a valid out pointer; null name and options are allowed.
    let r = unsafe {
        ffi::av_hwdevice_ctx_create(&mut ptr, kind, std::ptr::null(), std::ptr::null_mut(), 0)
    };
    if r < 0 {
        Err(MediaError::Decode)
    } else {
        Ok(Device(ptr))
    }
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
    let Some(codec) = ff::decoder::find(id) else {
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
    // SAFETY: both pointers come from live frames; the transfer allocates out's buffers.
    let r = unsafe { ffi::av_hwframe_transfer_data(out.as_mut_ptr(), frame.as_ptr(), 0) };
    if r < 0 {
        Err(MediaError::HwFailed)
    } else {
        Ok(out)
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
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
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
}
