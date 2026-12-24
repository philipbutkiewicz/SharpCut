//! What an export needs to know about every stream of a source.

use std::path::Path;

use ff::format::Pixel;
use ff::media::Type;
use ffmpeg_next as ff;

use super::StreamType;
use super::spscrop::has_layers;
use crate::CodecParameters;
use crate::crop::ContainerCrop;
use crate::error::MediaError;
use crate::probe::{has_alpha, open, pix_fmt_name, rational};
use crate::time::Rational;

/// How decoded pictures are to be shown, as far as the container says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayParams {
    /// The 2x2 part of the display matrix: rotation and flips.
    pub rotation: [i32; 4],
    /// Reduced; unknown is 1:1.
    pub sar: (i32, i32),
    /// Range, primaries, transfer and matrix.
    pub color: [i32; 4],
    /// Mastering display, content light and Dolby Vision side data.
    pub hdr: Vec<u8>,
    /// Already taken off the stream's `width` and `height`.
    pub crop: ContainerCrop,
}

const ONE: i32 = 1 << 16;
const UPRIGHT: [i32; 4] = [ONE, 0, 0, ONE];

impl Default for DisplayParams {
    fn default() -> DisplayParams {
        DisplayParams {
            rotation: UPRIGHT,
            sar: (0, 0),
            color: [0; 4],
            hdr: Vec::new(),
            crop: ContainerCrop::default(),
        }
    }
}

impl DisplayParams {
    /// Shown turned or mirrored. A matrix that only scales does neither, nor one that is empty or
    /// off by up to one percent, as by rounding.
    pub fn is_turned(&self) -> bool {
        let [a, b, c, d] = self.rotation.map(i64::from);
        let empty = a * d == b * c;
        !empty && (a <= 0 || d <= 0 || b.abs() * 100 > a || c.abs() * 100 > d)
    }
}

/// What a video stream has beside the picture that every player shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Beside {
    #[default]
    Nothing,
    /// Alpha that comes with the decoded pictures, in this pixel format.
    Alpha(String),
    /// A second view, or alpha in a layer or a stream of its own: decoding leaves it out.
    Undecoded,
}

#[derive(Clone)]
pub struct SourceStream {
    pub index: usize,
    pub kind: StreamType,
    pub codec: String,
    pub params: CodecParameters,
    pub time_base: Rational,
    pub frame_rate: Rational,
    pub metadata: Vec<(String, String)>,
    /// `AV_DISPOSITION_*` bits.
    pub disposition: i32,
    pub attached_pic: Option<Vec<u8>>,
    /// As shown, before any rotation; `params` have the stored size.
    pub width: u32,
    pub height: u32,
    pub pix_fmt: String,
    pub sample_rate: u32,
    pub channels: u32,
    pub extradata: Vec<u8>,
    pub hdr: bool,
    pub display: DisplayParams,
    pub beside: Beside,
}

// `CodecParameters` has no `Debug`.
impl std::fmt::Debug for SourceStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SourceStream")
            .field("index", &self.index)
            .field("kind", &self.kind)
            .field("codec", &self.codec)
            .finish_non_exhaustive()
    }
}

pub(crate) fn kind_of(s: &ff::format::stream::Stream) -> StreamType {
    use ff::format::stream::Disposition;
    match s.parameters().medium() {
        Type::Video if s.disposition().contains(Disposition::ATTACHED_PIC) => {
            StreamType::AttachedPic
        }
        Type::Video => StreamType::Video,
        Type::Audio => StreamType::Audio,
        Type::Subtitle => StreamType::Subtitle,
        Type::Attachment => StreamType::Attachment,
        _ => StreamType::Data,
    }
}

fn is_hdr(p: &ff::ffi::AVCodecParameters) -> bool {
    use ff::ffi::AVColorTransferCharacteristic::{AVCOL_TRC_ARIB_STD_B67, AVCOL_TRC_SMPTE2084};
    use ff::ffi::AVPacketSideDataType::{
        AV_PKT_DATA_CONTENT_LIGHT_LEVEL, AV_PKT_DATA_MASTERING_DISPLAY_METADATA,
    };
    let side = (0..p.nb_coded_side_data.max(0) as usize).any(|i| {
        // SAFETY: the array holds nb_coded_side_data entries.
        let t = unsafe { (*p.coded_side_data.add(i)).type_ };
        matches!(
            t,
            AV_PKT_DATA_MASTERING_DISPLAY_METADATA | AV_PKT_DATA_CONTENT_LIGHT_LEVEL
        )
    });
    side || matches!(p.color_trc, AVCOL_TRC_SMPTE2084 | AVCOL_TRC_ARIB_STD_B67)
}

fn side_data(p: &ff::ffi::AVCodecParameters, kind: ff::ffi::AVPacketSideDataType) -> Option<&[u8]> {
    (0..p.nb_coded_side_data.max(0) as usize).find_map(|i| {
        // SAFETY: the array holds nb_coded_side_data entries of `size` bytes each.
        unsafe {
            let d = &*p.coded_side_data.add(i);
            (d.type_ == kind && !d.data.is_null())
                .then(|| std::slice::from_raw_parts(d.data, d.size))
        }
    })
}

fn display(
    p: &ff::ffi::AVCodecParameters,
    sar: ff::ffi::AVRational,
    crop: ContainerCrop,
) -> DisplayParams {
    use ff::ffi::AVColorRange::{AVCOL_RANGE_MPEG, AVCOL_RANGE_UNSPECIFIED};
    use ff::ffi::AVPacketSideDataType::{
        AV_PKT_DATA_CONTENT_LIGHT_LEVEL, AV_PKT_DATA_DISPLAYMATRIX, AV_PKT_DATA_DOVI_CONF,
        AV_PKT_DATA_MASTERING_DISPLAY_METADATA,
    };
    let mut rotation = UPRIGHT;
    if let Some(m) = side_data(p, AV_PKT_DATA_DISPLAYMATRIX).filter(|m| m.len() >= 36) {
        for (out, at) in rotation.iter_mut().zip([0, 1, 3, 4]) {
            let mut b = [0; 4];
            b.copy_from_slice(&m[at * 4..at * 4 + 4]);
            *out = i32::from_ne_bytes(b);
        }
    }
    let mut reduced = ff::ffi::AVRational { num: 1, den: 1 };
    if sar.num > 0 && sar.den > 0 {
        // SAFETY: the out pointers are valid.
        unsafe {
            ff::ffi::av_reduce(
                &mut reduced.num,
                &mut reduced.den,
                sar.num.into(),
                sar.den.into(),
                i32::MAX.into(),
            );
        }
    }
    let range = match p.color_range {
        AVCOL_RANGE_UNSPECIFIED => AVCOL_RANGE_MPEG,
        r => r,
    };
    let mut hdr = Vec::new();
    for kind in [
        AV_PKT_DATA_MASTERING_DISPLAY_METADATA,
        AV_PKT_DATA_CONTENT_LIGHT_LEVEL,
        AV_PKT_DATA_DOVI_CONF,
    ] {
        let data = side_data(p, kind).unwrap_or_default();
        hdr.extend((data.len() as u32).to_le_bytes());
        hdr.extend_from_slice(data);
    }
    DisplayParams {
        rotation,
        sar: (reduced.num, reduced.den),
        color: [
            range as i32,
            p.color_primaries as i32,
            p.color_trc as i32,
            p.color_space as i32,
        ],
        hdr,
        crop,
    }
}

/// File tags worth carrying into an export: not the ones describing the old file itself.
pub fn probe_metadata(path: &Path) -> Result<Vec<(String, String)>, MediaError> {
    const STALE: [&str; 6] = [
        "major_brand",
        "minor_version",
        "compatible_brands",
        "encoder",
        "duration",
        "timecode",
    ];
    const APPLE_LOCATION: &str = "com.apple.quicktime.location.ISO6709";
    let ctx = open(path)?;
    let tags = ctx.metadata();
    let mut out: Vec<(String, String)> = tags
        .iter()
        .filter(|(k, _)| !STALE.iter().any(|s| k.eq_ignore_ascii_case(s)))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    // mov only writes the plain key.
    if tags.get("location").is_none()
        && let Some(v) = tags.get(APPLE_LOCATION)
    {
        out.push(("location".into(), v.to_string()));
    }
    Ok(out)
}

pub fn probe_streams(path: &Path) -> Result<Vec<SourceStream>, MediaError> {
    let mut ctx = open(path)?;
    let mut out = Vec::new();
    for s in ctx.streams() {
        // A clone owns its copy, so it outlives the context.
        let params = s.parameters().clone();
        // SAFETY: `params` owns the pointed-to struct for as long as `p` is used.
        let p = unsafe { &*params.as_ptr() };
        let extradata = if p.extradata.is_null() {
            Vec::new()
        } else {
            // SAFETY: extradata points at extradata_size bytes.
            unsafe { std::slice::from_raw_parts(p.extradata, p.extradata_size.max(0) as usize) }
                .to_vec()
        };
        let kind = kind_of(&s);
        // SAFETY: the stream belongs to the open context; attached_pic is empty or a valid packet.
        let attached_pic = unsafe {
            let pic = &(*s.as_ptr()).attached_pic;
            (kind == StreamType::AttachedPic && !pic.data.is_null() && pic.size > 0)
                .then(|| std::slice::from_raw_parts(pic.data, pic.size as usize).to_vec())
        };
        let rate = match s.rate() {
            r if r.numerator() > 0 && r.denominator() > 0 => r,
            _ => s.avg_frame_rate(),
        };
        // SAFETY: the context and stream are open; the call only reads them.
        let sar = unsafe {
            ff::ffi::av_guess_sample_aspect_ratio(
                ctx.as_ptr() as *mut _,
                s.as_ptr() as *mut _,
                std::ptr::null_mut(),
            )
        };
        let mut params = params;
        let mut size = (p.width.max(0) as u32, p.height.max(0) as u32);
        let mut crop = ContainerCrop::default();
        let mut sar = sar;
        if kind == StreamType::Video {
            crop = ContainerCrop::of(&params);
            if ctx.format().name().contains("mov") {
                sar = crop.mov_aspect(size, sar);
            }
            size = crop.size(size);
        }
        if kind == StreamType::Video && sar.num > 0 && sar.den > 0 {
            // The muxer writes the container's aspect from here; the bitstream may say 1:1.
            // SAFETY: `params` is an owned clone.
            unsafe { (*params.as_mut_ptr()).sample_aspect_ratio = sar };
        }
        let p = unsafe {
            // SAFETY: as above, `params` lives until the push below.
            &*params.as_ptr()
        };
        out.push(SourceStream {
            index: s.index(),
            kind,
            codec: params.id().name().to_string(),
            time_base: rational(s.time_base()),
            frame_rate: rational(rate),
            metadata: s
                .metadata()
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            // SAFETY: the stream belongs to the open context.
            disposition: unsafe { (*s.as_ptr()).disposition },
            attached_pic,
            width: size.0,
            height: size.1,
            pix_fmt: pix_fmt_name(p.format),
            sample_rate: p.sample_rate.max(0) as u32,
            channels: p.ch_layout.nb_channels.max(0) as u32,
            extradata,
            hdr: is_hdr(p),
            display: display(p, sar, crop),
            params,
            beside: Beside::Nothing,
        });
    }
    for s in out.iter_mut().filter(|s| s.kind == StreamType::Video) {
        s.beside = beside(&mut ctx, s);
    }
    Ok(out)
}

fn beside(ctx: &mut ff::format::context::Input, s: &SourceStream) -> Beside {
    // Its decoder gives every picture alpha, needed or not.
    if s.codec == "gif" {
        let clear = first_picture(ctx, s).is_some_and(|f| is_transparent(&f));
        return if clear {
            Beside::Alpha(s.pix_fmt.clone())
        } else {
            Beside::Nothing
        };
    }
    // VP8 and VP9 in Matroska.
    let marked = |(k, v): &(String, String)| k.eq_ignore_ascii_case("alpha_mode") && v == "1";
    if s.pix_fmt.parse().is_ok_and(has_alpha) {
        Beside::Alpha(s.pix_fmt.clone())
    } else if has_layers(s) || s.metadata.iter().any(marked) {
        Beside::Undecoded
    } else {
        Beside::Nothing
    }
}

fn first_picture(
    ctx: &mut ff::format::context::Input,
    s: &SourceStream,
) -> Option<ff::frame::Video> {
    let context = ff::codec::context::Context::from_parameters(s.params.clone()).ok()?;
    let mut decoder = context.decoder().video().ok()?;
    let mut frame = ff::frame::Video::empty();
    let (_, packet) = ctx.packets().find(|(t, _)| t.index() == s.index)?;
    decoder.send_packet(&packet).ok()?;
    decoder.send_eof().ok()?;
    decoder.receive_frame(&mut frame).ok()?;
    Some(frame)
}

/// Whether a BGRA picture has a pixel that is not opaque.
fn is_transparent(f: &ff::frame::Video) -> bool {
    let row = f.width() as usize * 4;
    f.format() == Pixel::BGRA
        && (f.data(0).chunks(f.stride(0)).take(f.height() as usize))
            .any(|line| line[..row].iter().skip(3).step_by(4).any(|&a| a < 255))
}
