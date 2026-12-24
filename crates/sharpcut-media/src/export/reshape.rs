//! Turns or crops the video of a stream copy.

use ff::ffi;
use ff::ffi::AVPacketSideDataType::{
    AV_PKT_DATA_DISPLAYMATRIX, AV_PKT_DATA_FRAME_CROPPING, AV_PKT_DATA_NEW_EXTRADATA,
};
use ff::packet::{Mut as _, Ref as _};
use ffmpeg_next as ff;

use super::Container;
use super::spscrop::{NalEdit, SpsCrop, crop_grid};
use super::streams::SourceStream;
use crate::crop::ContainerCrop;
use crate::error::MediaError;
use crate::transcode::Rotate;
use crate::vdec::uses_bt709;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reshape {
    /// On top of the rotation the container has. Lost if the output's keeps none.
    Turn(Rotate),
    /// All of the stored picture that is hidden, so with `DisplayParams::crop`. Only for a stream
    /// with a `crop_grid`. The video stream takes the right and bottom, as far as they are on that
    /// grid, and the container the rest: many players start at the top left corner whatever the
    /// video says.
    Crop(ContainerCrop),
}

const ONE: i32 = 1 << 16;
const IDENTITY: [i32; 9] = [ONE, 0, 0, 0, ONE, 0, 0, 0, 1 << 30];

/// Changes the parameters of `s`. The answer, if any, is for its packets.
pub(super) fn apply(
    s: &mut SourceStream,
    change: Reshape,
    container: Container,
) -> Result<Option<NalEdit>, MediaError> {
    match change {
        Reshape::Turn(turn) => {
            // SAFETY: `params` is an owned clone and holds its side data.
            unsafe {
                let p = s.params.as_mut_ptr();
                turn_matrix(p, turn, container)?;
                Ok(NalEdit::new(&*p, &s.extradata, None))
            }
        }
        Reshape::Crop(all) => {
            let grid = crop_grid(s).ok_or(MediaError::Unsupported)?;
            let (right, bottom) = (all.right / grid.x * grid.x, all.bottom / grid.y * grid.y);
            // In the order of the side data.
            let rest = [
                grid.top.saturating_add(all.top),
                all.bottom - bottom,
                grid.left.saturating_add(all.left),
                all.right - right,
            ];
            // SAFETY: as above.
            unsafe {
                let p = s.params.as_mut_ptr();
                let fits =
                    |size: i32, a: u32, b: u32| i64::from(size) > i64::from(a) + i64::from(b);
                if (rest != [0; 4] && !container.keeps_crop())
                    || !fits((*p).width, all.left, all.right)
                    || !fits((*p).height, all.top, all.bottom)
                {
                    return Err(MediaError::Unsupported);
                }
                // Untagged HD would pass for BT.601 from here on.
                let shown = (*p).height as u32 - all.top - all.bottom;
                if (*p).color_space == ffi::AVColorSpace::AVCOL_SPC_UNSPECIFIED
                    && uses_bt709((*p).height as u32)
                    && !uses_bt709(shown)
                {
                    (*p).color_space = ffi::AVColorSpace::AVCOL_SPC_BT709;
                }
                (*p).width += grid.left as i32 - right as i32;
                (*p).height += grid.top as i32 - bottom as i32;
                let crop = SpsCrop::new(grid, right, bottom);
                let edit =
                    NalEdit::new(&*p, &s.extradata, Some(crop)).ok_or(MediaError::Unsupported)?;
                set_extradata(p, &edit.extradata(&s.extradata)?)?;
                let bytes = rest.map(u32::to_le_bytes);
                let data = (rest != [0; 4]).then_some(bytes.as_flattened());
                set_side_data(p, AV_PKT_DATA_FRAME_CROPPING, data)?;
                // The track has another size now.
                turn_matrix(p, Rotate::None, container)?;
                Ok(Some(edit))
            }
        }
    }
}

/// # Safety
/// `p` is valid and owns its side data.
unsafe fn turn_matrix(
    p: *mut ffi::AVCodecParameters,
    turn: Rotate,
    container: Container,
) -> Result<(), MediaError> {
    // SAFETY: the size of the matrix is checked.
    unsafe {
        let old = side_data(p, AV_PKT_DATA_DISPLAYMATRIX)
            .filter(|m| m.len() >= 36)
            .map_or(IDENTITY, |m| {
                std::ptr::read_unaligned(m.as_ptr() as *const [i32; 9])
            });
        let new = turned(old, turn, track_size(&*p, container));
        let bytes = new.map(i32::to_ne_bytes);
        let data = (new != IDENTITY).then_some(bytes.as_flattened());
        set_side_data(p, AV_PKT_DATA_DISPLAYMATRIX, data)
    }
}

/// The size of the track, which the matrix is applied to.
fn track_size(p: &ffi::AVCodecParameters, container: Container) -> (i64, i64) {
    let sar = p.sample_aspect_ratio;
    let (w, h) = (i64::from(p.width), i64::from(p.height));
    if container == Container::Mp4 && sar.num > 0 && sar.den > 0 {
        (w * i64::from(sar.num) / i64::from(sar.den), h)
    } else {
        (w, h)
    }
}

/// `m` followed by the turn, with the picture's corner back at the origin.
fn turned(m: [i32; 9], turn: Rotate, (w, h): (i64, i64)) -> [i32; 9] {
    let row = |x: i32, y: i32| match turn {
        Rotate::None => (x, y),
        Rotate::Quarter => (y.saturating_neg(), x),
        Rotate::Half => (x.saturating_neg(), y.saturating_neg()),
        Rotate::ThreeQuarters => (y, x.saturating_neg()),
    };
    let ((a, b), (c, d)) = (row(m[0], m[1]), row(m[3], m[4]));
    let corner = |across: i32, down: i32| {
        let least = (i64::from(across) * w).min(0) + (i64::from(down) * h).min(0);
        i32::try_from(-least).unwrap_or(0)
    };
    [a, b, m[2], c, d, m[5], corner(a, c), corner(b, d), m[8]]
}

/// The packet with its units edited.
pub(super) fn packet(edit: &mut NalEdit, p: ff::Packet) -> Result<ff::Packet, MediaError> {
    let mut size = 0;
    // SAFETY: the packet is valid and owns its side data, whose size is given.
    let extradata = unsafe {
        let data = ffi::av_packet_get_side_data(p.as_ptr(), AV_PKT_DATA_NEW_EXTRADATA, &mut size);
        (!data.is_null()).then(|| std::slice::from_raw_parts(data, size).to_vec())
    };
    // First: it can say that lengths have another size from here on.
    let extradata = extradata.map(|e| edit.new_extradata(&e)).transpose()?;
    let mut p = match p.data().map(|d| edit.packet(d)).transpose()?.flatten() {
        None => p,
        Some(data) => {
            let mut new = ff::Packet::copy(&data);
            // SAFETY: both packets are valid.
            if unsafe { ffi::av_packet_copy_props(new.as_mut_ptr(), p.as_ptr()) } < 0 {
                return Err(MediaError::Mux);
            }
            new
        }
    };
    if let Some(new) = extradata {
        // SAFETY: the packet is valid; the new entry holds the bytes written.
        unsafe {
            let to =
                ffi::av_packet_new_side_data(p.as_mut_ptr(), AV_PKT_DATA_NEW_EXTRADATA, new.len());
            if to.is_null() {
                return Err(MediaError::Mux);
            }
            std::ptr::copy_nonoverlapping(new.as_ptr(), to, new.len());
        }
    }
    Ok(p)
}

/// # Safety
/// `p` is valid, and its side data stays as it is while the answer is used.
unsafe fn side_data<'a>(
    p: *const ffi::AVCodecParameters,
    kind: ffi::AVPacketSideDataType,
) -> Option<&'a [u8]> {
    // SAFETY: the array holds `nb_coded_side_data` entries of `size` bytes each.
    unsafe {
        let side =
            ffi::av_packet_side_data_get((*p).coded_side_data, (*p).nb_coded_side_data, kind);
        side.as_ref()
            .filter(|s| !s.data.is_null())
            .map(|s| std::slice::from_raw_parts(s.data, s.size))
    }
}

/// # Safety
/// `p` is valid and owns its side data.
unsafe fn set_side_data(
    p: *mut ffi::AVCodecParameters,
    kind: ffi::AVPacketSideDataType,
    data: Option<&[u8]>,
) -> Result<(), MediaError> {
    // SAFETY: the new entry holds the bytes written.
    unsafe {
        let (list, count) = (&mut (*p).coded_side_data, &mut (*p).nb_coded_side_data);
        let Some(data) = data else {
            ffi::av_packet_side_data_remove(*list, count, kind);
            return Ok(());
        };
        let side = ffi::av_packet_side_data_new(list, count, kind, data.len(), 0);
        if side.is_null() {
            return Err(MediaError::Mux);
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), (*side).data, data.len());
    }
    Ok(())
}

/// # Safety
/// `p` is valid and owns its extradata.
pub(super) unsafe fn set_extradata(
    p: *mut ffi::AVCodecParameters,
    data: &[u8],
) -> Result<(), MediaError> {
    // SAFETY: the old buffer is freed and replaced by a padded one of the new size.
    unsafe {
        let size = data.len() + ffi::AV_INPUT_BUFFER_PADDING_SIZE as usize;
        let buf = ffi::av_mallocz(size) as *mut u8;
        if buf.is_null() {
            return Err(MediaError::Mux);
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), buf, data.len());
        ffi::av_freep(&mut (*p).extradata as *mut _ as *mut std::ffi::c_void);
        (*p).extradata = buf;
        (*p).extradata_size = data.len() as i32;
    }
    Ok(())
}
