//! Runs the tool commands off the controller thread.

use std::collections::HashMap;
use std::mem::{self, Discriminant};
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{SystemTime, UNIX_EPOCH};

use sharpcut_media::remote::{self, Credentials, RemoteHold};
use sharpcut_media::transcode::{EncoderInfo, can_tone_map, detect_encoders};

use super::common::replaced;
use super::presets::Presets;
use super::{
    InputInfo, InspectError, Planned, ToolCommand, ToolEnv, ToolEvent, ToolIssue, ToolRequest,
    ToolSpec, TranscodeOptions, inspect, merge, remux, transcode, transform,
};
use crate::export::types::OnExists;
use crate::fs_detect::system_probe;
use crate::job::{CancelToken, JobCtx};
use crate::jobs::{JobSpec, Protected, Queue, TaskProgress, TaskReport, Work, same_place};
use crate::messages::MessageKey;
use crate::session::SessionEvent;
use crate::settings::Settings;

/// Results of worker threads, to be handed back to [`ToolsService::on_msg`].
pub enum ToolMsg {
    Inspected {
        id: u64,
        token: CancelToken,
        result: Result<(Box<InputInfo>, Option<RemoteHold>), InspectError>,
    },
    Previewed {
        seq: u64,
        planned: Planned,
    },
    Planned {
        seq: u64,
        planned: Planned,
        holds: Vec<RemoteHold>,
    },
    Encoders {
        list: Vec<EncoderInfo>,
        tone_map: bool,
    },
    Presets(Vec<(String, TranscodeOptions)>),
    PresetsNotSaved,
}

pub struct ToolsDeps {
    pub emit: Arc<dyn Fn(SessionEvent) + Send + Sync>,
    pub post: Arc<dyn Fn(ToolMsg) + Send + Sync>,
    pub config_dir: PathBuf,
}

enum PresetJob {
    List,
    Save(String, TranscodeOptions),
    Delete(String),
}

struct Input {
    info: InputInfo,
    hold: Option<RemoteHold>,
}

/// URL sources stay open while their job runs.
struct Held {
    work: Box<dyn Work>,
    urls: Vec<PathBuf>,
    _holds: Vec<RemoteHold>,
}

impl Work for Held {
    fn run(self: Box<Self>, ctx: &JobCtx<TaskProgress>, protected: &Protected) -> TaskReport {
        let _holds: Vec<RemoteHold> = self.urls.iter().map(|u| remote::retain(u)).collect();
        let token = ctx.token();
        remote::with_cancel(Arc::new(move || token.is_cancelled()), || {
            self.work.run(ctx, protected)
        })
    }

    fn software_retry(&self) -> Option<Box<dyn Work>> {
        // No holds: a retry that is never asked for must not keep a source open.
        Some(Box::new(Held {
            work: self.work.software_retry()?,
            urls: self.urls.clone(),
            _holds: Vec::new(),
        }))
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

pub(crate) fn held(mut spec: JobSpec) -> JobSpec {
    let urls: Vec<PathBuf> = spec
        .inputs
        .iter()
        .filter(|p| remote::is_remote(p))
        .cloned()
        .collect();
    if !urls.is_empty() {
        spec.work = Box::new(Held {
            _holds: urls.iter().map(|u| remote::retain(u)).collect(),
            work: spec.work,
            urls,
        });
    }
    spec
}

pub struct ToolsService {
    deps: ToolsDeps,
    inputs: HashMap<u64, Input>,
    inspecting: HashMap<u64, CancelToken>,
    preview: u64,
    /// Tool and clock of the last preview.
    previewed: Option<(Discriminant<ToolSpec>, u64)>,
    /// Enqueues asked for, and how many of them a cancel has since covered.
    enqueued: u64,
    cancelled: u64,
    /// One thread, so that saves happen in order.
    presets: Option<(mpsc::Sender<PresetJob>, JoinHandle<()>)>,
}

impl ToolsService {
    pub fn new(deps: ToolsDeps) -> ToolsService {
        ToolsService {
            deps,
            inputs: HashMap::new(),
            inspecting: HashMap::new(),
            preview: 0,
            previewed: None,
            enqueued: 0,
            cancelled: 0,
            presets: None,
        }
    }

    /// `used`: the files of the open project, whose URL sources stay open.
    /// Chapters and the queue commands are the caller's.
    /// `open` are the project's clips, which Overwrite never replaces.
    pub fn command(
        &mut self,
        cmd: ToolCommand,
        settings: &Settings,
        used: &[PathBuf],
        open: &[PathBuf],
    ) {
        match cmd {
            ToolCommand::Inspect { id, path, login } => self.inspect(id, path, login),
            ToolCommand::Forget(id) => self.forget(id, used),
            ToolCommand::Preview(req) => {
                self.preview += 1;
                let seq = self.preview;
                let now = now_ms();
                self.previewed = Some((mem::discriminant(&req.spec), now));
                self.plan(req, now, settings, open, move |planned| {
                    ToolMsg::Previewed { seq, planned }
                });
            }
            ToolCommand::Enqueue(req) => {
                // Taken now: the dialog forgets its inputs right after.
                let holds = self
                    .listed(&req)
                    .iter()
                    .filter(|i| remote::is_remote(&i.path))
                    .map(|i| remote::retain(&i.path))
                    .collect();
                // The clock of the preview, so the shown names are the written ones.
                let now = self
                    .previewed
                    .take()
                    .filter(|p| p.0 == mem::discriminant(&req.spec))
                    .map_or_else(now_ms, |p| p.1);
                self.enqueued += 1;
                let seq = self.enqueued;
                self.plan(req, now, settings, open, move |planned| ToolMsg::Planned {
                    seq,
                    planned,
                    holds,
                });
            }
            ToolCommand::CancelPending => self.cancel_pending(),
            ToolCommand::DetectEncoders => {
                self.presets(PresetJob::List);
                let (post, hardware) = (self.deps.post.clone(), settings.hardware_encode);
                thread::spawn(move || {
                    post(ToolMsg::Encoders {
                        list: detect_encoders(hardware),
                        tone_map: can_tone_map(),
                    });
                });
            }
            ToolCommand::SavePreset(name, options) => {
                self.presets(PresetJob::Save(name, options));
            }
            ToolCommand::DeletePreset(name) => self.presets(PresetJob::Delete(name)),
            ToolCommand::Chapters(_)
            | ToolCommand::Detect { .. }
            | ToolCommand::CancelJob(_)
            | ToolCommand::CancelAllJobs
            | ToolCommand::PauseJob(_)
            | ToolCommand::ResumeJob(_)
            | ToolCommand::PauseAllJobs
            | ToolCommand::ResumeAllJobs
            | ToolCommand::DetectObjects(_)
            | ToolCommand::ClearFinished
            | ToolCommand::RetrySoftware(_) => {}
        }
    }

    /// Drops every enqueue that has not reached the queue yet.
    pub fn cancel_pending(&mut self) {
        self.cancelled = self.enqueued;
    }

    /// True when the queue changed.
    pub fn on_msg(&mut self, msg: ToolMsg, queue: &mut Queue, used: &[PathBuf]) -> bool {
        match msg {
            ToolMsg::Inspected { id, token, result } => {
                if token.is_cancelled() {
                    if let Ok((info, hold)) = result {
                        drop(hold);
                        self.release(&info.path, used);
                    }
                    return false;
                }
                self.inspecting.remove(&id);
                let result = result.map(|(info, hold)| {
                    let input = Input {
                        info: (*info).clone(),
                        hold,
                    };
                    self.inputs.insert(id, input);
                    info
                });
                self.emit(ToolEvent::Inspected(id, result));
            }
            ToolMsg::Previewed { seq, planned } => {
                if seq == self.preview {
                    self.emit(ToolEvent::Preview(planned.preview));
                }
            }
            ToolMsg::Planned {
                seq,
                planned,
                holds,
            } => {
                if seq <= self.cancelled {
                    return false;
                }
                if planned.jobs.is_empty() {
                    self.emit(ToolEvent::Preview(planned.preview));
                    return false;
                }
                let ids = queue.push_run(planned.jobs.into_iter().map(held).collect());
                drop(holds);
                self.emit(ToolEvent::Enqueued(ids));
                return true;
            }
            ToolMsg::Encoders { list, tone_map } => {
                self.emit(ToolEvent::Encoders { list, tone_map });
            }
            ToolMsg::Presets(list) => self.emit(ToolEvent::Presets(list)),
            ToolMsg::PresetsNotSaved => (self.deps.emit)(SessionEvent::Rejected(
                MessageKey::SessionSettingsSaveFailed,
            )),
        }
        false
    }

    /// Stops the inspections and finishes writing presets.
    pub fn shutdown(&mut self) {
        for (_, token) in self.inspecting.drain() {
            token.cancel();
        }
        if let Some((jobs, thread)) = self.presets.take() {
            drop(jobs);
            let _ = thread.join();
        }
        for (_, input) in self.inputs.drain() {
            drop(input.hold);
            remote::release(&input.info.path);
        }
    }

    fn emit(&self, event: ToolEvent) {
        (self.deps.emit)(SessionEvent::Tools(event));
    }

    fn inspect(&mut self, id: u64, path: PathBuf, login: Option<Credentials>) {
        let token = CancelToken::new();
        if let Some(old) = self.inspecting.insert(id, token.clone()) {
            old.cancel();
        }
        let post = self.deps.post.clone();
        thread::spawn(move || {
            let stop = token.clone();
            let result = remote::with_cancel(Arc::new(move || stop.is_cancelled()), || {
                inspect::inspect(id, &path, login)
            })
            .map(|info| {
                let hold = remote::is_remote(&info.path).then(|| remote::retain(&info.path));
                (Box::new(info), hold)
            });
            post(ToolMsg::Inspected { id, token, result });
        });
    }

    fn forget(&mut self, id: u64, used: &[PathBuf]) {
        if let Some(token) = self.inspecting.remove(&id) {
            token.cancel();
        }
        if let Some(input) = self.inputs.remove(&id) {
            drop(input.hold);
            self.release(&input.info.path, used);
        }
    }

    /// A job's hold keeps the source open until the job ends.
    fn release(&self, path: &Path, used: &[PathBuf]) {
        if remote::is_remote(path)
            && !used.iter().any(|u| u == path)
            && !self.inputs.values().any(|i| i.info.path == path)
        {
            remote::release(path);
        }
    }

    fn listed(&self, req: &ToolRequest) -> Vec<InputInfo> {
        req.inputs
            .iter()
            .filter_map(|id| self.inputs.get(id))
            .map(|i| i.info.clone())
            .collect()
    }

    fn plan(
        &self,
        req: ToolRequest,
        now_ms: u64,
        settings: &Settings,
        open: &[PathBuf],
        answer: impl FnOnce(Planned) -> ToolMsg + Send + 'static,
    ) {
        let inputs = self.listed(&req);
        let (settings, post) = (settings.clone(), self.deps.post.clone());
        let open = open.to_vec();
        thread::spawn(move || {
            let encodes = matches!(
                req.spec,
                ToolSpec::Transcode { .. }
                    | ToolSpec::Merge {
                        reencode: Some(_),
                        ..
                    }
            ) || transform::encodes(&req.spec, &inputs);
            let encoders = if encodes {
                detect_encoders(settings.hardware_encode)
            } else {
                Vec::new()
            };
            let probe = system_probe();
            let env = ToolEnv {
                settings: &settings,
                probe: probe.as_ref(),
                encoders: &encoders,
                now_ms,
            };
            let mut planned = match req.spec {
                ToolSpec::Remux { .. } => remux::plan(&req, &inputs, &env),
                ToolSpec::Merge { .. } => merge::plan(&req, &inputs, &env),
                ToolSpec::Transcode { .. } => transcode::plan(&req, &inputs, &env),
                ToolSpec::Transform { .. } => transform::plan(&req, &inputs, &env),
            };
            // Not part of the job's warnings.
            let replaced = replaced(&req, &planned.preview.outputs);
            planned.preview.issues.extend(replaced);
            if req.on_exists == OnExists::Overwrite {
                for output in &planned.preview.outputs {
                    if output.symlink_metadata().is_ok()
                        && open.iter().any(|o| same_place(o, output))
                    {
                        let name = output.file_name().unwrap_or_default();
                        planned.preview.issues.push(ToolIssue {
                            input: None,
                            message: MessageKey::ToolOutputIsSource {
                                name: name.to_string_lossy().into_owned(),
                            },
                            blocks: true,
                        });
                        planned.jobs.clear();
                    }
                }
            }
            post(answer(planned));
        });
    }

    fn presets(&mut self, job: PresetJob) {
        let (jobs, _) = self.presets.get_or_insert_with(|| {
            let (tx, rx) = mpsc::channel();
            let (dir, post) = (self.deps.config_dir.clone(), self.deps.post.clone());
            let thread = thread::spawn(move || {
                for job in rx {
                    let saved = match job {
                        PresetJob::List => Ok(()),
                        PresetJob::Save(name, options) => Presets::save(&dir, &name, &options),
                        PresetJob::Delete(name) => Presets::delete(&dir, &name),
                    };
                    if saved.is_err() {
                        post(ToolMsg::PresetsNotSaved);
                    }
                    post(ToolMsg::Presets(Presets::load(&dir)));
                }
            });
            (tx, thread)
        });
        let _ = jobs.send(job);
    }
}
