//! Silent packets that a track's own decoder accepts.

use std::ffi::CStr;
use std::ptr;

use ff::codec::Id;
use ff::packet::Mut as _;
use ffmpeg_next as ff;

use crate::CodecParameters;
use crate::error::MediaError;

const AAC_RATES: [i32; 13] = [
    96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
];

fn raw(params: &CodecParameters) -> &ff::ffi::AVCodecParameters {
    // SAFETY: `params` owns the struct for as long as it is borrowed.
    unsafe { &*params.as_ptr() }
}

fn extradata(params: &CodecParameters) -> &[u8] {
    let p = raw(params);
    if p.extradata.is_null() {
        return &[];
    }
    // SAFETY: extradata points at extradata_size bytes.
    unsafe { std::slice::from_raw_parts(p.extradata, p.extradata_size.max(0) as usize) }
}

/// AAC comes as ADTS (TS: no extradata) or raw (MP4, MKV); a track holds one kind.
#[derive(Clone, Copy)]
pub(super) enum Framing {
    Keep,
    Adts { rate: u8, channels: u8 },
    Raw,
}

impl Framing {
    pub(super) fn of(params: &CodecParameters) -> Framing {
        if params.id() != Id::AAC {
            return Framing::Keep;
        }
        if !extradata(params).is_empty() {
            return Framing::Raw;
        }
        let p = raw(params);
        match AAC_RATES.iter().position(|&r| r == p.sample_rate) {
            Some(rate) => Framing::Adts {
                rate: rate as u8,
                channels: match p.ch_layout.nb_channels {
                    8 => 7,
                    n => n.clamp(0, 7) as u8,
                },
            },
            None => Framing::Keep,
        }
    }

    pub(super) fn apply(self, packet: &mut ff::Packet) {
        let Some(data) = packet.data() else { return };
        let adts = data.len() > 7 && data[0] == 0xff && data[1] & 0xf6 == 0xf0;
        let data = match self {
            Framing::Raw if adts => data[if data[1] & 1 == 1 { 7 } else { 9 }..].to_vec(),
            Framing::Adts { rate, channels } if !adts => {
                let n = data.len() + 7;
                let mut out = vec![
                    0xff,
                    0xf1,
                    0x40 | (rate << 2) | (channels >> 2),
                    ((channels & 3) << 6) | (n >> 11) as u8,
                    (n >> 3) as u8,
                    ((n & 7) << 5) as u8 | 0x1f,
                    0xfc,
                ];
                out.extend_from_slice(data);
                out
            }
            _ => return,
        };
        let mut out = ff::Packet::copy(&data);
        out.set_flags(packet.flags());
        out.set_pts(packet.pts());
        out.set_dts(packet.dts());
        out.set_duration(packet.duration());
        out.set_stream(packet.stream());
        *packet = out;
    }
}

pub(super) struct Silence {
    encoder: ff::codec::context::Context,
    frame: ff::frame::Audio,
    /// Per packet.
    pub(super) samples: i64,
    pts: i64,
}

impl Silence {
    pub(super) fn open(name: &str, params: &CodecParameters) -> Option<Silence> {
        use ff::ffi::AVSampleFormat as F;
        let codec = ff::encoder::find_by_name(name)?;
        let p = raw(params);
        let bits = p.bits_per_raw_sample;
        // The source's own format first, so that 24-bit stays 24-bit.
        let own = [
            F::AV_SAMPLE_FMT_U8,
            F::AV_SAMPLE_FMT_S16,
            F::AV_SAMPLE_FMT_S32,
            F::AV_SAMPLE_FMT_FLT,
            F::AV_SAMPLE_FMT_DBL,
            F::AV_SAMPLE_FMT_U8P,
            F::AV_SAMPLE_FMT_S16P,
            F::AV_SAMPLE_FMT_S32P,
            F::AV_SAMPLE_FMT_FLTP,
            F::AV_SAMPLE_FMT_DBLP,
        ]
        .into_iter()
        .find(|&f| f as i32 == p.format);
        let formats = own.into_iter().chain([
            F::AV_SAMPLE_FMT_S16,
            F::AV_SAMPLE_FMT_S32,
            F::AV_SAMPLE_FMT_FLTP,
            F::AV_SAMPLE_FMT_S16P,
            F::AV_SAMPLE_FMT_S32P,
            F::AV_SAMPLE_FMT_FLT,
        ]);
        for format in formats {
            let mut encoder = ff::codec::context::Context::new_with_codec(codec);
            // SAFETY: the context is allocated and not yet open; the dictionary is freed.
            let opened = unsafe {
                let c = encoder.as_mut_ptr();
                (*c).sample_fmt = format;
                (*c).sample_rate = p.sample_rate;
                (*c).time_base = ff::ffi::AVRational {
                    num: 1,
                    den: p.sample_rate,
                };
                if ff::ffi::av_channel_layout_copy(&mut (*c).ch_layout, &p.ch_layout) < 0 {
                    return None;
                }
                if p.ch_layout.order == ff::ffi::AVChannelOrder::AV_CHANNEL_ORDER_UNSPEC {
                    ff::ffi::av_channel_layout_default(
                        &mut (*c).ch_layout,
                        p.ch_layout.nb_channels,
                    );
                }
                (*c).bits_per_raw_sample = bits;
                if p.bit_rate > 0 {
                    (*c).bit_rate = p.bit_rate;
                }
                (*c).flags |= ff::ffi::AV_CODEC_FLAG_GLOBAL_HEADER as i32;
                // FLAC decoders size their buffers from the largest block in STREAMINFO.
                if p.codec_id == ff::ffi::AVCodecID::AV_CODEC_ID_FLAC
                    && let Some(&[hi, lo]) = extradata(params).get(2..4)
                {
                    (*c).frame_size = i32::from(u16::from_be_bytes([hi, lo]));
                }
                let mut options = ptr::null_mut();
                // MP3 frames must not borrow bits from frames of the part before.
                if p.codec_id == ff::ffi::AVCodecID::AV_CODEC_ID_MP3 {
                    ff::ffi::av_dict_set(&mut options, c"reservoir".as_ptr(), c"0".as_ptr(), 0);
                }
                let r = ff::ffi::avcodec_open2(c, codec.as_ptr(), &mut options);
                ff::ffi::av_dict_free(&mut options);
                r
            };
            if opened < 0 {
                continue;
            }
            // SAFETY: the context is open.
            let (size, layout) = unsafe {
                (
                    (*encoder.as_ptr()).frame_size,
                    (*encoder.as_ptr()).ch_layout,
                )
            };
            let samples = if size > 0 { size } else { 1024 };
            let mut frame = ff::frame::Audio::empty();
            // SAFETY: the frame is empty; its buffer is allocated for the fields set here.
            unsafe {
                let f = frame.as_mut_ptr();
                (*f).format = format as i32;
                (*f).nb_samples = samples;
                (*f).sample_rate = p.sample_rate;
                if ff::ffi::av_channel_layout_copy(&mut (*f).ch_layout, &layout) < 0
                    || ff::ffi::av_frame_get_buffer(f, 0) < 0
                {
                    return None;
                }
                ff::ffi::av_samples_set_silence(
                    (*f).extended_data,
                    0,
                    samples,
                    layout.nb_channels,
                    format,
                );
            }
            return Some(Silence {
                encoder,
                frame,
                samples: i64::from(samples),
                pts: 0,
            });
        }
        None
    }

    pub(super) fn packet(&mut self) -> Result<ff::Packet, MediaError> {
        let mut packet = ff::Packet::empty();
        loop {
            // SAFETY: the context is open and the packet and frame are valid.
            unsafe {
                let c = self.encoder.as_mut_ptr();
                let r = ff::ffi::avcodec_receive_packet(c, packet.as_mut_ptr());
                if r >= 0 {
                    ff::ffi::av_packet_free_side_data(packet.as_mut_ptr());
                    return Ok(packet);
                }
                if r != ff::ffi::AVERROR(ff::ffi::EAGAIN) {
                    return Err(MediaError::Unsupported);
                }
                (*self.frame.as_mut_ptr()).pts = self.pts;
                self.pts += self.samples;
                if ff::ffi::avcodec_send_frame(c, self.frame.as_ptr()) < 0 {
                    return Err(MediaError::Unsupported);
                }
            }
        }
    }
}

fn encoder_name(params: &CodecParameters) -> Option<String> {
    let p = raw(params);
    let id = params.id();
    let plain = p.profile == ff::ffi::AV_PROFILE_UNKNOWN;
    let name = match id {
        Id::AAC if plain || p.profile == ff::ffi::AV_PROFILE_AAC_LOW => "aac",
        Id::AC3 => "ac3",
        // Atmos has a profile of its own.
        Id::EAC3 if plain => "eac3",
        Id::FLAC => "flac",
        Id::ALAC => "alac",
        Id::MP2 => "mp2",
        Id::MP3 => "libmp3lame",
        Id::OPUS => "libopus",
        _ => {
            // SAFETY: returns a static NUL-terminated name.
            let name = unsafe { CStr::from_ptr(ff::ffi::avcodec_get_name(p.codec_id)) };
            let name = name.to_str().ok()?;
            return name.starts_with("pcm_").then(|| name.to_string());
        }
    };
    Some(name.to_string())
}

/// Whether the encoder's configuration says the same as the track's.
fn same_config(track: &CodecParameters, silence: &Silence) -> bool {
    let theirs = extradata(track);
    // SAFETY: the context is open; extradata points at extradata_size bytes.
    let ours = unsafe {
        let c = &*silence.encoder.as_ptr();
        if c.extradata.is_null() {
            &[]
        } else {
            std::slice::from_raw_parts(c.extradata, c.extradata_size.max(0) as usize)
        }
    };
    if theirs.is_empty() {
        return true;
    }
    match track.id() {
        // Object type, rate, channels and frame length.
        Id::AAC => theirs.get(..2).is_some() && theirs.get(..2) == ours.get(..2),
        // Channel count, then mapping family and table.
        Id::OPUS => theirs.get(9) == ours.get(9) && theirs.get(18..) == ours.get(18..),
        _ => true,
    }
}

/// Decodes a few silent packets with the track's decoder.
fn decodes(track: &CodecParameters, silence: &mut Silence) -> Option<()> {
    let p = raw(track);
    let framing = Framing::of(track);
    let mut decoder = ff::codec::context::Context::from_parameters(track.clone())
        .ok()?
        .decoder()
        .audio()
        .ok()?;
    // SAFETY: the context is open; only a flag is set.
    unsafe { (*decoder.as_mut_ptr()).err_recognition = ff::ffi::AV_EF_EXPLODE };
    let mut frames = 0;
    let mut frame = ff::frame::Audio::empty();
    for _ in 0..4 {
        let mut packet = silence.packet().ok()?;
        framing.apply(&mut packet);
        decoder.send_packet(&packet).ok()?;
        loop {
            match decoder.receive_frame(&mut frame) {
                Ok(()) => {}
                Err(ff::Error::Other { errno }) if errno == ff::ffi::EAGAIN => break,
                Err(_) => return None,
            }
            // SAFETY: a decoded frame.
            let f = unsafe { &*frame.as_ptr() };
            let same = f.sample_rate == p.sample_rate
                && f.ch_layout.nb_channels == p.ch_layout.nb_channels
                && (p.format < 0 || f.format == p.format);
            if !same {
                return None;
            }
            frames += 1;
        }
    }
    (frames > 0).then_some(())
}

/// The encoder whose silence decodes under these audio parameters, if any.
pub fn silence_encoder(params: &CodecParameters) -> Option<String> {
    crate::probe::init();
    if params.medium() != ff::media::Type::Audio || raw(params).sample_rate <= 0 {
        return None;
    }
    let name = encoder_name(params)?;
    let mut silence = Silence::open(&name, params)?;
    if !same_config(params, &silence) {
        return None;
    }
    decodes(params, &mut silence)?;
    Some(name)
}
