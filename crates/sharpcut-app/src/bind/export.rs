use sharpcut_media::remote;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::CONTAINERS;
use sharpcut_engine::export::source_container;
use sharpcut_engine::export::types::{
    Consent, ConsentItem, ExportMode, ExportPlan, ExportRequest, OnExists, OutputLocation,
    OutputPlan, StreamAction, StreamKey,
};
use sharpcut_engine::naming::{DEFAULT_CUT_MERGED_TEMPLATE, DEFAULT_CUT_TEMPLATE, TemplateIssue};
use sharpcut_engine::project::MediaRef;
use sharpcut_engine::session::{SessionEvent, UiCommand};
use sharpcut_engine::settings::{AfterMode, ExportSettings, Settings};
use sharpcut_engine::tools::{ToolCommand, TranscodeOptions};
use sharpcut_engine::{MessageKey, Segment, SegmentId};
use sharpcut_media::export::{Container, CutMode, SnapMode, StreamType, VideoMethod};
use sharpcut_media::transcode::RateControl;
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, VecModel};

use super::state;
use super::tools::options;
use crate::app::AppHandle;
use crate::message_text::message_text;
use crate::ui_bridge::format_time;
use crate::{
    ExportBlockerRow, ExportConsentRow, ExportOutputRow, ExportStreamRow, MainWindow, OptionsState,
    TemplateIssueRow,
};

const DEBOUNCE: Duration = Duration::from_millis(150);

// Dropdown order in export_dialog.slint.
const SNAPS: [SnapMode; 3] = [SnapMode::Nearest, SnapMode::Before, SnapMode::After];

/// Options that decide how a segment is cut; consent does not outlive them.
type MethodInputs = (i32, i32, i32, Vec<StreamKey>, bool);

#[derive(Default)]
struct Ctx {
    app: Option<AppHandle>,
    settings: Settings,
    segments: Vec<Segment>,
    clips: Vec<MediaRef>,
    request_id: u64,
    sent: Option<ExportRequest>,
    opening: u64,
    mode: usize,
    templates: [String; 2],
    chapters: [bool; 2],
    project_folder: Option<PathBuf>,
    streams: BTreeMap<StreamKey, StreamAction>,
    stream_keys: Vec<StreamKey>,
    consent: BTreeMap<SegmentId, Consent>,
    offered: BTreeMap<SegmentId, ConsentItem>,
    consent_ids: Vec<SegmentId>,
    method_inputs: Option<MethodInputs>,
    /// The option panel was reset for this opening.
    options_seeded: bool,
    /// Transcode's choices while this dialog has the panel.
    saved_options: Option<options::Saved>,
}

impl Ctx {
    /// The open project's working folder, else the default in Settings.
    fn working_folder(&self) -> Option<PathBuf> {
        sharpcut_engine::working_folder::resolve(
            self.project_folder.as_deref(),
            self.settings.export.working_folder.as_deref(),
        )
        .path
    }

    fn forget_consent(&mut self) {
        self.consent.clear();
        self.offered.clear();
        self.consent_ids.clear();
    }
}

thread_local! {
    static CTX: RefCell<Ctx> = RefCell::new(Ctx::default());
}

fn with<R>(f: impl FnOnce(&mut Ctx) -> R) -> R {
    CTX.with(|c| f(&mut c.borrow_mut()))
}

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

/// Index 0 of the dropdown is the source's own container.
fn container_at(index: i32) -> Option<Container> {
    let at = usize::try_from(index.checked_sub(1)?).ok()?;
    Some(*CONTAINERS.get(at).unwrap_or(&Container::Mkv))
}

fn container_index(container: Option<Container>) -> i32 {
    container
        .and_then(|c| CONTAINERS.iter().position(|v| *v == c))
        .map_or(0, |i| i as i32 + 1)
}

/// What the first clip's container stands for until a plan names the real one.
fn source_kind() -> Container {
    with(|c| {
        let clip = c
            .segments
            .first()
            .and_then(|seg| c.clips.iter().find(|m| m.id == seg.clip))
            .or(c.clips.first());
        clip.map_or(Container::Mkv, |m| source_container(&m.path))
    })
}

fn default_template(mode: usize) -> &'static str {
    [DEFAULT_CUT_TEMPLATE, DEFAULT_CUT_MERGED_TEMPLATE][mode]
}

/// The export the dialog would start unchanged, for a run without one. `source` is the first
/// segment's file; `folder` overrides where the settings save to.
pub fn saved_request(e: &ExportSettings, source: &Path, folder: Option<PathBuf>) -> ExportRequest {
    let merge = e.mode == ExportMode::Merge;
    let chapters = if merge {
        e.chapters_merge
    } else {
        e.chapters_separate
    };
    let mut request = default_request(e, source, PathBuf::new());
    request.mode = e.mode;
    request.cut_mode = e.cut_mode;
    request.same_as_source = e.container.is_none();
    request.chapters = chapters && request.container.supports_chapters();
    request.template = if merge {
        e.template_cut_merged.clone()
    } else {
        e.template_cut.clone()
    };
    request.location = if folder.is_some() {
        OutputLocation::WorkingFolder
    } else {
        e.location
    };
    request.working_folder = folder;
    request
}

/// The dialog's request for a default Separate keyframe export into `folder`.
pub fn default_request(e: &ExportSettings, source: &Path, folder: PathBuf) -> ExportRequest {
    let container = e.container.unwrap_or_else(|| source_container(source));
    ExportRequest {
        request_id: 1,
        mode: ExportMode::Separate,
        cut_mode: CutMode::Keyframe,
        snap: e.snap,
        container,
        same_as_source: false,
        chapters: e.chapters_separate && container.supports_chapters(),
        template: e.template_cut.clone(),
        location: OutputLocation::WorkingFolder,
        working_folder: Some(folder),
        on_exists: e.on_exists,
        write_log: e.write_log,
        after: AfterMode::Keep,
        consent: Default::default(),
        streams: Default::default(),
        segments: None,
        reencode: None,
    }
}

fn segment_label(win: &MainWindow, segments: &[Segment], id: SegmentId) -> String {
    let Some(i) = segments.iter().position(|s| s.id == id) else {
        return String::new();
    };
    state(win)
        .invoke_segment_label(segments[i].name.trim().into(), i as i32 + 1)
        .into()
}

/// The option panel has its own container while re-encoding.
fn container_of(win: &MainWindow) -> Container {
    let s = state(win);
    if s.get_export_reencode() {
        options::get().container
    } else {
        container_at(s.get_export_container()).unwrap_or_else(source_kind)
    }
}

/// The first time in a dialog: Transcode's last choices do not carry over.
fn seed_options(win: &MainWindow) {
    let s = state(win);
    if !s.get_export_reencode() || with(|c| std::mem::replace(&mut c.options_seeded, true)) {
        return;
    }
    let app = with(|c| c.app.clone());
    if let Some(app) = app {
        app.send(UiCommand::Tools(ToolCommand::DetectEncoders));
    }
    let saved = options::save();
    with(|c| c.saved_options = Some(saved));
    let source = source_kind();
    options::set(&TranscodeOptions {
        container: container_at(s.get_export_container()).unwrap_or(
            if CONTAINERS.contains(&source) {
                source
            } else {
                Container::Mkv
            },
        ),
        ..Default::default()
    });
}

fn show_estimate(win: &MainWindow, plan: &ExportPlan) {
    let text = match &plan.reencode {
        Some(o) if plan.est_total_bytes > 0 => {
            let rough = matches!(o.rate, RateControl::Quality(_));
            let tilde = if rough { "~" } else { "" };
            format!("{tilde}{}", options::size_text(plan.est_total_bytes))
        }
        _ => String::new(),
    };
    win.global::<OptionsState>().set_estimate(text.into());
}

fn publish_chapters(win: &MainWindow, planned_support: bool, container: Container) {
    let s = state(win);
    let supported = planned_support && container.supports_chapters();
    s.set_export_chapters_supported(supported);
    s.set_export_chapters_note(if supported {
        SharedString::new()
    } else {
        message_text(&MessageKey::ExportChaptersSkipped {
            container: container.label().into(),
        })
    });
}

/// Rows the plan lists, plus decided ones it no longer lists, so a choice can be changed.
fn publish_consent(win: &MainWindow, needed: &[ConsentItem]) {
    let (items, choices, segments) = with(|c| {
        let mut items = needed.to_vec();
        for (id, item) in &c.offered {
            if c.consent.contains_key(id) && !items.iter().any(|i| i.segment == *id) {
                items.push(item.clone());
            }
        }
        items.sort_by_key(|i| c.segments.iter().position(|s| s.id == i.segment));
        c.consent_ids = items.iter().map(|i| i.segment).collect();
        let choices: Vec<i32> = items
            .iter()
            .map(|i| match c.consent.get(&i.segment) {
                Some(Consent::Reencode) => 1,
                Some(Consent::UseKeyframe) => 2,
                None => 0,
            })
            .collect();
        (items, choices, c.segments.clone())
    });
    let rows = items
        .iter()
        .zip(choices)
        .map(|(i, choice)| {
            let label = segment_label(win, &segments, i.segment);
            // The planner names a missing encoder "-".
            let can_reencode = i.encoder != "-";
            let segment = if can_reencode {
                format!("{label} · {} → {}", i.codec, i.encoder)
            } else {
                format!("{label} · {}", i.codec)
            };
            ExportConsentRow {
                segment: segment.into(),
                detail: i.frames.to_string().into(),
                choice,
                can_reencode,
            }
        })
        .collect();
    state(win).set_export_consent(model(rows));
}

/// True when an agreement no longer matches what the plan would re-encode.
fn withdraw_outdated(needed: &[ConsentItem]) -> bool {
    with(|c| {
        let mut withdrawn = false;
        for item in needed {
            let changed = c.offered.get(&item.segment).is_some_and(|old| {
                (&old.codec, &old.encoder, old.frames) != (&item.codec, &item.encoder, item.frames)
            });
            if changed && c.consent.get(&item.segment) == Some(&Consent::Reencode) {
                c.consent.remove(&item.segment);
                withdrawn = true;
            }
            c.offered.insert(item.segment, item.clone());
        }
        withdrawn
    })
}

fn output_rows(win: &MainWindow, segments: &[Segment], plan: &ExportPlan) -> Vec<ExportOutputRow> {
    let mut rows = Vec::new();
    for output in &plan.outputs {
        rows.push(ExportOutputRow {
            name: output.file_name.as_str().into(),
            detail: SharedString::new(),
            warn: output.collides,
        });
        for part in &output.parts {
            let moved = part.actual_start != part.requested_start;
            let mut detail = format!(
                "{}  {}",
                segment_label(win, segments, part.segment),
                format_time(part.requested_start)
            );
            if moved {
                detail.push_str(&format!(" → {}", format_time(part.actual_start)));
            }
            let ms = (part.audio_offset_us as f64 / 1000.0).round() as i64;
            if ms != 0 {
                detail.push('\n');
                detail.push_str(&message_text(&MessageKey::ExportAvOffset { ms }));
            }
            let code = match part.video {
                VideoMethod::Copy => "@copy",
                VideoMethod::KeyframeSnap => "@snap",
                VideoMethod::EditList { .. } => "@editlist",
                VideoMethod::BoundaryReencode { .. } => "@reencode",
                VideoMethod::Reencode { .. } => "@full",
                VideoMethod::Unsupported(_) => "@unsupported",
            };
            let costly = matches!(
                part.video,
                VideoMethod::BoundaryReencode { .. } | VideoMethod::Unsupported(_)
            );
            rows.push(ExportOutputRow {
                name: code.into(),
                detail: detail.into(),
                warn: moved || costly,
            });
        }
    }
    rows
}

fn issue_row(template: &str, issue: &TemplateIssue) -> TemplateIssueRow {
    let column = |byte: usize| {
        template
            .get(..byte)
            .map_or(byte, |head| head.chars().count()) as i32
    };
    TemplateIssueRow {
        text: message_text(&issue.clone().into()),
        start: column(issue.span.start),
        end: column(issue.span.end),
    }
}

fn stream_rows(plan: &ExportPlan) -> Vec<ExportStreamRow> {
    let (clips, chosen) = with(|c| {
        c.stream_keys = plan.streams.iter().map(|s| s.key).collect();
        (c.clips.clone(), c.streams.clone())
    });
    plan.streams
        .iter()
        .map(|s| {
            let mut codec = format!("{} #{}", s.codec, s.key.index);
            if clips.len() > 1 {
                let name = clips
                    .iter()
                    .find(|c| c.id == s.key.clip)
                    .map(|c| remote::name(&c.path));
                if let Some(name) = name.as_ref().and_then(|p| p.file_name()) {
                    codec.push_str(&format!(" · {}", name.to_string_lossy()));
                }
            }
            let label = match s.kind {
                StreamType::Video => "@video",
                StreamType::Audio => "@audio",
                StreamType::Subtitle => "@subtitle",
                StreamType::Data => "@data",
                StreamType::AttachedPic => "@picture",
                StreamType::Attachment => "@attachment",
            };
            ExportStreamRow {
                label: label.into(),
                codec: codec.into(),
                action: i32::from(chosen.get(&s.key) == Some(&StreamAction::Drop)),
                compatible: s.compatible,
            }
        })
        .collect()
}

fn file_name(output: Option<&OutputPlan>) -> SharedString {
    output
        .map(|o| o.file_name.as_str().into())
        .unwrap_or_default()
}

fn show_plan(win: &MainWindow, plan: &ExportPlan) {
    let s = state(win);
    s.set_export_busy(false);
    let withdrawn = withdraw_outdated(&plan.consent_needed);
    let segments = with(|c| c.segments.clone());
    publish_consent(win, &plan.consent_needed);
    s.set_export_outputs(model(output_rows(win, &segments, plan)));
    s.set_export_streams(model(stream_rows(plan)));
    s.set_export_blockers(model(
        plan.blockers
            .iter()
            .map(|b| ExportBlockerRow {
                kind: b.kind as i32,
                text: message_text(&b.message),
            })
            .collect(),
    ));
    s.set_export_warnings(model(plan.warnings.iter().map(message_text).collect()));
    let template = s.get_export_template();
    s.set_export_template_issues(model(
        plan.template_issues
            .iter()
            .map(|i| issue_row(&template, i))
            .collect(),
    ));
    s.set_export_preview_first(file_name(plan.outputs.first()));
    s.set_export_preview_last(file_name(plan.outputs.last()));
    publish_chapters(win, plan.chapters_supported, plan.container);
    show_estimate(win, plan);
    s.set_export_can_start(plan.can_start());
    if withdrawn {
        changed(win);
    }
    // Last: a size preset may follow the source, which asks for a new plan.
    if s.get_export_reencode() {
        options::set_source(plan.sources.first().map(|src| {
            let mut video = src.video.clone();
            video.hdr = plan.sources.iter().any(|s| s.video.hdr);
            video
        }));
    }
}

fn request(win: &MainWindow) -> ExportRequest {
    let s = state(win);
    let reencode = s.get_export_reencode().then(options::get);
    let picked = container_at(s.get_export_container());
    let same_as_source = reencode.is_none() && picked.is_none();
    let container = match (&reencode, picked) {
        (Some(o), _) => o.container,
        (None, Some(c)) => c,
        (None, None) => source_kind(),
    };
    let chapters = s.get_export_chapters() && s.get_export_chapters_supported();
    let template = s.get_export_template().to_string();
    let mode = if s.get_export_mode() == 1 {
        ExportMode::Merge
    } else {
        ExportMode::Separate
    };
    let cut_mode = if s.get_export_cut_mode() == 1 {
        CutMode::Exact
    } else {
        CutMode::Keyframe
    };
    let snap = *SNAPS
        .get(s.get_export_snap() as usize)
        .unwrap_or(&SnapMode::Before);
    let location = if s.get_export_location() == 1 {
        OutputLocation::WorkingFolder
    } else {
        OutputLocation::NextToSource
    };
    let on_exists = if s.get_export_on_exists() == 1 {
        OnExists::Overwrite
    } else {
        OnExists::AutoNumber
    };
    let write_log = s.get_export_write_log();
    let after = super::after::mode(s.get_export_after());
    with(|c| ExportRequest {
        request_id: c.request_id,
        mode,
        cut_mode,
        snap,
        container,
        same_as_source,
        chapters,
        template,
        location,
        working_folder: c.working_folder(),
        on_exists,
        consent: c.consent.clone(),
        streams: c.streams.clone(),
        segments: None,
        write_log,
        after,
        reencode,
    })
}

fn send_prepare(win: &MainWindow) {
    let req = request(win);
    let app = with(|c| {
        c.sent = Some(req.clone());
        c.app.clone()
    });
    if let Some(app) = app {
        app.send(UiCommand::ExportPrepare(req));
    }
}

/// Invalidates the shown plan at once; the request itself goes out after the debounce.
fn schedule(win: &MainWindow) {
    state(win).set_export_can_start(false);
    let id = with(|c| {
        c.request_id += 1;
        c.request_id
    });
    let weak = win.as_weak();
    Timer::single_shot(DEBOUNCE, move || {
        let Some(win) = weak.upgrade() else { return };
        if state(&win).get_export_open() && with(|c| c.request_id) == id {
            send_prepare(&win);
        }
    });
}

/// Pulls the choices the dialog writes into its row models.
fn read_choices(win: &MainWindow) {
    let s = state(win);
    let consent = s.get_export_consent();
    let streams = s.get_export_streams();
    with(|c| {
        for (id, row) in c.consent_ids.iter().zip(consent.iter()) {
            match row.choice {
                1 => c.consent.insert(*id, Consent::Reencode),
                2 => c.consent.insert(*id, Consent::UseKeyframe),
                _ => c.consent.remove(id),
            };
        }
        for (key, row) in c.stream_keys.iter().zip(streams.iter()) {
            if row.action == 1 {
                c.streams.insert(*key, StreamAction::Drop);
            } else {
                c.streams.remove(key);
            }
        }
    });
}

fn method_inputs(win: &MainWindow) -> MethodInputs {
    let s = state(win);
    (
        s.get_export_mode(),
        s.get_export_cut_mode(),
        s.get_export_container(),
        with(|c| c.streams.keys().copied().collect()),
        s.get_export_reencode(),
    )
}

fn changed(win: &MainWindow) {
    let s = state(win);
    read_choices(win);

    let mode = usize::from(s.get_export_mode() == 1);
    let template: String = s.get_export_template().into();
    let chapters = s.get_export_chapters();
    let swapped = with(|c| {
        (c.mode != mode).then(|| {
            c.templates[c.mode] = template;
            c.chapters[c.mode] = chapters;
            c.mode = mode;
            (c.templates[mode].clone(), c.chapters[mode])
        })
    });
    if let Some((template, chapters)) = swapped {
        s.set_export_template(template.into());
        s.set_export_template_default(default_template(mode).into());
        s.set_export_chapters(chapters);
        s.set_export_template_issues(Default::default());
    }
    seed_options(win);
    publish_chapters(win, true, container_of(win));
    if !s.get_export_reencode() {
        win.global::<OptionsState>().set_estimate("".into());
    }

    let inputs = method_inputs(win);
    let reset = with(|c| {
        let reset = c.method_inputs.as_ref().is_some_and(|old| *old != inputs);
        c.method_inputs = Some(inputs);
        if reset {
            c.forget_consent();
        }
        reset
    });
    if reset {
        s.set_export_consent(Default::default());
    }
    schedule(win);
}

fn open(win: &MainWindow) {
    let s = state(win);
    if s.get_export_open() || s.get_export_progress_open() {
        return;
    }
    let Some((e, after, source, remote)) = with(|c| {
        let clip = c
            .segments
            .first()
            .and_then(|seg| c.clips.iter().find(|m| m.id == seg.clip))
            .or(c.clips.first())?;
        let remote = c.clips.iter().any(|m| remote::is_remote(&m.path));
        Some((
            c.settings.export.clone(),
            c.settings.after.export,
            source_container(&clip.path),
            remote,
        ))
    }) else {
        return;
    };
    let mode = usize::from(e.mode == ExportMode::Merge);
    let templates = [e.template_cut.clone(), e.template_cut_merged.clone()];
    let chapters = [e.chapters_separate, e.chapters_merge];

    s.set_export_mode(mode as i32);
    s.set_export_cut_mode(i32::from(e.cut_mode == CutMode::Exact));
    s.set_export_snap(SNAPS.iter().position(|v| *v == e.snap).unwrap_or(1) as i32);
    s.set_export_container(container_index(e.container));
    s.set_export_chapters(chapters[mode]);
    s.set_export_template(templates[mode].as_str().into());
    s.set_export_template_default(default_template(mode).into());
    s.set_export_remote(remote);
    s.set_export_location(i32::from(
        remote || e.location == OutputLocation::WorkingFolder,
    ));
    s.set_export_on_exists(i32::from(e.on_exists == OnExists::Overwrite));
    s.set_export_write_log(e.write_log);
    s.set_export_after(super::after::index(after));
    show_working_folder(win);
    s.set_export_reencode(false);
    options::set_source(None);
    s.set_export_busy(false);
    s.set_export_can_start(false);
    s.set_export_outputs(Default::default());
    s.set_export_blockers(Default::default());
    s.set_export_warnings(Default::default());
    s.set_export_consent(Default::default());
    s.set_export_streams(Default::default());
    s.set_export_template_issues(Default::default());
    s.set_export_preview_first(SharedString::new());
    s.set_export_preview_last(SharedString::new());
    publish_chapters(win, true, e.container.unwrap_or(source));

    with(|c| {
        c.opening += 1;
        c.request_id += 1;
        c.mode = mode;
        c.templates = templates;
        c.chapters = chapters;
        c.streams.clear();
        c.stream_keys.clear();
        c.forget_consent();
        c.options_seeded = false;
    });
    let inputs = method_inputs(win);
    with(|c| c.method_inputs = Some(inputs));
    s.set_export_open(true);
    send_prepare(win);
}

fn close(win: &MainWindow) {
    state(win).set_export_open(false);
    options::set_source(None);
    with(|c| {
        c.request_id += 1;
        c.sent = None;
    });
    if let Some(saved) = with(|c| c.saved_options.take()) {
        options::restore(saved);
    }
}

fn start(win: &MainWindow) {
    let s = state(win);
    if !s.get_export_open() || !s.get_export_can_start() {
        return;
    }
    let Some((app, req)) = with(|c| {
        let req = c.sent.clone().filter(|r| r.request_id == c.request_id)?;
        Some((c.app.clone()?, req))
    }) else {
        return;
    };
    let remembered = (!s.get_export_reencode())
        .then(|| container_at(s.get_export_container()))
        .and_then(|picked| {
            with(|c| {
                (c.settings.export.container != picked).then(|| {
                    let mut next = c.settings.clone();
                    next.export.container = picked;
                    next
                })
            })
        });
    if let Some(next) = remembered {
        app.send(UiCommand::UpdateSettings(next));
    }
    close(win);
    s.set_export_done(false);
    s.set_export_cancelling(false);
    s.set_export_progress(0.0);
    s.set_export_progress_text(SharedString::new());
    s.set_export_summary(SharedString::new());
    s.set_export_results(Default::default());
    s.set_export_progress_open(true);
    app.send(UiCommand::ExportStart(req));
}

fn show_working_folder(win: &MainWindow) {
    let folder = with(|c| c.working_folder());
    state(win).set_export_working_folder(
        folder
            .map(|p| p.display().to_string())
            .unwrap_or_default()
            .into(),
    );
}

/// Sets the project's own folder; the plan follows when the session answers.
fn pick_folder(win: &MainWindow) {
    let weak = win.as_weak();
    let opening = with(|c| c.opening);
    let _ = slint::spawn_local(async move {
        let Some(picked) = rfd::AsyncFileDialog::new().pick_folder().await else {
            return;
        };
        let Some(win) = weak.upgrade() else { return };
        if !state(&win).get_export_open() || with(|c| c.opening) != opening {
            return;
        }
        if let Some(app) = with(|c| c.app.clone()) {
            app.send(UiCommand::SetWorkingFolder(Some(
                picked.path().to_path_buf(),
            )));
        }
    });
}

fn revert_template(win: &MainWindow) {
    let mode = with(|c| c.mode);
    state(win).set_export_template(default_template(mode).into());
    changed(win);
}

pub fn bind_export(win: &MainWindow, app: &AppHandle) {
    with(|c| c.app = Some(app.clone()));
    let s = state(win);
    let on = |f: fn(&MainWindow)| {
        let weak = win.as_weak();
        move || {
            if let Some(win) = weak.upgrade() {
                f(&win);
            }
        }
    };
    s.on_export(on(open));
    s.on_export_changed(on(|win| {
        state(win).set_dialog_edited(true);
        changed(win);
    }));
    s.on_export_start(on(start));
    s.on_export_close(on(close));
    s.on_export_revert_template(on(revert_template));
    s.on_export_pick_folder(on(pick_folder));
    let weak = win.as_weak();
    options::on_change(move || {
        if let Some(win) = weak.upgrade() {
            let s = state(&win);
            if s.get_export_open() && s.get_export_reencode() {
                changed(&win);
            }
        }
    });
}

pub fn on_event(win: &MainWindow, event: &SessionEvent) {
    let s = state(win);
    match event {
        SessionEvent::SettingsChanged(settings) => {
            with(|c| c.settings = settings.clone());
            show_working_folder(win);
        }
        SessionEvent::ProjectState(info) => {
            let moved = with(|c| {
                c.clips = info.clips.clone();
                std::mem::replace(&mut c.project_folder, info.working_folder.clone())
                    != info.working_folder
            });
            show_working_folder(win);
            if moved && s.get_export_open() {
                changed(win);
            }
            if info.clips.is_empty() && s.get_export_open() {
                close(win);
            }
        }
        SessionEvent::SegmentsChanged(segments, _) => {
            let edited = with(|c| {
                let edited = c.segments != *segments;
                if edited {
                    c.segments = segments.clone();
                    c.forget_consent();
                }
                edited
            });
            if edited && s.get_export_open() {
                s.set_export_consent(Default::default());
                changed(win);
            }
        }
        SessionEvent::ExportScanning if s.get_export_open() => s.set_export_busy(true),
        SessionEvent::ExportPlan(plan)
            if s.get_export_open() && plan.request_id == with(|c| c.request_id) =>
        {
            show_plan(win, plan);
        }
        _ => {}
    }
}
