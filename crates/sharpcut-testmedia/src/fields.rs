//! Interlaced H.264 whose fields are pictures of their own, as in broadcasts. No encoder at hand
//! writes it, so the pictures of a progressive stream are relabelled: every two become the fields
//! of one frame. Coefficients are then read in the other scan order, which roughens the picture
//! but is valid, and the same for every decoder.

use std::path::{Path, PathBuf};
use std::process::Command;

use ffmpeg_next as ff;

use crate::ffmpeg_bin;

struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn bit(&mut self) -> bool {
        let bit = self.data[self.at / 8] >> (7 - self.at % 8) & 1;
        self.at += 1;
        bit == 1
    }

    fn u(&mut self, n: u32) -> u32 {
        (0..n).fold(0, |v, _| v << 1 | u32::from(self.bit()))
    }

    fn ue(&mut self) -> u32 {
        let zeros = (0..).take_while(|_| !self.bit()).count() as u32;
        (1 << zeros) - 1 + self.u(zeros)
    }
}

#[derive(Default)]
struct Out(Vec<bool>);

impl Out {
    fn u(&mut self, value: u32, n: u32) {
        self.0.extend((0..n).rev().map(|i| value >> i & 1 == 1));
    }

    fn ue(&mut self, value: u32) {
        let n = (value + 1).ilog2();
        self.u(0, n);
        self.u(value + 1, n + 1);
    }

    /// The rest of `from`, stop bit included.
    fn finish(mut self, mut from: Bits) -> Vec<u8> {
        let last = from.data.iter().rposition(|b| *b != 0).unwrap();
        let end = last * 8 + 8 - from.data[last].trailing_zeros() as usize;
        while from.at < end {
            let bit = from.bit();
            self.0.push(bit);
        }
        self.0
            .chunks(8)
            .map(|c| (0..8).fold(0, |v, i| v << 1 | u8::from(c.get(i) == Some(&true))))
            .collect()
    }
}

/// The NAL units of an Annex B stream, without emulation prevention.
fn nals(stream: &[u8]) -> Vec<Vec<u8>> {
    let mut starts = Vec::new();
    for i in 0..stream.len().saturating_sub(3) {
        if stream[i..i + 3] == [0, 0, 1] {
            starts.push(i + 3);
        }
    }
    let ends = starts.iter().skip(1).map(|s| s - 3).chain([stream.len()]);
    starts
        .iter()
        .zip(ends)
        .map(|(&start, end)| {
            let mut out: Vec<u8> = Vec::new();
            let mut zeros = 0;
            for &b in &stream[start..end] {
                if zeros >= 2 && b == 3 {
                    zeros = 0;
                    continue;
                }
                zeros = if b == 0 { zeros + 1 } else { 0 };
                out.push(b);
            }
            out
        })
        .collect()
}

fn write_nal(to: &mut Vec<u8>, nal: &[u8]) {
    to.extend([0, 0, 0, 1]);
    let mut zeros = 0;
    for &b in nal {
        if zeros >= 2 && b <= 3 {
            to.push(3);
            zeros = 0;
        }
        to.push(b);
        zeros = if b == 0 { zeros + 1 } else { 0 };
    }
}

/// Two seconds of 640x384 at 25 frames per second in MPEG-TS, one field per packet. Every frame
/// can be decoded alone: its first field is an IDR picture, its second one is not.
pub fn field_clip(dst: &Path) -> PathBuf {
    let raw = dst.with_extension("h264");
    let status = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg("testsrc2=size=640x192:rate=50:duration=2")
        .args([
            "-pix_fmt",
            "yuv420p",
            "-c:v",
            "libx264",
            "-profile:v",
            "main",
        ])
        .args([
            "-x264-params",
            "cabac=0:keyint=1:slices=1:threads=1:bframes=0",
        ])
        .args(["-bsf:v", "filter_units=remove_types=6"])
        .arg(&raw)
        .status()
        .unwrap();
    assert!(status.success());
    let stream = std::fs::read(&raw).unwrap();
    std::fs::remove_file(&raw).unwrap();

    let (mut frame_num_bits, mut poc_bits) = (0, 0);
    let mut fields: Vec<Vec<u8>> = Vec::new();
    let mut sets = Vec::new();
    for nal in nals(&stream) {
        let (head, kind) = (nal[0], nal[0] & 31);
        let mut from = Bits { data: &nal, at: 8 };
        let mut out = Out::default();
        match kind {
            7 => {
                sets.clear();
                out.u(head.into(), 8);
                // Baseline has no fields.
                assert_eq!(from.u(8), 66);
                from.u(8);
                out.u(77 << 8, 16);
                out.u(from.u(8), 8);
                out.ue(from.ue());
                let frame_num = from.ue();
                out.ue(frame_num);
                frame_num_bits = frame_num + 4;
                let poc_type = from.ue();
                out.ue(poc_type);
                assert_ne!(poc_type, 1);
                if poc_type == 0 {
                    let poc = from.ue();
                    out.ue(poc);
                    poc_bits = poc + 4;
                }
                out.ue(from.ue()); // max_num_ref_frames
                out.u(from.u(1), 1);
                out.ue(from.ue()); // width
                out.ue(from.ue()); // height, now of a field
                assert!(from.bit(), "progressive");
                from.bit();
                out.u(0b001, 3); // fields allowed, not per macroblock, direct_8x8_inference
                write_nal(&mut sets, &out.finish(from));
            }
            8 => write_nal(&mut sets, &nal),
            5 => {
                let second = fields.len() % 2 == 1;
                // The second field is a reference picture, but no IDR.
                out.u(
                    if second {
                        u32::from(head) & !31 | 1
                    } else {
                        head.into()
                    },
                    8,
                );
                for _ in 0..3 {
                    out.ue(from.ue()); // first macroblock, slice type, PPS
                }
                out.u(from.u(frame_num_bits), frame_num_bits);
                out.u(if second { 0b11 } else { 0b10 }, 2); // a field, and which
                let id = from.ue();
                if !second {
                    out.ue(id);
                }
                if poc_bits > 0 {
                    from.u(poc_bits);
                    out.u(second.into(), poc_bits);
                }
                let marking = from.u(2);
                if second {
                    out.u(0, 1);
                } else {
                    out.u(marking, 2);
                }
                let mut packet = if second { Vec::new() } else { sets.clone() };
                write_nal(&mut packet, &out.finish(from));
                fields.push(packet);
            }
            _ => {}
        }
    }

    ff::init().unwrap();
    let mut file = ff::format::output(dst).unwrap();
    let mut track = file
        .add_stream(ff::encoder::find(ff::codec::Id::None))
        .unwrap();
    // SAFETY: the parameters belong to the new stream.
    unsafe {
        let p = &mut *(*track.as_mut_ptr()).codecpar;
        p.codec_type = ff::ffi::AVMediaType::AVMEDIA_TYPE_VIDEO;
        p.codec_id = ff::ffi::AVCodecID::AV_CODEC_ID_H264;
        (p.width, p.height) = (640, 384);
    }
    track.set_time_base((1, 50));
    file.write_header().unwrap();
    let to = file.stream(0).unwrap().time_base();
    for (i, field) in fields.iter().enumerate() {
        let mut packet = ff::Packet::copy(field);
        packet.set_stream(0);
        packet.set_pts(Some(i as i64));
        packet.set_dts(Some(i as i64));
        if i % 2 == 0 {
            packet.set_flags(ff::packet::Flags::KEY);
        }
        packet.rescale_ts((1, 50), to);
        packet.write_interleaved(&mut file).unwrap();
    }
    file.write_trailer().unwrap();
    dst.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_field_clip_has_two_packets_and_one_whole_picture_per_frame() {
        let dir = tempfile::tempdir().unwrap();
        let clip = field_clip(&dir.path().join("fields.ts"));
        let mut input = ff::format::input(&clip).unwrap();
        let parameters = input.streams().next().unwrap().parameters();
        let mut decoder = ff::codec::context::Context::from_parameters(parameters)
            .unwrap()
            .decoder()
            .video()
            .unwrap();
        let packets: Vec<_> = input.packets().map(|(_, p)| p).collect();
        assert_eq!(packets.len(), 100);
        assert!(packets.iter().step_by(2).all(|p| p.is_key()));
        let mut frame = ff::frame::Video::empty();
        let mut pictures = 0;
        for p in packets.iter().map(Some).chain([None]) {
            match p {
                Some(p) => decoder.send_packet(p).unwrap(),
                None => decoder.send_eof().unwrap(),
            }
            while decoder.receive_frame(&mut frame).is_ok() {
                assert_eq!((frame.width(), frame.height()), (640, 384));
                assert!(frame.is_interlaced());
                pictures += 1;
            }
        }
        assert_eq!(pictures, 50);
    }
}
