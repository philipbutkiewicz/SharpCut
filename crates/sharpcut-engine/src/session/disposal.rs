//! Sources of finished runs: listed or, after the user agreed, moved to the trash.

use std::path::PathBuf;
use std::sync::Arc;
use std::thread;

use super::{Controller, Msg, SessionEvent};
use crate::disposal::{
    Assessment, Candidate, Keep, RemovalResult, SystemTrash, Trasher, assess, list_target, remove,
    write_list,
};
use crate::jobs::{AfterMode, EndedRun};

#[derive(Clone, Debug)]
pub enum DisposalCommand {
    /// Moves the files of a `Confirm` to the trash, or drops them.
    Answer { run: u64, delete: bool },
}

#[derive(Clone, Debug)]
pub struct Confirm {
    pub run: u64,
    pub title: String,
    pub files: Vec<Candidate>,
    /// Kept, with the reason.
    pub kept: Vec<(PathBuf, Keep)>,
    /// Files whose volume has no trash.
    pub permanent: Vec<PathBuf>,
}

#[derive(Clone, Debug)]
pub enum DisposalEvent {
    /// Waiting for `Answer`.
    Confirm(Box<Confirm>),
    Listed {
        title: String,
        list: PathBuf,
        count: usize,
        kept: Vec<(PathBuf, Keep)>,
    },
    ListFailed {
        title: String,
        error: String,
    },
    /// Nothing qualified.
    NoneLeft {
        title: String,
        kept: Vec<(PathBuf, Keep)>,
    },
    Removed {
        title: String,
        results: Vec<RemovalResult>,
        kept: Vec<(PathBuf, Keep)>,
    },
}

pub(super) enum DisposalMsg {
    Assessed {
        run: u64,
        title: String,
        mode: AfterMode,
        assessment: Assessment,
        list: Option<Result<PathBuf, String>>,
        permanent: Vec<PathBuf>,
    },
    Removed {
        title: String,
        results: Vec<RemovalResult>,
        kept: Vec<(PathBuf, Keep)>,
    },
}

pub(super) struct Pending {
    title: String,
    assessment: Assessment,
    kept: Vec<(PathBuf, Keep)>,
    permanent: Vec<PathBuf>,
}

impl Controller {
    fn trasher(&self) -> Arc<dyn Trasher> {
        self.hooks
            .trasher
            .clone()
            .unwrap_or_else(|| Arc::new(SystemTrash))
    }

    /// Files are looked at on a worker: a batch can list hundreds.
    pub(super) fn runs_ended(&mut self) {
        for ended in self.queue.take_ended_runs() {
            self.disposal_next += 1;
            let run = self.disposal_next;
            let (world, trash, tx) = (self.queue.world(), self.trasher(), self.tx.clone());
            thread::spawn(move || {
                let EndedRun {
                    mode,
                    title,
                    outcomes,
                } = ended;
                let outputs: Vec<PathBuf> = outcomes
                    .iter()
                    .flat_map(|o| o.outputs.iter().cloned())
                    .collect();
                let assessment = assess(&outcomes, &world);
                let list =
                    (mode == AfterMode::SaveList && !assessment.candidates.is_empty()).then(|| {
                        let (dir, stem) = list_target(&outputs).ok_or_else(String::new)?;
                        write_list(&assessment.candidates, &dir, &stem).map_err(|e| e.to_string())
                    });
                let permanent = assessment
                    .candidates
                    .iter()
                    .filter(|c| trash.available(&c.path) != Some(true))
                    .map(|c| c.path.clone())
                    .collect();
                let _ = tx.send(Msg::Disposal(DisposalMsg::Assessed {
                    run,
                    title,
                    mode,
                    assessment,
                    list,
                    permanent,
                }));
            });
        }
    }

    pub(super) fn disposal_msg(&mut self, msg: DisposalMsg) {
        let event = match msg {
            DisposalMsg::Assessed {
                run,
                title,
                mode,
                assessment,
                list,
                permanent,
            } => {
                let Assessment { candidates, kept } = assessment;
                if candidates.is_empty() {
                    DisposalEvent::NoneLeft { title, kept }
                } else if let Some(list) = list {
                    match list {
                        Ok(list) => DisposalEvent::Listed {
                            title,
                            list,
                            count: candidates.len(),
                            kept,
                        },
                        Err(error) => DisposalEvent::ListFailed { title, error },
                    }
                } else if mode == AfterMode::Delete {
                    let assessment = Assessment {
                        candidates: candidates.clone(),
                        kept: Vec::new(),
                    };
                    self.disposals.insert(
                        run,
                        Pending {
                            title: title.clone(),
                            assessment,
                            kept: kept.clone(),
                            permanent: permanent.clone(),
                        },
                    );
                    DisposalEvent::Confirm(Box::new(Confirm {
                        run,
                        title,
                        files: candidates,
                        kept,
                        permanent,
                    }))
                } else {
                    return;
                }
            }
            DisposalMsg::Removed {
                title,
                results,
                kept,
            } => DisposalEvent::Removed {
                title,
                results,
                kept,
            },
        };
        (self.emit)(SessionEvent::Disposal(event));
    }

    pub(super) fn disposal(&mut self, cmd: DisposalCommand) {
        let DisposalCommand::Answer { run, delete } = cmd;
        let Some(pending) = self.disposals.remove(&run) else {
            return;
        };
        if !delete {
            return;
        }
        let (world, trash, tx) = (self.queue.world(), self.trasher(), self.tx.clone());
        thread::spawn(move || {
            let results = remove(
                &pending.assessment.candidates,
                &pending.permanent,
                &world,
                trash.as_ref(),
            );
            let _ = tx.send(Msg::Disposal(DisposalMsg::Removed {
                title: pending.title,
                results,
                kept: pending.kept,
            }));
        });
    }
}
