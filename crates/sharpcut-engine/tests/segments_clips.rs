use sharpcut_engine::{ClipId, ClipInfo, EditRejected, Editor, FrameIndex, TIMELINE_BASE};
use sharpcut_media::{Rational, Timestamp};

const TB: Rational = Rational::new(1, 25);

fn local(frame: i64) -> Timestamp {
    Timestamp::new(frame, TB)
}

fn tl_ms(ms: i64) -> Timestamp {
    Timestamp::new(ms * 1000, TIMELINE_BASE)
}

fn clip(id: u64, secs: i64) -> ClipInfo {
    ClipInfo {
        id: ClipId(id),
        name: format!("clip{id}"),
        duration: local(secs * 25),
        frames: FrameIndex::new((0..secs * 25).collect(), TB),
    }
}

fn editor() -> Editor {
    Editor::with_clips(vec![clip(1, 6), clip(2, 4)])
}

#[test]
fn add_clip_appends_whole_file_segment_and_undo_redo() {
    let mut e = Editor::with_clips(vec![clip(1, 6)]);
    let id = e.add_clip(clip(2, 4)).unwrap();
    assert_eq!(e.clips().len(), 2);
    assert_eq!(e.segments().len(), 1);
    let s = &e.segments()[0];
    assert_eq!(s.id, id);
    assert_eq!(s.clip, ClipId(2));
    assert_eq!(s.start, local(0));
    assert_eq!(s.end, Some(local(100)));
    assert_eq!(s.name, "clip2");
    assert_eq!(e.selected(), Some(id));
    assert!(e.undo());
    assert_eq!(e.clips().len(), 1);
    assert!(e.segments().is_empty());
    assert!(e.redo());
    assert_eq!(e.clips().len(), 2);
    assert_eq!(e.segments().len(), 1);
    assert_eq!(e.segments()[0].id, id);
    assert_eq!(e.clip_offset(ClipId(2)), tl_ms(6000));
}

#[test]
fn add_clip_to_empty_editor() {
    let mut e = Editor::with_clips(vec![]);
    e.add_clip(clip(1, 6));
    assert_eq!(e.clips().len(), 1);
    assert_eq!(e.segments().len(), 1);
}

#[test]
fn insert_cut_lands_in_the_clip_under_the_playhead() {
    let mut e = editor();
    e.insert_cut(tl_ms(7000)).unwrap();
    assert_eq!(e.segments().len(), 1);
    let s = &e.segments()[0];
    assert_eq!(s.clip, ClipId(2));
    assert_eq!(s.start, local(25));
    assert_eq!(s.end, Some(local(100)));
}

#[test]
fn set_end_past_clip_end_clamps_to_that_clip() {
    let mut e = editor();
    e.insert_cut(tl_ms(7000)).unwrap();
    e.set_end(tl_ms(12_000)).unwrap();
    assert_eq!(e.segments()[0].end, Some(local(100)));
    e.set_end(tl_ms(8000)).unwrap();
    assert_eq!(e.segments()[0].end, Some(local(50)));
}

#[test]
fn set_end_in_an_earlier_clip_is_rejected() {
    let mut e = editor();
    e.insert_cut(tl_ms(7000)).unwrap();
    assert!(e.set_end(tl_ms(3000)).is_err());
    assert_eq!(e.segments()[0].end, Some(local(100)));
}

#[test]
fn clip_one_segment_never_covers_clip_two_time() {
    let mut e = editor();
    e.insert_cut(tl_ms(1000)).unwrap();
    assert_eq!(e.select_at(tl_ms(6500)), None);
    assert_eq!(e.selected(), None);
    assert_eq!(e.select_at(tl_ms(2000)), Some(e.segments()[0].id));
    e.select_at(tl_ms(100_000));
    e.insert_cut(tl_ms(6200)).unwrap();
    let second = e.segments()[1].id;
    assert_eq!(e.select_at(tl_ms(6500)), Some(second));
    assert_eq!(e.segments()[1].clip, ClipId(2));
}

#[test]
fn cut_locations_cross_clips_in_timeline_time() {
    let mut e = editor();
    e.insert_cut(tl_ms(2000)).unwrap();
    e.set_end(tl_ms(5000)).unwrap();
    e.select_at(tl_ms(100_000));
    e.insert_cut(tl_ms(6400)).unwrap();
    assert_eq!(e.next_cut_location(tl_ms(1000)), Some(tl_ms(2000)));
    assert_eq!(e.next_cut_location(tl_ms(5000)), Some(tl_ms(6400)));
    assert_eq!(e.next_cut_location(tl_ms(6400)), Some(tl_ms(10_000)));
    assert_eq!(e.prev_cut_location(tl_ms(6400)), Some(tl_ms(5000)));
    assert_eq!(e.prev_cut_location(tl_ms(2000)), None);
}

#[test]
fn next_cut_from_just_before_boundary() {
    let mut e = editor();
    e.insert_cut(tl_ms(1000)).unwrap();
    e.select_at(tl_ms(100_000));
    e.insert_cut(tl_ms(6000)).unwrap();
    assert_eq!(e.next_cut_location(tl_ms(5900)), Some(tl_ms(6000)));
}

#[test]
fn to_timeline_and_resolve_round_trip() {
    let e = editor();
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    for _ in 0..200 {
        x = x
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let (id, frames) = if (x >> 33).is_multiple_of(2) {
            (1, 150)
        } else {
            (2, 100)
        };
        let f = ((x >> 40) % frames) as i64;
        let t = e.to_timeline(ClipId(id), local(f));
        assert_eq!(t.tb.num, TIMELINE_BASE.num);
        assert_eq!(t.tb.den, TIMELINE_BASE.den);
        assert_eq!(e.resolve(t), Some((ClipId(id), local(f))));
    }
}

#[test]
fn resolve_clamps_and_snaps() {
    let e = editor();
    assert_eq!(e.resolve(tl_ms(-5)), Some((ClipId(1), local(0))));
    assert_eq!(e.resolve(tl_ms(99_000)), Some((ClipId(2), local(99))));
    assert_eq!(e.resolve(tl_ms(6000)), Some((ClipId(2), local(0))));
    assert_eq!(e.resolve(tl_ms(6021)), Some((ClipId(2), local(1))));
    assert_eq!(Editor::with_clips(vec![]).resolve(tl_ms(0)), None);
}

#[test]
fn reorder_across_clips_keeps_membership() {
    let mut e = editor();
    e.insert_cut(tl_ms(1000)).unwrap();
    e.select_at(tl_ms(100_000));
    e.insert_cut(tl_ms(7000)).unwrap();
    let (a, b) = (e.segments()[0].clone(), e.segments()[1].clone());
    e.reorder(a.id, 1);
    assert_eq!(e.segments()[0], b);
    assert_eq!(e.segments()[1], a);
    assert_eq!(e.segments()[0].clip, ClipId(2));
    assert_eq!(e.segments()[1].clip, ClipId(1));
}

const NTSC: Rational = Rational::new(1001, 30000);

fn ntsc(frame: i64) -> Timestamp {
    Timestamp::new(frame, NTSC)
}

fn ntsc_clip(id: u64) -> ClipInfo {
    ClipInfo {
        id: ClipId(id),
        name: format!("ntsc{id}"),
        duration: ntsc(30),
        frames: FrameIndex::new((0..30).collect(), NTSC),
    }
}

#[test]
fn select_at_own_boundaries_with_rounded_playhead_on_ntsc_clips() {
    let mut e = Editor::with_clips(vec![ntsc_clip(1), ntsc_clip(2)]);
    for id in [1, 2] {
        let at = |f| e.to_timeline(ClipId(id), ntsc(f));
        let (start, end) = (at(2), at(5));
        e.select_at(tl_ms(1_000_000));
        e.insert_cut(start).unwrap();
        e.set_end(end).unwrap();
        let seg = e.segments().last().unwrap().clone();
        assert_eq!(seg.clip, ClipId(id));
        assert_eq!(seg.start, ntsc(2));
        for t in [start, end] {
            e.select_at(tl_ms(1_000_000));
            assert_eq!(e.select_at(t), Some(seg.id), "clip {id} at {t:?}");
        }
    }
}

#[test]
fn single_ntsc_clip_cut_locations_stay_exact() {
    let mut e = Editor::with_clips(vec![ntsc_clip(1)]);
    e.insert_cut(ntsc(2)).unwrap();
    e.set_end(ntsc(5)).unwrap();
    assert_eq!(e.next_cut_location(ntsc(0)), Some(ntsc(2)));
    assert_eq!(e.next_cut_location(ntsc(2)), Some(ntsc(5)));
    assert_eq!(e.prev_cut_location(ntsc(5)), Some(ntsc(2)));
    let got = e.next_cut_location(ntsc(0)).unwrap();
    assert_eq!((got.tb.num, got.tb.den), (1001, 30000));
    assert_eq!(got.pts, 2);
}

#[test]
fn resolve_never_returns_a_pts_at_or_past_duration() {
    let c = ClipInfo {
        id: ClipId(1),
        name: String::new(),
        duration: local(25),
        frames: FrameIndex::new((0..=25).collect(), TB),
    };
    let e = Editor::with_clips(vec![c]);
    assert_eq!(e.resolve(tl_ms(5000)), Some((ClipId(1), local(25))));
}

#[test]
fn playhead_exactly_on_boundary_belongs_to_next_clip() {
    let mut e = editor();
    e.insert_cut(tl_ms(6000)).unwrap();
    assert_eq!(e.segments()[0].clip, ClipId(2));
    assert_eq!(e.segments()[0].start, local(0));
}

#[test]
fn set_end_exactly_at_boundary_ends_clip_one_at_its_duration() {
    let mut e = editor();
    e.insert_cut(tl_ms(1000)).unwrap();
    e.set_end(tl_ms(6000)).unwrap();
    let end = e.segments()[0].end.unwrap();
    assert_eq!(end, local(150));
    assert_eq!(end.tb.den, TB.den);
}

#[test]
fn undo_redo_of_add_clip_restores_selection() {
    let mut e = Editor::with_clips(vec![clip(1, 6)]);
    e.insert_cut(tl_ms(1000)).unwrap();
    let first = e.segments()[0].id;
    let added = e.add_clip(clip(2, 4)).unwrap();
    assert_eq!(e.selected(), Some(added));
    assert!(e.undo());
    assert_eq!(e.selected(), Some(first));
    assert!(e.redo());
    assert_eq!(e.selected(), Some(added));
}

#[test]
fn seeding_add_gives_an_unsegmented_first_clip_a_whole_file_segment_in_one_undo_step() {
    let mut e = Editor::with_clips(vec![clip(1, 6)]);
    e.add_clip_seeding_first(clip(2, 4));
    let segs = e.segments();
    assert_eq!(segs.len(), 2);
    assert_eq!((segs[0].clip, segs[0].name.as_str()), (ClipId(1), "clip1"));
    assert_eq!(segs[0].end, Some(local(150)));
    assert_eq!(segs[1].clip, ClipId(2));
    assert!(e.undo());
    assert!(e.segments().is_empty());
    assert!(!e.can_undo());
    assert!(e.redo());
    assert_eq!(e.segments().len(), 2);
}

#[test]
fn seeding_add_leaves_a_segmented_first_clip_alone() {
    let mut e = Editor::with_clips(vec![clip(1, 6)]);
    e.insert_cut(local(25)).unwrap();
    e.add_clip_seeding_first(clip(2, 4));
    assert_eq!(e.segments().len(), 2);
    assert_eq!(e.segments()[0].start, local(25));
}

#[test]
fn different_clips_may_share_the_same_local_start() {
    let mut e = editor();
    e.insert_cut(tl_ms(1000)).unwrap();
    e.set_end(tl_ms(2000)).unwrap();
    e.insert_cut(tl_ms(7000)).unwrap();
    assert_eq!(e.segments().len(), 2);
    assert_eq!(e.segments()[0].start, e.segments()[1].start);
}

#[test]
fn nav_crosses_clips_and_lands_in_the_second_clip() {
    let mut e = editor();
    e.insert_cut(tl_ms(1000)).unwrap();
    e.set_end(tl_ms(3000)).unwrap();
    e.insert_cut(tl_ms(7000)).unwrap();
    e.set_end(tl_ms(9000)).unwrap();
    let go = |e: &Editor, ms: i64, end: bool| e.segment_boundary(tl_ms(ms), end).map(|(_, t)| t);
    assert_eq!(go(&e, 8000, false), Some(tl_ms(7000)));
    assert_eq!(go(&e, 7000, false), Some(tl_ms(1000)));
    assert_eq!(go(&e, 2000, true), Some(tl_ms(3000)));
    assert_eq!(go(&e, 3000, true), Some(tl_ms(9000)));
    assert_eq!(go(&e, 9000, true), None);
    assert_eq!(go(&e, 5000, false), Some(tl_ms(1000)));
    let id = e.segment_boundary(tl_ms(8000), true).unwrap().0;
    assert_eq!(
        e.segments().iter().find(|s| s.id == id).unwrap().clip,
        ClipId(2)
    );
}

#[test]
fn nav_segment_ending_at_the_clip_end_is_reached_from_the_next_clip_start() {
    let mut e = editor();
    e.insert_cut(tl_ms(4000)).unwrap();
    assert_eq!(e.segments()[0].end, Some(local(150)));
    let t = e.segment_boundary(tl_ms(5000), true).unwrap().1;
    assert_eq!(t, tl_ms(6000));
    assert_eq!(e.segment_boundary(tl_ms(6000), true), None);
}

#[test]
fn split_cut_only_splits_segments_of_the_clip_under_the_playhead() {
    let mut e = editor();
    e.insert_cut(tl_ms(1000)).unwrap();
    e.insert_cut(tl_ms(7000)).unwrap();
    e.split_cut(tl_ms(3000)).unwrap();
    let got: Vec<_> = e
        .segments()
        .iter()
        .map(|s| (s.clip, s.start, s.end))
        .collect();
    assert_eq!(
        got,
        [
            (ClipId(1), local(25), Some(local(75))),
            (ClipId(1), local(75), Some(local(150))),
            (ClipId(2), local(25), Some(local(100))),
        ]
    );
}

#[test]
fn append_opened_seeds_the_first_clip_and_is_not_undoable() {
    let mut e = Editor::with_clips(vec![clip(1, 6)]);
    e.append_opened(clip(2, 4));
    assert_eq!(e.clips().len(), 2);
    let owners: Vec<_> = e.segments().iter().map(|s| s.clip).collect();
    assert_eq!(owners, [ClipId(1), ClipId(2)]);
    assert_eq!(e.selected(), None);
    assert!(!e.can_undo());
}

#[test]
fn undoing_an_edit_made_while_clips_arrive_keeps_the_clips() {
    let mut e = Editor::with_clips(vec![clip(1, 6)]);
    e.insert_cut(tl_ms(1000)).unwrap();
    e.append_opened(clip(2, 4));
    assert!(e.undo());
    assert_eq!(e.clips().len(), 2);
    let owners: Vec<_> = e.segments().iter().map(|s| s.clip).collect();
    assert_eq!(owners, [ClipId(1), ClipId(2)]);
    assert!(e.redo());
    assert_eq!(e.clips().len(), 2);
    assert_eq!(e.segments().len(), 2);
    assert_eq!(e.segments()[1].clip, ClipId(2));
}

#[test]
fn a_duplicate_id_or_an_empty_clip_is_not_added() {
    let mut e = editor();
    let before = (e.clips().len(), e.segments().len(), e.can_undo());
    assert!(e.add_clip(clip(2, 4)).is_none());
    assert!(e.add_clip(clip(3, 0)).is_none());
    assert!(e.add_clip_seeding_first(clip(1, 4)).is_none());
    e.append_opened(clip(2, 4));
    assert_eq!((e.clips().len(), e.segments().len(), e.can_undo()), before);
}

#[test]
fn set_end_from_an_earlier_clip_says_so() {
    let mut e = editor();
    e.set_start(tl_ms(8000)).unwrap();
    assert_eq!(
        e.set_end(tl_ms(3000)),
        Err(EditRejected::PlayheadInEarlierClip)
    );
    assert_eq!(e.set_end(tl_ms(7000)), Err(EditRejected::EndNotAfterStart));
}

#[test]
fn seeding_add_does_not_bring_back_a_deleted_segment() {
    let mut e = Editor::with_clips(vec![clip(1, 6)]);
    e.insert_cut(local(25)).unwrap();
    let id = e.segments()[0].id;
    e.remove_segment(id).unwrap();
    e.add_clip_seeding_first(clip(2, 4));
    assert_eq!(e.segments().len(), 1);
    assert_eq!(e.segments()[0].clip, ClipId(2));
}

#[test]
fn a_clip_arriving_from_a_folder_does_not_bring_back_a_deleted_segment() {
    let mut e = Editor::with_clips(vec![clip(1, 6)]);
    e.insert_cut(local(25)).unwrap();
    let id = e.segments()[0].id;
    e.remove_segment(id).unwrap();
    assert!(e.append_opened(clip(2, 4)));
    assert_eq!(e.segments().len(), 1);
    assert_eq!(e.segments()[0].clip, ClipId(2));
}

#[test]
fn a_clip_added_after_an_undone_add_still_seeds_the_first() {
    let mut e = Editor::with_clips(vec![clip(1, 6)]);
    e.add_clip_seeding_first(clip(2, 4));
    assert!(e.undo());
    e.add_clip_seeding_first(clip(3, 4));
    let owners: Vec<_> = e.segments().iter().map(|s| s.clip).collect();
    assert_eq!(owners, [ClipId(1), ClipId(3)]);
}

fn spans(e: &Editor) -> Vec<(u64, i64, i64)> {
    e.segments()
        .iter()
        .map(|s| (s.clip.0, s.start.pts, s.end.unwrap().pts))
        .collect()
}

/// A segment in each clip, and a second one in the first.
fn cut_up() -> Editor {
    let mut e = editor();
    e.insert_cut(tl_ms(1000)).unwrap();
    e.set_end(tl_ms(2000)).unwrap();
    e.select_at(tl_ms(100_000));
    e.insert_cut(tl_ms(7000)).unwrap();
    e.select_at(tl_ms(100_000));
    e.insert_cut(tl_ms(3000)).unwrap();
    assert_eq!(spans(&e), [(1, 25, 50), (2, 25, 100), (1, 75, 150)]);
    e
}

#[test]
fn segments_touch_and_cover_the_clip() {
    let mut e = cut_up();
    e.split_clip_at(ClipId(1), &[local(50), local(100)])
        .unwrap();
    assert_eq!(
        spans(&e),
        [(1, 0, 50), (1, 50, 100), (1, 100, 150), (2, 25, 100)]
    );
    let new = &e.segments()[..3];
    assert!(new.iter().all(|s| s.name.is_empty()));
    assert_eq!(e.selected(), Some(new[0].id));
}

#[test]
fn other_clips_keep_their_segments() {
    let mut e = cut_up();
    let kept = [e.segments()[0].clone(), e.segments()[2].clone()];
    e.split_clip_at(ClipId(2), &[local(50)]).unwrap();
    assert_eq!(
        spans(&e),
        [(1, 25, 50), (2, 0, 50), (2, 50, 100), (1, 75, 150)]
    );
    assert_eq!([&e.segments()[0], &e.segments()[3]], [&kept[0], &kept[1]]);
}

#[test]
fn a_clip_without_segments_gets_them_before_later_clips() {
    let mut e = editor();
    e.insert_cut(tl_ms(7000)).unwrap();
    e.split_clip_at(ClipId(1), &[local(50)]).unwrap();
    assert_eq!(spans(&e), [(1, 0, 50), (1, 50, 150), (2, 25, 100)]);
    let gone = e.split_clip_at(ClipId(3), &[local(50)]);
    assert_eq!(gone, Err(EditRejected::NoVideo));
}

#[test]
fn one_undo_brings_them_back() {
    let mut e = cut_up();
    let before = e.segments().to_vec();
    e.split_clip_at(ClipId(1), &[local(50)]).unwrap();
    assert!(e.undo());
    assert_eq!(e.segments(), before);
    assert!(e.redo());
    assert_eq!(spans(&e), [(1, 0, 50), (1, 50, 150), (2, 25, 100)]);
}

#[test]
fn points_outside_the_clip_are_dropped() {
    let mut e = editor();
    let points = [-5, 0, 50, 150, 200].map(local);
    e.split_clip_at(ClipId(1), &points).unwrap();
    assert_eq!(spans(&e), [(1, 0, 50), (1, 50, 150)]);
}

#[test]
fn no_point_inside_the_clip_is_rejected() {
    let mut e = cut_up();
    let before = e.segments().to_vec();
    for points in [&[][..], &[local(0), local(150), local(200)]] {
        let got = e.split_clip_at(ClipId(1), points);
        assert_eq!(got, Err(EditRejected::NoSplitPoint), "{points:?}");
    }
    assert_eq!(e.segments(), before);
}
