//! Detection jobs and the markers they return.

use std::path::{Path, PathBuf};

use sharpcut_media::remote;
use sharpcut_media::{Rational, Timestamp};

use super::{
    Controller, SIDECAR_SCAN, beside, fresh_project, project_candidates, sidecar_candidates,
};
use crate::detect::FrameBoxes;
use crate::detection::{DetectRequest, MarkerSpan, time};
use crate::job::JobId;
use crate::jobs::{Detected, ObjectsFound};
use crate::markers::Marker;
use crate::markers::MarkerKind;
use crate::messages::MessageKey;
use crate::player::Event;
use crate::project::{DetectionData, MarkerData, Project};
use crate::segments::ClipId;
use crate::session::SessionEvent;
use crate::store::MediaIdentity;
use crate::tools::detect::{self, DetectOptions};
use crate::tools::{ToolEvent, service};

/// What the app draws for one clip.
#[derive(Clone, Debug)]
pub struct ClipDetections {
    pub source: PathBuf,
    pub every_ms: u32,
    pub classes: Vec<String>,
    pub frames: Vec<FrameBoxes>,
    /// Its object markers, for the dialog's list.
    pub markers: Vec<Marker>,
}

/// Replaces what an earlier run found for `clip`: markers among `kinds`, and the boxes if given.
fn replace(
    project: &mut Project,
    clip: ClipId,
    kinds: &[MarkerKind],
    found: &Detected,
    boxes: Option<&ObjectsFound>,
) {
    if let Some(boxes) = boxes {
        project.detections.retain(|d| d.clip != clip);
        if boxes.result.frames.iter().any(|f| !f.boxes.is_empty()) {
            project.detections.push(DetectionData {
                clip,
                every_ms: boxes.every_ms,
                classes: boxes.result.classes.clone(),
                frames: boxes.result.frames.clone(),
            });
        }
    }
    let list = &mut project.markers;
    list.retain(|m| m.clip != clip || !kinds.contains(&m.marker.kind));
    list.extend(found.markers.iter().map(|marker| MarkerData {
        clip,
        marker: marker.clone(),
    }));
}

/// Takes away the boxes a deleted object marker stood for.
fn remove_boxes(list: &mut Vec<DetectionData>, clip: ClipId, marker: &Marker) {
    let ms = |r: Rational| i64::from(r.num) * 1000 / i64::from(r.den);
    let (start, end) = (ms(marker.start), ms(marker.end));
    for d in list.iter_mut().filter(|d| d.clip == clip) {
        let Some(class) = d.classes.iter().position(|c| *c == marker.label) else {
            continue;
        };
        for f in &mut d.frames {
            if f.time_ms >= start && f.time_ms < end {
                f.boxes.retain(|b| b.class != class);
            }
        }
        d.frames.retain(|f| !f.boxes.is_empty());
    }
    list.retain(|d| !d.frames.is_empty());
}

/// The project that opening `path` alone would load.
fn own_project(path: &Path, implicit: &Path) -> Option<(Project, PathBuf)> {
    let single = |p: &Project| p.clips.len() == 1;
    if !remote::is_remote(path) {
        for cand in project_candidates(path) {
            let dir = cand.parent().unwrap_or(Path::new(""));
            if cand.exists()
                && let Ok(p) = Project::read(&cand)
                && single(&p)
                && (p.clips[0].path == path
                    || std::fs::canonicalize(&p.clips[0].path).is_ok_and(|x| x == path)
                    || beside(dir, &p.clips[0]).as_deref() == Some(path))
            {
                return Some((p, cand));
            }
        }
    }
    let p = Project::read(implicit).ok().filter(single)?;
    Some((p, implicit.to_path_buf()))
}

impl Controller {
    pub(super) fn detect(&mut self, request: DetectRequest) {
        let mut options = request.options;
        let files = match request.files {
            Some(files) => files,
            None => match self.current_file() {
                Some(path) => {
                    options.audio_track = self.loaded.as_ref().and_then(|l| l.project.audio_track);
                    vec![path]
                }
                None => return self.reject(MessageKey::EditNoVideo),
            },
        };
        self.queue_detect(files, options);
        self.jobs_changed(None, None);
    }

    pub(super) fn queue_detect(&mut self, inputs: Vec<PathBuf>, options: DetectOptions) {
        let kinds: Vec<MarkerKind> = [
            (options.blank.is_some(), MarkerKind::Blank),
            (options.frozen.is_some(), MarkerKind::Frozen),
            (options.low_motion.is_some(), MarkerKind::LowMotion),
            (options.quiet.is_some(), MarkerKind::Quiet),
        ]
        .into_iter()
        .filter_map(|(wanted, kind)| wanted.then_some(kind))
        .collect();
        let ids: Vec<JobId> = inputs
            .into_iter()
            .map(|path| {
                let spec = detect::job(path, options.clone());
                self.queue.push(service::held(spec))
            })
            .collect();
        self.detecting
            .extend(ids.iter().map(|&id| (id, kinds.clone())));
        self.emit(SessionEvent::Tools(ToolEvent::DetectQueued(ids)));
    }

    fn current_file(&self) -> Option<PathBuf> {
        let l = self.loaded.as_ref()?;
        let (clip, _) = l.editor.as_ref()?.resolve(self.playhead())?;
        let clip = l.project.clips.iter().find(|c| c.id == clip)?;
        Some(clip.path.clone())
    }

    /// Stores what a job found, replacing the kinds it looked for.
    pub(super) fn store_detected(&mut self, job: JobId, found: &Detected) {
        if let Some(kinds) = self.detecting.remove(&job) {
            self.store_markers(&kinds, found, None);
        }
    }

    pub(super) fn store_objects(&mut self, found: &ObjectsFound) {
        let markers = Detected {
            path: found.source.clone(),
            markers: found.result.markers.clone(),
        };
        self.store_markers(&[MarkerKind::Object], &markers, Some(found));
    }

    /// Sends the app what the open project has stored.
    pub(super) fn emit_detections(&self) {
        let Some(l) = &self.loaded else { return };
        let stored: Vec<ClipId> = l.project.detections.iter().map(|d| d.clip).collect();
        self.emit_detections_of(&stored);
    }

    /// A clip with nothing stored is sent empty, which takes its boxes away.
    fn emit_detections_of(&self, clips: &[ClipId]) {
        let Some(l) = &self.loaded else { return };
        let list: Vec<ClipDetections> = clips
            .iter()
            .filter_map(|&id| {
                let clip = l.project.clips.iter().find(|c| c.id == id)?;
                let stored = l.project.detections.iter().find(|d| d.clip == id);
                Some(ClipDetections {
                    source: clip.path.clone(),
                    every_ms: stored.map_or(0, |d| d.every_ms),
                    classes: stored.map_or_else(Vec::new, |d| d.classes.clone()),
                    frames: stored.map_or_else(Vec::new, |d| d.frames.clone()),
                    markers: l
                        .project
                        .markers
                        .iter()
                        .filter(|m| m.clip == id && m.marker.kind == MarkerKind::Object)
                        .map(|m| m.marker.clone())
                        .collect(),
                })
            })
            .collect();
        if !list.is_empty() {
            self.emit(SessionEvent::Detections(list));
        }
    }

    pub(super) fn store_markers(
        &mut self,
        kinds: &[MarkerKind],
        found: &Detected,
        boxes: Option<&ObjectsFound>,
    ) {
        let identity = MediaIdentity::of(&found.path);
        let path = identity.as_ref().map_or(&found.path, |i| &i.path);
        let count = found.markers.len();
        let open: Vec<ClipId> = self
            .loaded
            .iter()
            .flat_map(|l| &l.project.clips)
            .filter(|c| c.path == *path || c.path == found.path)
            .map(|c| c.id)
            .collect();
        if open.is_empty() {
            let saved = identity.is_ok_and(|id| self.save_markers(id, kinds, found, boxes));
            if !saved {
                let name = remote::name(&found.path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                return self.reject(MessageKey::MarkersNotSaved { name });
            }
        } else if let Some(l) = self.loaded.as_mut() {
            let before = (l.project.markers.clone(), l.project.detections.clone());
            for clip in open {
                replace(&mut l.project, clip, kinds, found, boxes);
            }
            if (&l.project.markers, &l.project.detections) == (&before.0, &before.1) {
                self.changed(false);
            } else {
                self.markers_edited();
            }
        }
        self.emit(SessionEvent::Player(Event::Notice(
            MessageKey::MarkersFound { count },
        )));
    }

    /// For a file that is not open: its own project, made if there is none.
    fn save_markers(
        &mut self,
        id: MediaIdentity,
        kinds: &[MarkerKind],
        found: &Detected,
        boxes: Option<&ObjectsFound>,
    ) -> bool {
        let path = id.path.clone();
        let implicit = self.store.implicit_path(std::slice::from_ref(&id));
        if let Some((mut project, file)) = own_project(&path, &implicit) {
            let clip = project.clips[0].id;
            let before = project.clone();
            replace(&mut project, clip, kinds, found, boxes);
            return project == before || project.write(&file).is_ok();
        }
        if found.markers.is_empty()
            && boxes.is_none_or(|b| b.result.frames.iter().all(|f| f.boxes.is_empty()))
        {
            return true;
        }
        let mut project = fresh_project(vec![id]);
        let clip = project.clips[0].id;
        replace(&mut project, clip, kinds, found, boxes);
        if self.settings.autosave_project
            && !remote::is_remote(&path)
            && let Some(sidecar) = sidecar_candidates(&path)
                .take(SIDECAR_SCAN)
                .find(|c| !c.exists())
            && project.write(&sidecar).is_ok()
        {
            return true;
        }
        // Unreadable, or it would have been used above: perhaps a newer version's.
        if implicit.exists() {
            return false;
        }
        implicit
            .parent()
            .is_none_or(|d| std::fs::create_dir_all(d).is_ok())
            && project.write(&implicit).is_ok()
    }

    pub(super) fn remove_marker(&mut self, index: usize) {
        let Some(l) = self.loaded.as_mut() else {
            return;
        };
        if index >= l.project.markers.len() {
            return;
        }
        let MarkerData { clip, marker } = l.project.markers.remove(index);
        if marker.kind == MarkerKind::Object {
            remove_boxes(&mut l.project.detections, clip, &marker);
            self.emit_detections_of(&[clip]);
        }
        self.markers_edited();
    }

    pub(super) fn clear_markers(&mut self) {
        let Some(l) = self.loaded.as_mut() else {
            return;
        };
        if l.project.markers.is_empty() && l.project.detections.is_empty() {
            return;
        }
        l.project.markers.clear();
        l.project.detections.clear();
        // Every clip: a stopped run's boxes are on screen without being stored.
        let clips: Vec<ClipId> = l.project.clips.iter().map(|c| c.id).collect();
        self.emit_detections_of(&clips);
        self.markers_edited();
    }

    fn markers_edited(&mut self) {
        if self.editor().is_some() {
            self.changed(true);
        } else {
            self.mark_dirty();
        }
    }

    pub(super) fn create_segments(&mut self, keep_markers: bool) {
        let ranges: Vec<(ClipId, Timestamp, Timestamp, String)> = self
            .loaded
            .iter()
            .flat_map(|l| &l.project.markers)
            .map(|m| {
                let (a, b) = (time(m.marker.start), time(m.marker.end));
                (m.clip, a, b, m.marker.label.clone())
            })
            .collect();
        if ranges.is_empty() {
            return;
        }
        self.edit(move |e, _| e.create_segments(&ranges, keep_markers));
    }

    /// The markers of the clips on the timeline, in timeline order.
    pub(super) fn marker_spans(&self) -> Vec<MarkerSpan> {
        let Some(l) = &self.loaded else {
            return Vec::new();
        };
        let Some(e) = &l.editor else {
            return Vec::new();
        };
        let mut spans: Vec<MarkerSpan> = l
            .project
            .markers
            .iter()
            .enumerate()
            .filter_map(|(index, m)| {
                let clip = e.clips().iter().find(|c| c.id == m.clip)?;
                let start = time(m.marker.start);
                let end = time(m.marker.end).min(clip.duration);
                (start < end).then(|| MarkerSpan {
                    index,
                    clip: m.clip,
                    start: e.to_timeline(m.clip, start),
                    end: e.to_timeline(m.clip, end),
                    marker: m.marker.clone(),
                })
            })
            .collect();
        spans.sort_by_key(|s| (s.start, s.end));
        spans
    }
}
