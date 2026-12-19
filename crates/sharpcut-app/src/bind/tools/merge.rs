//! The Merge dialog.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use sharpcut_engine::MessageKey;
use sharpcut_engine::export::same_source::{self, Resolved};
use sharpcut_engine::export::types::OnExists;
use sharpcut_engine::naming::DEFAULT_MERGED_TEMPLATE;
use sharpcut_engine::session::UiCommand;
use sharpcut_engine::tools::{
    Destination, InputInfo, OutputTrack, ToolCommand, ToolEvent, ToolIssue, ToolPreview,
    ToolRequest, ToolSpec, TrackCell, TrackLayout, TranscodeOptions,
};
use sharpcut_media::export::streams::SourceStream;
use sharpcut_media::export::{Container, StreamType};
use sharpcut_media::transcode::{AudioCodec, AudioTarget, VideoCodec};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel, Weak};

use super::inputs::{self, Tool};
use super::options;
use crate::app::AppHandle;
use crate::bind::{project, state};
use crate::message_text::message_text;
use crate::{InputsState, JobsState, MainWindow, MergeCell, MergeState, MergeTrack};

const FOLLOW: i32 = 0;
const KEEP_ALL: i32 = 1;
const CUSTOM: i32 = 2;

#[derive(Default)]
struct View {
    app: Option<AppHandle>,
    win: Weak<MainWindow>,
    open: bool,
    request: u64,
    /// The Enqueue waiting for its answer.
    enqueue: Option<u64>,
    /// Inputs of the last request.
    asked: Vec<u64>,
    /// The last preview and the inputs its cells refer to.
    preview: Option<(Vec<u64>, ToolPreview)>,
    current: bool,
    custom: Vec<OutputTrack>,
    followed: Option<u64>,
    folder: Option<PathBuf>,
    reencoding: bool,
    /// The panel's options from before re-encoding, to give back.
    previous: Option<TranscodeOptions>,
    /// One per opening, so the previewed name is the one written.
    epoch_ms: u64,
}

thread_local! {
    static VIEW: RefCell<View> = RefCell::new(View::default());
}

fn window() -> Option<MainWindow> {
    VIEW.with_borrow(|v| v.win.upgrade())
}

fn is_open() -> bool {
    VIEW.with_borrow(|v| v.open)
}

fn edited() {
    if let Some(win) = window() {
        crate::bind::mark_edited(&win);
    }
}

pub fn bind(win: &MainWindow, app: &AppHandle) {
    VIEW.with_borrow_mut(|v| {
        *v = View {
            app: Some(app.clone()),
            win: win.as_weak(),
            ..View::default()
        }
    });
    let s = win.global::<MergeState>();
    s.on_open(|| open(project::open_clips()));
    s.on_open_with(|files| open(files.iter().map(|f| f.as_str().into()).collect()));
    s.on_changed(|| {
        edited();
        changed();
    });
    s.on_set_layout(|layout| {
        edited();
        set_layout(layout);
    });
    s.on_set_cell(|track, file, choice| {
        edited();
        set_cell(track, file, choice);
    });
    s.on_remove_track(|track| {
        edited();
        remove_track(track);
    });
    s.on_add_track(|kind| {
        edited();
        add_track(kind);
    });
    s.on_pick_folder(pick_folder);
    s.on_start(start);
    s.on_close(close);
    s.on_reencode(reencode);
    s.on_lossless(|| {
        leave_reencode();
        request(false);
    });
    inputs::on_change(inputs_changed);
    options::on_change(options_changed);
}

fn open(files: Vec<PathBuf>) {
    let Some(win) = window() else { return };
    let export = project::export_settings();
    let s = win.global::<MergeState>();
    leave_reencode();
    VIEW.with_borrow_mut(|v| {
        v.open = false;
        v.enqueue = None;
        v.preview = None;
        v.current = false;
        v.custom.clear();
        v.followed = None;
        v.folder = None;
        v.epoch_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
    });
    s.set_container(0);
    s.set_chapters(export.chapters_merge);
    s.set_layout(FOLLOW);
    s.set_follow(0);
    s.set_template(DEFAULT_MERGED_TEMPLATE.into());
    s.set_default_template(DEFAULT_MERGED_TEMPLATE.into());
    s.set_destination(0);
    s.set_folder("".into());
    s.set_overwrite(export.on_exists == OnExists::Overwrite);
    s.set_write_log(export.write_log);
    s.set_after(crate::bind::after::index(project::after_settings().merge));
    inputs::open(Tool::Merge, files);
    VIEW.with_borrow_mut(|v| v.open = true);
    s.set_shown(true);
    state(&win).set_tool_dialog_open(true);
    inputs_changed();
}

fn close() {
    let Some(win) = window() else { return };
    leave_reencode();
    let pending = VIEW.with_borrow_mut(|v| {
        v.open = false;
        v.enqueue.take().and(v.app.clone())
    });
    if let Some(app) = pending {
        app.send(UiCommand::Tools(ToolCommand::CancelPending));
    }
    win.global::<MergeState>().set_shown(false);
    win.global::<InputsState>().invoke_close();
    let app = state(&win);
    app.set_tool_dialog_open(false);
    app.set_text_editing(false);
}

fn inputs_changed() {
    if !is_open() {
        return;
    }
    leave_reencode();
    let infos = inputs::infos();
    VIEW.with_borrow_mut(|v| {
        v.custom.retain_mut(|t| {
            let had = !t.sources.is_empty();
            t.sources.retain(|id, _| infos.iter().any(|i| i.id == *id));
            !had || !t.sources.is_empty()
        });
    });
    request(false);
}

/// What the dropdown stands for with these inputs; entry 0 is the first file's own container.
fn chosen(index: i32, infos: &[InputInfo]) -> Resolved {
    match usize::try_from(index - 1) {
        Ok(at) => Resolved {
            container: crate::bind::CONTAINERS[at.min(4)],
            changed_from: None,
        },
        Err(_) => same_source::resolve_inputs(infos),
    }
}

/// The panel's starting point: the first file's codec, audio to AAC.
fn prefill(first: &InputInfo, container: Container) -> TranscodeOptions {
    let codec = match first.params.video.as_ref().map(|v| v.codec.as_str()) {
        Some("hevc") => VideoCodec::Hevc,
        Some("av1") => VideoCodec::Av1,
        Some("vp9") => VideoCodec::Vp9,
        _ => VideoCodec::H264,
    };
    TranscodeOptions {
        container,
        codec,
        audio: AudioTarget::Encode {
            codec: AudioCodec::Aac,
            kbps: 192,
            channels: None,
            sample_rate: None,
        },
        ..TranscodeOptions::default()
    }
}

/// The only way into re-encoding.
fn reencode() {
    let Some(win) = window() else { return };
    let s = win.global::<MergeState>();
    let infos = inputs::infos();
    let Some(first) = infos.first().filter(|_| inputs::all_ready()) else {
        return;
    };
    if !is_open() || VIEW.with_borrow(|v| v.reencoding) {
        return;
    }
    let previous = options::get();
    let container = chosen(s.get_container(), &infos).container;
    let container = if crate::bind::CONTAINERS.contains(&container) {
        container
    } else {
        Container::Mkv
    };
    options::set(&prefill(first, container));
    VIEW.with_borrow_mut(|v| {
        v.reencoding = true;
        v.previous = Some(previous);
    });
    options_changed();
}

fn leave_reencode() {
    let previous = VIEW.with_borrow_mut(|v| {
        v.reencoding = false;
        v.previous.take()
    });
    if let Some(previous) = previous {
        options::set(&previous);
    }
}

fn options_changed() {
    if !is_open() || !VIEW.with_borrow(|v| v.reencoding) {
        return;
    }
    let Some(win) = window() else { return };
    let container = options::get().container;
    let index = crate::bind::CONTAINERS.iter().position(|c| *c == container);
    win.global::<MergeState>()
        .set_container(index.map_or(0, |i| i as i32 + 1));
    request(false);
}

/// A control of the dialog was used.
fn changed() {
    let Some(win) = window() else { return };
    let s = win.global::<MergeState>();
    let infos = inputs::infos();
    VIEW.with_borrow_mut(|v| {
        v.followed = infos.get(s.get_follow().max(0) as usize).map(|i| i.id);
    });
    request(false);
}

fn request(enqueue: bool) {
    let Some(win) = window() else { return };
    if !is_open() {
        return;
    }
    let s = win.global::<MergeState>();
    let ids = inputs::ids();
    let options = VIEW.with_borrow(|v| v.reencoding).then(options::get);
    let container = match &options {
        Some(o) => Resolved {
            container: o.container,
            changed_from: None,
        },
        None => chosen(s.get_container(), &inputs::infos()),
    };
    s.set_container_note(match container.changed_from {
        Some(wanted) => message_text(&MessageKey::ExportContainerChanged {
            wanted: wanted.label().into(),
            used: container.container.label().into(),
        }),
        None => SharedString::new(),
    });
    let (request, app) = VIEW.with_borrow_mut(|v| {
        v.request += 1;
        if enqueue {
            v.enqueue = Some(v.request);
        }
        v.current = false;
        v.asked = ids.clone();
        let layout = match s.get_layout() {
            KEEP_ALL => TrackLayout::KeepAll,
            CUSTOM => TrackLayout::Custom(v.custom.clone()),
            _ => TrackLayout::Follow(
                v.followed
                    .filter(|id| ids.contains(id))
                    .or_else(|| ids.first().copied())
                    .unwrap_or_default(),
            ),
        };
        let dest = match &v.folder {
            Some(folder) if s.get_destination() == 1 => Destination::Folder(folder.clone()),
            _ => Destination::NextToSource,
        };
        let request = ToolRequest {
            request_id: v.request,
            inputs: ids.clone(),
            spec: ToolSpec::Merge {
                container: container.container,
                reencode: options,
                chapters: s.get_chapters(),
                layout,
            },
            dest,
            template: s
                .get_template()
                .replace("${EPOCH_MS}", &v.epoch_ms.to_string())
                .replace("${EPOCH_SECS}", &(v.epoch_ms / 1000).to_string()),
            on_exists: if s.get_overwrite() {
                OnExists::Overwrite
            } else {
                OnExists::AutoNumber
            },
            write_log: s.get_write_log(),
            after: crate::bind::after::mode(s.get_after()),
        };
        (request, v.app.clone())
    });
    render();
    if let Some(app) = app {
        app.send(UiCommand::Tools(if enqueue {
            ToolCommand::Enqueue(request)
        } else {
            ToolCommand::Preview(request)
        }));
    }
}

fn start() {
    if window().is_some_and(|w| w.global::<MergeState>().get_can_start()) {
        request(true);
    }
}

fn set_layout(layout: i32) {
    let Some(win) = window() else { return };
    let s = win.global::<MergeState>();
    if layout == CUSTOM && s.get_layout() != CUSTOM {
        let ids = inputs::ids();
        VIEW.with_borrow_mut(|v| {
            v.custom = v.preview.as_ref().map_or_else(Vec::new, |(asked, p)| {
                p.tracks
                    .iter()
                    .map(|t| OutputTrack {
                        kind: t.kind,
                        sources: asked
                            .iter()
                            .zip(&t.cells)
                            .filter_map(|(id, cell)| match cell {
                                TrackCell::Stream(i) if ids.contains(id) => Some((*id, *i)),
                                _ => None,
                            })
                            .collect(),
                    })
                    .collect()
            });
        });
    }
    s.set_layout(layout);
    request(false);
}

fn streams(input: &InputInfo, kind: StreamType) -> impl Iterator<Item = &SourceStream> {
    input.streams.iter().filter(move |s| s.kind == kind)
}

/// Choice 0 is silence or nothing.
fn set_cell(track: i32, file: i32, choice: i32) {
    let infos = inputs::infos();
    let Some(input) = infos.get(file as usize) else {
        return;
    };
    let changed = VIEW.with_borrow_mut(|v| {
        let Some(t) = v.custom.get_mut(track as usize) else {
            return false;
        };
        let stream = (choice as usize)
            .checked_sub(1)
            .and_then(|n| streams(input, t.kind).nth(n))
            .map(|s| s.index);
        let old = match stream {
            Some(s) => t.sources.insert(input.id, s),
            None => t.sources.remove(&input.id),
        };
        old != stream
    });
    if changed {
        request(false);
    }
}

fn remove_track(track: i32) {
    VIEW.with_borrow_mut(|v| {
        if (track as usize) < v.custom.len() {
            v.custom.remove(track as usize);
        }
    });
    request(false);
}

fn add_track(kind: i32) {
    let kind = if kind == 0 {
        StreamType::Audio
    } else {
        StreamType::Subtitle
    };
    VIEW.with_borrow_mut(|v| {
        // Audio stays ahead of subtitles.
        let at = match v.custom.iter().rposition(|t| t.kind == kind) {
            Some(i) => i + 1,
            None if kind == StreamType::Audio => 0,
            None => v.custom.len(),
        };
        let sources = BTreeMap::new();
        v.custom.insert(at, OutputTrack { kind, sources });
    });
    request(false);
}

fn pick_folder() {
    let Some(win) = window() else { return };
    let title = win.global::<MergeState>().get_folder_title().to_string();
    let _ = slint::spawn_local(async move {
        let picked = rfd::AsyncFileDialog::new()
            .set_title(title)
            .pick_folder()
            .await;
        let Some(win) = window() else { return };
        if !is_open() {
            return;
        }
        let s = win.global::<MergeState>();
        match picked {
            Some(dir) => {
                let dir = dir.path().to_path_buf();
                s.set_folder(dir.display().to_string().into());
                s.set_destination(1);
                VIEW.with_borrow_mut(|v| v.folder = Some(dir));
            }
            None if VIEW.with_borrow(|v| v.folder.is_none()) => s.set_destination(0),
            None => return,
        }
        changed();
    });
}

pub fn on_event(win: &MainWindow, event: &ToolEvent) {
    if !is_open() {
        return;
    }
    match event {
        ToolEvent::Preview(preview) => {
            let ours = VIEW.with_borrow_mut(|v| {
                // Only a blocked Enqueue is answered with a preview.
                let refused = v.enqueue == Some(preview.request_id);
                if refused {
                    v.enqueue = None;
                }
                let latest = preview.request_id == v.request;
                if latest {
                    v.preview = Some((v.asked.clone(), preview.clone()));
                    v.current = true;
                }
                latest || refused
            });
            if ours {
                render();
            }
        }
        ToolEvent::Enqueued(_) if VIEW.with_borrow(|v| v.enqueue.is_some()) => {
            VIEW.with_borrow_mut(|v| v.enqueue = None);
            close();
            win.global::<JobsState>().invoke_open();
        }
        _ => {}
    }
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

fn stream_label(s: &SourceStream) -> String {
    let mut label = format!("#{} {}", s.index, s.codec);
    if let Some((_, language)) = s
        .metadata
        .iter()
        .find(|(k, v)| k.eq_ignore_ascii_case("language") && v != "und")
    {
        label.push_str(&format!(" {language}"));
    }
    if s.kind == StreamType::Audio {
        label.push_str(&format!(" {}ch", s.channels));
    }
    label
}

fn kind_code(kind: StreamType) -> i32 {
    match kind {
        StreamType::Video => 0,
        StreamType::Audio => 1,
        StreamType::Subtitle => 2,
        StreamType::AttachedPic => 3,
        StreamType::Data => 4,
        StreamType::Attachment => 5,
    }
}

/// `stream` is None for a file without a source in this track.
fn cell(
    s: &MergeState<'_>,
    input: &InputInfo,
    kind: StreamType,
    stream: Option<usize>,
    custom: bool,
) -> MergeCell {
    let empty = if kind == StreamType::Audio {
        s.invoke_silence()
    } else {
        s.invoke_nothing()
    };
    let text = stream.map_or_else(
        || empty.clone(),
        |i| {
            let found = input.streams.iter().find(|s| s.index == i);
            found.map_or_else(|| format!("#{i}"), stream_label).into()
        },
    );
    let (mut choices, mut current) = (Vec::<SharedString>::new(), 0);
    if custom {
        choices.push(empty);
        for (n, found) in streams(input, kind).enumerate() {
            choices.push(stream_label(found).into());
            if stream == Some(found.index) {
                current = n as i32 + 1;
            }
        }
    }
    MergeCell {
        text,
        filled: stream.is_none() && kind == StreamType::Audio,
        choices: model(choices),
        current,
    }
}

/// Stream per file, for each output track.
fn layout_rows(
    v: &View,
    custom: bool,
    infos: &[InputInfo],
) -> Vec<(StreamType, Vec<Option<usize>>)> {
    if custom {
        // The engine leaves empty tracks out of its preview.
        return v
            .custom
            .iter()
            .map(|t| {
                let streams = infos.iter().map(|i| t.sources.get(&i.id).copied());
                (t.kind, streams.collect())
            })
            .collect();
    }
    let Some((asked, preview)) = &v.preview else {
        return Vec::new();
    };
    preview
        .tracks
        .iter()
        .map(|t| {
            let streams = infos.iter().map(|i| {
                let at = asked.iter().position(|id| *id == i.id)?;
                match t.cells.get(at)? {
                    TrackCell::Stream(s) => Some(*s),
                    TrackCell::Silence | TrackCell::Nothing => None,
                }
            });
            (t.kind, streams.collect())
        })
        .collect()
}

fn tracks(s: &MergeState<'_>, v: &View, infos: &[InputInfo]) -> Vec<MergeTrack> {
    let custom = s.get_layout() == CUSTOM;
    let (mut audio, mut subtitles) = (0, 0);
    layout_rows(v, custom, infos)
        .into_iter()
        .map(|(kind, streams)| {
            let mut title: String = if kind == StreamType::Audio {
                audio += 1;
                s.invoke_audio(audio).into()
            } else {
                subtitles += 1;
                s.invoke_subtitles(subtitles).into()
            };
            let of = |(input, i): (&InputInfo, &Option<usize>)| {
                input.streams.iter().find(|s| Some(s.index) == *i).cloned()
            };
            let followed = usize::try_from(s.get_follow())
                .ok()
                .filter(|_| s.get_layout() == FOLLOW)
                .and_then(|n| of((infos.get(n)?, streams.get(n)?)));
            let first = followed.or_else(|| infos.iter().zip(&streams).find_map(of));
            // Without the stream number, which differs between files.
            if let Some((_, what)) = first
                .as_ref()
                .map(stream_label)
                .as_deref()
                .and_then(|l| l.split_once(' '))
            {
                title.push_str(" · ");
                title.push_str(what);
            }
            let cells = infos
                .iter()
                .zip(streams)
                .map(|(input, i)| cell(s, input, kind, i, custom))
                .collect();
            MergeTrack {
                title: title.into(),
                cells: model(cells),
            }
        })
        .collect()
}

fn render() {
    let Some(win) = window() else { return };
    let s = win.global::<MergeState>();
    let infos = inputs::infos();
    let ready = inputs::all_ready();
    VIEW.with_borrow(|v| {
        let preview = v.preview.as_ref().map(|(_, p)| p);
        s.set_files(model(
            infos.iter().map(|i| i.name.as_str().into()).collect(),
        ));
        let follow = infos.iter().position(|i| Some(i.id) == v.followed);
        s.set_follow(follow.unwrap_or(0) as i32);
        s.set_tracks(model(tracks(&s, v, &infos)));
        s.set_tracks_differ(preview.is_some_and(|p| p.tracks_differ));
        let dropped = preview.map_or_else(Vec::new, |p| {
            p.dropped
                .iter()
                .filter_map(|d| {
                    let input = infos.iter().find(|i| i.id == d.input)?;
                    let kind = s.invoke_kind(kind_code(d.kind));
                    Some(format!("{} · #{} {kind} {}", input.name, d.stream, d.codec).into())
                })
                .collect()
        });
        s.set_dropped(model(dropped));
        let issues: &[ToolIssue] = preview.map_or(&[], |p| &p.issues);
        // Those of one file are shown on its row.
        let lines = |blocks: bool| {
            model(
                issues
                    .iter()
                    .filter(|i| i.input.is_none() && i.blocks == blocks)
                    .map(|i| message_text(&i.message))
                    .collect(),
            )
        };
        s.set_errors(lines(true));
        s.set_warnings(lines(false));
        s.set_can_reencode(preview.is_some_and(|p| p.can_reencode));
        s.set_reencoding(v.reencoding);
        s.set_reencode_ready(ready && !infos.is_empty());
        let output = preview
            .and_then(|p| p.outputs.first())
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        s.set_output(output.into());
        s.set_can_start(
            ready
                && v.current
                && v.enqueue.is_none()
                && preview
                    .is_some_and(|p| !p.outputs.is_empty() && !p.issues.iter().any(|i| i.blocks)),
        );
    });
}
