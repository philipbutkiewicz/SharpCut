//! Chapter text from the segment list.

use sharpcut_media::Timestamp;

use super::{ChapterFormat, ChapterRequest, ChapterResult, TimeBasis};
use crate::messages::MessageKey;
use crate::segments::{Segment, TIMELINE_BASE};

const YOUTUBE_MIN_CHAPTERS: usize = 3;
const YOUTUBE_MIN_SECONDS: i64 = 10;

/// One segment on the chosen timeline, in microseconds.
struct Row {
    name: String,
    start: i64,
    end: Option<i64>,
}

pub fn chapters(segments: &[Segment], clips: usize, req: &ChapterRequest) -> ChapterResult {
    let ascending = segments.windows(2).all(|w| w[0].start <= w[1].start);
    let basis = if clips <= 1 && ascending {
        req.basis
    } else {
        TimeBasis::Merged
    };
    let rows = rows(segments, basis, &req.default_name);
    let mut result = ChapterResult {
        text: String::new(),
        basis,
        warnings: Vec::new(),
        needs_leading: false,
    };
    match req.format {
        ChapterFormat::YouTube => youtube(rows, req.leading.as_deref(), &mut result),
        ChapterFormat::Csv => {
            result.text = csv(&rows);
            if basis == TimeBasis::Merged {
                result.warnings.push(MessageKey::ChaptersMergedTimes);
            }
        }
    }
    result
}

fn micros(t: Timestamp) -> i64 {
    t.rescale(TIMELINE_BASE).pts
}

fn rows(segments: &[Segment], basis: TimeBasis, default_name: &str) -> Vec<Row> {
    let mut elapsed = 0;
    segments
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let name = if s.name.trim().is_empty() {
                format!("{default_name} {}", i + 1)
            } else {
                s.name.clone()
            };
            let (mut start, mut end) = (micros(s.start), s.end.map(micros));
            if basis == TimeBasis::Merged {
                let length = end.map(|e| (e - start).max(0));
                start = elapsed;
                end = length.map(|l| start + l);
                elapsed = end.unwrap_or(start);
            }
            Row { name, start, end }
        })
        .collect()
}

fn youtube(mut rows: Vec<Row>, leading: Option<&str>, result: &mut ChapterResult) {
    let mut open = Vec::new();
    if result.basis == TimeBasis::Merged {
        rows.retain(|r| {
            if r.end.is_none() {
                open.push(r.name.clone());
            }
            r.end.is_some()
        });
    }

    result.needs_leading = rows.first().is_some_and(|r| seconds(r.start) > 0);
    if result.needs_leading {
        match leading {
            Some(name) => rows.insert(
                0,
                Row {
                    name: name.to_string(),
                    start: 0,
                    end: None,
                },
            ),
            None => result.warnings.push(MessageKey::ChaptersNotAtZero),
        }
    }

    if rows.len() < YOUTUBE_MIN_CHAPTERS {
        result.warnings.push(MessageKey::ChaptersTooFew);
    }
    // A chapter lasts until the next one; only the last one uses its own end.
    for (i, row) in rows.iter().enumerate() {
        let until = rows.get(i + 1).map(|next| next.start).or(row.end);
        if until.is_some_and(|u| seconds(u) - seconds(row.start) < YOUTUBE_MIN_SECONDS) {
            result.warnings.push(MessageKey::ChaptersTooShort {
                name: one_line(&row.name),
            });
        }
    }
    if result.basis == TimeBasis::Merged {
        result.warnings.push(MessageKey::ChaptersMergedTimes);
    }
    if !open.is_empty() {
        result.warnings.push(MessageKey::ExportOpenSegments {
            count: open.len(),
            names: open.join(", "),
        });
    }

    result.text = rows
        .iter()
        .map(|r| format!("{} {}", clock(seconds(r.start)), one_line(&r.name)))
        .collect::<Vec<_>>()
        .join("\n");
}

fn seconds(micros: i64) -> i64 {
    micros.max(0) / 1_000_000
}

fn clock(secs: i64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

fn one_line(name: &str) -> String {
    name.replace("\r\n", " ").replace(['\r', '\n'], " ")
}

fn csv(rows: &[Row]) -> String {
    let ms = |us: i64| (us + 500).div_euclid(1000) * 1000;
    let time = |us: i64| Timestamp::new(us, TIMELINE_BASE).display();
    let mut out = String::from("\u{feff}index,start,end,duration,name\r\n");
    for (i, r) in rows.iter().enumerate() {
        let (start, end) = (ms(r.start), r.end.map(ms));
        let duration = end.map(|e| time(e - start)).unwrap_or_default();
        let end = end.map(time).unwrap_or_default();
        out.push_str(&format!(
            "{},{},{end},{duration},{}\r\n",
            i + 1,
            time(start),
            field(&r.name)
        ));
    }
    out
}

fn field(name: &str) -> String {
    if name.contains([',', '"', '\r', '\n']) {
        format!("\"{}\"", name.replace('"', "\"\""))
    } else {
        name.to_string()
    }
}
