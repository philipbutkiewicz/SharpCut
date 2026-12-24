//! Whether reading a file brought all that its header and index promise.
//!
//! libav reads a file that was cut off, or that has a damaged stretch, to a clean end. What was
//! read is compared with what the file says about itself; a file that says nothing is not judged.

use ffmpeg_next as ff;

use ff::ffi;
use ff::packet::Ref as _;

use crate::probe::rational;
use crate::time::{Rational, Timestamp};

const US: Rational = Rational::new(1, 1_000_000);

/// Less than this missing is not judged. Stated and real ends of whole files differ by up to a
/// few frames (encoder delay, a last packet without a duration, rounding).
const MARGIN_US: i64 = 1_000_000;

/// More unread bytes than this between two packets are no headers or padding.
const SKIPPED_BYTES: i64 = 16 * 1024;

/// Far from the limits, so that sums of a damaged file's times do not overflow.
fn us(t: i64, tb: Rational) -> i64 {
    let us = Timestamp::new(t, tb).rescale(US).pts;
    us.clamp(-(i64::MAX / 4), i64::MAX / 4)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Video,
    Audio,
    Other,
}

#[derive(Clone, Copy)]
struct Track {
    kind: Kind,
    /// Largest decode time, in the stream's ticks.
    last: i64,
    /// Where its packets end, in microseconds.
    end: i64,
}

/// What has been read since the file was opened or [`Seen::forget`] was called.
#[derive(Default)]
pub(crate) struct Seen {
    tracks: Vec<Option<Track>>,
    /// The end of the file was reached.
    ended: bool,
    /// The position the latest packets carry, and their payload.
    at: i64,
    payload: i64,
    /// The video's end when something could not be read. Pictures from before it may still follow.
    unread: Option<i64>,
    /// Lost stretches of the video, in microseconds.
    holes: Vec<(i64, i64)>,
}

impl Seen {
    /// After a seek: what lies before is not known to be missing.
    pub(crate) fn forget(&mut self) {
        *self = Seen::default();
    }

    pub(crate) fn ended(&mut self) {
        self.ended = true;
    }

    /// The demuxer reported damage and goes on.
    pub(crate) fn damaged(&mut self) {
        self.unread = self.end_of(Kind::Video);
    }

    pub(crate) fn note(&mut self, packet: &ff::Packet, ctx: &ff::format::context::Input) {
        let Some(stream) = ctx.stream(packet.stream()) else {
            return;
        };
        let kind = kind(&stream);
        if !jumps(ctx) {
            self.position(packet);
        }
        let Some(time) = packet.dts().or(packet.pts()) else {
            return;
        };
        let tb = rational(stream.time_base());
        let shown = packet.pts().unwrap_or(time);
        let (from, to) = (
            us(shown, tb),
            us(shown.saturating_add(packet.duration().max(0)), tb),
        );
        if self.tracks.len() <= packet.stream() {
            self.tracks.resize(packet.stream() + 1, None);
        }
        let track = &mut self.tracks[packet.stream()];
        if let (Kind::Video, Some(unread), Some(t)) = (kind, self.unread, track.as_ref()) {
            if from > t.end + MARGIN_US {
                self.holes.push((t.end, from));
                self.unread = None;
            } else if t.end > unread + MARGIN_US {
                self.unread = None;
            }
        }
        match track {
            Some(t) => {
                t.last = t.last.max(time);
                t.end = t.end.max(to);
            }
            None => {
                *track = Some(Track {
                    kind,
                    last: time,
                    end: to,
                });
            }
        }
    }

    /// Demuxers skip what they cannot parse without a word, so the bytes between two packets tell.
    /// In Matroska all packets of a cluster carry its position.
    fn position(&mut self, packet: &ff::Packet) {
        // SAFETY: the packet is valid; only a field is read.
        let at = unsafe { (*packet.as_ptr()).pos };
        if at != self.at {
            if self.payload > 0 && at > self.at + self.payload + SKIPPED_BYTES {
                self.damaged();
            }
            (self.at, self.payload) = (at, 0);
        }
        self.payload += packet.size() as i64;
    }

    fn of(&self, kind: Kind) -> impl Iterator<Item = (usize, Track)> + '_ {
        self.tracks
            .iter()
            .enumerate()
            .filter_map(|(i, t)| Some((i, (*t)?)))
            .filter(move |(_, t)| t.kind == kind)
    }

    fn end_of(&self, kind: Kind) -> Option<i64> {
        self.of(kind).map(|(_, t)| t.end).max()
    }

    /// True once the video or audio is there: what follows is of no interest up to `to`.
    fn reached(&self, to: i64) -> bool {
        let streams = [self.end_of(Kind::Video), self.end_of(Kind::Audio)];
        streams.into_iter().flatten().any(|e| e + MARGIN_US >= to)
    }

    pub(crate) fn wants_more(&self, to: i64) -> bool {
        !self.ended && !self.reached(to)
    }

    /// True when part of the file, or of `range` (microseconds on the file's clock), was lost.
    pub(crate) fn short(
        &self,
        ctx: &ff::format::context::Input,
        range: Option<(i64, i64)>,
    ) -> bool {
        let (from, to) = range.unwrap_or((i64::MIN, i64::MAX));
        self.holes.iter().any(|h| h.0 < to && h.1 > from)
            || (self.ended && self.breaks_off(ctx, from, to))
    }

    /// The file was read to its end. `from` and `to` are the limits of the asked for part.
    fn breaks_off(&self, ctx: &ff::format::context::Input, from: i64, to: i64) -> bool {
        let name = ctx.format().name().to_string();
        let mov = name.starts_with("mov");
        if mov && self.index_goes_on(ctx, from, to) {
            return true;
        }
        if let Some(stated) = cut_off_end(ctx) {
            let end = self.tracks.iter().flatten().map(|t| t.end).max();
            return end.is_some_and(|end| end + MARGIN_US < stated.min(to));
        }
        let Some(stated) = stated_end(ctx) else {
            return false;
        };
        let missing = |end: i64| end + MARGIN_US < stated.min(to);
        let (video, audio) = (self.end_of(Kind::Video), self.end_of(Kind::Audio));
        if mov || name.starts_with("matroska") {
            // A subtitle may outlast both.
            let end = [video, audio, self.end_of(Kind::Other)];
            return end.into_iter().flatten().max().is_some_and(missing);
        }
        // These do not say how long the last picture lasts, only the file's length counts it.
        // Both streams breaking off together is no such picture.
        video
            .zip(audio)
            .is_some_and(|(v, a)| (v - a).abs() <= MARGIN_US && missing(v.max(a)))
    }

    /// MP4 and MOV list every sample up front, with an edit list already applied.
    fn index_goes_on(&self, ctx: &ff::format::context::Input, from: i64, to: i64) -> bool {
        ctx.streams()
            .filter(|s| kind(s) != Kind::Other)
            .any(|stream| {
                let tb = rational(stream.time_base());
                let read = self.tracks.get(stream.index()).copied().flatten();
                // SAFETY: the stream belongs to the open context and each entry is read before
                // anything can change the index.
                unsafe {
                    let st = stream.as_ptr();
                    if (*st).discard == ffi::AVDiscard::AVDISCARD_ALL {
                        return false;
                    }
                    let at = |n| {
                        let entry = ffi::avformat_index_get_entry(st.cast_mut(), n).as_ref();
                        entry.map(|e| us(e.timestamp, tb))
                    };
                    let count = ffi::avformat_index_get_entries_count(st);
                    let last = (0..count).rev().filter_map(at).find(|&t| t < to);
                    // Of a stream that lies behind the end of the file, nothing was read.
                    let end = match read {
                        Some(t) => Some(us(t.last, tb)),
                        None => at(0).map(|first| first.max(from)),
                    };
                    last.zip(end)
                        .is_some_and(|(last, end)| last > end + MARGIN_US)
                }
            })
    }
}

/// Timestamps may jump (MPEG-TS and PS), and other programs lie between the packets.
fn jumps(ctx: &ff::format::context::Input) -> bool {
    // SAFETY: the context is open, so its format is set.
    unsafe { (*(*ctx.as_ptr()).iformat).flags & ffi::AVFMT_TS_DISCONT != 0 }
}

/// The length an AVI or WMV header states when it also states more bytes than the file has. libav
/// then takes the length from what is left.
fn cut_off_end(ctx: &ff::format::context::Input) -> Option<i64> {
    let name = ctx.format().name().to_string();
    if name != "avi" && name != "asf" {
        return None;
    }
    // Not the binding's own: its type may differ between systems.
    const SEEK_SET: i32 = 0;
    let mut head = vec![0u8; 64 * 1024];
    // SAFETY: the context is open and was read to its end; `pb` is checked for null and the
    // buffer holds the bytes asked for.
    let size = unsafe {
        let pb = (*ctx.as_ptr()).pb;
        if pb.is_null() || ffi::avio_seek(pb, 0, SEEK_SET) < 0 {
            return None;
        }
        let read = ffi::avio_read(pb, head.as_mut_ptr(), head.len() as i32);
        head.truncate(read.max(0) as usize);
        ffi::avio_size(pb)
    };
    let (bytes, length) = if name == "avi" {
        avi_header(&head)?
    } else {
        asf_header(&head)?
    };
    (size > 0 && bytes > size).then_some(length)
}

fn u32_at(b: &[u8], at: usize) -> Option<i64> {
    let b = b.get(at..at + 4)?;
    Some(u32::from_le_bytes(b.try_into().ok()?).into())
}

fn u64_at(b: &[u8], at: usize) -> Option<i64> {
    let b = b.get(at..at + 8)?;
    i64::try_from(u64::from_le_bytes(b.try_into().ok()?)).ok()
}

/// Bytes of the first RIFF chunk, and frames times the frame duration.
fn avi_header(b: &[u8]) -> Option<(i64, i64)> {
    if b.get(..4)? != b"RIFF" || b.get(24..28)? != b"avih" {
        return None;
    }
    Some((
        u32_at(b, 4)? + 8,
        u32_at(b, 32)?.checked_mul(u32_at(b, 48)?)?,
    ))
}

/// Bytes of the file, and its play time without the preroll, from the File Properties object.
fn asf_header(b: &[u8]) -> Option<(i64, i64)> {
    const FILE_PROPERTIES: [u8; 16] = [
        0xa1, 0xdc, 0xab, 0x8c, 0x47, 0xa9, 0xcf, 0x11, 0x8e, 0xe4, 0x00, 0xc0, 0x0c, 0x20, 0x53,
        0x65,
    ];
    let mut at = 30;
    while b.get(at..at + 16)? != FILE_PROPERTIES {
        at = at.checked_add(usize::try_from(u64_at(b, at + 16)?).ok()?.max(24))?;
    }
    let play = u64_at(b, at + 64)? / 10;
    Some((
        u64_at(b, at + 40)?,
        play - u64_at(b, at + 80)?.checked_mul(1000)?,
    ))
}

fn kind(stream: &ff::Stream) -> Kind {
    let cover = stream
        .disposition()
        .contains(ff::format::stream::Disposition::ATTACHED_PIC);
    match stream.parameters().medium() {
        ff::media::Type::Video if !cover => Kind::Video,
        ff::media::Type::Audio => Kind::Audio,
        _ => Kind::Other,
    }
}

/// Where the file says it ends, on its own clock. `None` when the length was not read from the
/// file but measured (MPEG-TS and PS) or guessed.
fn stated_end(ctx: &ff::format::context::Input) -> Option<i64> {
    // SAFETY: the context is open; only fields are read.
    let (duration, start, method) = unsafe {
        let c = &*ctx.as_ptr();
        (c.duration, c.start_time, c.duration_estimation_method)
    };
    if duration <= 0 || method != ffi::AVDurationEstimationMethod::AVFMT_DURATION_FROM_STREAM {
        return None;
    }
    // Some writers count the length from zero, some from the first packet: the earlier end.
    let start = if start == ffi::AV_NOPTS_VALUE {
        0
    } else {
        start
    };
    Some(duration + start.min(0))
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use sharpcut_testmedia::ffmpeg_bin;

    use super::*;
    use crate::probe::{open, read_packet};

    /// Runs `ffmpeg` with these words in `dir`; the last one is the output.
    fn make(dir: &Path, words: &str) -> PathBuf {
        let args: Vec<&str> = words.split_whitespace().collect();
        let done = Command::new(ffmpeg_bin())
            .args(["-v", "error", "-nostdin", "-y"])
            .args(&args)
            .current_dir(dir)
            .status()
            .unwrap();
        assert!(done.success(), "{words}");
        dir.join(args.last().unwrap())
    }

    fn short(path: &Path, range: Option<(i64, i64)>) -> bool {
        let mut ctx = open(path).unwrap_or_else(|e| panic!("{path:?}: {e:?}"));
        let mut packet = ff::Packet::empty();
        while !matches!(read_packet(&mut packet, &mut ctx), Err(ff::Error::Eof)) {}
        ctx.short(range)
    }

    const PICTURES: &str = "-f lavfi -i testsrc2=size=320x180:rate=25:duration";
    const H264: &str = "-c:v libx264 -pix_fmt yuv420p -g 25";

    /// 10 s of picture and sound.
    fn plain(dir: &Path) {
        make(
            dir,
            &format!("{PICTURES}=10 -f lavfi -i sine=duration=10 {H264} -c:a aac -ar 44100 av.mkv"),
        );
    }

    const WMV: &str = "-c:v wmv2 -c:a wmav2";
    const AVI: &str = "-c:v mpeg4 -c:a mp2";

    #[test]
    fn whole_files_are_not_called_short() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        plain(dir);
        let v = |s: u32| format!("{PICTURES}={s}");
        let a = |s: u32| format!("-f lavfi -i sine=duration={s}");
        let av = format!("{H264} -c:a aac -ar 44100");
        std::fs::write(
            dir.join("late.srt"),
            "1\n00:00:05,000 --> 00:00:19,000\nlate\n",
        )
        .unwrap();
        // Each picture lasts 4 s.
        let slides = "-f lavfi -i testsrc2=size=320x180:rate=1/4:duration=20";
        // 4 s without picture and sound, as a recorder that was paused leaves them.
        let pause = "-vf select='lt(t,4)+gte(t,8)' -af aselect='lt(t,4)+gte(t,8)' -fps_mode vfr";
        let vfr = "-vf select='not(eq(mod(n,7),3))*not(between(t,3,6))' -fps_mode vfr";
        let held = "-c copy -bsf:v setts=duration='if(eq(N,74),6*12800,DURATION)'";
        let files = [
            "-i av.mkv -c copy av.mp4".into(),
            "-i av.mkv -c copy av.mov".into(),
            "-i av.mkv -c copy av.ts".into(),
            "-i av.mkv -c copy av.m2ts".into(),
            "-i av.mkv -c copy av.flv".into(),
            format!("-i av.mkv {WMV} av.wmv"),
            format!("-i av.mkv {AVI} av.avi"),
            "-i av.mkv -c:v mpeg2video -c:a mp2 av.mpg".into(),
            "-i av.mkv -c copy -cues_to_front 1 front.mkv".into(),
            "-i av.mkv -c copy -live 1 live.mkv".into(),
            "-i av.mkv -c copy -movflags +frag_keyframe+empty_moov frag.mp4".into(),
            "-i av.mkv -c copy -movflags +frag_keyframe+default_base_moof+global_sidx dash.mp4"
                .into(),
            // Streams that end at different times.
            format!("{} {} {av} short-audio.mp4", v(10), a(4)),
            "-i short-audio.mp4 -c copy short-audio.mkv".into(),
            "-i short-audio.mp4 -c copy short-audio.flv".into(),
            format!("-i short-audio.mp4 {WMV} short-audio.wmv"),
            format!("-i short-audio.mp4 {AVI} short-audio.avi"),
            format!("{} {} {av} long-audio.mp4", v(4), a(10)),
            "-i long-audio.mp4 -c copy long-audio.mkv".into(),
            "-i long-audio.mp4 -c copy long-audio.flv".into(),
            format!("-i long-audio.mp4 {WMV} long-audio.wmv"),
            format!("-i long-audio.mp4 {AVI} long-audio.avi"),
            "-i av.mkv -i late.srt -map 0 -map 1 -c copy subtitle.mkv".into(),
            "-i av.mkv -i late.srt -map 0 -map 1 -c copy -c:s mov_text subtitle.mp4".into(),
            // Streams or files that start late.
            "-itsoffset 3 -i av.mp4 -i long-audio.mp4 -map 0:v -map 1:a -c copy late-video.mp4"
                .into(),
            "-i late-video.mp4 -c copy late-video.mkv".into(),
            "-i av.mp4 -itsoffset 3 -i long-audio.mp4 -map 0:v -map 1:a -c copy late-audio.mp4"
                .into(),
            "-i late-audio.mp4 -c copy late-audio.mkv".into(),
            "-i av.mkv -c copy -output_ts_offset 3 offset.mkv".into(),
            "-i av.mkv -c copy -output_ts_offset 3 offset.mp4".into(),
            "-i av.mkv -c copy -output_ts_offset 3 offset.flv".into(),
            // Edit lists.
            "-ss 3.3 -i av.mp4 -t 4 -c copy cut.mp4".into(),
            "-ss 3.3 -i av.mp4 -t 4 -c copy cut.mov".into(),
            "-i cut.mp4 -c copy cut.mkv".into(),
            format!("{} {H264} -timecode 01:00:00:00 timecode.mov", v(10)),
            // Variable frame rate.
            format!("{} {vfr} {H264} vfr.mkv", v(10)),
            "-i vfr.mkv -c copy vfr.mp4".into(),
            "-i vfr.mkv -c copy vfr.flv".into(),
            format!("{} {} {pause} {av} pause.mkv", v(12), a(12)),
            "-i pause.mkv -c copy pause.mp4".into(),
            "-i pause.mkv -c copy pause.flv".into(),
            "-i pause.mkv -c copy pause.ts".into(),
            format!("-i pause.mkv {WMV} pause.wmv"),
            format!("{slides} {H264} slides.mp4"),
            "-i slides.mp4 -c copy slides.mkv".into(),
            "-i slides.mp4 -c copy slides.flv".into(),
            "-i slides.mp4 -c:v wmv2 slides.wmv".into(),
            "-i slides.mp4 -c:v mpeg4 slides.avi".into(),
            // The last picture lasts 6 s.
            format!("{} {H264} -bf 0 steady.mp4", v(3)),
            format!("-i steady.mp4 {held} held.mp4"),
            "-i held.mp4 -c copy held.mkv".into(),
            "-i held.mp4 -c copy held.flv".into(),
            "-i held.mp4 -c copy held.mov".into(),
        ];
        assert!(!short(&dir.join("av.mkv"), None));
        for words in files {
            let path = make(dir, &words);
            assert!(!short(&path, None), "{words}");
        }
        // The end cut away by an edit list only, as a trim on a phone does.
        let trimmed = dir.join("trimmed.mp4");
        std::fs::copy(dir.join("av.mp4"), &trimmed).unwrap();
        let end = Timestamp::new(6_000_000, US);
        crate::export::editlist::trim_edit_list(&trimmed, 1, end).unwrap();
        assert!(!short(&trimmed, None));
    }

    #[test]
    fn cut_off_and_damaged_files_are_short() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        plain(dir);
        let fast = "-movflags +faststart";
        let files = [
            // One keyframe.
            format!("-i av.mkv -an {H264} -g 1000 long-gop.mkv"),
            "-i av.mkv -an -c copy silent.mkv".into(),
            "-i av.mkv -c copy -cues_to_front 1 front.mkv".into(),
            format!("-i av.mkv -c copy {fast} av.mp4"),
            format!("-i av.mkv -c copy {fast} av.mov"),
            "-i av.mkv -c copy av.flv".into(),
            format!("-i av.mkv {WMV} av.wmv"),
            format!("-i av.mkv {AVI} av.avi"),
        ];
        let mut paths = vec![dir.join("av.mkv")];
        paths.extend(files.iter().map(|words| make(dir, words)));
        for path in paths {
            let whole = std::fs::read(&path).unwrap();
            let n = whole.len();
            let damaged = path.with_file_name(format!(
                "damaged-{}",
                path.file_name().unwrap().to_string_lossy()
            ));
            for kept in [50, 80] {
                std::fs::write(&damaged, &whole[..n * kept / 100]).unwrap();
                assert!(short(&damaged, None), "{path:?} cut to {kept} percent");
            }
            // MP4 hands out its samples whatever is in them.
            if path.extension().is_some_and(|e| e == "mp4" || e == "mov") {
                continue;
            }
            let mut holed = whole;
            holed[n * 2 / 5..n * 3 / 5].fill(0);
            std::fs::write(&damaged, &holed).unwrap();
            assert!(short(&damaged, None), "{path:?} with a hole");
        }
    }

    #[test]
    fn sound_that_lies_behind_the_cut_is_missed() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        plain(dir);
        // The sound begins after the last picture.
        let late = "-t 3 -i av.mkv -itsoffset 6 -i av.mkv -map 0:v -map 1:a -c copy";
        let path = make(dir, &format!("{late} -movflags +faststart late.mp4"));
        assert!(!short(&path, None));
        let mut ctx = open(&path).unwrap();
        let mut packet = ff::Packet::empty();
        let cut = loop {
            read_packet(&mut packet, &mut ctx).unwrap();
            if kind(&ctx.stream(packet.stream()).unwrap()) == Kind::Audio {
                break packet.position();
            }
        };
        drop(ctx);
        let whole = std::fs::read(&path).unwrap();
        std::fs::write(&path, &whole[..cut as usize]).unwrap();
        assert!(short(&path, None));
        assert!(!short(&path, Some((0, 3_000_000))));
    }

    #[test]
    fn a_file_that_states_no_length_is_not_judged() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        plain(dir);
        for words in [
            "-i av.mkv -c copy av.ts",
            "-i av.mkv -c copy -live 1 live.mkv",
        ] {
            let path = make(dir, words);
            let whole = std::fs::read(&path).unwrap();
            std::fs::write(&path, &whole[..whole.len() / 2]).unwrap();
            assert!(!short(&path, None), "{words}");
        }
    }

    #[test]
    fn only_the_part_asked_for_counts() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        plain(dir);
        let path = dir.join("av.mkv");
        let whole = std::fs::read(&path).unwrap();
        let second = 1_000_000;

        std::fs::write(&path, &whole[..whole.len() / 2]).unwrap();
        assert!(!short(&path, Some((0, 3 * second))));
        assert!(short(&path, Some((0, 8 * second))));

        let mut holed = whole;
        let n = holed.len();
        holed[n * 2 / 5..n * 3 / 5].fill(0);
        std::fs::write(&path, &holed).unwrap();
        assert!(!short(&path, Some((0, 3 * second))));
        assert!(short(&path, Some((3 * second, 6 * second))));
        assert!(!short(&path, Some((8 * second, 10 * second))));
    }
}
