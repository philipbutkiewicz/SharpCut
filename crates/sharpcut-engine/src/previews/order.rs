use std::ops::Range;

pub(super) const COARSE: usize = 48;

/// Every index once, each pass halving the gaps.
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

/// The first `spread` over the whole file, then the rest, both in order of time.
pub(super) fn thumbnails(n: usize, spread: usize) -> Vec<usize> {
    let mut order = coarse_order(n);
    let (first, rest) = order.split_at_mut(spread.min(n));
    first.sort_unstable();
    rest.sort_unstable();
    order
}

pub(super) fn next(
    order: &[usize],
    spread: usize,
    view: &Range<usize>,
    missing: impl Fn(usize) -> bool,
) -> Option<usize> {
    let first = order.iter().take(spread).copied().find(|&i| missing(i));
    first
        .or_else(|| {
            order
                .iter()
                .copied()
                .find(|&i| view.contains(&i) && missing(i))
        })
        .or_else(|| order.iter().copied().find(|&i| missing(i)))
}

/// The view from `from` on, then what lies before it.
pub(super) fn next_block(
    from: usize,
    mut view: Range<usize>,
    missing: impl Fn(usize) -> bool,
) -> Option<usize> {
    let from = from.clamp(view.start, view.end.max(view.start));
    (from..view.end)
        .find(|&b| missing(b))
        .or_else(|| view.find(|&b| missing(b)))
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
    fn thumbnails_come_in_order_of_time_after_the_first_pass() {
        let sorted = |o: &[usize]| o.is_sorted();
        for n in [0, 1, 47, 48, 49, 360, 1000] {
            let o = thumbnails(n, COARSE);
            let (first, rest) = o.split_at(COARSE.min(n));
            assert!(sorted(first) && sorted(rest), "{n}");
            let mut all = o.clone();
            all.sort_unstable();
            assert_eq!(all, (0..n).collect::<Vec<_>>());
            assert_eq!(thumbnails(n, 0), all);
        }
        let first = &thumbnails(1000, COARSE)[..COARSE];
        assert!(first[0] == 0 && first[COARSE - 1] >= 960);
        assert!(first.windows(2).all(|w| w[1] - w[0] <= 32));
    }

    #[test]
    fn a_moved_view_comes_next() {
        let order = thumbnails(1000, COARSE);
        let missing = |i: usize| !order[..COARSE].contains(&i) && !(900..905).contains(&i);
        assert_eq!(next(&order, COARSE, &(900..920), missing), Some(905));
        assert_eq!(next(&order, COARSE, &(301..310), missing), Some(301));
        assert_eq!(next(&order, COARSE, &(0..0), missing), Some(1));
    }

    #[test]
    fn view_comes_before_the_rest_but_after_the_first_pass() {
        let order = thumbnails(1000, COARSE);
        let mut done = std::collections::HashSet::new();
        for k in 0..COARSE + 5 {
            let i = next(&order, COARSE, &(900..920), |i| !done.contains(&i)).unwrap();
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
        while let Some(b) = next_block(52, 50..54, |b| !done[b]) {
            done[b] = true;
            got.push(b);
        }
        assert_eq!(got, [52, 53, 50, 51]);
        assert_eq!(next_block(52, 10..12, |b| !done[b]), Some(10), "moved");
    }
}
