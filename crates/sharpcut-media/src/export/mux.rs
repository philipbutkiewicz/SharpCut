use std::ffi::CString;
use std::path::Path;

use ff::packet::Ref as _;
use ffmpeg_next as ff;

use super::chapters::Chapter;
use super::containers::format_name;
use super::{Container, StreamType, hevc, movdovi};
use crate::CodecParameters;
use crate::error::MediaError;
use crate::time::Rational;

const ENOSPC: i32 = 28;
#[cfg(target_os = "macos")]
const EDQUOT: i32 = 69;
#[cfg(not(target_os = "macos"))]
const EDQUOT: i32 = 122;

pub struct OutputStreamSpec {
    pub source_index: usize,
    pub kind: StreamType,
    pub params: CodecParameters,
    pub src_tb: Rational,
    pub metadata: Vec<(String, String)>,
    /// Cover image bytes for an `AttachedPic` stream.
    pub attached_pic: Option<Vec<u8>>,
    /// `AV_DISPOSITION_*` bits.
    pub disposition: i32,
}

pub struct Muxer {
    ctx: ff::format::context::Output,
    map: Vec<(usize, usize)>,
    path: std::path::PathBuf,
    written: u64,
    last_dts: Vec<Option<i64>>,
    fail_at: Option<u64>,
    /// Dolby Vision record of each HEVC track of a MOV, added after the trailer.
    mov_dovi: Vec<Option<movdovi::Record>>,
}

fn rat(r: Rational) -> ff::ffi::AVRational {
    ff::ffi::AVRational {
        num: r.num,
        den: r.den,
    }
}

fn map_err(e: ff::Error) -> MediaError {
    match e {
        ff::Error::Other { errno } if errno == ENOSPC || errno == EDQUOT => MediaError::DiskFull,
        _ => MediaError::Mux,
    }
}

fn set_meta(dict: *mut *mut ff::ffi::AVDictionary, k: &str, v: &str) {
    let (Ok(k), Ok(v)) = (CString::new(k), CString::new(v)) else {
        return;
    };
    // SAFETY: both strings are NUL-terminated and copied by av_dict_set.
    unsafe { ff::ffi::av_dict_set(dict, k.as_ptr(), v.as_ptr(), 0) };
}

impl Muxer {
    /// Writes the header. `path` is used as given (the caller owns `.part` handling).
    pub fn create(
        path: &Path,
        container: Container,
        streams: &[OutputStreamSpec],
        chapters: &[Chapter],
    ) -> Result<Muxer, MediaError> {
        Muxer::create_with_metadata(path, container, streams, chapters, &[])
    }

    /// As [`Muxer::create`], with file-level tags.
    pub fn create_with_metadata(
        path: &Path,
        container: Container,
        streams: &[OutputStreamSpec],
        chapters: &[Chapter],
        metadata: &[(String, String)],
    ) -> Result<Muxer, MediaError> {
        crate::probe::init();
        // ffmpeg-next panics on a non-UTF-8 path.
        if path.to_str().is_none() {
            return Err(MediaError::Io);
        }
        let mut ctx = ff::format::output_as(path, format_name(container)).map_err(map_err)?;
        for (k, v) in metadata {
            // SAFETY: ctx is a valid output context that owns its metadata.
            unsafe { set_meta(&mut (*ctx.as_mut_ptr()).metadata, k, v) };
        }
        let mut map = Vec::with_capacity(streams.len());
        for spec in streams {
            // SAFETY: ctx is a valid output context; the new stream and its codecpar belong to
            // it, and the source parameters pointer is valid for the borrow of `spec`.
            unsafe {
                let st = ff::ffi::avformat_new_stream(ctx.as_mut_ptr(), std::ptr::null());
                if st.is_null() {
                    return Err(MediaError::Mux);
                }
                let r = ff::ffi::avcodec_parameters_copy((*st).codecpar, spec.params.as_ptr());
                if r < 0 {
                    return Err(MediaError::Mux);
                }
                // The mov and mkv muxers drop the Dolby Vision record otherwise.
                if hevc::dovi_record(&*(*st).codecpar).is_some() {
                    (*ctx.as_mut_ptr()).strict_std_compliance = ff::ffi::FF_COMPLIANCE_UNOFFICIAL;
                }
                // Keep the source tag only where the target container knows it.
                let cp = (*st).codecpar;
                let tags = (*(*ctx.as_mut_ptr()).oformat).codec_tag;
                // Matroska records a ProRes profile as this tag.
                let prores_mkv = container == Container::Mkv
                    && (*cp).codec_id == ff::ffi::AVCodecID::AV_CODEC_ID_PRORES;
                if !prores_mkv
                    && (tags.is_null()
                        || ff::ffi::av_codec_get_id(tags, (*cp).codec_tag) != (*cp).codec_id)
                {
                    (*cp).codec_tag = 0;
                }
                // Apple players refuse the default hev1.
                if (*cp).codec_tag == 0
                    && (*cp).codec_id == ff::ffi::AVCodecID::AV_CODEC_ID_HEVC
                    && matches!(container, Container::Mp4 | Container::Mov)
                {
                    (*cp).codec_tag = u32::from_le_bytes(*b"hvc1");
                }
                if (*cp).sample_aspect_ratio.num > 0 {
                    (*st).sample_aspect_ratio = (*cp).sample_aspect_ratio;
                }
                // Matroska PCM has no channel order, which the mov trailer rejects.
                if (*cp).ch_layout.order == ff::ffi::AVChannelOrder::AV_CHANNEL_ORDER_UNSPEC
                    && (*cp).ch_layout.nb_channels > 0
                {
                    let n = (*cp).ch_layout.nb_channels;
                    ff::ffi::av_channel_layout_default(&mut (*cp).ch_layout, n);
                }
                (*st).disposition = spec.disposition;
                (*st).time_base = rat(spec.src_tb);
                // The demuxer-side rate lives in codecpar; without it mkv writes a rounded rate.
                if spec.kind == StreamType::Video && (*cp).framerate.num > 0 {
                    (*st).avg_frame_rate = (*cp).framerate;
                    (*st).r_frame_rate = (*cp).framerate;
                }
                for (k, v) in &spec.metadata {
                    set_meta(&mut (*st).metadata, k, v);
                }
                if let (Some(data), true) = (&spec.attached_pic, container == Container::Mkv) {
                    // mkv keeps covers as image attachments, not as a one-frame video track.
                    let ext = match (*cp).codec_id {
                        ff::ffi::AVCodecID::AV_CODEC_ID_PNG => ("png", "image/png"),
                        _ => ("jpg", "image/jpeg"),
                    };
                    (*cp).codec_type = ff::ffi::AVMediaType::AVMEDIA_TYPE_ATTACHMENT;
                    (*st).disposition &= !ff::ffi::AV_DISPOSITION_ATTACHED_PIC;
                    let buf = ff::ffi::av_mallocz(
                        data.len() + ff::ffi::AV_INPUT_BUFFER_PADDING_SIZE as usize,
                    ) as *mut u8;
                    if buf.is_null() {
                        return Err(MediaError::Mux);
                    }
                    std::ptr::copy_nonoverlapping(data.as_ptr(), buf, data.len());
                    ff::ffi::av_freep(&mut (*cp).extradata as *mut _ as *mut std::ffi::c_void);
                    (*cp).extradata = buf;
                    (*cp).extradata_size = data.len() as i32;
                    set_meta(&mut (*st).metadata, "filename", &format!("cover.{}", ext.0));
                    set_meta(&mut (*st).metadata, "mimetype", ext.1);
                    map.push((spec.source_index, (*st).index as usize));
                    continue;
                }
                if let Some(data) = &spec.attached_pic {
                    (*st).disposition |= ff::ffi::AV_DISPOSITION_ATTACHED_PIC;
                    let mut pkt = ff::Packet::copy(data);
                    pkt.set_flags(ff::codec::packet::Flags::KEY);
                    pkt.set_stream((*st).index as usize);
                    if ff::ffi::av_packet_ref(&mut (*st).attached_pic, pkt.as_ptr()) < 0 {
                        return Err(MediaError::Mux);
                    }
                }
                map.push((spec.source_index, (*st).index as usize));
            }
        }
        for (i, ch) in chapters.iter().enumerate() {
            let tb = ff::Rational::new(ch.start.tb.num, ch.start.tb.den);
            let end = ch.end.rescale(ch.start.tb).pts.max(ch.start.pts);
            // ffmpeg-next panics on a NUL.
            let title = ch.title.replace('\0', "");
            ctx.add_chapter(i as i64, tb, ch.start.pts, end, &title)
                .map_err(|_| MediaError::Mux)?;
        }
        let mut mov_dovi = Vec::new();
        if container == Container::Mov {
            for spec in streams.iter().filter(|s| s.kind == StreamType::Video) {
                // SAFETY: the pointer is valid for the borrow of `spec`.
                let p = unsafe { &*spec.params.as_ptr() };
                if p.codec_id == ff::ffi::AVCodecID::AV_CODEC_ID_HEVC {
                    mov_dovi.push(hevc::dovi_record(p).and_then(|r| r.first_chunk().copied()));
                }
            }
            if mov_dovi.iter().all(Option::is_none) {
                mov_dovi.clear();
            }
        }
        let mut opts = ff::Dictionary::new();
        if container.supports_edit_list() {
            opts.set("use_editlist", "1");
        } else {
            opts.set("avoid_negative_ts", "make_zero");
        }
        if container == Container::M2ts {
            opts.set("mpegts_m2ts_mode", "1");
        }
        if container == Container::MpegPs {
            // As the ffmpeg CLI's DVD target: sectors of 2048 bytes at 10.08 Mbit/s.
            opts.set("muxrate", "10080000");
            opts.set("packetsize", "2048");
            opts.set("max_delay", "700000");
        }
        ctx.write_header_with(opts).map_err(map_err)?;
        // mov fills its cover track from a written packet, not from attached_pic.
        for (spec, (_, out)) in streams.iter().zip(&map) {
            if let (Some(data), false) = (&spec.attached_pic, container == Container::Mkv) {
                let mut pkt = ff::Packet::copy(data);
                pkt.set_flags(ff::codec::packet::Flags::KEY);
                pkt.set_pts(Some(0));
                pkt.set_dts(Some(0));
                pkt.set_stream(*out);
                pkt.write_interleaved(&mut ctx).map_err(map_err)?;
            }
        }
        Ok(Muxer {
            ctx,
            map,
            path: path.to_path_buf(),
            written: 0,
            last_dts: vec![None; streams.len()],
            fail_at: None,
            mov_dovi,
        })
    }

    /// Rescales from `pkt_tb` to the output stream's time base and interleaves.
    /// A dts that does not advance is bumped, as the ffmpeg CLI does.
    pub fn write(
        &mut self,
        source_index: usize,
        mut pkt: ff::Packet,
        pkt_tb: Rational,
    ) -> Result<(), MediaError> {
        if self.fail_at.is_some_and(|n| self.written >= n) {
            return Err(MediaError::DiskFull);
        }
        let out = self
            .map
            .iter()
            .find(|(s, _)| *s == source_index)
            .map(|(_, o)| *o)
            .ok_or(MediaError::Mux)?;
        // SAFETY: the packet is valid; only a field is read.
        if pkt.size() == 0 && unsafe { (*pkt.as_ptr()).side_data_elems } == 0 {
            return Ok(());
        }
        let tb = self.ctx.stream(out).ok_or(MediaError::Mux)?.time_base();
        self.written += pkt.size() as u64;
        pkt.rescale_ts(ff::Rational::new(pkt_tb.num, pkt_tb.den), tb);
        if let Some(mut dts) = pkt.dts() {
            if let Some(last) = self.last_dts[out]
                && dts <= last
            {
                let min = last + 1;
                if let Some(pts) = pkt.pts().filter(|&p| p >= dts) {
                    pkt.set_pts(Some(pts.max(min)));
                }
                dts = min;
                pkt.set_dts(Some(dts));
            }
            self.last_dts[out] = Some(dts);
        }
        pkt.set_stream(out);
        pkt.set_position(-1);
        pkt.write_interleaved(&mut self.ctx).map_err(map_err)
    }

    pub(super) fn is_mpegts(&self) -> bool {
        self.ctx.format().name() == "mpegts"
    }

    /// Writes the trailer and returns the file size.
    pub fn finish(mut self) -> Result<u64, MediaError> {
        self.ctx.write_trailer().map_err(map_err)?;
        let path = self.path.clone();
        let mov_dovi = std::mem::take(&mut self.mov_dovi);
        drop(self);
        if !mov_dovi.is_empty() {
            movdovi::add_records(&path, &mov_dovi).map_err(|_| MediaError::Mux)?;
        }
        std::fs::metadata(path)
            .map(|m| m.len())
            .map_err(|_| MediaError::Io)
    }

    #[doc(hidden)]
    pub fn fail_after_bytes(&mut self, n: u64) {
        self.fail_at = Some(n);
    }
}
