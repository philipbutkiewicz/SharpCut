//! The crop a container carries: MP4 and MOV `clap`, Matroska PixelCrop. Demuxers hand it over as
//! side data and no decoder applies it, so every decoder whose pictures are shown or re-encoded is
//! a `PictureDecoder`. Exact cuts are not: their output keeps the crop, so it needs whole pictures.

use ff::ffi;
use ffmpeg_next as ff;

use crate::vdec::uses_bt709;

/// Rows and columns outside the picture, in stored pixels, before any rotation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ContainerCrop {
    pub top: u32,
    pub bottom: u32,
    pub left: u32,
    pub right: u32,
}

impl ContainerCrop {
    /// None at all if nothing of the picture would be left.
    pub(crate) fn of(params: &ff::codec::Parameters) -> ContainerCrop {
        // SAFETY: the parameters are valid and own their side data, whose size is checked.
        let (bytes, size) = unsafe {
            let p = &*params.as_ptr();
            let side = ffi::av_packet_side_data_get(
                p.coded_side_data,
                p.nb_coded_side_data,
                ffi::AVPacketSideDataType::AV_PKT_DATA_FRAME_CROPPING,
            );
            if side.is_null() || (*side).size < 16 {
                return ContainerCrop::default();
            }
            let bytes = std::ptr::read_unaligned((*side).data as *const [[u8; 4]; 4]);
            (bytes, (p.width.max(0) as u32, p.height.max(0) as u32))
        };
        let [top, bottom, left, right] = bytes.map(u32::from_le_bytes);
        let crop = ContainerCrop {
            top,
            bottom,
            left,
            right,
        };
        if crop.size(size) == size {
            ContainerCrop::default()
        } else {
            crop
        }
    }

    /// What is left of a picture of this size, or all of it if that is nothing.
    pub(crate) fn size(self, (w, h): (u32, u32)) -> (u32, u32) {
        let left =
            |all: u32, a: u32, b: u32| all.checked_sub(a.checked_add(b)?).filter(|&rest| rest > 0);
        match (
            left(w, self.left, self.right),
            left(h, self.top, self.bottom),
        ) {
            (Some(w), Some(h)) => (w, h),
            _ => (w, h),
        }
    }
    /// The pixel aspect of an MP4 or MOV picture of this size. FFmpeg divides the track's size by
    /// the whole picture, but QuickTime makes the track as large as the crop.
    pub(crate) fn mov_aspect(self, (w, h): (u32, u32), sar: ffi::AVRational) -> ffi::AVRational {
        let (cw, ch) = self.size((w, h));
        let whole = [sar.num.into(), w.into(), ch.into()]
            .iter()
            .product::<i128>();
        let shown = [sar.den.into(), h.into(), cw.into()]
            .iter()
            .product::<i128>();
        if whole == shown {
            ffi::AVRational { num: 1, den: 1 }
        } else {
            sar
        }
    }

    /// Hardware frames only get smaller by the right and bottom, as in libavcodec: what is off on
    /// the left and top stays in `crop_left` and `crop_top`, see `shown_area`.
    fn apply(self, frame: &mut ff::frame::Video) -> Result<(), ff::Error> {
        if self == ContainerCrop::default() {
            return Ok(());
        }
        // SAFETY: the frame is valid and ours.
        let f = unsafe { &mut *frame.as_mut_ptr() };
        let whole = (
            f.width as u32 - f.crop_left as u32,
            f.height as u32 - f.crop_top as u32,
        );
        if self.size(whole) == whole {
            return Ok(());
        }
        let height = f.height as u32;
        f.opaque = height as usize as *mut _;
        f.crop_left += self.left as usize;
        f.crop_top += self.top as usize;
        f.crop_right = self.right as usize;
        f.crop_bottom = self.bottom as usize;
        if self.top % 2 == 1 && f.flags & ffi::AV_FRAME_FLAG_INTERLACED != 0 {
            f.flags ^= ffi::AV_FRAME_FLAG_TOP_FIELD_FIRST;
        }
        // SAFETY: as above.
        let r = unsafe { ffi::av_frame_apply_cropping(f, UNALIGNED) };
        if r < 0 {
            return Err(ff::Error::from(r));
        }
        // Untagged HD would pass for BT.601 from here on.
        // SAFETY: the format of a decoded frame has a descriptor.
        let rgb = unsafe {
            let format = std::mem::transmute::<i32, ffi::AVPixelFormat>(f.format);
            let d = ffi::av_pix_fmt_desc_get(format);
            d.as_ref()
                .is_some_and(|d| d.flags & u64::from(ffi::AV_PIX_FMT_FLAG_RGB as u32) != 0)
        };
        if f.colorspace == ffi::AVColorSpace::AVCOL_SPC_UNSPECIFIED
            && !rgb
            && uses_bt709(height)
            && !uses_bt709(f.height as u32)
        {
            f.colorspace = ffi::AVColorSpace::AVCOL_SPC_BT709;
        }
        Ok(())
    }
}

/// To the pixel, not rounded so that rows stay aligned.
pub(crate) const UNALIGNED: i32 = ffi::AV_FRAME_CROP_UNALIGNED as i32;

/// The matrix the player uses for this frame. It goes by the height before the container's crop:
/// 720 lines without their black bars are still HD.
pub fn frame_uses_bt709(frame: &ff::frame::Video) -> bool {
    // SAFETY: plain field read of a live frame. Only `ContainerCrop::apply` sets the field.
    let height = unsafe { (*frame.as_ptr()).opaque } as usize as u32;
    uses_bt709(if height > 0 { height } else { frame.height() })
}

/// Where the picture is inside a hardware frame: its left and top, and its size.
pub fn shown_area(frame: &ff::frame::Video) -> ((u32, u32), (u32, u32)) {
    // SAFETY: plain field reads of a live frame.
    let (left, top) = unsafe { ((*frame.as_ptr()).crop_left, (*frame.as_ptr()).crop_top) };
    let (left, top) = (left as u32, top as u32);
    let size = (
        frame.width().saturating_sub(left).max(1),
        frame.height().saturating_sub(top).max(1),
    );
    ((left, top), size)
}

/// Makes the decoder apply a left crop inside the video stream in full. By default it leaves
/// columns there so that rows stay aligned, and pictures come out wider than stated.
pub(crate) fn cut_exactly(decoder: &mut ff::decoder::Video) {
    // Not before opening: `set_flags` replaces all flags. libavcodec reads this one per picture.
    // SAFETY: the context is valid and ours; only a field is written.
    unsafe { (*decoder.as_mut_ptr()).flags |= ffi::AV_CODEC_FLAG_UNALIGNED as i32 };
}

/// A video decoder whose pictures are what the container shows.
pub(crate) struct PictureDecoder {
    decoder: ff::decoder::Video,
    crop: ContainerCrop,
}

impl PictureDecoder {
    /// `params` are the ones of the stream the decoder was made for.
    pub fn new(mut decoder: ff::decoder::Video, params: &ff::codec::Parameters) -> PictureDecoder {
        cut_exactly(&mut decoder);
        PictureDecoder {
            decoder,
            crop: ContainerCrop::of(params),
        }
    }

    pub fn receive_frame(&mut self, frame: &mut ff::frame::Video) -> Result<(), ff::Error> {
        self.decoder.receive_frame(frame)?;
        self.crop.apply(frame)
    }

    pub fn send_packet(&mut self, packet: &ff::Packet) -> Result<(), ff::Error> {
        self.decoder.send_packet(packet)
    }

    pub fn send_eof(&mut self) -> Result<(), ff::Error> {
        self.decoder.send_eof()
    }

    pub fn flush(&mut self) {
        self.decoder.flush();
    }

    pub fn discard_unused(&mut self, on: bool) {
        use ff::codec::discard::Discard;
        self.decoder.skip_frame(if on {
            Discard::NonReference
        } else {
            Discard::Default
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ff::format::Pixel;

    const CROP: ContainerCrop = ContainerCrop {
        top: 3,
        bottom: 1,
        left: 2,
        right: 4,
    };

    fn params(size: (i32, i32), crop: [u32; 4]) -> ff::codec::Parameters {
        let mut params = ff::codec::Parameters::new();
        // SAFETY: the parameters were just allocated; the side data holds the 16 bytes written.
        unsafe {
            let p = params.as_mut_ptr();
            ((*p).width, (*p).height) = size;
            let side = ffi::av_packet_side_data_new(
                &mut (*p).coded_side_data,
                &mut (*p).nb_coded_side_data,
                ffi::AVPacketSideDataType::AV_PKT_DATA_FRAME_CROPPING,
                16,
                0,
            );
            let bytes = crop.map(u32::to_le_bytes);
            std::ptr::copy_nonoverlapping(bytes.as_ptr().cast(), (*side).data, 16);
        }
        params
    }

    fn frame(w: u32, h: u32) -> ff::frame::Video {
        ff::frame::Video::new(Pixel::YUV420P, w, h)
    }

    #[test]
    fn a_crop_that_leaves_nothing_is_no_crop() {
        assert_eq!(ContainerCrop::of(&params((64, 48), [3, 1, 2, 4])), CROP);
        for crop in [
            [0; 4],
            [24, 24, 0, 0],
            [0, 0, 64, 0],
            [0, 0, u32::MAX, 2],
            [u32::MAX; 4],
        ] {
            let found = ContainerCrop::of(&params((64, 48), crop));
            assert_eq!(found, ContainerCrop::default(), "{crop:?}");
        }
        let none = ff::codec::Parameters::new();
        assert_eq!(ContainerCrop::of(&none), ContainerCrop::default());
    }

    #[test]
    fn frames_that_change_size_lose_the_same_edges() {
        for (w, h) in [(64, 48), (128, 96)] {
            let mut f = frame(w, h);
            CROP.apply(&mut f).unwrap();
            assert_eq!((f.width(), f.height()), (w - 6, h - 4));
        }
        let mut small = frame(6, 48);
        CROP.apply(&mut small).unwrap();
        assert_eq!((small.width(), small.height()), (6, 48));
    }

    #[test]
    fn an_odd_top_swaps_the_fields() {
        let first = |top: u32, interlaced: bool| {
            let mut f = frame(64, 48);
            let set = ffi::AV_FRAME_FLAG_TOP_FIELD_FIRST
                | if interlaced {
                    ffi::AV_FRAME_FLAG_INTERLACED
                } else {
                    0
                };
            // SAFETY: the frame is valid and ours.
            unsafe { (*f.as_mut_ptr()).flags |= set };
            ContainerCrop { top, ..CROP }.apply(&mut f).unwrap();
            // SAFETY: as above.
            unsafe { (*f.as_ptr()).flags & ffi::AV_FRAME_FLAG_TOP_FIELD_FIRST != 0 }
        };
        assert!(first(4, true));
        assert!(!first(3, true));
        assert!(first(3, false));
    }

    #[test]
    fn a_stated_pixel_aspect_is_kept() {
        let of = |crop: ContainerCrop, size, num, den| {
            let sar = crop.mov_aspect(size, ffi::AVRational { num, den });
            (sar.num, sar.den)
        };
        let rows = ContainerCrop {
            bottom: 2,
            ..ContainerCrop::default()
        };
        assert_eq!(of(rows, (1920, 1082), 541, 540), (1, 1));
        assert_eq!(of(rows, (1920, 1082), 4, 3), (4, 3));
        assert_eq!(of(rows, (1920, 1082), 0, 1), (0, 1));
        let none = ContainerCrop::default();
        assert_eq!(of(none, (1920, 1082), 541, 540), (541, 540));
    }

    #[test]
    fn hd_cropped_below_720_rows_is_still_hd() {
        let crop = ContainerCrop {
            top: 60,
            bottom: 60,
            ..ContainerCrop::default()
        };
        let mut hd = frame(64, 720);
        crop.apply(&mut hd).unwrap();
        assert!(frame_uses_bt709(&hd));
        assert_eq!(hd.color_space(), ff::color::Space::BT709);
        let mut sd = frame(64, 576);
        crop.apply(&mut sd).unwrap();
        assert!(!frame_uses_bt709(&sd));
        assert_eq!(sd.color_space(), ff::color::Space::Unspecified);
        let mut rgb = ff::frame::Video::new(Pixel::RGB24, 64, 720);
        crop.apply(&mut rgb).unwrap();
        assert_eq!(rgb.color_space(), ff::color::Space::Unspecified);
    }
}
