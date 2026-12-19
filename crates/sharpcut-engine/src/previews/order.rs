//! Which thumbnail or waveform block to make next.

use std::ops::Range;

/// Slots of the first pass, spread over the whole file.
pub(super) const COARSE: usize = 48;

/// Every index once, each pass halving the gaps of the one before.
pub(super) fn coarse_order(n: usize) -> Vec<usize> {
    let mut stride = n.next_power_of_two().max(1);
    let mut order = Vec::with_capacity(n);
    if n > 0 {
        order.push(0);
    }
    while stride > 1 {
        let half = stride / 2;
        order.extend((half..n).step_by(stride));
        stride = half;
    }
    order
}

/// The next missing index: in `order` within the first pass, then within `view`, then anywhere.
pub(super) fn next(
    order: &[usize],
    view: &Range<usize>,
    missing: impl Fn(usize) -> bool,
) -> Option<usize> {
    let first = order.iter().take(COARSE).copied().find(|&i| missing(i));
    first
        .or_else(|| {
            order
                .iter()
                .copied()
                .find(|&i| view.contains(&i) && missing(i))
        })
        .or_else(|| order.iter().copied().find(|&i| missing(i)))
}

/// Waveform blocks: those in view from `from` onward, then outward from it.
pub(super) fn next_block(
    blocks: usize,
    from: usize,
    view: &Range<usize>,
    missing: impl Fn(usize) -> bool,
) -> Option<usize> {
    let from = from.min(blocks.saturating_sub(1));
    (view.start..view.end.min(blocks))
        .filter(|&b| missing(b))
        .min_by_key(|&b| (b < from, b.abs_diff(from)))
        .or_else(|| {
            (0..blocks)
                .filter(|&b| missing(b))
                .min_by_key(|&b| (b.abs_diff(from), b < from))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coarse_order_visits_everything_once_and_spreads_first() {
        for n in [0, 1, 2, 3, 100, 1000] {
            let mut o = coarse_order(n);
            if n == 1000 {
                let head: Vec<usize> = o[..4].to_vec();
                assert_eq!(head, [0, 512, 256, 768]);
            }
            o.sort_unstable();
            assert_eq!(o, (0..n).collect::<Vec<_>>());
        }
    }

    #[test]
    fn view_comes_before_the_rest_but_after_the_first_pass() {
        let order = coarse_order(1000);
        let mut done = std::collections::HashSet::new();
        for k in 0..COARSE + 5 {
            let i = next(&order, &(900..920), |i| !done.contains(&i)).unwrap();
            if k >= COARSE {
                assert!((900..920).contains(&i), "{k}: {i}");
            }
            done.insert(i);
        }
    }

    #[test]
    fn waveform_blocks_start_where_the_user_looks() {
        let mut done = [false; 100];
        let mut got = Vec::new();
        for _ in 0..4 {
            let b = next_block(100, 51, &(50..53), |b| !done[b]).unwrap();
            done[b] = true;
            got.push(b);
        }
        assert_eq!(got, [51, 52, 50, 53]);
    }
}
