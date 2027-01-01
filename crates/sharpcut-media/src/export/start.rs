use std::collections::{BTreeMap, BTreeSet};
use std::iter::successors;

use ffmpeg_next as ff;

use super::hevc;
use super::splice::{Bits, annexb_nals, avcc_nals, extradata, prefixed_nals, unescape};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Codec {
    H264,
    Hevc,
    Mpeg2,
}

/// Kind and id.
type Key = (u8, u32);

/// A parameter set as last sent.
struct Set {
    /// Position of its packet; `None` for the file's header.
    sent: Option<usize>,
    in_file: bool,
    /// The set it builds on.
    names: Option<Key>,
}

/// Finds the keyframes a decoder can start at with the file's own header.
pub(super) struct Starts {
    codec: Codec,
    length_size: Option<usize>,
    file: BTreeMap<Key, Vec<u8>>,
    current: BTreeMap<Key, Set>,
    seen: usize,
    /// Keyframes nothing has ruled out so far, by whether their part gets the file's header.
    with_header: Vec<usize>,
    without: Vec<usize>,
    /// The MPEG-TS muxer would put a set of the file's header over a newer one.
    pub(super) header_undoes: bool,
}

fn h264_kind(nal: &[u8]) -> u8 {
    nal.first().map_or(0, |h| h & 0x1f)
}

/// The key of a parameter set and of the one it names.
fn header_keys(codec: Codec, nal: &[u8]) -> Option<(Key, Option<Key>)> {
    let (kind, size) = match codec {
        Codec::H264 => (h264_kind(nal), 1),
        Codec::Hevc => (hevc::kind(nal), 2),
        Codec::Mpeg2 => (*nal.first()?, 1),
    };
    let is_header = match codec {
        Codec::H264 => matches!(kind, 7 | 8 | 15),
        Codec::Hevc => matches!(kind, hevc::VPS..=hevc::PPS),
        Codec::Mpeg2 => kind == 0xb3,
    };
    if !is_header {
        return None;
    }
    let data = unescape(nal.get(size..)?);
    let mut b = Bits { data: &data, at: 0 };
    let id = match (codec, kind) {
        (Codec::H264, 7 | 15) => {
            b.bits(24)?;
            b.ue()
        }
        (Codec::H264, 8) | (Codec::Hevc, hevc::PPS) => b.ue(),
        (Codec::Hevc, hevc::VPS) => b.bits(4),
        (Codec::Hevc, hevc::SPS) => hevc::sps_head(&mut b).map(|h| h.0),
        (Codec::Mpeg2, _) => Some(0),
        _ => return None,
    };
    let names = match (codec, kind) {
        (Codec::H264, 8) => b.ue().map(|sps| (7, sps)),
        (Codec::Hevc, hevc::PPS) => b.ue().map(|sps| (hevc::SPS, sps)),
        (Codec::Hevc, hevc::SPS) => data.first().map(|d| (hevc::VPS, u32::from(d >> 4))),
        _ => None,
    };
    // Layers number theirs alike.
    let layer = match codec {
        Codec::H264 | Codec::Mpeg2 => 0,
        Codec::Hevc => u32::from(hevc::layer(nal)) << 16,
    };
    Some(((kind, id.unwrap_or(u32::from(u16::MAX)) | layer), names))
}

enum Uses {
    One(Key),
    /// Another layer or view.
    Any,
}

/// The parameter set a slice names.
fn slice_uses(codec: Codec, nal: &[u8]) -> Option<Uses> {
    let (size, flags, pps) = match codec {
        Codec::H264 => match h264_kind(nal) {
            1 | 2 | 5 | 19 => (1, 0, 8),
            20 | 21 => return Some(Uses::Any),
            _ => return None,
        },
        Codec::Hevc => match hevc::kind(nal) {
            0..=31 if hevc::layer(nal) > 0 => return Some(Uses::Any),
            0..=9 => (2, 1, hevc::PPS),
            16..=21 => (2, 2, hevc::PPS),
            _ => return None,
        },
        Codec::Mpeg2 => return (nal.first() == Some(&0)).then_some(Uses::One((0xb3, 0))),
    };
    let data = nal.get(size..)?;
    let data = unescape(&data[..data.len().min(15)]);
    let mut b = Bits { data: &data, at: 0 };
    b.bits(flags)?;
    if codec == Codec::H264 {
        b.ue()?;
        b.ue()?;
    }
    Some(Uses::One((pps, b.ue()?)))
}

/// Of the first field, for a picture coded as two.
fn h264_all_intra(nals: &[&[u8]]) -> bool {
    let mut slices = 0;
    for nal in nals.iter().filter(|n| matches!(h264_kind(n), 1 | 2 | 5)) {
        let data = unescape(&nal[1..nal.len().min(16)]);
        let mut b = Bits { data: &data, at: 0 };
        let (Some(first_block), Some(kind)) = (b.ue(), b.ue()) else {
            return false;
        };
        if slices > 0 && first_block == 0 {
            break;
        }
        if !matches!(kind % 5, 2 | 4) {
            return false;
        }
        slices += 1;
    }
    slices > 0
}

fn h264_recovery(nals: &[&[u8]]) -> Option<u32> {
    const RECOVERY_POINT: u32 = 6;
    let sei = nals.iter().filter(|n| h264_kind(n) == 6);
    sei.flat_map(|n| hevc::messages(&unescape(&n[1..])))
        .find(|m| m.0 == RECOVERY_POINT)
        .and_then(|(_, body)| Bits { data: &body, at: 0 }.ue())
}

fn h264_idr(nals: &[&[u8]]) -> bool {
    nals.iter().any(|n| h264_kind(n) == 5)
}

fn hevc_random_access(nals: &[&[u8]]) -> bool {
    let mut pictures = nals.iter().filter(|n| hevc::layer(n) == 0);
    let first = pictures.find(|n| hevc::kind(n) < hevc::VPS);
    first.is_some_and(|n| (16..=23).contains(&hevc::kind(n)))
}

impl Starts {
    pub(super) fn new(params: &ff::codec::Parameters) -> Option<Starts> {
        let codec = match params.id() {
            ff::codec::Id::H264 => Codec::H264,
            ff::codec::Id::HEVC => Codec::Hevc,
            ff::codec::Id::MPEG1VIDEO | ff::codec::Id::MPEG2VIDEO => Codec::Mpeg2,
            _ => return None,
        };
        // SAFETY: the pointer is valid while `params` lives.
        let header = extradata(unsafe { &*params.as_ptr() });
        let (length_size, nals) = match codec {
            Codec::H264 => avcc_nals(header),
            Codec::Hevc => hevc::extradata_nals(header),
            // Whether the file holds it cannot be told: one in the stream has to be repeated.
            Codec::Mpeg2 => (None, Vec::new()),
        };
        Some(Starts::with(codec, length_size, &nals))
    }

    fn with(codec: Codec, length_size: Option<usize>, header: &[&[u8]]) -> Starts {
        let mut starts = Starts {
            codec,
            length_size,
            file: BTreeMap::new(),
            current: BTreeMap::new(),
            seen: 0,
            with_header: Vec::new(),
            without: Vec::new(),
            header_undoes: false,
        };
        for nal in header {
            starts.receive(nal, None);
        }
        starts
    }

    /// False when it is no parameter set.
    fn receive(&mut self, nal: &[u8], sent: Option<usize>) -> bool {
        let Some((key, names)) = header_keys(self.codec, nal) else {
            return false;
        };
        // MP4 written from a TS can keep a zero of the next start code.
        let end = nal.iter().rposition(|&b| b != 0).map_or(0, |last| last + 1);
        let nal = &nal[..end];
        if sent.is_none() {
            self.file.insert(key, nal.to_vec());
        }
        let set = Set {
            sent,
            in_file: self.file.get(&key).is_some_and(|f| f == nal),
            names,
        };
        self.current.insert(key, set);
        true
    }

    /// Every packet has to pass, in order: a later picture can rule out a keyframe.
    pub(super) fn note(&mut self, packet: &[u8], key: bool) {
        let at = self.seen;
        self.seen += 1;
        let nals = match self.length_size {
            Some(size) => prefixed_nals(packet, size),
            None => annexb_nals(packet),
        };
        let mut added = key && self.length_size.is_none() && self.muxer_adds_header(&nals);
        if key && self.whole(&nals) {
            match self.length_size.is_some() || added {
                true => self.with_header.push(at),
                false => self.without.push(at),
            }
        }
        for nal in nals {
            if !self.receive(nal, Some(at))
                && let Some(uses) = slice_uses(self.codec, nal)
            {
                self.rule_out(uses);
                // It comes first in the packet, whose own sets then count again.
                if std::mem::take(&mut added) {
                    let undone = |(key, set): (&Key, &Set)| {
                        !set.in_file && set.sent != Some(at) && self.file.contains_key(key)
                    };
                    self.header_undoes |= self.current.iter().any(undone);
                }
            }
        }
    }

    pub(super) fn usable(self) -> BTreeSet<usize> {
        self.with_header.into_iter().chain(self.without).collect()
    }

    /// A set that was never sent is missing in the source too.
    fn rule_out(&mut self, uses: Uses) {
        let current = &self.current;
        let sets: Vec<&Set> = match uses {
            Uses::One(key) => successors(current.get(&key), |s| current.get(&s.names?)).collect(),
            Uses::Any => current.values().collect(),
        };
        for set in sets {
            let missed = |at: &mut usize| Some(*at) > set.sent;
            while self.without.pop_if(missed).is_some() {}
            while !set.in_file && self.with_header.pop_if(missed).is_some() {}
        }
    }

    /// Whether the keyframe shows a whole picture with nothing before it.
    fn whole(&self, nals: &[&[u8]]) -> bool {
        match self.codec {
            Codec::H264 => match h264_recovery(nals) {
                _ if h264_idr(nals) => true,
                Some(count) => count == 0,
                None => h264_all_intra(nals),
            },
            Codec::Hevc => hevc_random_access(nals),
            Codec::Mpeg2 => true,
        }
    }

    /// Before a keyframe in Annex B, by the conditions of FFmpeg's MPEG-TS muxer.
    fn muxer_adds_header(&self, nals: &[&[u8]]) -> bool {
        const AUD: u8 = 35;
        let mut kinds = nals.iter().map(|n| match self.codec {
            Codec::H264 => h264_kind(n),
            Codec::Hevc => hevc::kind(n),
            Codec::Mpeg2 => 0,
        });
        match self.codec {
            Codec::H264 => kinds.find(|k| matches!(k, 1 | 5 | 7)) == Some(5),
            Codec::Hevc => kinds
                .find(|k| matches!(*k, 0..=hevc::VPS | AUD))
                .is_some_and(|k| (16..=23).contains(&k)),
            Codec::Mpeg2 => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::hevc::Writer;
    use super::*;

    const SPS: &[u8] = &[0x67, 66, 0, 10, 0x80];
    const OTHER_SPS: &[u8] = &[0x67, 66, 0, 20, 0x80];
    /// Ids 0 and 1, both on SPS 0.
    const PPS: &[u8] = &[0x68, 0b1110_0000];
    const SECOND_PPS: &[u8] = &[0x68, 0b0101_1000];

    fn slice_with(nal: u8, first_block: u32, kind: u32, pps: u32) -> Vec<u8> {
        let mut w = Writer::default();
        w.ue(first_block);
        w.ue(kind);
        w.ue(pps);
        w.bits(0xff, 8);
        [vec![nal], w.close()].concat()
    }

    fn slice(nal: u8, first_block: u32, kind: u32) -> Vec<u8> {
        slice_with(nal, first_block, kind, 0)
    }

    fn recovery(count: u32) -> Vec<u8> {
        let mut w = Writer::default();
        w.ue(count);
        w.bits(0, 4);
        let body = w.close();
        [vec![6, 6, body.len() as u8], body, vec![0x80]].concat()
    }

    /// Positions of the usable ones among `packets`, of which the bool marks keyframes.
    fn usable(mut starts: Starts, packets: &[(bool, &[&[u8]])]) -> Vec<usize> {
        for (key, nals) in packets {
            let packet: Vec<u8> = nals
                .iter()
                .flat_map(|n| match starts.length_size {
                    Some(_) => [&(n.len() as u32).to_be_bytes()[..], n].concat(),
                    None => [&[0, 0, 0, 1][..], n].concat(),
                })
                .collect();
            starts.note(&packet, *key);
        }
        starts.usable().into_iter().collect()
    }

    fn h264(length_size: Option<usize>, header: &[&[u8]]) -> Starts {
        Starts::with(Codec::H264, length_size, header)
    }

    #[test]
    fn a_refresh_is_told_from_a_whole_picture() {
        let can = |nals: &[&[u8]]| {
            let all = [&[SPS, PPS], nals].concat();
            usable(h264(None, &[SPS, PPS]), &[(true, &all)]) == [0]
        };
        assert!(can(&[&slice(0x65, 0, 7)]));
        assert!(can(&[&recovery(0), &slice(0x41, 0, 7)]));
        assert!(!can(&[&recovery(24), &slice(0x41, 0, 5)]));
        assert!(!can(&[&recovery(24), &slice(0x41, 0, 7)]));
        // No message: the slices tell.
        assert!(can(&[&slice(0x41, 0, 7), &slice(0x41, 40, 2)]));
        assert!(!can(&[&slice(0x41, 0, 2), &slice(0x41, 40, 0)]));
        assert!(!can(&[&slice(0x41, 0, 5)]));
        // An intra field and the one predicted from it.
        assert!(can(&[&slice(0x41, 0, 7), &slice(0x41, 0, 5)]));
        assert!(!can(&[]));
    }

    #[test]
    fn a_header_the_file_does_not_have_must_come_with_the_keyframe() {
        let (idr, open, p) = (slice(0x65, 0, 7), slice(0x41, 0, 7), slice(0x41, 0, 5));
        let packets: &[(bool, &[&[u8]])] = &[
            (true, &[&idr]),
            (true, &[&open]),
            (true, &[SPS, PPS, &open]),
            (false, &[OTHER_SPS, &p]),
            (true, &[&idr]),
            (true, &[OTHER_SPS, PPS, &idr]),
            (true, &[SPS, PPS, &idr]),
            (true, &[&idr]),
        ];
        assert_eq!(usable(h264(None, &[SPS, PPS]), packets), [0, 2, 5, 6, 7]);
    }

    #[test]
    fn a_set_counts_only_where_a_picture_uses_it() {
        let idr = slice(0x65, 0, 7);
        let p = |pps| slice_with(0x41, 0, 5, pps);
        let key: (bool, &[&[u8]]) = (true, &[SPS, PPS, &idr]);
        let (first, second) = (p(0), p(1));
        let run = |length, header: &[&[u8]], rest: &[(bool, &[&[u8]])]| {
            usable(h264(length, header), &[&[key], rest].concat())
        };
        let own: (bool, &[&[u8]]) = (false, &[SECOND_PPS, &second]);
        let bare: (bool, &[&[u8]]) = (false, &[&second]);
        let plain: (bool, &[&[u8]]) = (false, &[&first]);
        for length in [None, Some(4)] {
            let both = [SPS, PPS];
            assert_eq!(run(length, &both, &[own, key, own, key]), [0, 2, 4]);
            assert_eq!(run(length, &both, &[own, key, plain, key]), [0, 2, 4]);
            // Used past the keyframes at 2 and 3, not past the one at 5.
            assert_eq!(run(length, &both, &[own, key, key, bare, key]), [0, 5]);
            // After the slice that needs it.
            let late: (bool, &[&[u8]]) = (true, &[SPS, PPS, &second, SECOND_PPS]);
            assert_eq!(run(length, &both, &[own, late]), [0]);
            // A zero left at the end of the header's own set.
            let padded = [SPS, PPS, &[SECOND_PPS, &[0]].concat()];
            if length.is_some() {
                assert_eq!(run(length, &padded, &[own, key, bare]), [0, 2]);
            }
            // Never sent: damaged in the source too.
            assert_eq!(run(length, &both, &[key, bare]), [0, 1]);
        }
        // The TS muxer adds no header to a keyframe that brings an SPS.
        let all = [SPS, PPS, SECOND_PPS];
        assert_eq!(run(None, &all, &[key, bare]), []);
        assert_eq!(run(Some(4), &all, &[key, bare]), [0, 1]);
    }

    #[test]
    fn a_header_that_undoes_a_newer_set_is_told() {
        let (idr, open) = (slice(0x65, 0, 7), slice(0x41, 0, 7));
        let undoes = |length, last: &[&[u8]]| {
            let mut starts = h264(length, &[SPS, PPS]);
            let newer: &[&[u8]] = &[OTHER_SPS, PPS, &idr];
            for nals in [newer, last] {
                let one = |n: &&[u8]| match length {
                    Some(_) => [&(n.len() as u32).to_be_bytes()[..], n].concat(),
                    None => [&[0, 0, 0, 1][..], n].concat(),
                };
                starts.note(&nals.iter().flat_map(one).collect::<Vec<_>>(), true);
            }
            starts.header_undoes
        };
        assert!(undoes(None, &[&idr]));
        assert!(undoes(None, &[PPS, &idr]));
        assert!(!undoes(None, &[SPS, PPS, &idr]));
        assert!(!undoes(None, &[&open]));
        assert!(!undoes(Some(4), &[&idr]));
        let mut same = h264(None, &[SPS, PPS]);
        same.note(&[&[0, 0, 0, 1][..], &idr].concat(), true);
        assert!(!same.header_undoes);
    }

    #[test]
    fn the_sps_a_pps_names_counts_too() {
        let (idr, p) = (slice(0x65, 0, 7), slice(0x41, 0, 5));
        let packets: &[(bool, &[&[u8]])] = &[
            (true, &[SPS, PPS, &idr]),
            (false, &[OTHER_SPS, &p]),
            (true, &[PPS, &idr]),
        ];
        assert_eq!(usable(h264(Some(4), &[SPS, PPS]), packets), [0]);
    }

    #[test]
    fn another_view_needs_every_set() {
        let (idr, view) = (slice(0x65, 0, 7), [0x74, 0, 0, 0, 0xff]);
        let packets: &[(bool, &[&[u8]])] = &[
            (true, &[SPS, PPS, SECOND_PPS, &idr]),
            (true, &[SPS, PPS, &idr]),
            (false, &[&view]),
        ];
        assert_eq!(usable(h264(Some(4), &[SPS, PPS]), packets), [0]);
    }

    #[test]
    fn an_mpeg2_keyframe_needs_a_sequence_header_once_there_was_one() {
        let starts = Starts::with(Codec::Mpeg2, None, &[]);
        let (sequence, picture) = ([0xb3, 1, 2, 3], [0, 0x40]);
        let packets: &[(bool, &[&[u8]])] = &[
            (true, &[&picture]),
            (true, &[&sequence, &picture]),
            (true, &[&picture]),
        ];
        assert_eq!(usable(starts, packets), [0, 1]);
    }

    fn hevc_nal(kind: u8, body: impl FnOnce(&mut Writer)) -> Vec<u8> {
        let mut w = Writer::default();
        body(&mut w);
        [vec![kind << 1, 1], w.close()].concat()
    }

    #[test]
    fn an_hevc_keyframe_has_to_be_a_random_access_point() {
        let can = |kind: u8| {
            let starts = Starts::with(Codec::Hevc, None, &[]);
            usable(starts, &[(true, &[&[kind << 1, 1, 0x80, 0]])]) == [0]
        };
        assert!([16, 19, 20, 21].into_iter().all(can));
        assert!(!can(1));
    }

    #[test]
    fn a_damaged_picture_is_passed_over() {
        for codec in [Codec::H264, Codec::Hevc, Codec::Mpeg2] {
            let packets: &[(bool, &[&[u8]])] = &[(true, &[&[2]]), (false, &[&[1], &[1, 0]])];
            usable(Starts::with(codec, None, &[]), packets);
        }
    }

    #[test]
    fn an_hevc_picture_needs_its_pps_sps_and_vps() {
        let vps = hevc_nal(hevc::VPS, |w| w.bits(0, 12));
        let sps = hevc_nal(hevc::SPS, |w| {
            w.bits(0, 32);
            w.bits(0, 32);
            w.bits(0, 32);
            w.bits(0, 8);
            w.ue(0);
        });
        let pps = |id| {
            hevc_nal(hevc::PPS, |w| {
                w.ue(id);
                w.ue(0);
            })
        };
        let cra = hevc_nal(21, |w| {
            w.bits(0b10, 2);
            w.ue(0);
        });
        let p = |id| {
            hevc_nal(1, |w| {
                w.bits(1, 1);
                w.ue(id);
            })
        };
        let (first, second) = (pps(0), pps(1));
        let run = |key: &[&[u8]], last: u32| {
            let whole: &[&[u8]] = &[&vps, &sps, &first, &second, &cra];
            let packets: &[(bool, &[&[u8]])] = &[(true, whole), (true, key), (false, &[&p(last)])];
            usable(Starts::with(Codec::Hevc, None, &[]), packets)
        };
        assert_eq!(run(&[&vps, &sps, &first, &cra], 0), [0, 1]);
        assert_eq!(run(&[&vps, &sps, &first, &cra], 1), [0]);
        assert_eq!(run(&[&sps, &first, &cra], 0), [0]);
        assert_eq!(run(&[&vps, &first, &cra], 0), [0]);
    }
}
