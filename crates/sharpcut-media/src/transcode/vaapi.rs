//! GPU surfaces for the VAAPI encoders, which take nothing else.

use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::sync::Mutex;

use ff::ffi;
use ff::format::Pixel;
use ff::packet::{Mut, Ref};
use ffmpeg_next as ff;

pub(super) fn is_vaapi(encoder: &str) -> bool {
    encoder.ends_with("_vaapi")
}

/// The DRM render node to encode on: the first one where the encoder works in this depth. It is
/// kept, so that a job runs on the GPU the encoder was found on.
pub(super) fn node_for(encoder: &str, ten_bit: bool) -> Option<CString> {
    static FOUND: Mutex<Option<HashMap<(String, bool), CString>>> = Mutex::new(None);
    let key = (encoder.to_string(), ten_bit);
    let found = || FOUND.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(node) = found().as_ref().and_then(|f| f.get(&key)) {
        return Some(node.clone());
    }
    let node = first_working(crate::hw::render_nodes(), |node| {
        super::encoders::works_on(encoder, ten_bit, node)
    })?;
    // Another thread may have been first.
    let mut found = found();
    let kept = found.get_or_insert_default().entry(key).or_insert(node);
    Some(kept.clone())
}

pub(super) fn first_working(nodes: Vec<CString>, works: impl Fn(&CStr) -> bool) -> Option<CString> {
    nodes.into_iter().find(|n| works(n))
}

/// Copies pictures of one size and format to the GPU.
pub(super) struct Upload(*mut ffi::AVBufferRef);

// SAFETY: AVBufferRef is reference counted with atomic counts, and FFmpeg locks the pool behind it.
unsafe impl Send for Upload {}

impl Drop for Upload {
    fn drop(&mut self) {
        // SAFETY: self.0 is the one reference this wrapper owns.
        unsafe { ffi::av_buffer_unref(&mut self.0) };
    }
}

impl Upload {
    /// `format` is what the pictures have in memory: NV12 or P010.
    pub fn new(node: &CStr, format: Pixel, width: u32, height: u32) -> Result<Upload, ff::Error> {
        let mut device = std::ptr::null_mut();
        // SAFETY: `device` is a valid out pointer and `node` a string; null options are allowed.
        // The frames context takes its own reference to the device.
        let frames = unsafe {
            let r = ffi::av_hwdevice_ctx_create(
                &mut device,
                ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
                node.as_ptr(),
                std::ptr::null_mut(),
                0,
            );
            if r < 0 {
                return Err(r.into());
            }
            let frames = ffi::av_hwframe_ctx_alloc(device);
            ffi::av_buffer_unref(&mut device);
            frames
        };
        if frames.is_null() {
            return Err(ff::Error::Other {
                errno: ff::util::error::ENOMEM,
            });
        }
        let upload = Upload(frames);
        // SAFETY: the buffer holds a frames context that is not initialised yet.
        let r = unsafe {
            let c = &mut *((*frames).data as *mut ffi::AVHWFramesContext);
            c.format = ffi::AVPixelFormat::AV_PIX_FMT_VAAPI;
            c.sw_format = format.into();
            c.width = width as i32;
            c.height = height as i32;
            ffi::av_hwframe_ctx_init(frames)
        };
        if r < 0 { Err(r.into()) } else { Ok(upload) }
    }

    /// For an encoder that is not open yet.
    pub fn attach(&self, video: &mut ff::codec::encoder::video::Video) {
        video.set_format(Pixel::VAAPI);
        // SAFETY: the context is valid and takes its own reference.
        unsafe { (*video.as_mut_ptr()).hw_frames_ctx = ffi::av_buffer_ref(self.0) };
    }

    pub fn copy(&self, from: &ff::frame::Video) -> Result<ff::frame::Video, ff::Error> {
        let mut to = ff::frame::Video::empty();
        // SAFETY: both frames are valid and the pool is initialised.
        unsafe {
            let mut r = ffi::av_hwframe_get_buffer(self.0, to.as_mut_ptr(), 0);
            if r >= 0 {
                r = ffi::av_hwframe_transfer_data(to.as_mut_ptr(), from.as_ptr(), 0);
            }
            if r >= 0 {
                r = ffi::av_frame_copy_props(to.as_mut_ptr(), from.as_ptr());
            }
            if r < 0 {
                return Err(r.into());
            }
        }
        Ok(to)
    }
}

/// What the driver writes in front of the first picture. It need not be what
/// FFmpeg puts in `extradata`: AMD changes the HEVC parameter sets, and MP4
/// keeps only the ones from `extradata`.
pub(super) struct Headers {
    extradata: Vec<u8>,
    /// Coded AV1 size: AMD rounds it up, and AV1 has no cropping of its own.
    pub size: Option<(i32, i32)>,
}

impl Headers {
    /// `packet` is a key frame from `video`. None if it carries no headers.
    pub fn read(video: &ff::codec::encoder::video::Video, packet: &ff::Packet) -> Option<Headers> {
        // SAFETY: the context is open.
        let codec = unsafe { (*video.as_ptr()).codec_id };
        let size = match codec {
            ffi::AVCodecID::AV_CODEC_ID_AV1 => Some(av1_size(packet)?),
            _ => None,
        };
        let mut bsf = std::ptr::null_mut();
        // SAFETY: the filter is allocated, set up, used and freed here; the
        // side data is copied before its packet goes.
        let extradata = unsafe {
            let filter = ffi::av_bsf_get_by_name(c"extract_extradata".as_ptr());
            if filter.is_null() || ffi::av_bsf_alloc(filter, &mut bsf) < 0 {
                return None;
            }
            (*(*bsf).par_in).codec_type = ffi::AVMediaType::AVMEDIA_TYPE_VIDEO;
            (*(*bsf).par_in).codec_id = codec;
            let mut through = packet.clone();
            let mut found = None;
            if ffi::av_bsf_init(bsf) >= 0
                && ffi::av_bsf_send_packet(bsf, through.as_mut_ptr()) >= 0
                && ffi::av_bsf_receive_packet(bsf, through.as_mut_ptr()) >= 0
            {
                let mut len = 0;
                let data = ffi::av_packet_get_side_data(
                    through.as_ptr(),
                    ffi::AVPacketSideDataType::AV_PKT_DATA_NEW_EXTRADATA,
                    &mut len,
                );
                if !data.is_null() {
                    found = Some(std::slice::from_raw_parts(data, len).to_vec());
                }
            }
            ffi::av_bsf_free(&mut bsf);
            found?
        };
        Some(Headers { extradata, size })
    }

    /// False when out of memory.
    pub fn apply(&self, video: &mut ff::codec::encoder::video::Video) -> bool {
        // SAFETY: the context is open and owns its extradata; the new buffer is zeroed
        // past the end, as FFmpeg asks.
        unsafe {
            let c = &mut *video.as_mut_ptr();
            let len = self.extradata.len();
            let to = ffi::av_mallocz(len + ffi::AV_INPUT_BUFFER_PADDING_SIZE as usize) as *mut u8;
            if to.is_null() {
                return false;
            }
            std::ptr::copy_nonoverlapping(self.extradata.as_ptr(), to, len);
            ffi::av_free(c.extradata as *mut _);
            c.extradata = to;
            c.extradata_size = len as i32;
        }
        true
    }
}

fn av1_size(packet: &ff::Packet) -> Option<(i32, i32)> {
    let data = packet.data()?;
    // SAFETY: both contexts are made and freed here; the packet's data is padded.
    unsafe {
        let parser = ffi::av_parser_init(ffi::AVCodecID::AV_CODEC_ID_AV1 as i32);
        let mut ctx = ffi::avcodec_alloc_context3(std::ptr::null());
        let mut size = None;
        if !parser.is_null() && !ctx.is_null() {
            let (mut out, mut len) = (std::ptr::null_mut(), 0);
            ffi::av_parser_parse2(
                parser,
                ctx,
                &mut out,
                &mut len,
                data.as_ptr(),
                data.len() as i32,
                ffi::AV_NOPTS_VALUE,
                ffi::AV_NOPTS_VALUE,
                0,
            );
            let (w, h) = ((*parser).width, (*parser).height);
            size = (w > 0 && h > 0).then_some((w, h));
        }
        ffi::av_parser_close(parser);
        ffi::avcodec_free_context(&mut ctx);
        size
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_packet_without_headers_is_refused() {
        crate::probe::init();
        // HEVC: an access unit delimiter alone, then the three parameter sets.
        let none = [0, 0, 0, 1, 35 << 1, 1, 0x50];
        let mut all = none.to_vec();
        for kind in [32u8, 33, 34] {
            all.extend([0, 0, 0, 1, kind << 1, 1, 0x80]);
        }
        let codec = ff::encoder::find(ff::codec::Id::HEVC).expect("an HEVC encoder");
        let video = ff::codec::context::Context::new_with_codec(codec)
            .encoder()
            .video()
            .unwrap();
        assert!(Headers::read(&video, &ff::Packet::copy(&none)).is_none());
        let found = Headers::read(&video, &ff::Packet::copy(&all)).unwrap();
        assert_eq!(found.size, None);
        // The first start code comes back in its short form.
        assert_eq!(found.extradata, all[none.len() + 1..]);
    }
}
