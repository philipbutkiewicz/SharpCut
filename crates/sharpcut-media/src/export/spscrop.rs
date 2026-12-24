//! Crops H.264 and HEVC without re-encoding, by the cropping fields of the sequence parameter
//! sets. Not with FFmpeg's `h264_metadata` and `hevc_metadata`: those set one crop on every set,
//! whatever crop and size it had. Only the right and bottom: VLC 3, QuickTime and Chrome take the
//! size from the set but start at the coded top left corner, so with a left or top offset they
//! show the wrong part of the picture.

use ffmpeg_next as ff;

use super::hevc::{self, Writer, escaped, stop_bit};
use super::splice::{Bits, annexb_nals, avcc_nals, prefixed_nals, sps_until_size, unescape};
use super::streams::SourceStream;
use crate::error::MediaError;

/// The steps, in stored pixels, such a crop can take.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CropGrid {
    pub x: u32,
    pub y: u32,
    /// Hidden inside the video stream already. A crop hands these over to the container.
    pub left: u32,
    pub top: u32,
}

/// None: this stream cannot be cropped without re-encoding.
pub fn crop_grid(s: &SourceStream) -> Option<CropGrid> {
    use ff::ffi::AVFieldOrder::{AV_FIELD_PROGRESSIVE, AV_FIELD_UNKNOWN};
    // SAFETY: the pointer is valid while `s` lives.
    let p = unsafe { &*s.params.as_ptr() };
    let sets = Sets::new(p)?;
    // The enhancement layer of dual-layer Dolby Vision would keep its size.
    if hevc::dovi_record(p).is_some_and(|r| r.get(5) != Some(&0)) {
        return None;
    }
    if has_layers(s) {
        return None;
    }
    let (_, nals) = sets.extradata_nals(&s.extradata);
    let mut grid: Option<CropGrid> = None;
    for nal in nals.iter().filter(|n| sets.is_sps(n)) {
        let sps = sets.parse(nal)?;
        let (left, top) = sps.corner()?;
        let g = grid.get_or_insert(CropGrid {
            x: 1,
            y: 1,
            left,
            top,
        });
        if (g.left, g.top) != (left, top) {
            return None;
        }
        // Steps are 1, 2 or 4.
        g.x = g.x.max(sps.unit.0);
        g.y = g.y.max(sps.unit.1);
        if !matches!(p.field_order, AV_FIELD_UNKNOWN | AV_FIELD_PROGRESSIVE) {
            g.y = g.y.max(2 * sps.chroma_rows);
        }
    }
    grid
}

/// HEVC with more than one layer: a second view, or alpha.
pub(super) fn has_layers(s: &SourceStream) -> bool {
    // SAFETY: the pointer is valid while `s` lives.
    let p = unsafe { &*s.params.as_ptr() };
    Sets::new(p).is_some_and(|sets| {
        let (_, nals) = sets.extradata_nals(&s.extradata);
        nals.iter().any(|n| sets.layered(n))
    })
}

/// The SEI message of a rotation, in both codecs.
const DISPLAY_ORIENTATION: u32 = 47;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sets {
    H264,
    Hevc,
}

struct Sps {
    /// Without emulation prevention.
    data: Vec<u8>,
    /// Bit positions around the cropping flag and offsets.
    before: usize,
    after: usize,
    size: (u32, u32),
    /// Left, right, top, bottom, in `unit`s.
    crop: [u32; 4],
    unit: (u32, u32),
    chroma_rows: u32,
}

impl Sps {
    /// Pixels hidden on the left and top.
    fn corner(&self) -> Option<(u32, u32)> {
        Some((
            self.crop[0].checked_mul(self.unit.0)?,
            self.crop[2].checked_mul(self.unit.1)?,
        ))
    }
}

impl Sets {
    fn new(p: &ff::ffi::AVCodecParameters) -> Option<Sets> {
        match p.codec_id {
            ff::ffi::AVCodecID::AV_CODEC_ID_H264 => Some(Sets::H264),
            ff::ffi::AVCodecID::AV_CODEC_ID_HEVC => Some(Sets::Hevc),
            _ => None,
        }
    }

    fn header(self) -> usize {
        match self {
            Sets::H264 => 1,
            Sets::Hevc => 2,
        }
    }

    fn is_sps(self, nal: &[u8]) -> bool {
        match self {
            // 15 is the one of a second view, which starts alike.
            Sets::H264 => matches!(nal[0] & 0x1f, 7 | 15),
            Sets::Hevc => hevc::kind(nal) == hevc::SPS,
        }
    }

    fn is_sei(self, nal: &[u8]) -> bool {
        match self {
            Sets::H264 => nal[0] & 0x1f == 6,
            Sets::Hevc => hevc::kind(nal) == hevc::SEI,
        }
    }

    /// More than one layer: spatial video, or alpha.
    fn layered(self, nal: &[u8]) -> bool {
        // Six bits after the first six are the number of layers less one.
        self == Sets::Hevc
            && (hevc::kind(nal) == hevc::VPS && {
                let data = unescape(nal.get(2..4).unwrap_or(&[]));
                let mut b = Bits { data: &data, at: 6 };
                b.bits(6) != Some(0)
            } || hevc::kind(nal) == hevc::SPS && hevc::layer(nal) > 0)
    }

    fn parse(self, nal: &[u8]) -> Option<Sps> {
        let data = unescape(nal.get(self.header()..)?);
        let mut b = Bits { data: &data, at: 0 };
        let (chroma, size, field) = match self {
            Sets::H264 => {
                let chroma = sps_until_size(&mut b)?.chroma;
                let (w, h) = (b.ue()?.checked_add(1)?, b.ue()?.checked_add(1)?);
                let field = 2 - b.bit()?;
                if field == 2 {
                    b.bit()?;
                }
                b.bit()?;
                let size = (w.checked_mul(16)?, h.checked_mul(16)?.checked_mul(field)?);
                (chroma, size, field)
            }
            Sets::Hevc => {
                hevc::sps_head(&mut b)?;
                let mut chroma = b.ue()?;
                if chroma == 3 && b.bit()? == 1 {
                    chroma = 0;
                }
                (chroma, (b.ue()?, b.ue()?), 1)
            }
        };
        let (columns, chroma_rows) = match chroma {
            1 => (2, 2),
            2 => (2, 1),
            _ => (1, 1),
        };
        let before = b.at;
        let mut crop = [0; 4];
        if b.bit()? == 1 {
            for c in &mut crop {
                *c = b.ue()?;
            }
        }
        let after = b.at;
        Some(Sps {
            data,
            before,
            after,
            size,
            crop,
            unit: (columns, chroma_rows * field),
            chroma_rows,
        })
    }

    fn extradata_nals(self, data: &[u8]) -> (Option<usize>, Vec<&[u8]>) {
        match self {
            Sets::H264 => avcc_nals(data),
            Sets::Hevc => hevc::extradata_nals(data),
        }
    }
}

/// Edits the NAL units of a stream: the crop of every sequence parameter set, and no rotation of
/// the video's own, which would come on top of the container's.
pub(super) struct NalEdit {
    sets: Sets,
    crop: Option<SpsCrop>,
    length_size: Option<usize>,
}

/// Crops the right and bottom.
#[derive(Clone, Copy)]
pub(super) struct SpsCrop {
    /// What every set hides on the left and top, and is to show.
    corner: (u32, u32),
    right: u32,
    bottom: u32,
}

impl SpsCrop {
    /// `right` and `bottom` are on the stream's grid, on top of what it hides.
    pub(super) fn new(grid: CropGrid, right: u32, bottom: u32) -> SpsCrop {
        SpsCrop {
            corner: (grid.left, grid.top),
            right,
            bottom,
        }
    }
}

impl NalEdit {
    /// None for a stream without such units.
    pub(super) fn new(
        p: &ff::ffi::AVCodecParameters,
        extradata: &[u8],
        crop: Option<SpsCrop>,
    ) -> Option<NalEdit> {
        let sets = Sets::new(p)?;
        Some(NalEdit {
            sets,
            crop,
            length_size: sets.extradata_nals(extradata).0,
        })
    }

    fn sps(&self, by: &SpsCrop, nal: &[u8]) -> Option<Vec<u8>> {
        if self.sets.layered(nal) {
            return None;
        }
        let sps = self.sets.parse(nal)?;
        // The grid of the first sets need not be that of a later one.
        let (x, y) = sps.unit;
        let fits = by.right.is_multiple_of(x) && by.bottom.is_multiple_of(y);
        if sps.corner()? != by.corner || !fits {
            return None;
        }
        let crop = [
            0,
            sps.crop[1].checked_add(by.right / x)?,
            0,
            sps.crop[3].checked_add(by.bottom / y)?,
        ];
        let rest = |size: u32, a: u32, b: u32, unit: u32| {
            size.checked_sub(a.checked_add(b)?.checked_mul(unit)?)
                .filter(|&rest| rest > 0)
        };
        rest(sps.size.0, crop[0], crop[1], sps.unit.0)?;
        rest(sps.size.1, crop[2], crop[3], sps.unit.1)?;

        let end = stop_bit(&sps.data)?;
        let mut b = Bits {
            data: &sps.data,
            at: 0,
        };
        let mut w = Writer::default();
        w.copy(&mut b, sps.before);
        let cropped = crop != [0; 4];
        w.bits(cropped.into(), 1);
        if cropped {
            crop.into_iter().for_each(|c| w.ue(c));
        }
        b.at = sps.after;
        w.copy(&mut b, end);
        Some(escaped(&nal[..self.sets.header()], &w.close()))
    }

    /// What becomes of a unit: None if it stays, empty if it goes.
    fn edited(&self, nal: &[u8]) -> Result<Option<Vec<u8>>, MediaError> {
        if let Some(crop) = self.crop.as_ref().filter(|_| self.sets.is_sps(nal)) {
            return self.sps(crop, nal).map(Some).ok_or(MediaError::Unsupported);
        }
        if self.sets.is_sei(nal) {
            return Ok(hevc::without_sei(
                nal,
                self.sets.header(),
                DISPLAY_ORIENTATION,
            ));
        }
        Ok(None)
    }

    /// `data` with the edited units, each behind a length of `prefix` bytes or a start code; None
    /// if there are none. Everything else stays as it is.
    fn replace(
        &self,
        data: &[u8],
        nals: &[&[u8]],
        prefix: usize,
    ) -> Result<Option<Vec<u8>>, MediaError> {
        let mut out = Vec::new();
        let mut at = 0;
        for nal in nals {
            let Some(new) = self.edited(nal)? else {
                continue;
            };
            let start = nal.as_ptr() as usize - data.as_ptr() as usize;
            let head = if prefix > 0 { prefix } else { 3 };
            out.extend_from_slice(&data[at..start - head]);
            at = start + nal.len();
            if new.is_empty() {
                continue;
            }
            if prefix > 0 {
                let len = (new.len() as u64).to_be_bytes();
                if len[..8 - prefix].iter().any(|&b| b != 0) {
                    return Err(MediaError::Unsupported);
                }
                out.extend_from_slice(&len[8 - prefix..]);
            } else {
                out.extend_from_slice(&[0, 0, 1]);
            }
            out.extend(new);
        }
        if at == 0 {
            return Ok(None);
        }
        out.extend_from_slice(&data[at..]);
        Ok(Some(out))
    }

    pub(super) fn extradata(&self, data: &[u8]) -> Result<Vec<u8>, MediaError> {
        let (length_size, mut nals) = self.sets.extradata_nals(data);
        // The records count their units, so none may go.
        nals.retain(|n| self.sets.is_sps(n));
        // Both records give the sets a length of two bytes.
        let prefix = if length_size.is_some() { 2 } else { 0 };
        Ok(self
            .replace(data, &nals, prefix)?
            .unwrap_or_else(|| data.to_vec()))
    }

    /// As [`NalEdit::extradata`], for what the stream goes on with.
    pub(super) fn new_extradata(&mut self, data: &[u8]) -> Result<Vec<u8>, MediaError> {
        self.length_size = self.sets.extradata_nals(data).0;
        self.extradata(data)
    }

    /// None if the packet stays as it is.
    pub(super) fn packet(&self, data: &[u8]) -> Result<Option<Vec<u8>>, MediaError> {
        match self.length_size {
            Some(size) => self.replace(data, &prefixed_nals(data, size), size),
            None => self.replace(data, &annexb_nals(data), 0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_layer_is_seen_in_the_video_parameter_set() {
        // Id 0, base layer flags, and six bits for the layers after the first.
        let vps = |layers: u8| [0x40, 0x01, 0x0c, layers << 4 | 1];
        assert!(!Sets::Hevc.layered(&vps(0)));
        assert!(Sets::Hevc.layered(&vps(1)));
        let sps = |layer: u8| [0x42, layer << 3 | 1, 0];
        assert!(!Sets::Hevc.layered(&sps(0)));
        assert!(Sets::Hevc.layered(&sps(1)));
        assert!(!Sets::H264.layered(&vps(1)));
    }

    #[test]
    fn a_rotation_of_the_videos_own_goes_and_other_messages_stay() {
        let long = vec![7; 300];
        // An unregistered message of 300 bytes around one of type 47.
        let mut both = vec![0x06, 47, 3, 1, 2, 0x80, 5, 255, 45];
        both.extend(&long);
        both.push(0x80);
        let mut kept = vec![0x06, 5, 255, 45];
        kept.extend(&long);
        kept.push(0x80);
        let without = |nal: &[u8]| hevc::without_sei(nal, 1, DISPLAY_ORIENTATION);
        assert_eq!(without(&both), Some(kept.clone()));
        assert_eq!(without(&kept), None);
        let alone = [&both[..6], &[0x80]].concat();
        assert_eq!(without(&alone), Some(Vec::new()));
        // Its stop bit is missing.
        assert_eq!(without(&both[..6]), None);
        // Trailing zeros are no message.
        assert_eq!(without(&[&both[..], &[0, 0]].concat()), Some(kept));
        // The second message says it is longer than the unit: nothing is known of what follows.
        let mut broken = both[..6].to_vec();
        broken.extend([5, 9, 1, 2, 3, 0x80]);
        assert_eq!(without(&broken), None);

        let edit = NalEdit {
            sets: Sets::H264,
            crop: None,
            length_size: Some(4),
        };
        let slice = [0, 0, 0, 2, 0x65, 9];
        let packet = [&[0, 0, 0, 7][..], &alone, &slice].concat();
        assert_eq!(edit.packet(&packet).unwrap().as_deref(), Some(&slice[..]));
        assert_eq!(edit.packet(&slice).unwrap(), None);
        let raw = NalEdit {
            length_size: None,
            ..edit
        };
        let packet = [&[0, 0, 0, 1][..], &alone, &[0, 0, 1, 0x65, 9]].concat();
        let left = raw.packet(&packet).unwrap();
        assert_eq!(left.as_deref(), Some(&[0, 0, 0, 1, 0x65, 9][..]));
    }
}
