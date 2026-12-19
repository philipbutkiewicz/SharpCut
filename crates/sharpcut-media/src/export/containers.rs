use std::ffi::CString;

use ff::codec::Id;
use ffmpeg_next as ff;

use super::{Container, StreamType};
use crate::CodecParameters;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compat {
    Ok,
    Unsupported,
}

pub fn offered_containers() -> &'static [Container] {
    &[
        Container::Mp4,
        Container::Mov,
        Container::Mkv,
        Container::WebM,
        Container::MpegTs,
    ]
}

/// Every container with a muxer here; only `offered_containers` are shown in pickers.
pub fn all_containers() -> &'static [Container] {
    &[
        Container::Mp4,
        Container::Mov,
        Container::Mkv,
        Container::WebM,
        Container::MpegTs,
        Container::MpegPs,
        Container::Avi,
        Container::Flv,
        Container::Asf,
        Container::Ogg,
        Container::M2ts,
    ]
}

pub fn format_name(c: Container) -> &'static str {
    match c {
        Container::Mp4 => "mp4",
        Container::Mov => "mov",
        Container::Mkv => "matroska",
        Container::WebM => "webm",
        Container::MpegTs => "mpegts",
        Container::MpegPs => "dvd",
        Container::Avi => "avi",
        Container::Flv => "flv",
        Container::Asf => "asf",
        Container::Ogg => "ogg",
        Container::M2ts => "mpegts",
        Container::Gif => "gif",
    }
}

/// The mov family is ambiguous by name alone; this picks Mp4 for it.
pub fn container_from_format_name(name: &str) -> Option<Container> {
    container_from_format_name_hint(name, None)
}

/// `hint` is the file extension or major brand (`mov`, `qt  `) used to tell Mov from Mp4.
pub fn container_from_format_name_hint(name: &str, hint: Option<&str>) -> Option<Container> {
    let names: Vec<&str> = name.split(',').collect();
    if names.contains(&"mov") && names.contains(&"mp4") {
        let h = hint.map(|h| h.trim().to_ascii_lowercase());
        return Some(match h.as_deref() {
            Some("mov") | Some("qt") | Some("qt  ") => Container::Mov,
            _ => Container::Mp4,
        });
    }
    names.iter().find_map(|n| match *n {
        "matroska" => Some(Container::Mkv),
        "webm" => Some(Container::WebM),
        "mpegts" => Some(Container::MpegTs),
        "mp4" => Some(Container::Mp4),
        "mov" => Some(Container::Mov),
        _ => None,
    })
}

// mpegts has no query hook or tag table, so its codec list is spelled out.
fn ts_allows(kind: StreamType, id: Id) -> bool {
    match kind {
        StreamType::Video => matches!(
            id,
            Id::H264 | Id::HEVC | Id::MPEG2VIDEO | Id::MPEG1VIDEO | Id::VC1 | Id::CAVS | Id::MPEG4
        ),
        StreamType::Audio => matches!(
            id,
            Id::AAC
                | Id::AAC_LATM
                | Id::AC3
                | Id::EAC3
                | Id::MP2
                | Id::MP3
                | Id::OPUS
                | Id::DTS
                | Id::TRUEHD
        ),
        StreamType::Subtitle => matches!(id, Id::DVB_SUBTITLE | Id::DVB_TELETEXT),
        StreamType::Data => matches!(id, Id::SMPTE_KLV | Id::TIMED_ID3),
        _ => false,
    }
}

// Where avformat_query_codec disagrees with what muxing and reading back does.
fn exception(c: Container, params: &CodecParameters) -> Option<bool> {
    let id = params.id();
    match c {
        Container::Mov => match id {
            Id::VP8 | Id::VP9 | Id::AV1 | Id::OPUS | Id::FLAC | Id::TRUEHD => Some(false),
            Id::FFV1 | Id::WMV2 | Id::FLV1 | Id::WMAV2 | Id::VORBIS => Some(true),
            _ => None,
        },
        Container::Mp4 => (id == Id::TRUEHD).then_some(false),
        // The query only knows Theora and Vorbis; the muxer also writes VP8 and Opus.
        Container::Ogg => matches!(id, Id::VP8 | Id::OPUS).then_some(true),
        Container::Mkv => {
            matches!(id, Id::PNG | Id::WMV2 | Id::FLV1 | Id::WMAV2 | Id::DNXHD).then_some(true)
        }
        // The TS muxer needs the frame size, which e.g. a Matroska source does not give.
        c if c.is_ts() && id == Id::TRUEHD => {
            // SAFETY: the pointer is valid while `params` lives.
            Some(unsafe { (*params.as_ptr()).frame_size } > 0)
        }
        _ => None,
    }
}

pub fn check_stream(c: Container, kind: StreamType, params: &CodecParameters) -> Compat {
    crate::probe::init();
    if c == Container::MpegPs {
        // The muxer has no codec query.
        let ok = match kind {
            StreamType::Video => params.id() == Id::MPEG2VIDEO,
            StreamType::Audio => matches!(params.id(), Id::AC3 | Id::MP2),
            _ => false,
        };
        return if ok { Compat::Ok } else { Compat::Unsupported };
    }
    let only = |ok| if ok { Compat::Ok } else { Compat::Unsupported };
    match c {
        Container::Gif => return only(kind == StreamType::Video && params.id() == Id::GIF),
        Container::Avi if !matches!(kind, StreamType::Video | StreamType::Audio) => {
            return Compat::Unsupported;
        }
        _ => {}
    }
    match kind {
        StreamType::Attachment => {
            return if c == Container::Mkv {
                Compat::Ok
            } else {
                Compat::Unsupported
            };
        }
        // mkv's query hook rejects covers, which we write as image attachments.
        StreamType::AttachedPic => {
            // The mov muxer silently leaves covers out; only its mp4 flavour stores them.
            let ok = matches!(c, Container::Mp4 | Container::Mkv)
                && matches!(params.id(), Id::PNG | Id::MJPEG);
            return if ok { Compat::Ok } else { Compat::Unsupported };
        }
        _ => {}
    }
    if let Some(ok) = exception(c, params) {
        return if ok { Compat::Ok } else { Compat::Unsupported };
    }
    let id = params.id();
    let name = CString::new(format_name(c)).expect("static name");
    // SAFETY: the name is NUL-terminated; a null result means the format is not built in.
    let ofmt =
        unsafe { ff::ffi::av_guess_format(name.as_ptr(), std::ptr::null(), std::ptr::null()) };
    if ofmt.is_null() {
        return Compat::Unsupported;
    }
    // SAFETY: ofmt is a valid static format.
    let r =
        unsafe { ff::ffi::avformat_query_codec(ofmt, id.into(), ff::ffi::FF_COMPLIANCE_NORMAL) };
    let ok = if r > 0 {
        true
    } else if r == 0 {
        false
    } else {
        c.is_ts() && ts_allows(kind, id)
    };
    if ok { Compat::Ok } else { Compat::Unsupported }
}
