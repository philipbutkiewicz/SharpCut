//! Questions and results about the source files of finished runs.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sharpcut_engine::disposal::{Keep, Removal};
use sharpcut_engine::session::{Confirm, DisposalCommand, DisposalEvent, SessionEvent, UiCommand};
use slint::{ComponentHandle, ModelRc, Timer, TimerMode, VecModel};

use super::state;
use super::tools::options::size_text;
use crate::app::AppHandle;
use crate::{DisposalRow, DisposalState, MainWindow};

const POLL: Duration = Duration::from_millis(500);

const MOVED: i32 = 1;
const DELETED: i32 = 2;
const FAILED: i32 = 3;

enum Item {
    Ask(Box<Confirm>),
    Report(Report),
}

struct Report {
    kind: i32,
    count: i32,
    name: String,
    rows: Vec<DisposalRow>,
}

#[derive(Default)]
struct View {
    app: Option<AppHandle>,
    items: VecDeque<Item>,
    asking: Option<u64>,
}

thread_local! {
    static VIEW: RefCell<View> = RefCell::new(View::default());
    static WATCH: Timer = Timer::default();
}

fn name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

fn keep_code(keep: &Keep) -> i32 {
    10 + match keep {
        Keep::Unfinished => 0,
        Keep::NoOutput => 1,
        Keep::IsOutput => 2,
        Keep::Open => 3,
        Keep::InUse => 4,
        Keep::Remote => 5,
        Keep::Missing => 6,
        Keep::NotAFile => 7,
        Keep::Unlistable => 8,
        Keep::Changed => 9,
        Keep::Damaged => 10,
    }
}

fn kept_rows(kept: &[(PathBuf, Keep)]) -> Vec<DisposalRow> {
    kept.iter()
        .map(|(path, keep)| DisposalRow {
            name: name(path).into(),
            detail: "".into(),
            status: keep_code(keep),
        })
        .collect()
}

fn model(rows: Vec<DisposalRow>) -> ModelRc<DisposalRow> {
    ModelRc::new(VecModel::from(rows))
}

fn report_of(event: &DisposalEvent) -> Option<Report> {
    let (kind, count, name_, mut rows) = match event {
        DisposalEvent::Confirm(_) => return None,
        DisposalEvent::Listed {
            list, count, kept, ..
        } => (1, *count, name(list), kept_rows(kept)),
        DisposalEvent::ListFailed { error, .. } => (2, 0, error.clone(), Vec::new()),
        DisposalEvent::NoneLeft { kept, .. } => (0, 0, String::new(), kept_rows(kept)),
        DisposalEvent::Removed { results, kept, .. } => {
            let done = results
                .iter()
                .filter(|r| matches!(r.result, Removal::Trashed | Removal::Deleted))
                .count();
            let rows = results
                .iter()
                .map(|r| {
                    let (status, detail) = match &r.result {
                        Removal::Trashed => (MOVED, String::new()),
                        Removal::Deleted => (DELETED, String::new()),
                        Removal::Kept(k) => (keep_code(k), String::new()),
                        Removal::Failed(e) => (FAILED, e.clone()),
                    };
                    DisposalRow {
                        name: name(&r.path).into(),
                        detail: detail.into(),
                        status,
                    }
                })
                .chain(kept_rows(kept))
                .collect();
            (3, done, String::new(), rows)
        }
    };
    rows.retain(|r| r.status != 0);
    Some(Report {
        kind,
        count: count as i32,
        name: name_,
        rows,
    })
}

/// A report that says nothing a toast does not.
fn plain(report: &Report) -> bool {
    report.rows.iter().all(|r| r.status == MOVED) && report.kind != 2
}

fn show_next(win: &MainWindow, force: bool) {
    let s = win.global::<DisposalState>();
    if s.get_asking() || s.get_reporting() {
        return;
    }
    if !force && state(win).get_modal_open() {
        return;
    }
    let Some(item) = VIEW.with_borrow_mut(|v| v.items.pop_front()) else {
        return;
    };
    match item {
        Item::Ask(c) => {
            VIEW.with_borrow_mut(|v| v.asking = Some(c.run));
            let files = c
                .files
                .iter()
                .map(|f| DisposalRow {
                    name: name(&f.path).into(),
                    detail: size_text(f.size).into(),
                    status: 0,
                })
                .collect();
            s.set_count(c.files.len() as i32);
            s.set_size(size_text(c.files.iter().map(|f| f.size).sum()).into());
            s.set_permanent(c.permanent.len() as i32);
            s.set_files(model(files));
            s.set_kept(model(kept_rows(&c.kept)));
            s.set_asking(true);
        }
        Item::Report(r) => {
            s.set_report_kind(r.kind);
            s.set_report_count(r.count);
            s.set_report_name(r.name.into());
            s.set_rows(model(r.rows));
            s.set_reporting(true);
        }
    }
    state(win).set_disposal_open(true);
    count_waiting(win);
}

fn count_waiting(win: &MainWindow) {
    let waiting = VIEW.with_borrow(|v| v.items.len());
    win.global::<DisposalState>().set_waiting(waiting as i32);
}

fn finished(win: &MainWindow) {
    state(win).set_disposal_open(false);
    show_next(win, false);
}

pub fn bind(win: &MainWindow, app: &AppHandle) {
    VIEW.with_borrow_mut(|v| v.app = Some(app.clone()));
    let s = win.global::<DisposalState>();
    let weak = win.as_weak();
    s.on_answered(move |delete| {
        let Some(win) = weak.upgrade() else { return };
        win.global::<DisposalState>().set_asking(false);
        if let Some((app, run)) = VIEW.with_borrow_mut(|v| Some((v.app.clone()?, v.asking.take()?)))
        {
            app.send(UiCommand::Disposal(DisposalCommand::Answer { run, delete }));
        }
        finished(&win);
    });
    let weak = win.as_weak();
    s.on_result_closed(move || {
        let Some(win) = weak.upgrade() else { return };
        win.global::<DisposalState>().set_reporting(false);
        finished(&win);
    });
    let weak = win.as_weak();
    s.on_review(move || {
        if let Some(win) = weak.upgrade() {
            show_next(&win, true);
        }
    });
    let weak = win.as_weak();
    WATCH.with(|t| {
        t.start(TimerMode::Repeated, POLL, move || {
            if let Some(win) = weak.upgrade() {
                show_next(&win, false);
            }
        });
    });
}

pub fn on_event(win: &MainWindow, event: &SessionEvent) {
    let SessionEvent::Disposal(event) = event else {
        return;
    };
    if let DisposalEvent::Confirm(c) = event {
        VIEW.with_borrow_mut(|v| v.items.push_back(Item::Ask(c.clone())));
    } else if let Some(report) = report_of(event) {
        if plain(&report) {
            let (kind, count, name) = (report.kind, report.count, report.name);
            let text = move |win: &MainWindow| {
                win.global::<DisposalState>()
                    .invoke_summary(kind, count, name.as_str().into())
            };
            return super::status::toast(win, text, false);
        }
        VIEW.with_borrow_mut(|v| v.items.push_back(Item::Report(report)));
    }
    show_next(win, false);
    count_waiting(win);
}
