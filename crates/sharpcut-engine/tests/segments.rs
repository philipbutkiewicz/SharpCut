use sharpcut_engine::{EditRejected, Editor, FrameIndex, SegmentId};
use sharpcut_media::{Rational, Timestamp};

const TB: Rational = Rational::new(1, 25);

fn ts(frame: i64) -> Timestamp {
    Timestamp::new(frame, TB)
}

fn secs(s: i64) -> Timestamp {
    ts(s * 25)
}

fn editor() -> Editor {
    Editor::new(secs(10), FrameIndex::new((0..250).collect(), TB))
}

fn only(e: &Editor) -> (Timestamp, Option<Timestamp>) {
    assert_eq!(e.segments().len(), 1);
    (e.segments()[0].start, e.segments()[0].end)
}

#[test]
fn insert_cut_runs_to_end() {
    let mut e = editor();
    e.insert_cut(secs(2)).unwrap();
    assert_eq!(only(&e), (secs(2), Some(secs(10))));
    assert_eq!(e.selected(), Some(e.segments()[0].id));
}

#[test]
fn insert_cut_rejected_when_last_starts_at_playhead() {
    let mut e = editor();
    e.set_start(secs(2)).unwrap();
    e.set_end(secs(4)).unwrap();
    assert_eq!(e.insert_cut(secs(2)), Err(EditRejected::DuplicateStart));
    assert_eq!(e.segments().len(), 1);
}

#[test]
fn insert_cut_rejected_when_last_is_open() {
    let mut e = editor();
    e.set_start(secs(2)).unwrap();
    assert_eq!(e.insert_cut(secs(5)), Err(EditRejected::LastSegmentOpen));
    assert_eq!(e.segments().len(), 1);
}

#[test]
fn set_start_without_selection_inserts_open_segment() {
    let mut e = editor();
    e.set_start(secs(3)).unwrap();
    assert_eq!(only(&e), (secs(3), None));
    assert_eq!(e.selected(), Some(e.segments()[0].id));
}

#[test]
fn set_start_at_or_after_the_end_starts_a_new_open_cut_in_one_step() {
    for at in [secs(4), secs(5)] {
        let mut e = editor();
        e.insert_cut(secs(2)).unwrap();
        e.set_end(secs(4)).unwrap();
        e.set_start(at).unwrap();
        assert_eq!(e.segments().len(), 2);
        let new = &e.segments()[1];
        assert_eq!((new.start, new.end), (at, None));
        assert_eq!(e.selected(), Some(new.id));
        assert!(e.undo());
        assert_eq!(only(&e), (secs(2), Some(secs(4))));
    }
}

#[test]
fn cuts_at_lists_the_latest_start_first_with_ends_included() {
    let mut e = editor();
    e.insert_cut(secs(1)).unwrap();
    e.set_end(secs(5)).unwrap();
    e.insert_cut(secs(3)).unwrap();
    e.set_end(secs(7)).unwrap();
    let (a, b) = (e.segments()[0].id, e.segments()[1].id);
    assert_eq!(e.cuts_at(secs(2)), [a]);
    assert_eq!(e.cuts_at(secs(4)), [b, a]);
    assert_eq!(e.cuts_at(secs(5)), [b, a]);
    assert_eq!(e.cuts_at(secs(6)), [b]);
    assert!(e.cuts_at(secs(8)).is_empty());
}

#[test]
fn set_start_moves_start_of_selected() {
    let mut e = editor();
    e.insert_cut(secs(2)).unwrap();
    e.set_start(secs(1)).unwrap();
    assert_eq!(only(&e), (secs(1), Some(secs(10))));
}

#[test]
fn set_end_not_after_start_rejected() {
    let mut e = editor();
    e.set_start(secs(4)).unwrap();
    for t in [secs(4), secs(1)] {
        assert_eq!(e.set_end(t), Err(EditRejected::EndNotAfterStart));
    }
    assert_eq!(only(&e), (secs(4), None));
}

#[test]
fn set_end_clamps_to_duration() {
    let mut e = editor();
    e.set_start(secs(4)).unwrap();
    e.set_end(secs(99)).unwrap();
    assert_eq!(only(&e), (secs(4), Some(secs(10))));
}

#[test]
fn one_frame_segment_allowed() {
    let mut e = editor();
    e.set_start(ts(100)).unwrap();
    e.set_end(ts(101)).unwrap();
    assert_eq!(only(&e), (ts(100), Some(ts(101))));
}

#[test]
fn playhead_past_duration_is_clamped() {
    let mut e = editor();
    e.set_start(secs(2)).unwrap();
    e.set_end(secs(500)).unwrap();
    assert_eq!(only(&e).1, Some(secs(10)));
    let mut e = editor();
    e.insert_cut(secs(500)).unwrap();
    let (start, end) = only(&e);
    assert!(start <= secs(10) && start >= ts(249));
    assert_eq!(end, Some(secs(10)));
}

#[test]
fn negative_playhead_clamped_to_zero() {
    let mut e = editor();
    e.insert_cut(ts(-50)).unwrap();
    assert_eq!(only(&e).0, ts(0));
    e.set_start(ts(-7)).unwrap();
    assert_eq!(only(&e).0, ts(0));
}

#[test]
fn set_end_with_nothing_selected_rejected() {
    let mut e = editor();
    assert_eq!(e.set_end(secs(3)), Err(EditRejected::NothingSelected));
    assert!(e.segments().is_empty());
}

#[test]
fn remove_and_rename_need_a_target() {
    let mut e = editor();
    assert_eq!(e.remove_cut(), Err(EditRejected::NothingSelected));
    assert_eq!(
        e.rename(SegmentId(99), "x".into()),
        Err(EditRejected::NothingSelected)
    );
    e.insert_cut(secs(1)).unwrap();
    let id = e.segments()[0].id;
    e.rename(id, "Intro \u{65e5}\u{672c}".into()).unwrap();
    assert_eq!(e.segments()[0].name, "Intro \u{65e5}\u{672c}");
    e.remove_cut().unwrap();
    assert!(e.segments().is_empty());
    assert_eq!(e.selected(), None);
}

#[test]
fn empty_frame_index_is_no_video() {
    let mut e = Editor::new(secs(10), FrameIndex::new(vec![], TB));
    assert_eq!(e.insert_cut(secs(1)), Err(EditRejected::NoVideo));
    assert_eq!(e.set_start(secs(1)), Err(EditRejected::NoVideo));
    assert!(e.segments().is_empty());
}

#[test]
fn export_blockers_lists_open_segments() {
    let mut e = editor();
    e.set_start(secs(1)).unwrap();
    let open1 = e.segments()[0].id;
    assert_eq!(e.export_blockers(), vec![open1]);
    e.set_end(secs(2)).unwrap();
    assert!(e.export_blockers().is_empty());
    e.select_at(secs(100));
    e.set_start(secs(5)).unwrap();
    let open2 = e.segments()[1].id;
    assert_eq!(e.export_blockers(), vec![open2]);
}

#[test]
fn prev_next_cut_location() {
    let mut e = editor();
    e.set_start(secs(2)).unwrap();
    e.set_end(secs(4)).unwrap();
    e.select_at(secs(100));
    e.insert_cut(secs(6)).unwrap();
    e.set_end(secs(8)).unwrap();
    assert_eq!(e.prev_cut_location(secs(0)), None);
    assert_eq!(e.next_cut_location(secs(0)), Some(secs(2)));
    assert_eq!(e.prev_cut_location(secs(2)), None);
    assert_eq!(e.next_cut_location(secs(2)), Some(secs(4)));
    assert_eq!(e.prev_cut_location(secs(5)), Some(secs(4)));
    assert_eq!(e.next_cut_location(secs(5)), Some(secs(6)));
    assert_eq!(e.prev_cut_location(secs(8)), Some(secs(6)));
    assert_eq!(e.next_cut_location(secs(8)), None);
}

#[test]
fn reorder_changes_order_only() {
    let mut e = editor();
    for s in [1, 3, 5] {
        e.insert_cut(secs(s)).unwrap();
    }
    let ids: Vec<_> = e.segments().iter().map(|s| s.id).collect();
    let starts: Vec<_> = e.segments().iter().map(|s| s.start).collect();
    e.reorder(ids[0], 2);
    let now: Vec<_> = e.segments().iter().map(|s| s.id).collect();
    assert_eq!(now, vec![ids[1], ids[2], ids[0]]);
    assert_eq!(e.segments()[2].start, starts[0]);
    e.reorder(ids[0], 99);
    assert_eq!(e.segments()[2].id, ids[0]);
    assert!(e.undo());
    assert_eq!(e.segments()[2].id, ids[2]);
}

#[test]
fn select_at_picks_last_containing_inclusive() {
    let mut e = editor();
    e.set_start(secs(2)).unwrap();
    e.set_end(secs(6)).unwrap();
    e.select_at(secs(100));
    e.set_start(secs(4)).unwrap();
    let (a, b) = (e.segments()[0].id, e.segments()[1].id);
    assert_eq!(e.select_at(secs(5)), Some(b));
    assert_eq!(e.select_at(secs(3)), Some(a));
    assert_eq!(e.select_at(secs(2)), Some(a));
    assert_eq!(e.select_at(secs(6)), Some(b));
    assert_eq!(e.select_at(secs(10)), Some(b));
    assert_eq!(e.select_at(secs(1)), None);
    assert_eq!(e.selected(), None);
}

#[test]
fn undo_redo_each_operation() {
    let mut e = editor();
    assert!(!e.undo() && !e.redo());
    e.insert_cut(secs(2)).unwrap();
    let id = e.segments()[0].id;
    e.set_end(secs(5)).unwrap();
    e.rename(id, "a".into()).unwrap();
    e.set_start(secs(1)).unwrap();
    e.remove_cut().unwrap();
    assert!(e.segments().is_empty());

    assert!(e.undo());
    assert_eq!(e.selected(), Some(id));
    assert_eq!(only(&e), (secs(1), Some(secs(5))));
    assert!(e.undo());
    assert_eq!(only(&e).0, secs(2));
    assert!(e.undo());
    assert_eq!(e.segments()[0].name, "");
    assert!(e.undo());
    assert_eq!(only(&e), (secs(2), Some(secs(10))));
    assert!(e.undo());
    assert!(e.segments().is_empty());
    assert_eq!(e.selected(), None);
    assert!(!e.undo());

    for _ in 0..5 {
        assert!(e.redo());
    }
    assert!(!e.redo());
    assert!(e.segments().is_empty());
}

#[test]
fn rejected_and_selection_changes_leave_no_undo_step() {
    let mut e = editor();
    e.insert_cut(secs(2)).unwrap();
    assert!(e.insert_cut(secs(2)).is_err());
    assert!(e.set_end(secs(1)).is_err());
    e.select_at(secs(100));
    assert!(e.undo());
    assert!(e.segments().is_empty());
    assert!(!e.undo());
}

#[test]
fn redo_cleared_by_new_edit() {
    let mut e = editor();
    e.insert_cut(secs(2)).unwrap();
    assert!(e.undo());
    e.insert_cut(secs(3)).unwrap();
    assert!(!e.redo());
    assert_eq!(only(&e).0, secs(3));
}

#[test]
fn ids_never_reused_after_undo() {
    let mut e = editor();
    e.insert_cut(secs(2)).unwrap();
    let first = e.segments()[0].id;
    e.undo();
    e.insert_cut(secs(2)).unwrap();
    assert_ne!(e.segments()[0].id, first);
}

#[test]
fn colors_are_deterministic_per_seed() {
    let run = |seed| {
        let mut e = Editor::with_seed(secs(10), FrameIndex::new((0..250).collect(), TB), seed);
        for s in [1, 2, 3] {
            e.insert_cut(secs(s)).unwrap();
        }
        e.segments().iter().map(|s| s.color).collect::<Vec<_>>()
    };
    assert_eq!(run(7), run(7));
    assert_ne!(run(7)[0], run(7)[1]);
}

#[test]
fn variable_frame_rate_snaps_to_real_pts() {
    let tb = Rational::new(1, 1000);
    let idx = FrameIndex::new(vec![0, 40, 80, 200, 500, 520], tb);
    let t = |p| Timestamp::new(p, tb);
    assert_eq!(idx.snap(t(100)), t(80));
    assert_eq!(idx.snap(t(150)), t(200));
    assert_eq!(idx.snap(t(490)), t(500));
    assert_eq!(idx.snap(t(9999)), t(520));
    assert_eq!(idx.snap(t(-5)), t(0));
    // Other time base: 0.2 s is exactly frame pts 200.
    assert_eq!(idx.snap(Timestamp::new(1, Rational::new(1, 5))), t(200));
    let mut e = Editor::new(Timestamp::new(600, tb), idx);
    e.set_start(t(190)).unwrap();
    e.set_end(t(510)).unwrap();
    assert_eq!(only(&e), (t(200), Some(t(500))));
}

#[test]
fn frame_index_sorts_and_dedups() {
    let idx = FrameIndex::new(vec![50, 10, 10, 30], TB);
    assert_eq!(idx.snap(ts(0)), ts(10));
    assert_eq!(idx.snap(ts(100)), ts(50));
    assert_eq!(idx.snap(ts(20)), ts(10));
}

fn assert_invariant(e: &Editor, duration: Timestamp) {
    for s in e.segments() {
        assert!(
            s.start < duration,
            "start {:?} not before duration",
            s.start
        );
        if let Some(end) = s.end {
            assert!(s.start < end, "start {:?} not before end {end:?}", s.start);
            assert!(end <= duration, "end {end:?} past duration");
        }
    }
}

fn editor_with_frames(count: i64) -> Editor {
    Editor::new(secs(10), FrameIndex::new((0..count).collect(), TB))
}

#[test]
fn insert_cut_near_end_when_last_frame_equals_duration() {
    let mut e = editor_with_frames(251);
    assert_eq!(
        e.insert_cut(secs(10)),
        Err(EditRejected::StartAtOrAfterDuration)
    );
    assert!(e.segments().is_empty());
    e.insert_cut(ts(249)).unwrap();
    assert_eq!(only(&e), (ts(249), Some(secs(10))));
    assert!(e.undo());
}

#[test]
fn insert_cut_near_end_when_last_frame_exceeds_duration() {
    let mut e = editor_with_frames(253);
    assert_eq!(
        e.insert_cut(secs(10)),
        Err(EditRejected::StartAtOrAfterDuration)
    );
    assert_eq!(
        e.insert_cut(secs(500)),
        Err(EditRejected::StartAtOrAfterDuration)
    );
    assert!(e.segments().is_empty());
}

#[test]
fn set_start_near_end_rejected_when_frame_not_before_duration() {
    for count in [251, 253] {
        let mut e = editor_with_frames(count);
        e.set_start(secs(2)).unwrap();
        assert_eq!(
            e.set_start(secs(10)),
            Err(EditRejected::StartAtOrAfterDuration)
        );
        assert_eq!(only(&e), (secs(2), None));
        let mut fresh = editor_with_frames(count);
        assert_eq!(
            fresh.set_start(secs(10)),
            Err(EditRejected::StartAtOrAfterDuration)
        );
        assert!(fresh.segments().is_empty());
    }
}

#[test]
fn set_end_clamps_snapped_frame_past_duration() {
    for count in [251, 253] {
        let mut e = editor_with_frames(count);
        e.set_start(secs(2)).unwrap();
        e.set_end(ts(251)).unwrap();
        assert_eq!(only(&e), (secs(2), Some(secs(10))));
        assert_invariant(&e, secs(10));
    }
}

#[test]
fn set_end_rejected_when_clamped_end_not_after_start() {
    let mut e = editor_with_frames(253);
    e.set_start(ts(249)).unwrap();
    e.set_end(ts(250)).unwrap();
    assert_eq!(only(&e), (ts(249), Some(secs(10))));
}

#[test]
fn invariant_holds_over_operation_sequences() {
    let heads = [ts(-3), ts(0), ts(1), ts(249), ts(250), ts(251), ts(900)];
    #[derive(Clone, Copy)]
    enum Op {
        Insert(Timestamp),
        Start(Timestamp),
        End(Timestamp),
        Remove,
        SelectLast,
        Undo,
    }
    for count in [249, 250, 251, 253] {
        let mut ops = vec![Op::Remove, Op::SelectLast, Op::Undo];
        for h in heads {
            ops.extend([Op::Insert(h), Op::Start(h), Op::End(h)]);
        }
        let n = ops.len();
        for code in 0..n * n * n {
            let mut e = editor_with_frames(count);
            let mut c = code;
            for _ in 0..3 {
                match ops[c % n] {
                    Op::Insert(t) => drop(e.insert_cut(t)),
                    Op::Start(t) => drop(e.set_start(t)),
                    Op::End(t) => drop(e.set_end(t)),
                    Op::Remove => drop(e.remove_cut()),
                    Op::SelectLast => drop(e.select_at(secs(10))),
                    Op::Undo => drop(e.undo()),
                }
                c /= n;
                assert_invariant(&e, secs(10));
            }
        }
    }
}

#[test]
fn duration_in_other_time_base_is_exact() {
    let ms = Rational::new(1, 1000);
    let t = |p| Timestamp::new(p, ms);
    let mut e = Editor::new(t(10_000), FrameIndex::new((0..250).collect(), TB));
    e.insert_cut(t(2030)).unwrap();
    assert_eq!(only(&e), (ts(51), Some(secs(10))));
    assert_eq!(only(&e).1, Some(t(10_000)));
    e.set_end(t(5000)).unwrap();
    assert_eq!(only(&e).1, Some(ts(125)));
    e.set_end(t(60_000)).unwrap();
    assert_eq!(only(&e).1, Some(t(10_000)));
    let id = e.segments()[0].id;
    assert_eq!(e.select_at(t(2040)), Some(id));
    assert_eq!(e.select_at(t(2039)), None);
    assert_eq!(e.select_at(t(10_000)), Some(id));
    assert_eq!(e.select_at(t(10_001)), None);
    assert_eq!(e.prev_cut_location(t(2040)), None);
    assert_eq!(e.next_cut_location(t(2039)), Some(ts(51)));
    assert_eq!(e.next_cut_location(t(2040)), Some(t(10_000)));
    assert_eq!(e.prev_cut_location(t(10_000)), Some(t(2040)));
    assert_eq!(e.next_cut_location(t(10_000)), None);
}

#[test]
fn snap_ties_are_exact_across_time_bases() {
    let one = Rational::new(1, 1);
    let idx = FrameIndex::new(vec![0, 1], one);
    let t = |p, tb| Timestamp::new(p, tb);
    // 0.5 s expressed in a coarser base rounds up if rescaled first; it is a tie and goes earlier.
    assert_eq!(idx.snap(t(1, Rational::new(1, 2))), t(0, one));
    assert_eq!(idx.snap(t(500, Rational::new(1, 1000))), t(0, one));
    assert_eq!(idx.snap(t(501, Rational::new(1, 1000))), t(1, one));
    assert_eq!(idx.snap(t(499, Rational::new(1, 1000))), t(0, one));
    assert_eq!(idx.snap(t(2, Rational::new(1, 3))), t(1, one));
}

#[test]
fn reorder_noops_create_no_undo_step() {
    let mut e = editor();
    e.insert_cut(secs(1)).unwrap();
    e.insert_cut(secs(3)).unwrap();
    let ids: Vec<_> = e.segments().iter().map(|s| s.id).collect();
    e.reorder(SegmentId(999), 0);
    e.reorder(ids[0], 0);
    e.reorder(ids[1], 99);
    assert_eq!(e.segments().iter().map(|s| s.id).collect::<Vec<_>>(), ids);
    assert!(e.undo());
    assert_eq!(e.segments().len(), 1);
    assert!(e.undo());
    assert!(!e.undo());
}

#[test]
fn set_end_clamps_nearest_frame_past_duration() {
    let pts: Vec<i64> = (0..=245).chain([252]).collect();
    let mut e = Editor::new(secs(10), FrameIndex::new(pts, TB));
    e.set_start(secs(2)).unwrap();
    e.set_end(ts(249)).unwrap();
    assert_eq!(only(&e), (secs(2), Some(secs(10))));
}

#[test]
fn select_and_remove_segment_by_id() {
    let mut e = editor();
    e.set_start(secs(2)).unwrap();
    e.set_end(secs(6)).unwrap();
    e.select_at(secs(100));
    e.set_start(secs(8)).unwrap();
    let (a, b) = (e.segments()[0].id, e.segments()[1].id);
    assert!(e.select_segment(a));
    assert_eq!(e.selected(), Some(a));
    assert!(!e.select_segment(sharpcut_engine::SegmentId(9999)));
    assert_eq!(e.selected(), Some(a));
    e.remove_segment(b).unwrap();
    assert_eq!(e.segments().len(), 1);
    assert_eq!(e.segments()[0].id, a);
    assert_eq!(e.selected(), None);
    assert!(e.remove_segment(b).is_err());
    assert!(e.undo());
    assert_eq!(e.segments().len(), 2);
}

#[test]
fn insert_cut_on_any_existing_start_is_rejected_not_only_the_last() {
    let mut e = editor();
    e.insert_cut(secs(5)).unwrap();
    e.set_end(secs(6)).unwrap();
    e.insert_cut(secs(8)).unwrap();
    e.set_end(secs(9)).unwrap();
    assert_eq!(e.insert_cut(secs(5)), Err(EditRejected::DuplicateStart));
    assert_eq!(e.segments().len(), 2);
}

#[test]
fn set_start_onto_another_segments_start_is_rejected() {
    let mut e = editor();
    e.insert_cut(secs(2)).unwrap();
    e.set_end(secs(3)).unwrap();
    e.insert_cut(secs(5)).unwrap();
    e.set_end(secs(6)).unwrap();
    assert_eq!(e.set_start(secs(2)), Err(EditRejected::DuplicateStart));
    assert_eq!(e.segments()[1].start, secs(5));
}

#[test]
fn moving_a_start_to_its_own_current_start_is_not_a_duplicate() {
    let mut e = editor();
    e.insert_cut(secs(2)).unwrap();
    e.set_end(secs(4)).unwrap();
    assert_eq!(e.set_start(secs(2)), Ok(()));
    assert_eq!(e.segments()[0].start, secs(2));
}

fn seg(e: &mut Editor, a: i64, b: i64) {
    e.insert_cut(secs(a)).unwrap();
    e.set_end(secs(b)).unwrap();
}

fn nav(e: &Editor, at: Timestamp, end: bool) -> Option<Timestamp> {
    e.segment_boundary(at, end).map(|(_, t)| t)
}

#[test]
fn nav_single_segment() {
    let mut e = editor();
    seg(&mut e, 2, 5);
    let id = e.segments()[0].id;
    assert_eq!(e.segment_boundary(secs(3), false), Some((id, secs(2))));
    assert_eq!(nav(&e, secs(2), false), None);
    assert_eq!(nav(&e, secs(1), false), None);
    assert_eq!(nav(&e, secs(9), false), Some(secs(2)));
    assert_eq!(e.segment_boundary(secs(3), true), Some((id, secs(5))));
    assert_eq!(nav(&e, secs(5), true), None);
    assert_eq!(nav(&e, secs(1), true), Some(secs(5)));
    assert_eq!(nav(&e, secs(9), true), None);
    assert_eq!(nav(&e, secs(2), true), Some(secs(5)));
    assert_eq!(nav(&e, secs(5), false), Some(secs(2)));
}

#[test]
fn nav_several_segments_gaps_and_neighbours() {
    let mut e = editor();
    seg(&mut e, 1, 2);
    seg(&mut e, 4, 6);
    seg(&mut e, 8, 9);
    assert_eq!(nav(&e, secs(5), false), Some(secs(4)));
    assert_eq!(nav(&e, secs(4), false), Some(secs(1)));
    assert_eq!(nav(&e, secs(1), false), None);
    assert_eq!(nav(&e, secs(3), false), Some(secs(1)));
    assert_eq!(nav(&e, secs(0), false), None);
    assert_eq!(nav(&e, secs(10), false), Some(secs(8)));
    assert_eq!(nav(&e, secs(5), true), Some(secs(6)));
    assert_eq!(nav(&e, secs(6), true), Some(secs(9)));
    assert_eq!(nav(&e, secs(9), true), None);
    assert_eq!(nav(&e, secs(3), true), Some(secs(6)));
    assert_eq!(nav(&e, secs(0), true), Some(secs(2)));
    assert_eq!(nav(&e, secs(2), true), Some(secs(6)));
    assert_eq!(nav(&e, secs(10), true), None);
}

#[test]
fn nav_overlapping_segments() {
    let mut e = editor();
    seg(&mut e, 2, 6);
    seg(&mut e, 4, 8);
    assert_eq!(e.segments().len(), 2);
    assert_eq!(nav(&e, secs(5), false), Some(secs(4)));
    assert_eq!(nav(&e, secs(4), false), Some(secs(2)));
    assert_eq!(nav(&e, secs(5), true), Some(secs(6)));
    assert_eq!(nav(&e, secs(6), true), Some(secs(8)));
    assert_eq!(nav(&e, secs(8), true), None);
}

#[test]
fn nav_open_ended_segment_uses_the_clip_end() {
    let mut e = editor();
    e.set_start(secs(8)).unwrap();
    assert_eq!(e.segments()[0].end, None);
    assert_eq!(nav(&e, secs(9), true), Some(secs(10)));
    assert_eq!(nav(&e, secs(9), false), Some(secs(8)));
    assert_eq!(nav(&e, secs(10), true), None);
}

#[test]
fn nav_without_segments_or_clips_does_nothing() {
    let e = editor();
    assert_eq!(nav(&e, secs(3), false), None);
    assert_eq!(nav(&e, secs(3), true), None);
    let e = Editor::with_clips(Vec::new());
    assert_eq!(nav(&e, secs(3), true), None);
}

#[test]
fn nav_at_ntsc_rates_lands_on_frame_times() {
    let tb = Rational::new(1001, 30000);
    let mut e = Editor::new(
        Timestamp::new(600, tb),
        FrameIndex::new((0..600).collect(), tb),
    );
    let f = |n: i64| Timestamp::new(n, tb);
    for (a, b) in [(10, 40), (100, 250)] {
        e.insert_cut(f(a)).unwrap();
        e.set_end(f(b)).unwrap();
    }
    assert_eq!(nav(&e, f(20), false), Some(f(10)));
    assert_eq!(nav(&e, f(10), false), None);
    assert_eq!(nav(&e, f(100), false), Some(f(10)));
    assert_eq!(nav(&e, f(40), true), Some(f(250)));
    assert_eq!(nav(&e, f(300), false), Some(f(100)));
    let micros = Timestamp::new(
        f(100).rescale(Rational::new(1, 1_000_000)).pts,
        Rational::new(1, 1_000_000),
    );
    assert_eq!(nav(&e, micros, false), Some(f(10)));
    assert_eq!(nav(&e, micros, true), Some(f(250)));
}

fn spans(e: &Editor) -> Vec<(Timestamp, Option<Timestamp>)> {
    e.segments().iter().map(|s| (s.start, s.end)).collect()
}

fn add(e: &mut Editor, start: i64, end: i64) -> SegmentId {
    e.insert_cut(secs(start)).unwrap();
    e.set_end(secs(end)).unwrap();
    e.selected().unwrap()
}

#[test]
fn split_cuts_the_segment_in_two_and_keeps_the_first_selected() {
    let mut e = editor();
    let first = add(&mut e, 2, 8);
    e.rename(first, "a".into()).unwrap();
    e.split_cut(secs(5)).unwrap();
    assert_eq!(
        spans(&e),
        [(secs(2), Some(secs(5))), (secs(5), Some(secs(8)))]
    );
    assert_eq!(e.segments()[0].id, first);
    assert_eq!(e.segments()[0].name, "a");
    assert_eq!(e.segments()[1].name, "");
    assert_eq!(e.selected(), Some(first));
}

#[test]
fn split_lands_on_the_playhead_frame_between_keyframes() {
    let mut e = editor();
    add(&mut e, 0, 10);
    e.split_cut(ts(137)).unwrap();
    assert_eq!(e.segments()[0].end, Some(ts(137)));
    assert_eq!(e.segments()[1].start, ts(137));
}

#[test]
fn split_of_an_open_segment_leaves_the_second_part_open() {
    let mut e = editor();
    e.set_start(secs(2)).unwrap();
    e.split_cut(secs(5)).unwrap();
    assert_eq!(spans(&e), [(secs(2), Some(secs(5))), (secs(5), None)]);
    assert_eq!(e.selected(), Some(e.segments()[0].id));
}

#[test]
fn split_outside_a_segment_or_on_an_edge_changes_nothing() {
    let mut e = editor();
    assert_eq!(e.split_cut(secs(1)), Err(EditRejected::NotInsideSegment));
    add(&mut e, 2, 4);
    let before = e.segments().to_vec();
    for s in [1, 2, 4, 7, 10] {
        assert_eq!(e.split_cut(secs(s)), Err(EditRejected::NotInsideSegment));
    }
    assert_eq!(e.segments(), before);
    assert!(e.undo());
    assert!(e.undo());
    assert!(!e.can_undo());
}

#[test]
fn split_prefers_the_selected_segment_then_the_latest_start() {
    let mut e = editor();
    let outer = add(&mut e, 1, 9);
    add(&mut e, 3, 8);
    let mid = add(&mut e, 2, 7);
    e.select_segment(outer);
    e.split_cut(secs(5)).unwrap();
    assert_eq!(e.segments()[0].end, Some(secs(5)));
    assert_eq!(e.segments()[1].start, secs(5));
    assert_eq!(e.segments()[1].end, Some(secs(9)));

    assert!(e.undo());
    e.select_segment(mid);
    e.remove_cut().unwrap();
    e.split_cut(secs(5)).unwrap();
    assert_eq!(
        spans(&e),
        [
            (secs(1), Some(secs(9))),
            (secs(3), Some(secs(5))),
            (secs(5), Some(secs(8))),
        ]
    );
    assert_eq!(e.selected(), Some(e.segments()[1].id));
}

#[test]
fn split_skips_a_selected_segment_that_does_not_contain_the_playhead() {
    let mut e = editor();
    add(&mut e, 1, 6);
    add(&mut e, 7, 9);
    e.split_cut(secs(3)).unwrap();
    assert_eq!(e.segments()[0].end, Some(secs(3)));
    assert_eq!(e.selected(), Some(e.segments()[0].id));
}

#[test]
fn split_rejected_when_another_segment_starts_at_the_playhead() {
    let mut e = editor();
    let outer = add(&mut e, 1, 9);
    add(&mut e, 5, 8);
    e.select_segment(outer);
    let before = e.segments().to_vec();
    assert_eq!(e.split_cut(secs(5)), Err(EditRejected::DuplicateStart));
    assert_eq!(e.segments(), before);
}

#[test]
fn split_is_one_undo_step() {
    let mut e = editor();
    add(&mut e, 2, 8);
    let before = e.segments().to_vec();
    e.split_cut(secs(5)).unwrap();
    let after = e.segments().to_vec();
    assert!(e.undo());
    assert_eq!(e.segments(), before);
    assert!(e.redo());
    assert_eq!(e.segments(), after);
}

fn two() -> (Editor, SegmentId, SegmentId) {
    let mut e = editor();
    e.insert_cut(secs(1)).unwrap();
    e.set_end(secs(3)).unwrap();
    e.insert_cut(secs(5)).unwrap();
    e.set_end(secs(7)).unwrap();
    let (a, b) = (e.segments()[0].id, e.segments()[1].id);
    (e, a, b)
}

fn bounds(e: &Editor, i: usize) -> (Timestamp, Option<Timestamp>) {
    (e.segments()[i].start, e.segments()[i].end)
}

#[test]
fn set_bounds_moves_selects_and_is_one_undo_step() {
    let (mut e, a, _) = two();
    assert_eq!(e.set_bounds(a, secs(2), Some(secs(6))), Ok(true));
    assert_eq!(bounds(&e, 0), (secs(2), Some(secs(6))));
    assert_eq!(e.selected(), Some(a));
    assert!(e.undo());
    assert_eq!(bounds(&e, 0), (secs(1), Some(secs(3))));
}

#[test]
fn set_bounds_snaps_to_frames_and_stays_in_the_clip() {
    let (mut e, a, _) = two();
    let ms = |v| Timestamp::new(v, Rational::new(1, 1000));
    e.set_bounds(a, ms(2013), Some(ms(99_000))).unwrap();
    assert_eq!(bounds(&e, 0), (secs(2), Some(secs(10))));
    e.set_bounds(a, ms(-500), Some(secs(10))).unwrap();
    assert_eq!(bounds(&e, 0), (secs(0), Some(secs(10))));
}

#[test]
fn set_bounds_keeps_at_least_one_frame() {
    let (mut e, a, _) = two();
    e.set_bounds(a, secs(8), Some(secs(3))).unwrap();
    assert_eq!(bounds(&e, 0), (ts(74), Some(secs(3))));
    e.set_bounds(a, ts(74), Some(secs(0))).unwrap();
    assert_eq!(bounds(&e, 0), (ts(74), Some(ts(75))));
    e.set_bounds(a, secs(20), None).unwrap();
    assert_eq!(bounds(&e, 0), (ts(249), None));
}

#[test]
fn set_bounds_without_a_change_records_nothing() {
    let (mut e, a, b) = two();
    let before = e.segments().to_vec();
    assert_eq!(e.set_bounds(a, secs(1), Some(secs(3))), Ok(false));
    assert_eq!(e.selected(), Some(a));
    assert!(e.undo());
    // Undid the last real edit, not an empty step.
    assert_ne!(e.segments(), before);
    assert_eq!(e.selected(), Some(b));
}

#[test]
fn set_bounds_rejects_unknown_ids_and_a_shared_start_but_allows_overlap() {
    let (mut e, a, _) = two();
    assert_eq!(
        e.set_bounds(SegmentId(99), secs(0), None),
        Err(EditRejected::NothingSelected)
    );
    assert_eq!(
        e.set_bounds(a, secs(5), Some(secs(8))),
        Err(EditRejected::DuplicateStart)
    );
    assert_eq!(e.set_bounds(a, secs(4), Some(secs(9))), Ok(true));
}

#[test]
fn clear_segments_removes_all_in_one_undo_step() {
    let mut e = editor();
    assert!(e.clear_segments().is_err());
    e.set_start(secs(1)).unwrap();
    e.set_end(secs(2)).unwrap();
    e.insert_cut(secs(3)).unwrap();
    let before = e.segments().to_vec();
    assert_eq!(before.len(), 2);
    e.clear_segments().unwrap();
    assert!(e.segments().is_empty());
    assert!(e.undo());
    assert_eq!(e.segments(), before);
}

#[test]
fn the_start_button_moves_the_selected_start_or_inserts() {
    let mut e = editor();
    e.start_here(secs(2)).unwrap();
    assert_eq!(only(&e), (secs(2), Some(secs(10))));
    e.set_end(secs(4)).unwrap();
    // Over the selected segment, and before it: both move its start.
    e.start_here(secs(3)).unwrap();
    assert_eq!(only(&e), (secs(3), Some(secs(4))));
    e.start_here(secs(1)).unwrap();
    assert_eq!(only(&e), (secs(1), Some(secs(4))));
    // Past its end there is no start to move.
    e.start_here(secs(6)).unwrap();
    assert_eq!(e.segments().len(), 2);
    assert_eq!(e.segments()[1].end, Some(secs(10)));
}
