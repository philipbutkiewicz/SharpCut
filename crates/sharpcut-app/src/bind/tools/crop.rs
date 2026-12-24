//! The arithmetic of the crop rectangle, in shares of the picture as shown.

use sharpcut_engine::tools::CropShare;

/// Dragging stops at this many pixels; the fields go further.
const SMALLEST: f64 = 16.0;
/// Rows of an interlaced picture.
const LARGEST_STEP: u32 = 4;

/// What a drag holds: -1 left or top, 1 right or bottom, 0 neither. Both 0 moves the rectangle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grip {
    pub x: i32,
    pub y: i32,
}

#[derive(Clone, Copy)]
struct Span {
    from: f64,
    size: f64,
}

impl Span {
    fn new(before: f64, after: f64) -> Span {
        Span {
            from: before,
            size: (1.0 - before - after).max(0.0),
        }
    }

    fn end(self) -> f64 {
        self.from + self.size
    }

    /// From the far side, or the middle if neither side is held.
    fn resized(self, size: f64, side: i32) -> Span {
        let from = match side {
            -1 => self.end() - size,
            1 => self.from,
            _ => self.from + (self.size - size) / 2.0,
        };
        Span {
            from: from.clamp(0.0, (1.0 - size).max(0.0)),
            size,
        }
    }

    /// The largest size a drag of this side can reach.
    fn room(self, side: i32) -> f64 {
        match side {
            -1 => self.end(),
            1 => 1.0 - self.from,
            _ => 1.0,
        }
    }
}

fn share(x: Span, y: Span) -> CropShare {
    let side = |v: f64| v.clamp(0.0, 1.0);
    CropShare {
        left: side(x.from),
        right: side(1.0 - x.end()),
        top: side(y.from),
        bottom: side(1.0 - y.end()),
    }
}

/// Width by height in shares, for a shape in pixels.
fn in_shares(shape: f64, shown: (u32, u32)) -> f64 {
    shape * f64::from(shown.1) / f64::from(shown.0)
}

/// The largest rectangle of this shape, in the middle.
pub fn largest(shape: f64, shown: (u32, u32)) -> CropShare {
    let k = in_shares(shape, shown);
    let whole = Span::new(0.0, 0.0);
    share(
        whole.resized(k.min(1.0), 0),
        whole.resized((1.0 / k).min(1.0), 0),
    )
}

/// `from` dragged by (dx, dy), in shares. `shape` is width by height in pixels.
pub fn drag(
    from: CropShare,
    grip: Grip,
    (dx, dy): (f64, f64),
    shape: Option<f64>,
    shown: (u32, u32),
) -> CropShare {
    let x = Span::new(from.left, from.right);
    let y = Span::new(from.top, from.bottom);
    if (grip.x, grip.y) == (0, 0) {
        let moved = |s: Span, d: f64| Span {
            from: (s.from + d).clamp(0.0, 1.0 - s.size),
            ..s
        };
        return share(moved(x, dx), moved(y, dy));
    }
    let least = |of: u32| (SMALLEST / f64::from(of)).min(1.0);
    let (least_w, least_h) = (least(shown.0), least(shown.1));
    let w = x.size + dx * f64::from(grip.x);
    let h = y.size + dy * f64::from(grip.y);
    let Some(shape) = shape else {
        let side = |s: Span, size: f64, least: f64, side: i32| {
            if side == 0 {
                return s;
            }
            let room = s.room(side);
            s.resized(size.clamp(least.min(room), room), side)
        };
        return share(side(x, w, least_w, grip.x), side(y, h, least_h, grip.y));
    };
    let k = in_shares(shape, shown);
    let wanted = match (grip.x, grip.y) {
        (_, 0) => w,
        (0, _) => h * k,
        // The side that is further out leads.
        _ => w.max(h * k),
    };
    let room = x.room(grip.x).min(y.room(grip.y) * k);
    let w = wanted.clamp(least_w.max(least_h * k).min(room), room);
    share(x.resized(w, grip.x), y.resized(w / k, grip.y))
}

/// The ways to cut `px` more of one direction, as pixels before and after: from the held side, or
/// shared if neither is, the most even way first and at most a step from each.
fn split(held: i32, px: u32) -> Vec<(u32, u32)> {
    match held {
        -1 => vec![(px, 0)],
        1 => vec![(0, px)],
        _ => {
            let before = px.saturating_sub(LARGEST_STEP)..=px.min(LARGEST_STEP);
            let mut ways: Vec<_> = before.map(|before| (before, px - before)).collect();
            ways.sort_by_key(|&(before, after)| before.abs_diff(after));
            ways
        }
    }
}

/// The grid takes a little off each side, so a shape can miss by a step. Cuts up to two steps more
/// if that comes closer to it, see `split`. `size` is what a share leaves of the picture.
pub fn meet_shape(
    to: CropShare,
    grip: Grip,
    shape: f64,
    shown: (u32, u32),
    size: impl Fn(CropShare) -> (u32, u32),
) -> CropShare {
    let (w, h) = (f64::from(shown.0), f64::from(shown.1));
    let off = |s: &CropShare| {
        let (w, h) = size(*s);
        (f64::from(w) - f64::from(h) * shape).abs()
    };
    let mut best = (off(&to), to);
    for px in 1..=2 * LARGEST_STEP {
        // One direction at a time: the shape is what both leave.
        let across = split(grip.x, px)
            .into_iter()
            .map(|(before, after)| CropShare {
                left: to.left + f64::from(before) / w,
                right: to.right + f64::from(after) / w,
                ..to
            });
        let down = split(grip.y, px)
            .into_iter()
            .map(|(before, after)| CropShare {
                top: to.top + f64::from(before) / h,
                bottom: to.bottom + f64::from(after) / h,
                ..to
            });
        for s in across.chain(down) {
            if s.left + s.right < 1.0 && s.top + s.bottom < 1.0 && off(&s) < best.0 {
                best = (off(&s), s);
            }
        }
    }
    best.1
}

/// Shifts a moved rectangle to where it keeps its size on the codec's grid: its two sides would
/// otherwise round apart. `size` is what a share leaves of the picture. Unchanged where there is
/// no such place, as when the move changes how the file is cropped.
pub fn keep_size(
    from: CropShare,
    to: CropShare,
    shown: (u32, u32),
    size: impl Fn(CropShare) -> (u32, u32),
) -> CropShare {
    let start = size(from);
    let near = |moved: &dyn Fn(f64) -> CropShare, fits: &dyn Fn(CropShare) -> bool| {
        [0, 1, -1, 2, -2, 3, -3]
            .into_iter()
            .map(|px| moved(f64::from(px)))
            .find(|s| {
                [s.left, s.right, s.top, s.bottom]
                    .iter()
                    .all(|v| (0.0..=1.0).contains(v))
                    && fits(*s)
            })
    };
    let (w, h) = (f64::from(shown.0), f64::from(shown.1));
    let across = |px: f64| CropShare {
        left: to.left + px / w,
        right: to.right - px / w,
        ..to
    };
    let to = near(&across, &|s| size(s).0 == start.0).unwrap_or(to);
    let down = |px: f64| CropShare {
        top: to.top + px / h,
        bottom: to.bottom - px / h,
        ..to
    };
    near(&down, &|s| size(s).1 == start.1).unwrap_or(to)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HD: (u32, u32) = (1920, 1080);

    fn px(s: CropShare, shown: (u32, u32)) -> [i64; 4] {
        let of = |v: f64, n: u32| (v * f64::from(n)).round() as i64;
        [
            of(s.left, shown.0),
            of(s.right, shown.0),
            of(s.top, shown.1),
            of(s.bottom, shown.1),
        ]
    }

    fn cut([left, right, top, bottom]: [u32; 4], shown: (u32, u32)) -> CropShare {
        let of = |v: u32, n: u32| f64::from(v) / f64::from(n);
        CropShare {
            left: of(left, shown.0),
            right: of(right, shown.0),
            top: of(top, shown.1),
            bottom: of(bottom, shown.1),
        }
    }

    fn by(x: i32, y: i32, shown: (u32, u32)) -> (f64, f64) {
        (
            f64::from(x) / f64::from(shown.0),
            f64::from(y) / f64::from(shown.1),
        )
    }

    const fn grip(x: i32, y: i32) -> Grip {
        Grip { x, y }
    }

    #[test]
    fn shapes_are_as_large_as_fits_and_centred() {
        assert_eq!(px(largest(16.0 / 9.0, HD), HD), [0, 0, 0, 0]);
        assert_eq!(px(largest(4.0 / 3.0, HD), HD), [240, 240, 0, 0]);
        assert_eq!(px(largest(1.0, HD), HD), [420, 420, 0, 0]);
        let tall = (1080, 1920);
        assert_eq!(px(largest(1.0, tall), tall), [0, 0, 420, 420]);
        assert_eq!(px(largest(9.0 / 16.0, tall), tall), [0, 0, 0, 0]);
    }

    #[test]
    fn a_free_drag_moves_only_the_held_sides() {
        let from = cut([100, 200, 50, 60], HD);
        let d = by(30, -20, HD);
        let to = |x, y| px(drag(from, grip(x, y), d, None, HD), HD);
        assert_eq!(to(-1, 0), [130, 200, 50, 60]);
        assert_eq!(to(1, 0), [100, 170, 50, 60]);
        assert_eq!(to(0, -1), [100, 200, 30, 60]);
        assert_eq!(to(0, 1), [100, 200, 50, 80]);
        assert_eq!(to(-1, -1), [130, 200, 30, 60]);
        assert_eq!(to(1, 1), [100, 170, 50, 80]);
        assert_eq!(to(0, 0), [130, 170, 30, 80]);
    }

    #[test]
    fn a_drag_stays_in_the_picture_and_leaves_something() {
        let from = cut([100, 200, 50, 60], HD);
        let far = (9.0, 9.0);
        let near = (-9.0, -9.0);
        let to = |x, y, d| px(drag(from, grip(x, y), d, None, HD), HD);
        assert_eq!(to(-1, -1, near), [0, 200, 0, 60]);
        assert_eq!(to(1, 1, far), [100, 0, 50, 0]);
        assert_eq!(to(-1, -1, far), [1704, 200, 1004, 60]);
        assert_eq!(to(1, 1, near), [100, 1804, 50, 1014]);
        assert_eq!(to(0, 0, near), [0, 300, 0, 110]);
        assert_eq!(to(0, 0, far), [300, 0, 110, 0]);
    }

    #[test]
    fn a_locked_shape_is_kept_by_every_handle() {
        for shown in [HD, (1080, 1920), (1024, 576)] {
            for shape in [16.0 / 9.0, 4.0 / 3.0, 1.0, 9.0 / 16.0] {
                let from = drag(
                    largest(shape, shown),
                    grip(-1, -1),
                    (0.2, 0.2),
                    Some(shape),
                    shown,
                );
                for x in -1..=1 {
                    for y in -1..=1 {
                        for d in [(0.1, 0.05), (-0.1, 0.3), (3.0, 3.0), (-3.0, -3.0)] {
                            let s = drag(from, grip(x, y), d, Some(shape), shown);
                            for v in [s.left, s.right, s.top, s.bottom] {
                                assert!((0.0..=1.0).contains(&v), "{s:?}");
                            }
                            let w = (1.0 - s.left - s.right) * f64::from(shown.0);
                            let h = (1.0 - s.top - s.bottom) * f64::from(shown.1);
                            assert!(
                                (w / h / shape - 1.0).abs() < 1e-6,
                                "{shown:?} {shape} {s:?}"
                            );
                            assert!(w > 15.9 && h > 15.9, "{w}x{h}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_locked_corner_leaves_the_far_one_where_it_is() {
        let from = cut([420, 420, 0, 0], HD);
        let to = drag(from, grip(-1, -1), by(200, 100, HD), Some(1.0), HD);
        assert_eq!(px(to, HD), [520, 420, 100, 0]);
        let to = drag(from, grip(1, 1), by(-200, -300, HD), Some(1.0), HD);
        assert_eq!(px(to, HD), [420, 620, 0, 200]);
    }

    /// As the planner does it: each side is rounded down to the grid.
    fn on_grid(s: CropShare) -> [i64; 4] {
        let [l, r, t, b] = px(s, HD);
        [l / 2 * 2, r / 2 * 2, t / 4 * 4, b / 4 * 4]
    }

    fn size(s: CropShare) -> (u32, u32) {
        let [l, r, t, b] = on_grid(s).map(|v| v as u32);
        (HD.0 - l - r, HD.1 - t - b)
    }

    #[test]
    fn a_shape_is_met_from_both_sides_when_neither_is_held() {
        for shape in [16.0 / 9.0, 4.0 / 3.0, 1.0, 9.0 / 16.0] {
            let from = drag(
                largest(shape, HD),
                grip(-1, -1),
                (0.1, 0.1),
                Some(shape),
                HD,
            );
            for d in 1..200 {
                for g in [grip(1, 0), grip(0, 1)] {
                    let to = drag(from, g, by(-d, -d, HD), Some(shape), HD);
                    let met = meet_shape(to, g, shape, HD, size);
                    let (w, h) = size(met);
                    let off = (f64::from(w) - f64::from(h) * shape).abs();
                    assert!(off < 4.0, "{shape} {d} {g:?}: {w}x{h}");
                    let (was, now) = (on_grid(to), on_grid(met));
                    let more: [i64; 4] = std::array::from_fn(|i| now[i] - was[i]);
                    let uneven = if g.x == 0 {
                        (more[0] - more[1]).abs() > 2
                    } else {
                        (more[2] - more[3]).abs() > 4
                    };
                    assert!(!uneven, "{shape} {d} {g:?}: {more:?}");
                }
            }
        }
    }

    #[test]
    fn a_moved_rectangle_keeps_its_size_on_the_grid() {
        let from = cut([100, 200, 40, 60], HD);
        for d in -60..60 {
            let to = drag(from, grip(0, 0), by(d, d, HD), None, HD);
            let kept = keep_size(from, to, HD, size);
            assert_eq!(size(kept), (1620, 980), "{d}");
            let (at, wanted) = (px(kept, HD), px(to, HD));
            assert!((at[0] - wanted[0]).abs() <= 1, "{d}");
            assert!((at[2] - wanted[2]).abs() <= 3, "{d}");
        }
    }

    #[test]
    fn a_move_onto_another_grid_still_moves() {
        // Cutting the left re-encodes, and that makes the size even.
        let size = |s: CropShare| {
            let [l, r, ..] = px(s, HD).map(|v| v as u32);
            (HD.0 - l - r + u32::from(l > 0), HD.1)
        };
        let from = cut([0, 201, 0, 0], HD);
        let to = drag(from, grip(0, 0), by(50, 0, HD), None, HD);
        assert_eq!(keep_size(from, to, HD, size), to);
    }
}
