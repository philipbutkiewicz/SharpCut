use sharpcut_engine::messages::MessageKey;
use sharpcut_engine::tools::chapters::chapters;
use sharpcut_engine::tools::{ChapterFormat, ChapterRequest, TimeBasis};
use sharpcut_engine::{ClipId, Rgb, Segment, SegmentId};
use sharpcut_media::{Rational, Timestamp};

const MS: Rational = Rational::new(1, 1000);

fn seg(start_ms: i64, end_ms: Option<i64>, name: &str) -> Segment {
    Segment {
        id: SegmentId(start_ms as u64),
        clip: ClipId(1),
        start: Timestamp::new(start_ms, MS),
        end: end_ms.map(|e| Timestamp::new(e, MS)),
        name: name.to_string(),
        color: Rgb(0, 0, 0),
    }
}

fn req(format: ChapterFormat, basis: TimeBasis) -> ChapterRequest {
    ChapterRequest {
        format,
        basis,
        leading: None,
        default_name: "Segment".to_string(),
    }
}

fn youtube() -> ChapterRequest {
    req(ChapterFormat::YouTube, TimeBasis::Source)
}

fn csv() -> ChapterRequest {
    req(ChapterFormat::Csv, TimeBasis::Source)
}

#[test]
fn youtube_formats_under_and_over_an_hour() {
    let segs = [
        seg(900, Some(60_000), "A"),
        seg(3_605_999, Some(3_700_000), "B"),
        seg(3_700_000, Some(3_800_000), ""),
    ];
    let r = chapters(&segs, 1, &youtube());
    assert_eq!(r.text, "0:00 A\n1:00:05 B\n1:01:40 Segment 3");
    assert_eq!(r.basis, TimeBasis::Source);
    assert!(r.warnings.is_empty());
    assert!(!r.needs_leading);
}

#[test]
fn youtube_replaces_newlines_in_names() {
    let r = chapters(&[seg(0, Some(20_000), "a\r\nb\nc")], 1, &youtube());
    assert_eq!(r.text, "0:00 a b c");
}

#[test]
fn not_at_zero_sets_needs_leading() {
    let segs = [
        seg(30_000, Some(50_000), "A"),
        seg(60_000, Some(80_000), "B"),
        seg(90_000, Some(120_000), "C"),
    ];
    let r = chapters(&segs, 1, &youtube());
    assert!(r.needs_leading);
    assert_eq!(r.warnings, vec![MessageKey::ChaptersNotAtZero]);
    assert!(r.text.starts_with("0:30 A\n"));

    let mut with = youtube();
    with.leading = Some("Start".to_string());
    let r = chapters(&segs, 1, &with);
    assert!(r.needs_leading);
    assert!(r.warnings.is_empty());
    assert_eq!(r.text, "0:00 Start\n0:30 A\n1:00 B\n1:30 C");
}

#[test]
fn two_chapters_warns_too_few() {
    let segs = [seg(0, Some(20_000), "A"), seg(20_000, Some(40_000), "B")];
    let r = chapters(&segs, 1, &youtube());
    assert_eq!(r.warnings, vec![MessageKey::ChaptersTooFew]);
}

#[test]
fn nine_second_chapter_warns_too_short() {
    // Length runs to the next start, not to the segment's own end.
    let segs = [
        seg(0, Some(2_000), "A"),
        seg(10_000, Some(12_000), "B"),
        seg(19_000, Some(40_000), "C"),
    ];
    let r = chapters(&segs, 1, &youtube());
    assert_eq!(
        r.warnings,
        vec![MessageKey::ChaptersTooShort {
            name: "B".to_string()
        }]
    );
}

#[test]
fn reordered_list_uses_merged_times_and_says_so() {
    let segs = [
        seg(100_000, Some(120_000), "A"),
        seg(10_000, Some(25_000), "B"),
        seg(50_000, Some(70_000), "C"),
    ];
    let r = chapters(&segs, 1, &youtube());
    assert_eq!(r.basis, TimeBasis::Merged);
    assert_eq!(r.text, "0:00 A\n0:20 B\n0:35 C");
    assert_eq!(r.warnings, vec![MessageKey::ChaptersMergedTimes]);
    assert!(!r.needs_leading);
}

#[test]
fn two_clips_force_merged() {
    let r = chapters(&[seg(5_000, Some(20_000), "A")], 2, &csv());
    assert_eq!(r.basis, TimeBasis::Merged);
    assert!(
        r.text
            .contains("1,00:00:00.000,00:00:15.000,00:00:15.000,A")
    );
}

#[test]
fn requested_merged_basis_is_used() {
    let r = chapters(
        &[seg(5_000, Some(20_000), "A")],
        1,
        &req(ChapterFormat::Csv, TimeBasis::Merged),
    );
    assert_eq!(r.basis, TimeBasis::Merged);
}

#[test]
fn csv_quotes_comma_quote_newline() {
    let segs = [
        seg(62_500, Some(70_000), "a,b"),
        seg(80_000, Some(90_000), "say \"hi\""),
        seg(90_000, Some(95_000), "x\ny"),
        seg(100_000, Some(101_000), ""),
    ];
    let r = chapters(&segs, 1, &csv());
    assert_eq!(
        r.text,
        "\u{feff}index,start,end,duration,name\r\n\
         1,00:01:02.500,00:01:10.000,00:00:07.500,\"a,b\"\r\n\
         2,00:01:20.000,00:01:30.000,00:00:10.000,\"say \"\"hi\"\"\"\r\n\
         3,00:01:30.000,00:01:35.000,00:00:05.000,\"x\ny\"\r\n\
         4,00:01:40.000,00:01:41.000,00:00:01.000,Segment 4\r\n"
    );
    assert!(r.warnings.is_empty());
    assert!(!r.needs_leading);
}

#[test]
fn open_segment_has_empty_end_and_duration() {
    let r = chapters(&[seg(1_000, None, "A")], 1, &csv());
    assert!(r.text.ends_with("\r\n1,00:00:01.000,,,A\r\n"));
}

#[test]
fn open_segment_is_left_out_of_merged_youtube() {
    let segs = [
        seg(100_000, Some(120_000), "A"),
        seg(10_000, None, "B"),
        seg(50_000, Some(70_000), "C"),
    ];
    let r = chapters(&segs, 1, &youtube());
    assert_eq!(r.text, "0:00 A\n0:20 C");
    assert!(r.warnings.contains(&MessageKey::ExportOpenSegments {
        names: "B".to_string(),
        count: 1
    }));
}

#[test]
fn csv_times_round_to_the_millisecond() {
    let us = Rational::new(1, 1_000_000);
    let mut s = seg(0, None, "A");
    s.start = Timestamp::new(1_000_600, us);
    s.end = Some(Timestamp::new(2_999_700, us));
    let r = chapters(&[s], 1, &csv());
    assert!(
        r.text
            .ends_with("\r\n1,00:00:01.001,00:00:03.000,00:00:01.999,A\r\n"),
        "{}",
        r.text
    );
}
