use std::path::Path;

use ffmpeg_next as ff;

use crate::fields::{Bits, Out, nals, write_nal};

/// What happens to a picture, counted in stored order.
#[derive(Clone, Copy, Default)]
pub struct SecondPps {
    /// A copy of the picture parameter set, with id 1, comes before it.
    pub sent: bool,
    /// It names that set instead of set 0.
    pub used: bool,
}

/// `src` is H.264 without CABAC in MPEG-TS, written by x264.
pub fn second_pps(src: &Path, dst: &Path, picture: impl Fn(usize) -> SecondPps) {
    ff::init().unwrap();
    let mut input = ff::format::input(src).unwrap();
    let mut out = ff::format::output(dst).unwrap();
    let mut bases = Vec::new();
    for s in input.streams() {
        let mut o = out
            .add_stream(ff::encoder::find(ff::codec::Id::None))
            .unwrap();
        o.set_parameters(s.parameters());
        // SAFETY: the parameters belong to the new stream.
        unsafe { (*(*o.as_mut_ptr()).codecpar).codec_tag = 0 };
        bases.push((s.time_base(), s.parameters().medium()));
    }
    out.write_header().unwrap();
    let to: Vec<_> = out.streams().map(|s| s.time_base()).collect();
    let mut pps = Vec::new();
    let mut at = 0;
    for (s, packet) in input.packets() {
        let (base, medium) = bases[s.index()];
        let mut copy = packet.clone();
        if medium == ff::media::Type::Video {
            let data = edit(packet.data().unwrap(), &mut pps, picture(at));
            at += 1;
            copy = ff::Packet::copy(&data);
            copy.set_flags(packet.flags());
            copy.set_pts(packet.pts());
            copy.set_dts(packet.dts());
            copy.set_duration(packet.duration());
            copy.set_stream(s.index());
        }
        copy.rescale_ts(base, to[s.index()]);
        copy.set_position(-1);
        copy.write_interleaved(&mut out).unwrap();
    }
    out.write_trailer().unwrap();
}

fn edit(data: &[u8], pps: &mut Vec<u8>, picture: SecondPps) -> Vec<u8> {
    let mut out = Vec::new();
    let mut sent = !picture.sent;
    for nal in nals(data) {
        let mut from = Bits { data: &nal, at: 8 };
        let mut to = Out::default();
        to.u(nal[0].into(), 8);
        match nal[0] & 31 {
            8 => {
                write_nal(&mut out, &nal);
                assert_eq!(from.ue(), 0);
                to.ue(1);
                *pps = to.finish(from);
            }
            1 | 5 => {
                if !sent {
                    write_nal(&mut out, pps);
                    sent = true;
                }
                to.ue(from.ue()); // first macroblock
                to.ue(from.ue()); // slice type
                assert_eq!(from.ue(), 0);
                to.ue(picture.used.into());
                write_nal(&mut out, &to.finish(from));
            }
            _ => write_nal(&mut out, &nal),
        }
    }
    out
}
