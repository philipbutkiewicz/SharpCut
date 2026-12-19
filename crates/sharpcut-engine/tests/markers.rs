use sharpcut_engine::markers::{Marker, MarkerKind};
use sharpcut_engine::project::{MarkerData, Project};
use sharpcut_engine::{ClipId, ClipInfo, EditRejected, Editor, FrameIndex};
use sharpcut_media::{Rational, Timestamp};

const TB: Rational = Rational::new(1, 25);

fn secs(s: i64) -> Timestamp {
    Timestamp::new(s * 25, TB)
}

fn marker(kind: MarkerKind, start: i32, end: i32, label: &str) -> Marker {
    Marker {
        kind,
        start: Rational::new(start, 1),
        end: Rational::new(end, 1),
        label: label.into(),
        confidence: 0.5,
    }
}

fn editor(lengths: &[i64]) -> Editor {
    Editor::with_clips(
        lengths
            .iter()
            .enumerate()
            .map(|(i, &s)| ClipInfo {
                id: ClipId(i as u64 + 1),
                name: format!("c{i}"),
                duration: secs(s),
                frames: FrameIndex::new((0..s * 25).collect(), TB),
            })
            .collect(),
    )
}

fn cuts(e: &Editor) -> Vec<(u64, f64, f64, String)> {
    e.segments()
        .iter()
        .map(|s| {
            let end = s.end.unwrap().to_seconds();
            (s.clip.0, s.start.to_seconds(), end, s.name.clone())
        })
        .collect()
}

fn range(clip: u64, start: i64, end: i64, label: &str) -> (ClipId, Timestamp, Timestamp, String) {
    (ClipId(clip), secs(start), secs(end), label.into())
}

#[test]
fn keeping_the_rest_cuts_the_union_of_markers_out_of_every_clip() {
    let mut e = editor(&[10, 6]);
    let ranges = [
        range(1, 6, 8, "b"),
        range(1, 0, 2, "a"),
        range(1, 1, 3, "c"),
    ];
    e.create_segments(&ranges, false).unwrap();
    assert_eq!(
        cuts(&e),
        [
            (1, 3.0, 6.0, String::new()),
            (1, 8.0, 10.0, String::new()),
            (2, 0.0, 6.0, String::new()),
        ]
    );
}

#[test]
fn keeping_the_markers_merges_overlaps_and_names_them() {
    let mut e = editor(&[10, 6]);
    let ranges = [
        range(2, 4, 9, "end"),
        range(1, 1, 3, "a"),
        range(1, 2, 4, "b"),
        range(1, 4, 5, "a"),
    ];
    e.create_segments(&ranges, true).unwrap();
    assert_eq!(
        cuts(&e),
        [(1, 1.0, 5.0, "a, b".into()), (2, 4.0, 6.0, "end".into())]
    );
}

#[test]
fn creating_segments_is_one_undo_step() {
    let mut e = editor(&[10]);
    e.insert_cut(secs(7)).unwrap();
    let before = e.segments().to_vec();
    e.create_segments(&[range(1, 1, 2, ""), range(1, 4, 5, "")], false)
        .unwrap();
    assert_eq!(e.segments().len(), 3);
    assert!(e.undo());
    assert_eq!(e.segments(), before);
    assert!(e.redo());
    assert_eq!(e.segments().len(), 3);
}

#[test]
fn creating_nothing_is_refused_and_keeps_the_segments() {
    let mut e = editor(&[10]);
    e.insert_cut(secs(7)).unwrap();
    let before = e.segments().to_vec();
    let all = [range(1, 0, 10, "")];
    assert_eq!(
        e.create_segments(&all, false),
        Err(EditRejected::NothingLeft)
    );
    assert_eq!(e.create_segments(&[], true), Err(EditRejected::NothingLeft));
    assert_eq!(e.segments(), before);
}

fn project() -> Project {
    Project::from_ron(
        "(format_version: 1, clips: [(id: 1, path: \"/a.mp4\", size: 1, mtime_unix_ms: 2)], segments: [])",
    )
    .unwrap()
}

#[test]
fn a_project_without_markers_reads_and_writes_as_before() {
    let p = project();
    assert!(p.markers.is_empty());
    assert!(!p.to_ron().unwrap().contains("markers"));
}

#[test]
fn markers_round_trip() {
    let mut p = project();
    p.markers = vec![
        MarkerData {
            clip: ClipId(1),
            marker: marker(MarkerKind::Quiet, 1, 4, "静か"),
        },
        MarkerData {
            clip: ClipId(1),
            marker: marker(MarkerKind::LowMotion, 5, 6, ""),
        },
    ];
    assert_eq!(Project::from_ron(&p.to_ron().unwrap()).unwrap(), p);
}
