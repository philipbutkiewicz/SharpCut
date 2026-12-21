use std::cell::RefCell;
use std::future::Future;
use std::path::PathBuf;
use std::rc::Rc;

use sharpcut_engine::MessageKey;
use sharpcut_engine::session::SessionEvent;
use sharpcut_engine::settings::{ExportSettings, Settings};
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::message_text::{message_text, template_column};
use crate::settings_export_model::{Check, Choices, check};
use crate::{AppState, MainWindow, TemplateIssueRow};

pub type Picked = Box<dyn FnOnce(Option<PathBuf>)>;
pub type Pick = Rc<dyn Fn(Picked)>;

#[derive(Default)]
struct Ctx {
    /// None until the Session has reported its settings, so defaults never overwrite them.
    latest: Option<Settings>,
    /// The dialog's edits, stored by its apply path.
    draft: Option<ExportSettings>,
}

thread_local! {
    static CTX: RefCell<Ctx> = RefCell::new(Ctx::default());
}

fn state(win: &MainWindow) -> AppState<'_> {
    win.global::<AppState>()
}

fn issue_rows(check: &Check) -> ModelRc<TemplateIssueRow> {
    let rows: Vec<TemplateIssueRow> = check
        .issues
        .iter()
        .map(|i| TemplateIssueRow {
            text: message_text(&MessageKey::from(i.clone())),
            start: i.span.start as i32,
            end: i.span.end as i32,
        })
        .collect();
    ModelRc::new(VecModel::from(rows))
}

fn choices(s: &AppState) -> Choices {
    Choices {
        mode: s.get_settings_export_mode(),
        cut_mode: s.get_settings_export_cut_mode(),
        snap: s.get_settings_export_snap(),
        container: s.get_settings_export_container(),
        chapters_merge: s.get_settings_export_chapters_merge(),
        chapters_separate: s.get_settings_export_chapters_separate(),
        location: s.get_settings_export_location(),
        on_exists: s.get_settings_export_on_exists(),
        capture_format: s.get_settings_export_capture_format(),
        write_log: s.get_settings_export_write_log(),
    }
}

fn show_choices(s: &AppState, export: &ExportSettings) {
    let c = Choices::of(export);
    s.set_settings_export_mode(c.mode);
    s.set_settings_export_cut_mode(c.cut_mode);
    s.set_settings_export_snap(c.snap);
    s.set_settings_export_container(c.container);
    s.set_settings_export_chapters_merge(c.chapters_merge);
    s.set_settings_export_chapters_separate(c.chapters_separate);
    s.set_settings_export_location(c.location);
    s.set_settings_export_on_exists(c.on_exists);
    s.set_settings_export_capture_format(c.capture_format);
    s.set_settings_export_write_log(c.write_log);
    let folder = export.working_folder.as_ref();
    s.set_settings_export_working_folder(
        folder
            .map(|p| p.display().to_string())
            .unwrap_or_default()
            .into(),
    );
}

/// Issues and previews for what the two fields hold now.
fn validate(win: &MainWindow) -> (Check, Check) {
    let s = state(win);
    let mut picked = ExportSettings::default();
    choices(&s).apply_to(&mut picked);
    let cut = check(
        &s.get_settings_export_template_cut(),
        false,
        picked.container,
    );
    let merged = check(
        &s.get_settings_export_template_merged(),
        true,
        picked.container,
    );
    let columns = |template: &str, check: &Check| {
        let columns: Vec<i32> = check
            .issues
            .iter()
            .map(|i| template_column(template, i.span.start))
            .collect();
        ModelRc::new(VecModel::from(columns))
    };
    s.set_settings_export_template_cut_issue_columns(columns(
        &s.get_settings_export_template_cut(),
        &cut,
    ));
    s.set_settings_export_template_merged_issue_columns(columns(
        &s.get_settings_export_template_merged(),
        &merged,
    ));
    s.set_settings_export_invalid(!cut.issues.is_empty() || !merged.issues.is_empty());
    s.set_settings_export_template_cut_issues(issue_rows(&cut));
    s.set_settings_export_template_cut_preview_first(cut.first.as_str().into());
    s.set_settings_export_template_cut_preview_last(cut.last.as_str().into());
    s.set_settings_export_template_merged_issues(issue_rows(&merged));
    s.set_settings_export_template_merged_preview_first(merged.first.as_str().into());
    s.set_settings_export_template_merged_preview_last(merged.last.as_str().into());
    (cut, merged)
}

fn edit(f: impl FnOnce(&mut ExportSettings, &ExportSettings)) {
    CTX.with_borrow_mut(|c| {
        let Some(latest) = &c.latest else { return };
        f(
            c.draft.get_or_insert_with(|| latest.export.clone()),
            &latest.export,
        );
    });
}

fn changed(win: &MainWindow) {
    let (cut, merged) = validate(win);
    let s = state(win);
    let choices = choices(&s);
    let cut_text = s.get_settings_export_template_cut();
    let merged_text = s.get_settings_export_template_merged();
    edit(|draft, stored| {
        choices.apply_to(draft);
        // An invalid template keeps the stored one, not the last valid keystroke.
        draft.template_cut = if cut.issues.is_empty() {
            cut_text.into()
        } else {
            stored.template_cut.clone()
        };
        draft.template_cut_merged = if merged.issues.is_empty() {
            merged_text.into()
        } else {
            stored.template_cut_merged.clone()
        };
    });
}

/// 0 reverts the cut template, 1 the merged one.
fn revert(win: &MainWindow, which: i32) {
    let s = state(win);
    let default = ExportSettings::default();
    match which {
        0 => s.set_settings_export_template_cut(default.template_cut.into()),
        1 => s.set_settings_export_template_merged(default.template_cut_merged.into()),
        _ => return,
    }
    changed(win);
}

fn show_all(win: &MainWindow, export: &ExportSettings) {
    let s = state(win);
    show_choices(&s, export);
    s.set_settings_export_template_cut(export.template_cut.as_str().into());
    s.set_settings_export_template_merged(export.template_cut_merged.as_str().into());
    validate(win);
}

/// Called when the settings dialog opens: drops whatever was not applied.
pub fn open(win: &MainWindow) {
    let stored = CTX.with_borrow_mut(|c| {
        c.draft = c.latest.as_ref().map(|l| l.export.clone());
        c.draft.clone()
    });
    if let Some(export) = stored {
        show_all(win, &export);
    }
}

/// The template issues are on screen while the settings dialog applies a language.
pub fn retranslate(win: &MainWindow) {
    if CTX.with_borrow(|c| c.draft.is_some()) {
        validate(win);
    }
}

pub fn close() {
    CTX.with_borrow_mut(|c| c.draft = None);
}

/// The export settings to store when the dialog's edits differ from the stored ones.
pub fn edited() -> Option<ExportSettings> {
    CTX.with_borrow(|c| {
        let draft = c.draft.as_ref()?;
        (*draft != c.latest.as_ref()?.export).then(|| draft.clone())
    })
}

fn spawn_dialog(future: impl Future<Output = ()> + 'static) {
    let _ = slint::spawn_local(future);
}

fn pick_folder(done: Picked) {
    spawn_dialog(async move {
        let picked = rfd::AsyncFileDialog::new().pick_folder().await;
        done(picked.map(|f| f.path().to_path_buf()));
    });
}

pub fn bind_settings_export(win: &MainWindow) {
    bind_with(win, Rc::new(pick_folder));
}

pub fn bind_with(win: &MainWindow, pick: Pick) {
    CTX.set(Ctx::default());
    let s = state(win);
    let default = ExportSettings::default();
    s.set_settings_export_template_cut_default(default.template_cut.into());
    s.set_settings_export_template_merged_default(default.template_cut_merged.into());

    let w = win.as_weak();
    s.on_settings_export_changed(move || {
        if let Some(win) = w.upgrade() {
            changed(&win);
        }
    });
    let w = win.as_weak();
    s.on_settings_export_revert_template(move |which| {
        if let Some(win) = w.upgrade() {
            revert(&win, which);
        }
    });
    let w = win.as_weak();
    s.on_settings_export_pick_folder(move || {
        let w = w.clone();
        pick(Box::new(move |folder| {
            let (Some(win), Some(folder)) = (w.upgrade(), folder) else {
                return;
            };
            state(&win).set_settings_export_working_folder(folder.display().to_string().into());
            edit(|draft, _| draft.working_folder = Some(folder));
        }));
    });
}

pub fn on_event(win: &MainWindow, event: &SessionEvent) {
    let SessionEvent::SettingsChanged(settings) = event else {
        return;
    };
    let prev = CTX.with_borrow_mut(|c| c.latest.replace(settings.clone()));
    let prev = prev.map(|p| p.export);
    let export = &settings.export;
    // Unapplied edits stay while the stored export settings have not moved.
    if prev.as_ref() == Some(export) {
        return;
    }
    CTX.with_borrow_mut(|c| {
        if c.draft.is_some() {
            c.draft = Some(export.clone());
        }
    });
    let s = state(win);
    show_choices(&s, export);
    // A template still being typed stays unless the stored one moved.
    if prev.as_ref().map(|p| &p.template_cut) != Some(&export.template_cut) {
        s.set_settings_export_template_cut(export.template_cut.as_str().into());
    }
    if prev.as_ref().map(|p| &p.template_cut_merged) != Some(&export.template_cut_merged) {
        s.set_settings_export_template_merged(export.template_cut_merged.as_str().into());
    }
    validate(win);
}
