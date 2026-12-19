//! Hands a [`Source`] to libavformat.

use std::os::raw::{c_char, c_int, c_void};
use std::path::Path;
use std::ptr;
use std::sync::Arc;

use ff::ffi;
use ffmpeg_next as ff;

use super::{Cancel, ReadError, Source};
use crate::error::MediaError;

const BUFFER: usize = 64 * 1024;

struct Opaque {
    source: Arc<Source>,
    pos: u64,
    cancel: Option<Cancel>,
}

/// Must outlive the format context that reads through it.
pub(crate) struct Avio(*mut ffi::AVIOContext);

// SAFETY: owned by one context, which moves between threads as a whole.
unsafe impl Send for Avio {}

impl Drop for Avio {
    fn drop(&mut self) {
        // SAFETY: allocated in `input`, freed once, after its format context.
        unsafe {
            drop(Box::from_raw((*self.0).opaque.cast::<Opaque>()));
            ffi::av_freep(ptr::addr_of_mut!((*self.0).buffer).cast());
            ffi::avio_context_free(&mut self.0);
        }
    }
}

unsafe extern "C" fn read(opaque: *mut c_void, buf: *mut u8, len: c_int) -> c_int {
    // SAFETY: `opaque` is the box made in `input`, and libav hands `len` writable bytes.
    let (o, buf) = unsafe {
        (
            &mut *opaque.cast::<Opaque>(),
            std::slice::from_raw_parts_mut(buf, len.max(0) as usize),
        )
    };
    let cancel = o.cancel.as_ref().map(|c| &**c as &dyn Fn() -> bool);
    let got = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        o.source.read(o.pos, buf, cancel)
    }));
    match got {
        Ok(Ok(0)) => ffi::AVERROR_EOF,
        Ok(Ok(n)) => {
            o.pos += n as u64;
            n as c_int
        }
        Ok(Err(ReadError::Cancelled)) => ffi::AVERROR_EXIT,
        _ => ffi::AVERROR(ffi::EIO),
    }
}

unsafe extern "C" fn seek(opaque: *mut c_void, offset: i64, whence: c_int) -> i64 {
    // SAFETY: as in `read`.
    let o = unsafe { &mut *opaque.cast::<Opaque>() };
    let size = o.source.size().map(|s| s as i64);
    if whence & ffi::AVSEEK_SIZE as c_int != 0 {
        return size.unwrap_or(-1);
    }
    let base = match whence & !(ffi::AVSEEK_FORCE as c_int) {
        0 => Some(0),
        1 => Some(o.pos as i64),
        2 => size,
        _ => None,
    };
    match base.and_then(|b| b.checked_add(offset)).filter(|&p| p >= 0) {
        Some(p) => {
            o.pos = p as u64;
            p
        }
        None => -1,
    }
}

/// A remote playlist or reference file must not reach local files or other hosts.
unsafe extern "C" fn refuse(
    _: *mut ffi::AVFormatContext,
    _: *mut *mut ffi::AVIOContext,
    _: *const c_char,
    _: c_int,
    _: *mut *mut ffi::AVDictionary,
) -> c_int {
    ffi::AVERROR(ffi::EPERM)
}

/// Fails for a file not opened with [`super::open`].
pub(crate) fn input(path: &Path) -> Result<(ff::format::context::Input, Avio), MediaError> {
    let source = super::source(path).ok_or(MediaError::Open)?;
    // Only for guessing the format from the extension.
    let name = super::name(path).to_string_lossy().replace('\0', "");
    let name = std::ffi::CString::new(name).map_err(|_| MediaError::Open)?;
    // SAFETY: each pointer is checked, and ownership passes to `Avio` and `Input`.
    unsafe {
        let buffer = ffi::av_malloc(BUFFER).cast::<u8>();
        if buffer.is_null() {
            return Err(MediaError::Open);
        }
        let opaque = Box::into_raw(Box::new(Opaque {
            source,
            pos: 0,
            cancel: super::cancel_of_thread(),
        }));
        let pb = ffi::avio_alloc_context(
            buffer,
            BUFFER as c_int,
            0,
            opaque.cast(),
            Some(read),
            None,
            Some(seek),
        );
        if pb.is_null() {
            ffi::av_free(buffer.cast());
            drop(Box::from_raw(opaque));
            return Err(MediaError::Open);
        }
        let io = Avio(pb);
        let mut ctx = ffi::avformat_alloc_context();
        if ctx.is_null() {
            return Err(MediaError::Open);
        }
        (*ctx).pb = pb;
        (*ctx).flags |= ffi::AVFMT_FLAG_CUSTOM_IO;
        (*ctx).io_open = Some(refuse);
        // Some demuxers (SDP) open connections themselves, past `io_open`.
        let mut options = ptr::null_mut();
        ffi::av_dict_set(
            &mut options,
            c"protocol_whitelist".as_ptr(),
            c"none".as_ptr(),
            0,
        );
        // Frees `ctx` on failure.
        let opened =
            ffi::avformat_open_input(&mut ctx, name.as_ptr(), ptr::null_mut(), &mut options);
        ffi::av_dict_free(&mut options);
        if opened < 0 {
            return Err(MediaError::Open);
        }
        if ffi::avformat_find_stream_info(ctx, ptr::null_mut()) < 0 {
            ffi::avformat_close_input(&mut ctx);
            return Err(MediaError::Open);
        }
        Ok((ff::format::context::Input::wrap(ctx), io))
    }
}
