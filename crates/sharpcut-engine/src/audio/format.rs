//! Hardware formats: which one to open, and the samples written in it.

use super::BitDepth;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SampleLayout {
    I16,
    /// Three bytes per sample.
    I24Packed,
    /// 24 bits in the top of four bytes.
    I24In32,
    I32,
    F32,
}

impl SampleLayout {
    pub(crate) fn depth(self) -> BitDepth {
        match self {
            SampleLayout::I16 => BitDepth::I16,
            SampleLayout::I24Packed | SampleLayout::I24In32 => BitDepth::I24,
            SampleLayout::I32 => BitDepth::I32,
            SampleLayout::F32 => BitDepth::F32,
        }
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn bytes(self) -> usize {
        match self {
            SampleLayout::I16 => 2,
            SampleLayout::I24Packed => 3,
            SampleLayout::I24In32 | SampleLayout::I32 | SampleLayout::F32 => 4,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HwFormat {
    pub rate: u32,
    pub channels: u16,
    pub layout: SampleLayout,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Selected {
    /// Same rate, depth and channels, in the order to try the layouts.
    pub candidates: Vec<HwFormat>,
    pub rate_fell_back: bool,
    pub depth_fell_back: bool,
}

/// `current` is what the device is set to now; it stands in for anything not asked for.
pub(crate) fn select(
    formats: &[HwFormat],
    want_rate: Option<u32>,
    want_depth: Option<BitDepth>,
    current: Option<HwFormat>,
) -> Option<Selected> {
    let rate = want_rate.or(current.map(|c| c.rate)).unwrap_or(48_000);
    let depth = want_depth.or(current.map(|c| c.layout.depth()));
    let channels = current.map_or(2, |c| c.channels);
    let key = |f: &HwFormat| {
        let d = f.layout.depth();
        (
            f.rate.abs_diff(rate),
            // Nearest to the one wanted, or else the deepest.
            depth.map_or(-d.bits(), |w| (d.bits() - w.bits()).abs()),
            depth.is_some_and(|w| w != d),
            depth.is_none() && d == BitDepth::F32,
            f.channels.abs_diff(channels),
        )
    };
    let best = *formats.iter().min_by_key(|f| key(f))?;
    let mut candidates: Vec<HwFormat> = formats
        .iter()
        .copied()
        .filter(|f| {
            (f.rate, f.channels, f.layout.depth())
                == (best.rate, best.channels, best.layout.depth())
        })
        .collect();
    candidates.sort_by_key(|f| f.layout == SampleLayout::I24Packed);
    candidates.dedup();
    Some(Selected {
        candidates,
        rate_fell_back: want_rate.is_some_and(|r| r != best.rate),
        depth_fell_back: want_depth.is_some_and(|d| d != best.layout.depth()),
    })
}

#[cfg_attr(not(windows), allow(dead_code))]
/// Little-endian. `out` holds `samples.len() * layout.bytes()` bytes.
pub(crate) fn encode(samples: &[f32], layout: SampleLayout, out: &mut [u8]) {
    fn int(s: f32, bits: u32) -> i32 {
        let full = (1u64 << (bits - 1)) as f64;
        (f64::from(s) * full).round().clamp(-full, full - 1.0) as i32
    }
    for (&s, o) in samples.iter().zip(out.chunks_exact_mut(layout.bytes())) {
        match layout {
            SampleLayout::I16 => o.copy_from_slice(&(int(s, 16) as i16).to_le_bytes()),
            SampleLayout::I24Packed => o.copy_from_slice(&int(s, 24).to_le_bytes()[..3]),
            SampleLayout::I24In32 => o.copy_from_slice(&(int(s, 24) << 8).to_le_bytes()),
            SampleLayout::I32 => o.copy_from_slice(&int(s, 32).to_le_bytes()),
            SampleLayout::F32 => o.copy_from_slice(&s.to_le_bytes()),
        }
    }
}

/// TPDF dither to 16 bits, applied in f32 so that the later conversion is exact.
pub(crate) struct Dither {
    state: u32,
}

impl Dither {
    pub(crate) fn new() -> Dither {
        Dither { state: 0x9e37_79b9 }
    }

    /// Digital silence (mute, pause) is left alone.
    pub(crate) fn dither_16(&mut self, samples: &mut [f32]) {
        for s in samples.iter_mut().filter(|s| **s != 0.0) {
            let noise = self.uniform() - self.uniform();
            *s = (*s * 32768.0 + noise).round().clamp(-32768.0, 32767.0) / 32768.0;
        }
    }

    fn uniform(&mut self) -> f32 {
        self.state ^= self.state << 13;
        self.state ^= self.state >> 17;
        self.state ^= self.state << 5;
        (self.state >> 8) as f32 / (1u32 << 24) as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use SampleLayout::*;

    fn f(rate: u32, layout: SampleLayout, channels: u16) -> HwFormat {
        HwFormat {
            rate,
            channels,
            layout,
        }
    }

    fn formats() -> Vec<HwFormat> {
        vec![
            f(44_100, I16, 2),
            f(48_000, I16, 2),
            f(48_000, I24Packed, 2),
            f(48_000, I24In32, 2),
            f(96_000, I24Packed, 2),
            f(48_000, I16, 8),
        ]
    }

    fn pick(rate: Option<u32>, depth: Option<BitDepth>, current: Option<HwFormat>) -> Selected {
        select(&formats(), rate, depth, current).unwrap()
    }

    #[test]
    fn an_exact_request_is_met_without_fallback() {
        let s = pick(Some(96_000), Some(BitDepth::I24), None);
        assert_eq!(s.candidates, [f(96_000, I24Packed, 2)]);
        assert!(!s.rate_fell_back && !s.depth_fell_back);
    }

    #[test]
    fn both_24_bit_layouts_are_candidates_padded_first() {
        let s = pick(Some(48_000), Some(BitDepth::I24), None);
        assert_eq!(
            s.candidates,
            [f(48_000, I24In32, 2), f(48_000, I24Packed, 2)]
        );
    }

    #[test]
    fn nothing_asked_keeps_the_current_format() {
        let s = pick(None, None, Some(f(48_000, I16, 2)));
        assert_eq!(s.candidates, [f(48_000, I16, 2)]);
        assert!(!s.rate_fell_back && !s.depth_fell_back);
    }

    #[test]
    fn current_channels_win() {
        let s = pick(Some(48_000), Some(BitDepth::I16), Some(f(48_000, I16, 8)));
        assert_eq!(s.candidates, [f(48_000, I16, 8)]);
    }

    #[test]
    fn without_a_current_format_the_highest_depth_and_48k_stereo_are_used() {
        let s = pick(None, None, None);
        assert_eq!(s.candidates[0], f(48_000, I24In32, 2));
    }

    #[test]
    fn an_unsupported_combination_keeps_the_rate_and_reports_the_depth() {
        let s = pick(Some(44_100), Some(BitDepth::I24), None);
        assert_eq!(s.candidates, [f(44_100, I16, 2)]);
        assert!(!s.rate_fell_back && s.depth_fell_back);
    }

    #[test]
    fn an_unsupported_rate_takes_the_nearest() {
        let s = pick(Some(192_000), Some(BitDepth::I24), None);
        assert_eq!(s.candidates, [f(96_000, I24Packed, 2)]);
        assert!(s.rate_fell_back && !s.depth_fell_back);
    }

    #[test]
    fn no_formats_selects_nothing() {
        assert_eq!(select(&[], Some(48_000), None, None), None);
    }

    fn bytes(layout: SampleLayout, samples: &[f32]) -> Vec<u8> {
        let mut out = vec![0u8; samples.len() * layout.bytes()];
        encode(samples, layout, &mut out);
        out
    }

    #[test]
    fn integers_are_little_endian_and_clip_at_full_scale() {
        assert_eq!(
            bytes(I16, &[0.5, 1.0, -1.0, 2.0]),
            [0, 0x40, 0xff, 0x7f, 0, 0x80, 0xff, 0x7f]
        );
        assert_eq!(
            bytes(I24Packed, &[0.5, -1.0, 1.0]),
            [0, 0, 0x40, 0, 0, 0x80, 0xff, 0xff, 0x7f]
        );
        assert_eq!(
            bytes(I24In32, &[0.5, -1.0, 1.0]),
            [0, 0, 0, 0x40, 0, 0, 0, 0x80, 0, 0xff, 0xff, 0x7f]
        );
        assert_eq!(
            bytes(I32, &[0.5, -1.0, 1.0]),
            [0, 0, 0, 0x40, 0, 0, 0, 0x80, 0xff, 0xff, 0xff, 0x7f]
        );
        assert_eq!(bytes(F32, &[0.25]), 0.25f32.to_le_bytes());
    }

    #[test]
    fn layouts_report_depth_and_size() {
        let got: Vec<_> = [I16, I24Packed, I24In32, I32, F32]
            .map(|l| (l.depth(), l.bytes()))
            .into();
        assert_eq!(
            got,
            [
                (BitDepth::I16, 2),
                (BitDepth::I24, 3),
                (BitDepth::I24, 4),
                (BitDepth::I32, 4),
                (BitDepth::F32, 4)
            ]
        );
    }

    #[test]
    fn dither_lands_on_16_bit_steps_and_averages_to_the_input() {
        let value = 100.3 / 32768.0;
        let mut samples = vec![value; 100_000];
        Dither::new().dither_16(&mut samples);
        assert!(samples.iter().all(|s| (s * 32768.0).fract() == 0.0));
        assert!(samples.iter().all(|s| (s * 32768.0 - 100.3).abs() <= 1.5));
        let mean = samples.iter().map(|&s| f64::from(s)).sum::<f64>() / 100_000.0;
        assert!((mean * 32768.0 - 100.3).abs() < 0.02, "{mean}");
    }

    #[test]
    fn dither_leaves_silence_silent_and_stays_in_range() {
        let mut samples = vec![0.0, 1.0, -1.0, 0.0];
        for _ in 0..100 {
            Dither::new().dither_16(&mut samples);
            assert_eq!((samples[0], samples[3]), (0.0, 0.0));
            assert!(samples[1] <= 32767.0 / 32768.0 && samples[2] >= -1.0);
        }
    }
}
