use std::path::Path;

use ffmpeg_next as ff;

use crate::error::MediaError;
use crate::keyframes::MAX_CONSECUTIVE_ERRORS;
use crate::probe::{Input, MediaInfo, info_from, open, rational, read_packet};
use crate::time::{Rational, Timestamp};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamKind {
    Video,
    Audio,
}

#[derive(Clone)]
pub struct Packet {
    pub stream: usize,
    pub kind: StreamKind,
    pub pts: Option<Timestamp>,
    pub dts: Option<Timestamp>,
    pub keyframe: bool,
    inner: ff::Packet,
}

impl Packet {
    /// Bytes of payload.
    pub fn size(&self) -> usize {
        self.inner.size()
    }

    pub fn into_ffmpeg(self) -> ff::Packet {
        self.inner
    }
}

#[derive(Clone, Copy, Debug)]
pub struct IndexEntry {
    pos: i64,
    timestamp: i64,
    keyframe: bool,
}

pub struct Demuxer {
    ctx: Input,
    info: MediaInfo,
    video_index: usize,
    video_tb: Rational,
    audio_index: Option<usize>,
    tbs: Vec<Rational>,
}

impl Demuxer {
    /// `audio_track` indexes `MediaInfo::audio_tracks`; `None` or a track the file
    /// lacks picks the stream flagged default, else the first audio stream.
    /// `usize::MAX` selects no audio.
    pub fn open(path: &Path, audio_track: Option<usize>) -> Result<Demuxer, MediaError> {
        let ctx = open(path)?;
        let info = info_from(&ctx)?;
        let video = info.video.as_ref().ok_or(MediaError::NoVideo)?;
        let (video_index, video_tb) = (video.index, video.time_base);
        let tbs = ctx.streams().map(|s| rational(s.time_base())).collect();
        let mut d = Demuxer {
            ctx,
            info,
            video_index,
            video_tb,
            audio_index: None,
            tbs,
        };
        if audio_track != Some(usize::MAX) {
            d.audio_index = d
                .info
                .audio_tracks
                .iter()
                .find(|t| t.default)
                .or(d.info.audio_tracks.first())
                .map(|t| t.index);
            if let Some(i) = audio_track {
                d.set_audio_track(i);
            }
        }
        Ok(d)
    }

    pub fn info(&self) -> &MediaInfo {
        &self.info
    }

    pub fn video_parameters(&self) -> ff::codec::Parameters {
        self.ctx
            .stream(self.video_index)
            .expect("video stream index is valid")
            .parameters()
    }

    /// Lets the container skip every other stream, which MP4 does without reading them.
    pub fn keep_only(&mut self, kind: StreamKind) {
        let keep = match kind {
            StreamKind::Video => Some(self.video_index),
            StreamKind::Audio => self.audio_index,
        };
        for (i, mut s) in self.ctx.streams_mut().enumerate() {
            if Some(i) != keep {
                // SAFETY: the stream belongs to the open context.
                unsafe { (*s.as_mut_ptr()).discard = ff::ffi::AVDiscard::AVDISCARD_ALL };
            }
        }
    }

    pub fn audio_time_base(&self) -> Option<Rational> {
        self.audio_index.map(|i| self.tbs[i])
    }

    pub fn audio_parameters(&self) -> Option<ff::codec::Parameters> {
        self.ctx.stream(self.audio_index?).map(|s| s.parameters())
    }

    pub fn audio_track_parameters(&self, track: usize) -> Option<(usize, ff::codec::Parameters)> {
        let t = self.info.audio_tracks.get(track)?;
        self.ctx.stream(t.index).map(|s| (t.index, s.parameters()))
    }

    /// Whether the file says which channels a track has, not only how many.
    pub fn states_channel_layout(&self, track: usize) -> bool {
        self.audio_track_parameters(track).is_some_and(|(_, p)| {
            // SAFETY: the parameters are valid.
            let order = unsafe { (*p.as_ptr()).ch_layout.order };
            order != ff::ffi::AVChannelOrder::AV_CHANNEL_ORDER_UNSPEC
        })
    }

    /// Out of range indices leave the selection unchanged.
    pub fn set_audio_track(&mut self, index: usize) {
        if let Some(t) = self.info.audio_tracks.get(index) {
            self.audio_index = Some(t.index);
        }
    }

    pub fn read(&mut self) -> Result<Option<Packet>, MediaError> {
        let mut errors = 0u32;
        loop {
            let mut packet = ff::Packet::empty();
            match read_packet(&mut packet, &mut self.ctx) {
                Ok(()) => {
                    errors = 0;
                    let stream = packet.stream();
                    let kind = if stream == self.video_index {
                        StreamKind::Video
                    } else if Some(stream) == self.audio_index {
                        StreamKind::Audio
                    } else {
                        continue;
                    };
                    let tb = self.tbs[stream];
                    return Ok(Some(Packet {
                        stream,
                        kind,
                        pts: packet.pts().map(|t| Timestamp::new(t, tb)),
                        dts: packet.dts().map(|t| Timestamp::new(t, tb)),
                        keyframe: packet.is_key(),
                        inner: packet,
                    }));
                }
                Err(ff::Error::Eof) => return Ok(None),
                Err(ff::Error::InvalidData) => {
                    errors += 1;
                    if errors >= MAX_CONSECUTIVE_ERRORS {
                        return Err(MediaError::Io);
                    }
                }
                Err(_) => return Err(MediaError::Io),
            }
        }
    }

    /// False when a seek would read the file up to the target: Matroska without
    /// Cues. Moves the read position to the start.
    pub fn has_seek_index(&mut self) -> bool {
        if !self.info.container.starts_with("matroska") {
            return true;
        }
        let Some(duration) = self.info.duration else {
            return true;
        };
        // Cues are only parsed on the first seek.
        let _ = self.seek_to_keyframe(self.info.start);
        self.covers(&self.seek_index(), duration)
    }

    fn covers(&self, index: &[IndexEntry], duration: Timestamp) -> bool {
        index.last().is_some_and(|last| {
            let last = Timestamp::new(last.timestamp, self.video_tb).to_seconds();
            last - self.info.start.to_seconds() >= duration.to_seconds() * 0.9
        })
    }

    /// Keyframe times (container) from the index alone, empty when it does not
    /// cover the file. `None` without any video packet. Moves the read position.
    pub fn indexed_keyframes(&mut self) -> Option<Vec<Timestamp>> {
        self.has_seek_index();
        let first = loop {
            let packet = self.read().ok()??;
            if packet.kind == StreamKind::Video {
                break packet.pts.or(packet.dts)?;
            }
        };
        let index = self.seek_index();
        if !self.info.duration.is_some_and(|d| self.covers(&index, d)) {
            return Some(Vec::new());
        }
        // MP4 indexes decode times; the first frame gives the shift.
        let shift = first.rescale(self.video_tb).pts - index[0].timestamp;
        Some(
            index
                .iter()
                .filter(|e| e.keyframe)
                .map(|e| Timestamp::new(e.timestamp + shift, self.video_tb))
                .collect(),
        )
    }

    /// The video keyframe positions libav knows so far.
    pub fn seek_index(&self) -> Vec<IndexEntry> {
        // SAFETY: the context is open, the stream index is valid, and each
        // returned pointer is read before anything can change the index.
        unsafe {
            let st = *(*self.ctx.as_ptr()).streams.add(self.video_index);
            (0..ff::ffi::avformat_index_get_entries_count(st))
                .filter_map(|i| {
                    let e = ff::ffi::avformat_index_get_entry(st, i).as_ref()?;
                    Some(IndexEntry {
                        pos: e.pos,
                        timestamp: e.timestamp,
                        keyframe: e.flags() & ff::ffi::AVINDEX_KEYFRAME != 0,
                    })
                })
                .collect()
        }
    }

    /// Takes entries read from another demuxer of the same file.
    pub fn add_seek_index(&mut self, entries: &[IndexEntry]) {
        // SAFETY: the context is open and the stream index is valid.
        unsafe {
            let st = *(*self.ctx.as_ptr()).streams.add(self.video_index);
            for e in entries {
                ff::ffi::av_add_index_entry(
                    st,
                    e.pos,
                    e.timestamp,
                    0,
                    0,
                    ff::ffi::AVINDEX_KEYFRAME,
                );
            }
        }
    }

    /// Bytes read so far, for progress.
    pub fn position(&self) -> u64 {
        // SAFETY: the context is open; `pb` is checked for null.
        unsafe {
            let pb = (*self.ctx.as_ptr()).pb;
            if pb.is_null() {
                return 0;
            }
            (*pb).pos.max(0) as u64
        }
    }

    /// True when the input failed, which some containers report as the end.
    pub fn io_failed(&self) -> bool {
        // SAFETY: the context is open; `pb` is checked for null.
        unsafe {
            let pb = (*self.ctx.as_ptr()).pb;
            !pb.is_null() && (*pb).error < 0 && (*pb).error != ff::ffi::AVERROR_EOF
        }
    }

    pub fn seek_to_keyframe(&mut self, target: Timestamp) -> Result<(), MediaError> {
        let ts = target.rescale(self.video_tb).pts;
        self.seek_stream(self.video_index, ts)
    }

    /// To the first audio packet. It can lie before the start, for the encoder delay, where a
    /// seek by time passes over it. An error where only a newly opened file is that far back.
    pub fn seek_to_audio_start(&mut self) -> Result<(), MediaError> {
        if self.info.container.starts_with("mpegts") {
            return self.rewind();
        }
        let first = self
            .audio_index
            .filter(|_| self.info.container.starts_with("mov"))
            .and_then(|i| {
                // SAFETY: the context is open, the stream index is valid and the entry is read
                // before anything can change the index.
                unsafe {
                    let st = *(*self.ctx.as_ptr()).streams.add(i);
                    let e = ff::ffi::avformat_index_get_entry(st, 0).as_ref()?;
                    Some((i, e.timestamp))
                }
            });
        let (stream, ts) = first.ok_or(MediaError::Seek)?;
        self.seek_stream(stream, ts)
    }

    fn seek_stream(&mut self, stream: usize, ts: i64) -> Result<(), MediaError> {
        // SAFETY: the context is open, `pb` is checked for null and the stream index is valid.
        let r = unsafe {
            // A read that failed on the network may work from here.
            let pb = (*self.ctx.as_ptr()).pb;
            if !pb.is_null() {
                (*pb).error = 0;
                (*pb).eof_reached = 0;
            }
            ff::ffi::av_seek_frame(
                self.ctx.as_mut_ptr(),
                stream as i32,
                ts,
                ff::ffi::AVSEEK_FLAG_BACKWARD,
            )
        };
        if r < 0 { Err(MediaError::Seek) } else { Ok(()) }
    }

    /// See [`first_byte`].
    pub fn rewind(&mut self) -> Result<(), MediaError> {
        first_byte(&mut self.ctx)
    }
}

/// Back to the first byte, for a stream (MPEG-TS) whose seek by time cannot reach its first
/// group of frames: it lands on a packet after it.
pub(crate) fn first_byte(ctx: &mut Input) -> Result<(), MediaError> {
    // SAFETY: the context is open, `pb` is checked for null.
    let r = unsafe {
        let pb = (*ctx.as_ptr()).pb;
        if !pb.is_null() {
            (*pb).error = 0;
            (*pb).eof_reached = 0;
        }
        ff::ffi::av_seek_frame(ctx.as_mut_ptr(), -1, 0, ff::ffi::AVSEEK_FLAG_BYTE)
    };
    if r < 0 { Err(MediaError::Seek) } else { Ok(()) }
}
