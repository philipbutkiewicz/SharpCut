use sharpcut_engine::TIMELINE_BASE;
use sharpcut_media::{Rational, Timestamp};

const MILLIS: Rational = Rational::new(1, 1000);

pub fn format_time(t: Timestamp) -> String {
    let ms = t.rescale(MILLIS).pts.max(0);
    let h = ms / 3_600_000;
    let m = (ms / 60_000) % 60;
    let s = (ms / 1000) % 60;
    format!("{h:02}:{m:02}:{s:02}.{:03}", ms % 1000)
}

fn digits(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// Fractional digits beyond microseconds are truncated, not rounded.
fn seconds_micros(s: &str) -> Option<u64> {
    let (whole, frac) = match s.split_once('.') {
        Some((w, f)) => (w, f),
        None => (s, ""),
    };
    let whole = digits(whole)?;
    let micros = if frac.is_empty() {
        if s.contains('.') {
            return None;
        }
        0
    } else {
        let f = digits(frac)?;
        let used = frac.len().min(6);
        let kept = if frac.len() > 6 {
            digits(&frac[..6])?
        } else {
            f
        };
        kept * 10u64.pow((6 - used) as u32)
    };
    whole.checked_mul(1_000_000)?.checked_add(micros)
}

pub fn parse_time(s: &str) -> Option<Timestamp> {
    let parts: Vec<&str> = s.trim().split(':').collect();
    if parts.len() > 3 {
        return None;
    }
    let (secs_part, rest) = parts.split_last()?;
    let mut micros = seconds_micros(secs_part)?;
    if !rest.is_empty() && micros >= 60 * 1_000_000 {
        return None;
    }
    let mut unit = 60u64;
    for (i, p) in rest.iter().rev().enumerate() {
        let v = digits(p)?;
        if i == 0 && rest.len() == 2 && v > 59 {
            return None;
        }
        micros = micros.checked_add(v.checked_mul(unit)?.checked_mul(1_000_000)?)?;
        unit *= 60;
    }
    Some(Timestamp::new(i64::try_from(micros).ok()?, TIMELINE_BASE))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn us(t: Timestamp) -> i64 {
        assert_eq!(t.tb.num, 1);
        assert_eq!(t.tb.den, 1_000_000);
        t.pts
    }

    #[test]
    fn formats_hh_mm_ss_mmm() {
        let t = Timestamp::new(62_040_000, TIMELINE_BASE);
        assert_eq!(format_time(t), "00:01:02.040");
    }

    #[test]
    fn format_rounds_to_nearest_ms_and_clamps_negative() {
        assert_eq!(
            format_time(Timestamp::new(1_500, TIMELINE_BASE)),
            "00:00:00.002"
        );
        assert_eq!(
            format_time(Timestamp::new(1_499, TIMELINE_BASE)),
            "00:00:00.001"
        );
        assert_eq!(
            format_time(Timestamp::new(-5, TIMELINE_BASE)),
            "00:00:00.000"
        );
        assert_eq!(
            format_time(Timestamp::new(1, Rational::new(1, 25))),
            "00:00:00.040"
        );
    }

    #[test]
    fn format_hours_may_exceed_99() {
        let t = Timestamp::new(100 * 3600, Rational::new(1, 1));
        assert_eq!(format_time(t), "100:00:00.000");
    }

    #[test]
    fn parses_accepted_forms() {
        for (s, want) in [
            ("62.04", 62_040_000),
            ("1:02.04", 62_040_000),
            ("1:02:03.5", 3_723_500_000),
            ("00:01:02.040", 62_040_000),
            ("01:02", 62_000_000),
            ("0", 0),
            ("1.123456789", 1_123_456),
        ] {
            assert_eq!(
                us(parse_time(s).unwrap_or_else(|| panic!("{s}"))),
                want,
                "{s}"
            );
        }
    }

    #[test]
    fn rejects_bad_input() {
        for s in [
            "",
            "abc",
            "-1",
            "-0:01",
            "1:99",
            "1:60",
            "1:60:00",
            "1:2:3:4",
            ":",
            "1:",
            ":30",
            "1.",
            ".",
            "1..2",
            "1.2.3",
            "99999999999999999999",
            "99999999999999:00:00",
            "1e3",
        ] {
            assert!(parse_time(s).is_none(), "{s}");
        }
    }
}
