pub fn has_cuda() -> bool {
    use ffmpeg_next::ffi::*;
    let mut device = std::ptr::null_mut();
    let none = std::ptr::null_mut();
    // SAFETY: the out pointer is valid, no name and no options are allowed; the reference is dropped.
    unsafe {
        let kind = AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA;
        let r = av_hwdevice_ctx_create(&mut device, kind, std::ptr::null(), none, 0);
        av_buffer_unref(&mut device);
        r >= 0
    }
}
