//! Stream copy into another container.

use std::path::Path;

use ffmpeg_next as ff;

use super::chapters::Chapter;
use super::containers::{Compat, check_stream};
use super::mux::{Muxer, OutputStreamSpec};
use super::streams::{SourceStream, probe_metadata, probe_streams};
use super::{CancelCheck, Container, StreamType};
use crate::error::MediaError;
use crate::keyframes::MAX_CONSECUTIVE_ERRORS;
use crate::probe::{Input, open, rational, read_packet};
use crate::time::{Rational, Timestamp};

const US: Rational = Rational::new(1, 1_000_000);

/// `drop` holds stream indexes. The caller owns `out` as a part file.
/// Every other stream must fit `container`, else `Unsupported`; so are a
/// rotation or pixel aspect the container would lose. The chapter track of an
/// MP4 or MOV source counts as its chapters, not as a stream.
pub fn remux(
    src: &Path,
    out: &Path,
    container: Container,
    drop: &[usize],
    progress: &dyn Fn(f32),
    cancel: CancelCheck,
) -> Result<(), MediaError> {
    if cancel() {
        return Err(MediaError::Cancelled);
    }
    let mut streams = probe_streams(src)?;
    let count = streams.len();
    let mut ctx = open(src)?;
    streams.retain(|s| !drop.contains(&s.index) && !is_chapter_track(&ctx, s));
    if streams.is_empty()
        || streams.iter().any(|s| {
            check_stream(container, s.kind, &s.params) != Compat::Ok
                || (container == Container::MpegTs && loses_picture_shape(&ctx, s))
        })
    {
        return Err(MediaError::Unsupported);
    }
    // Per source index: the kind of each stream that has packets to copy.
    let mut copied = vec![None; count];
    for s in &streams {
        if !matches!(s.kind, StreamType::AttachedPic | StreamType::Attachment) {
            copied[s.index] = Some(s.kind);
        }
    }
    let metadata = probe_metadata(src)?;
    let specs: Vec<OutputStreamSpec> = streams
        .into_iter()
        .map(|s| spec(s, container))
        .collect::<Result<_, _>>()?;

    // SAFETY: the context is open; only fields are read.
    let (start, discontinuous) = unsafe {
        let c = &*ctx.as_ptr();
        let start = if c.start_time == ff::ffi::AV_NOPTS_VALUE {
            0
        } else {
            c.start_time
        };
        (start, (*c.iformat).flags & ff::ffi::AVFMT_TS_DISCONT != 0)
    };
    let tbs: Vec<Rational> = ctx.streams().map(|s| rational(s.time_base())).collect();
    let chapters = chapters(&ctx, start);
    let mut muxer = Muxer::create_with_metadata(out, container, &specs, &chapters, &metadata)?;

    let mut clock = Clock::new(start, discontinuous, count);
    let size = io_size(&ctx);
    let mut reported = 0.0f32;
    let mut errors = 0;
    let mut packet = ff::Packet::empty();
    loop {
        if cancel() {
            return Err(MediaError::Cancelled);
        }
        match read_packet(&mut packet, &mut ctx) {
            Ok(()) => errors = 0,
            Err(ff::Error::Eof) => break,
            Err(ff::Error::InvalidData) => {
                errors += 1;
                if errors >= MAX_CONSECUTIVE_ERRORS {
                    return Err(MediaError::Io);
                }
                continue;
            }
            Err(_) => return Err(MediaError::Io),
        }
        let i = packet.stream();
        // A stream that first shows up here has no output to go to.
        if i >= count {
            if drop.contains(&i) {
                continue;
            }
            return Err(MediaError::Unsupported);
        }
        let Some(kind) = copied[i] else {
            continue;
        };
        let mut p = std::mem::replace(&mut packet, ff::Packet::empty());
        let tb = tbs[i];
        clock.rebase(&mut p, i, kind, tb);
        muxer.write(i, p, tb)?;
        if size > 0 {
            let done = (io_position(&ctx) as f64 / size as f64).min(0.999) as f32;
            if done >= reported + 0.001 {
                reported = done;
                progress(done);
            }
        }
    }
    if io_failed(&ctx) {
        return Err(MediaError::Io);
    }
    muxer.finish()?;
    progress(1.0);
    Ok(())
}

fn spec(mut s: SourceStream, container: Container) -> Result<OutputStreamSpec, MediaError> {
    // The muxer names covers `cover.jpg`; passing a named one on as a plain
    // attachment keeps its own file name.
    let named = s.metadata.iter().any(|(k, _)| k == "filename");
    if let (true, Container::Mkv, Some(data)) = (named, container, &s.attached_pic) {
        // SAFETY: `params` is an owned clone, so replacing its extradata is safe;
        // libav frees what av_mallocz returned.
        unsafe {
            let p = s.params.as_mut_ptr();
            let buf =
                ff::ffi::av_mallocz(data.len() + ff::ffi::AV_INPUT_BUFFER_PADDING_SIZE as usize)
                    as *mut u8;
            if buf.is_null() {
                return Err(MediaError::Mux);
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), buf, data.len());
            ff::ffi::av_free((*p).extradata.cast());
            (*p).extradata = buf;
            (*p).extradata_size = data.len() as i32;
            (*p).codec_type = ff::ffi::AVMediaType::AVMEDIA_TYPE_ATTACHMENT;
        }
        s.kind = StreamType::Attachment;
        s.disposition &= !ff::ffi::AV_DISPOSITION_ATTACHED_PIC;
        s.attached_pic = None;
    }
    Ok(OutputStreamSpec {
        source_index: s.index,
        kind: s.kind,
        params: s.params,
        src_tb: s.time_base,
        metadata: s.metadata,
        attached_pic: s.attached_pic,
        disposition: s.disposition,
    })
}

/// The mov demuxer shows its chapter list as a discarded text track as well,
/// which the muxer writes anew from the chapters.
fn is_chapter_track(ctx: &Input, s: &SourceStream) -> bool {
    s.kind == StreamType::Data
        && s.codec == "bin_data"
        && ctx.nb_chapters() > 0
        && ctx.format().name().contains("mov")
        && ctx.stream(s.index).is_some_and(|st| {
            // SAFETY: the stream belongs to the open context.
            unsafe { (*st.as_ptr()).discard == ff::ffi::AVDiscard::AVDISCARD_ALL }
        })
}

/// TS has no rotation, and its pixel aspect is only the one in the video bitstream.
fn loses_picture_shape(ctx: &Input, s: &SourceStream) -> bool {
    const UPRIGHT: [i32; 4] = [1 << 16, 0, 0, 1 << 16];
    if s.kind != StreamType::Video {
        return false;
    }
    let coded = ctx.stream(s.index).map_or((1, 1), |st| {
        // SAFETY: the stream belongs to the open context, as does its codecpar.
        let r = unsafe { (*(*st.as_ptr()).codecpar).sample_aspect_ratio };
        if r.num > 0 && r.den > 0 {
            (r.num, r.den)
        } else {
            (1, 1)
        }
    });
    let (num, den) = s.display.sar;
    s.display.rotation != UPRIGHT
        || i64::from(num) * i64::from(coded.1) != i64::from(den) * i64::from(coded.0)
}

/// Chapters on the output's timeline, which starts at `start` microseconds.
fn chapters(ctx: &Input, start: i64) -> Vec<Chapter> {
    ctx.chapters()
        .map(|c| {
            let tb = rational(c.time_base());
            let shift = Timestamp::new(start, US).rescale(tb).pts;
            let at = |t: i64| Timestamp::new(t.saturating_sub(shift).max(0), tb);
            Chapter {
                start: at(c.start()),
                end: at(c.end()),
                title: c.metadata().get("title").unwrap_or_default().to_string(),
            }
        })
        .collect()
}

/// Moves packets so the file starts at zero, with one shift for all streams.
/// A transport stream whose clock restarts is carried on from where it was,
/// or the muxer would squash the rest into consecutive ticks.
struct Clock {
    start: i64,
    discontinuous: bool,
    /// Microseconds added after a clock restart.
    offset: i64,
    /// Per stream: its offset, and the end of its latest packet.
    streams: Vec<(i64, Option<i64>)>,
}

impl Clock {
    fn new(start: i64, discontinuous: bool, count: usize) -> Clock {
        Clock {
            start,
            discontinuous,
            offset: 0,
            streams: vec![(0, None); count],
        }
    }

    fn rebase(&mut self, p: &mut ff::Packet, i: usize, kind: StreamType, tb: Rational) {
        let us = |t: i64| Timestamp::new(t, tb).rescale(US).pts;
        let mut offset = self.offset;
        if self.discontinuous
            && matches!(kind, StreamType::Video | StreamType::Audio)
            && let Some(at) = p.dts().map(us)
        {
            let (own, last) = &mut self.streams[i];
            if let Some(end) = *last {
                let back = |offset: i64| at + offset < end - 1_000_000;
                if back(*own) {
                    if back(self.offset) {
                        self.offset = end - at;
                    }
                    *own = self.offset;
                }
            }
            offset = *own;
            *last = Some(at + offset + us(p.duration()));
        }
        let shift = Timestamp::new(offset - self.start, US).rescale(tb).pts;
        p.set_pts(p.pts().map(|t| t.saturating_add(shift)));
        p.set_dts(p.dts().map(|t| t.saturating_add(shift)));
    }
}

fn io_size(ctx: &Input) -> i64 {
    // SAFETY: the context is open; `pb` is checked for null.
    unsafe {
        let pb = (*ctx.as_ptr()).pb;
        if pb.is_null() {
            0
        } else {
            ff::ffi::avio_size(pb)
        }
    }
}

fn io_position(ctx: &Input) -> i64 {
    // SAFETY: as above.
    unsafe {
        let pb = (*ctx.as_ptr()).pb;
        if pb.is_null() { 0 } else { (*pb).pos }
    }
}

/// A failed read that the demuxer reported as the end of the file.
fn io_failed(ctx: &Input) -> bool {
    // SAFETY: as above.
    unsafe {
        let pb = (*ctx.as_ptr()).pb;
        !pb.is_null() && (*pb).error < 0 && (*pb).error != ff::ffi::AVERROR_EOF
    }
}
