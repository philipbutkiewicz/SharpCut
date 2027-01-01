use std::cell::RefCell;

use sharpcut_engine::session::{SessionEvent, UiCommand};
use sharpcut_engine::settings::Settings;
use sharpcut_engine::{Rgb, Segment, SegmentId};
use sharpcut_media::export::split::part_count;
use sharpcut_media::{Rational, Timestamp, remote};
use slint::{Color, ComponentHandle, ModelRc, SharedString, VecModel};

use super::tools::split::part_minutes;
use super::{state, timeline};
use crate::app::AppHandle;
use crate::timeline_model::{display_name, is_unnamed};
use crate::ui_bridge::{format_time, parse_time};
use crate::{MainWindow, SegmentListRow, SegmentRow};

const RENAME: i32 = 1;
const SET_START: i32 = 2;
const SET_END: i32 = 3;
const GO_TO: i32 = 4;
const SPLIT_EVERY: i32 = 5;

#[derive(Default)]
struct View {
    segments: Vec<Segment>,
    rename_target: Option<SegmentId>,
    /// Per clip, in order: not a URL.
    local: Vec<bool>,
    settings: Settings,
}

thread_local! {
    static VIEW: RefCell<View> = RefCell::new(View::default());
}

pub fn segment_id_at(segments: &[Segment], index: i32) -> Option<SegmentId> {
    usize::try_from(index)
        .ok()
        .and_then(|i| segments.get(i))
        .map(|s| s.id)
}

pub fn reorder_index(len: usize, index: i32, up: bool) -> Option<usize> {
    let i = usize::try_from(index).ok().filter(|&i| i < len)?;
    if up {
        i.checked_sub(1)
    } else {
        (i + 1 < len).then_some(i + 1)
    }
}

fn row_of(position: usize, segment: &Segment) -> SegmentListRow {
    let end_text = segment.end.map_or_else(|| "...".to_string(), format_time);
    let (name, number) = display_name(&segment.name, position);
    SegmentListRow {
        name: name.into(),
        number,
        start_text: format_time(segment.start).into(),
        end_text: end_text.into(),
        color: color_of(segment.color),
    }
}

fn color_of(Rgb(r, g, b): Rgb) -> Color {
    Color::from_rgb_u8(r, g, b)
}

fn segment_count(length_ms: i64, minutes: u32) -> usize {
    let length = Timestamp::new(length_ms, Rational::new(1, 1000));
    part_count(length, minutes.saturating_mul(60))
}

pub(super) fn playhead_moved(win: &MainWindow) {
    let shown = timeline::shown();
    let at = shown.playhead_us;
    let under = shown.clips.iter().rposition(|&(offset, _)| offset <= at);
    let under = under.filter(|&i| VIEW.with_borrow(|v| v.local.get(i) == Some(&true)));
    let length_ms = under.map_or(0, |i| shown.clips[i].1 / 1000);
    state(win).set_split_every_length(length_ms);
}

fn bind_split_every(win: &MainWindow, app: &AppHandle) {
    let s = state(win);
    s.on_split_every_count(|length_ms, text| {
        part_minutes(&text).map_or(0, |m| segment_count(length_ms, m) as i32)
    });

    let w = win.as_weak();
    s.on_request_split_every(move || {
        let Some(win) = w.upgrade() else { return };
        if state(&win).get_split_every_length() > 0 {
            let minutes = VIEW.with_borrow(|v| v.settings.split_minutes);
            open_dialog(&win, SPLIT_EVERY, minutes.to_string().into());
        }
    });

    let (a, w) = (app.clone(), win.as_weak());
    s.on_split_every(move |text| {
        let Some(win) = w.upgrade() else { return };
        let s = state(&win);
        let length = s.get_split_every_length();
        if let Some(minutes) = part_minutes(&text)
            && !s.get_split_every_busy()
            && segment_count(length, minutes) > 1
        {
            s.set_split_every_busy(true);
            a.send(UiCommand::SplitEvery { minutes });
        }
    });

    let (a, w) = (app.clone(), win.as_weak());
    s.on_split_every_cancel(move || {
        let Some(win) = w.upgrade() else { return };
        if state(&win).get_split_every_busy() {
            state(&win).set_split_every_busy(false);
            a.send(UiCommand::CancelSplitEvery);
        }
    });
}

/// False: invalid input, nothing sent, the dialog stays open with an error.
pub fn submit_dialog(
    kind: i32,
    rename_target: Option<SegmentId>,
    text: &str,
    send: &mut impl FnMut(UiCommand),
) -> bool {
    let command = match kind {
        RENAME => {
            let name = text.trim();
            match rename_target {
                Some(id) if !name.is_empty() => UiCommand::Rename {
                    id,
                    name: name.to_string(),
                },
                _ => return false,
            }
        }
        SET_START | SET_END | GO_TO => {
            let Some(t) = parse_time(text) else {
                return false;
            };
            match kind {
                SET_START => UiCommand::SetStartAt(t),
                SET_END => UiCommand::SetEndAt(t),
                _ => UiCommand::GoTo(t),
            }
        }
        _ => return false,
    };
    send(command);
    true
}

fn open_dialog(win: &MainWindow, kind: i32, text: SharedString) {
    let s = state(win);
    s.set_segment_dialog_text(text);
    s.set_segment_dialog(kind);
}

pub fn bind_segments(win: &MainWindow, app: &AppHandle) {
    bind_split_every(win, app);
    let s = state(win);

    macro_rules! command {
        ($on:ident, $cmd:expr) => {{
            let a = app.clone();
            s.$on(move || a.send($cmd));
        }};
    }
    command!(on_undo, UiCommand::Undo);
    command!(on_redo, UiCommand::Redo);
    command!(on_insert_cut, UiCommand::InsertCut);
    command!(on_split_cut, UiCommand::SplitCut);
    command!(on_remove_cut, UiCommand::RemoveCut);
    command!(on_set_start, UiCommand::SetStart);
    command!(on_set_end, UiCommand::SetEnd);
    command!(on_clear_segments, UiCommand::ClearSegments);
    command!(on_capture_frame, UiCommand::CaptureFrame);

    let a = app.clone();
    s.on_select_segment(move |index| {
        if let Some(id) = VIEW.with_borrow(|v| segment_id_at(&v.segments, index)) {
            a.send(UiCommand::SelectSegment(id));
        }
    });

    let a = app.clone();
    s.on_delete_segment(move |index| {
        if let Some(id) = VIEW.with_borrow(|v| segment_id_at(&v.segments, index)) {
            a.send(UiCommand::RemoveSegment(id));
        }
    });

    let a = app.clone();
    s.on_move_segment(move |index, up| {
        let cmd = VIEW.with_borrow(|v| {
            let id = segment_id_at(&v.segments, index)?;
            let to = reorder_index(v.segments.len(), index, up)?;
            Some(UiCommand::Reorder { id, index: to })
        });
        if let Some(cmd) = cmd {
            a.send(cmd);
        }
    });

    let w = win.as_weak();
    s.on_request_rename(move |index| {
        let Some(win) = w.upgrade() else { return };
        let found = VIEW.with_borrow_mut(|v| {
            let seg = usize::try_from(index)
                .ok()
                .and_then(|i| v.segments.get(i))?;
            let (id, name) = (seg.id, seg.name.clone());
            v.rename_target = Some(id);
            Some((name, index + 1))
        });
        if let Some((name, number)) = found {
            let initial = if is_unnamed(&name) {
                String::new()
            } else {
                name
            };
            state(&win).set_segment_dialog_number(number);
            open_dialog(&win, RENAME, initial.into());
        }
    });

    let w = win.as_weak();
    s.on_set_start_at_time(move || {
        if let Some(win) = w.upgrade() {
            open_dialog(&win, SET_START, state(&win).get_position_text());
        }
    });
    let w = win.as_weak();
    s.on_set_end_at_time(move || {
        if let Some(win) = w.upgrade() {
            open_dialog(&win, SET_END, state(&win).get_position_text());
        }
    });
    let w = win.as_weak();
    s.on_go_to_typed_time(move || {
        if let Some(win) = w.upgrade() {
            open_dialog(&win, GO_TO, state(&win).get_position_text());
        }
    });

    let a = app.clone();
    let w = win.as_weak();
    s.on_submit_segment_dialog(move |text| {
        let Some(win) = w.upgrade() else {
            return false;
        };
        let kind = state(&win).get_segment_dialog();
        let target = VIEW.with_borrow(|v| v.rename_target);
        submit_dialog(kind, target, text.as_str(), &mut |c| a.send(c))
    });
}

pub fn on_event(win: &MainWindow, event: &SessionEvent) {
    let s = state(win);
    match event {
        SessionEvent::UndoState { can_undo, can_redo } => {
            s.set_can_undo(*can_undo);
            s.set_can_redo(*can_redo);
        }
        SessionEvent::SegmentsChanged(segments, selected) => {
            VIEW.with_borrow_mut(|v| v.segments = segments.clone());
            let rows: Vec<SegmentListRow> = segments
                .iter()
                .enumerate()
                .map(|(i, s)| row_of(i, s))
                .collect();
            let timeline_rows: Vec<SegmentRow> = rows
                .iter()
                .map(|r| SegmentRow {
                    name: r.name.clone(),
                    start_text: r.start_text.clone(),
                    end_text: r.end_text.clone(),
                    color: r.color,
                })
                .collect();
            s.set_segment_list(ModelRc::new(VecModel::from(rows)));
            s.set_segments(ModelRc::new(VecModel::from(timeline_rows)));
            let index = selected
                .and_then(|id| segments.iter().position(|g| g.id == id))
                .map_or(-1, |i| i as i32);
            s.set_selected_segment(index);
        }
        SessionEvent::SettingsChanged(settings) => {
            VIEW.with_borrow_mut(|v| v.settings = settings.clone());
        }
        SessionEvent::ProjectState(info) => {
            let local = info.clips.iter().map(|c| !remote::is_remote(&c.path));
            VIEW.with_borrow_mut(|v| v.local = local.collect());
            playhead_moved(win);
        }
        SessionEvent::SplitEveryDone if s.get_split_every_busy() => {
            s.set_split_every_busy(false);
            s.set_segment_dialog(0);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sharpcut_engine::{ClipId, TIMELINE_BASE};
    use sharpcut_media::Timestamp;

    fn micros(t: Timestamp) -> i64 {
        t.rescale(TIMELINE_BASE).pts
    }

    fn seg(id: u64, start_us: i64, end_us: Option<i64>) -> Segment {
        Segment {
            id: SegmentId(id),
            clip: ClipId(0),
            start: Timestamp::new(start_us, TIMELINE_BASE),
            end: end_us.map(|e| Timestamp::new(e, TIMELINE_BASE)),
            name: format!("s{id}"),
            color: Rgb(1, 2, 3),
        }
    }

    #[test]
    fn list_index_maps_to_segment_id() {
        let segs = [seg(7, 0, Some(10)), seg(9, 10, None)];
        assert_eq!(segment_id_at(&segs, 0), Some(SegmentId(7)));
        assert_eq!(segment_id_at(&segs, 1), Some(SegmentId(9)));
        assert_eq!(segment_id_at(&segs, 2), None);
        assert_eq!(segment_id_at(&segs, -1), None);
    }

    #[test]
    fn reorder_moves_one_step_and_edges_are_no_ops() {
        assert_eq!(reorder_index(3, 1, true), Some(0));
        assert_eq!(reorder_index(3, 1, false), Some(2));
        assert_eq!(reorder_index(3, 0, true), None);
        assert_eq!(reorder_index(3, 2, false), None);
        assert_eq!(reorder_index(1, 0, true), None);
        assert_eq!(reorder_index(1, 0, false), None);
        assert_eq!(reorder_index(3, 5, true), None);
        assert_eq!(reorder_index(3, -1, false), None);
        assert_eq!(reorder_index(0, 0, false), None);
    }

    fn run(kind: i32, target: Option<SegmentId>, text: &str) -> (bool, Vec<UiCommand>) {
        let mut sent = Vec::new();
        let ok = submit_dialog(kind, target, text, &mut |c| sent.push(c));
        (ok, sent)
    }

    #[test]
    fn typed_time_dialogs_send_the_parsed_time() {
        let (ok, sent) = run(SET_START, None, "1:02.5");
        assert!(ok);
        assert!(matches!(sent[..], [UiCommand::SetStartAt(t)] if micros(t) == 62_500_000));
        let (_, sent) = run(SET_END, None, "3");
        assert!(matches!(sent[..], [UiCommand::SetEndAt(t)] if micros(t) == 3_000_000));
        let (_, sent) = run(GO_TO, None, "00:00:01.000");
        assert!(matches!(sent[..], [UiCommand::GoTo(t)] if micros(t) == 1_000_000));
    }

    #[test]
    fn invalid_typed_time_sends_nothing() {
        for kind in [SET_START, SET_END, GO_TO] {
            for text in ["", "abc", "1:99", "-1"] {
                let (ok, sent) = run(kind, None, text);
                assert!(!ok && sent.is_empty(), "{kind} {text}");
            }
        }
    }

    #[test]
    fn closed_dialog_sends_nothing() {
        let (ok, sent) = run(0, None, "1");
        assert!(!ok && sent.is_empty());
    }

    #[test]
    fn rename_trims_and_needs_a_target_and_a_name() {
        let (ok, sent) = run(RENAME, Some(SegmentId(4)), "  Intro ");
        assert!(ok);
        assert!(
            matches!(&sent[..], [UiCommand::Rename { id: SegmentId(4), name }] if name == "Intro")
        );
        assert!(!run(RENAME, Some(SegmentId(4)), "   ").0);
        assert!(!run(RENAME, None, "x").0);
    }
}
