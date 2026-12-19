//! Exact rational time: integer pts plus a time base, never f64 seconds.

use std::cmp::Ordering;
use std::hash::{Hash, Hasher};

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct Rational {
    pub num: i32,
    pub den: i32,
}

impl Rational {
    pub const fn new(num: i32, den: i32) -> Rational {
        Rational { num, den }
    }
}

/// Equality, ordering and hashing are by exact value across time bases.
///
/// Degenerate time bases never panic. A zero numerator or zero denominator is
/// treated as exactly zero seconds (equal to, and hashing with, every other
/// zero). A negative denominator is allowed and flips the sign.
#[derive(Clone, Copy, Debug)]
pub struct Timestamp {
    pub pts: i64,
    pub tb: Rational,
}

impl Timestamp {
    pub const fn new(pts: i64, tb: Rational) -> Timestamp {
        Timestamp { pts, tb }
    }

    fn canonical(self) -> (i128, i128) {
        if self.tb.num == 0 || self.tb.den == 0 {
            return (0, 1);
        }
        let mut n = self.pts as i128 * self.tb.num as i128;
        let mut d = self.tb.den as i128;
        if d < 0 {
            n = -n;
            d = -d;
        }
        let g = gcd(n.unsigned_abs(), d as u128) as i128;
        (n / g, d / g)
    }

    /// NaN gives 0; out of range values saturate; a degenerate time base gives pts 0.
    pub fn from_seconds_floor(secs: f64, tb: Rational) -> Timestamp {
        if tb.num == 0 || tb.den == 0 {
            return Timestamp::new(0, tb);
        }
        let ticks = secs * tb.den as f64 / tb.num as f64;
        Timestamp::new(ticks.floor() as i64, tb)
    }

    pub fn to_seconds(self) -> f64 {
        if self.tb.num == 0 || self.tb.den == 0 {
            return 0.0;
        }
        self.pts as f64 * self.tb.num as f64 / self.tb.den as f64
    }

    /// Converts to another time base, rounding to nearest with ties away from
    /// zero. Saturates at the i64 range. A degenerate source or target time
    /// base gives pts 0.
    pub fn rescale(self, tb: Rational) -> Timestamp {
        if tb.num == 0 || tb.den == 0 || self.tb.num == 0 || self.tb.den == 0 {
            return Timestamp::new(0, tb);
        }
        let mut n = self.pts as i128 * self.tb.num as i128 * tb.den as i128;
        let mut d = self.tb.den as i128 * tb.num as i128;
        if d < 0 {
            n = -n;
            d = -d;
        }
        let mut q = n / d;
        let r = n % d;
        if r.abs() * 2 >= d {
            q += if n < 0 { -1 } else { 1 };
        }
        let pts = q.clamp(i64::MIN as i128, i64::MAX as i128) as i64;
        Timestamp::new(pts, tb)
    }

    fn millis_trunc(self) -> i128 {
        let (n, d) = self.canonical();
        n * 1000 / d
    }

    fn format_with(self, sep: char) -> String {
        let ms = self.millis_trunc();
        let sign = if ms < 0 { "-" } else { "" };
        let ms = ms.unsigned_abs();
        let h = ms / 3_600_000;
        let m = (ms / 60_000) % 60;
        let s = (ms / 1000) % 60;
        let milli = ms % 1000;
        format!("{sign}{h:02}{sep}{m:02}{sep}{s:02}.{milli:03}")
    }

    /// Milliseconds are truncated; negative values get a leading `-`.
    pub fn display(self) -> String {
        self.format_with(':')
    }

    pub fn file_name_friendly(self) -> String {
        self.format_with('.')
    }
}

fn gcd(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a.max(1)
}

impl PartialEq for Timestamp {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Timestamp {}

impl PartialOrd for Timestamp {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Timestamp {
    fn cmp(&self, other: &Self) -> Ordering {
        let (an, ad) = self.canonical();
        let (bn, bd) = other.canonical();
        // Magnitudes stay below 2^95 and 2^31, so the products fit in i128.
        (an * bd).cmp(&(bn * ad))
    }
}

impl Hash for Timestamp {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // Reduced fractions are unique, so equal values hash equal.
        self.canonical().hash(state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    const TB90K: Rational = Rational::new(1, 90000);
    const TB1: Rational = Rational::new(1, 1);
    const TB1000: Rational = Rational::new(1, 1000);

    #[test]
    fn equal_across_time_bases() {
        let a = Timestamp::new(90000, TB90K);
        let b = Timestamp::new(1, TB1);
        assert_eq!(a, b);
        let mut set = HashSet::new();
        set.insert(a);
        assert!(set.contains(&b));
    }

    #[test]
    fn ordering_across_time_bases() {
        let a = Timestamp::new(44100, Rational::new(1, 44100));
        let b = Timestamp::new(1001, TB1000);
        assert!(a < b);
        assert!(b > a);
    }

    #[test]
    fn rescale_round_trip_is_exact_for_integer_multiples() {
        let t = Timestamp::new(3, TB1);
        let up = t.rescale(TB90K);
        assert_eq!(up.pts, 270000);
        assert_eq!(up.rescale(TB1).pts, 3);
        assert_eq!(up, t);
    }

    #[test]
    fn rescale_rounds_nearest_ties_away_from_zero() {
        assert_eq!(Timestamp::new(1, Rational::new(1, 2)).rescale(TB1).pts, 1);
        assert_eq!(Timestamp::new(-1, Rational::new(1, 2)).rescale(TB1).pts, -1);
        assert_eq!(Timestamp::new(1, Rational::new(1, 3)).rescale(TB1).pts, 0);
        assert_eq!(Timestamp::new(-2, Rational::new(1, 3)).rescale(TB1).pts, -1);
    }

    #[test]
    fn display_format() {
        let t = Timestamp::from_seconds_floor(5025.5, TB1000);
        assert_eq!(t.display(), "01:23:45.500");
    }

    #[test]
    fn display_truncates_milliseconds() {
        let t = Timestamp::new(50_259_999, Rational::new(1, 10_000));
        assert_eq!(t.display(), "01:23:45.999");
    }

    #[test]
    fn display_hours_grow() {
        let t = Timestamp::new(100 * 3600, TB1);
        assert_eq!(t.display(), "100:00:00.000");
    }

    #[test]
    fn file_name_friendly_format() {
        let t = Timestamp::from_seconds_floor(1.5, TB1000);
        assert_eq!(t.file_name_friendly(), "00.00.01.500");
    }

    #[test]
    fn negative_pts_display_has_leading_minus() {
        let t = Timestamp::new(-1500, TB1000);
        assert_eq!(t.display(), "-00:00:01.500");
        assert_eq!(t.file_name_friendly(), "-00.00.01.500");
    }

    #[test]
    fn from_seconds_floor_floors() {
        assert_eq!(Timestamp::from_seconds_floor(1.9999, TB1000).pts, 1999);
        assert_eq!(Timestamp::from_seconds_floor(-0.0001, TB1000).pts, -1);
    }

    #[test]
    fn to_seconds_converts() {
        assert_eq!(Timestamp::new(1500, TB1000).to_seconds(), 1.5);
    }

    #[test]
    fn degenerate_time_bases_do_not_panic() {
        let z = Timestamp::new(5, Rational::new(1, 0));
        let zero = Timestamp::new(0, TB1);
        assert_eq!(z, zero);
        assert!(z < Timestamp::new(1, TB1000));
        assert_eq!(z.to_seconds(), 0.0);
        assert_eq!(z.display(), "00:00:00.000");
        assert_eq!(z.rescale(TB1).pts, 0);
        assert_eq!(Timestamp::new(5, TB1).rescale(Rational::new(0, 1)).pts, 0);
        let neg = Timestamp::new(1, Rational::new(1, -2));
        assert_eq!(neg, Timestamp::new(-1, Rational::new(1, 2)));
    }

    #[test]
    fn extreme_values_do_not_overflow() {
        let a = Timestamp::new(i64::MAX, Rational::new(i32::MAX, 1));
        let b = Timestamp::new(i64::MIN, Rational::new(i32::MAX, 1));
        assert!(a > b);
        let _ = a.rescale(Rational::new(1, i32::MAX));
        let _ = a.display();
    }
}
