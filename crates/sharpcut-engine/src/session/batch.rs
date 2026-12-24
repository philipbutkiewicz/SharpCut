use std::path::PathBuf;
use std::thread;

use super::{Controller, Msg, SessionEvent};
use crate::batch::{self, BatchOptions, BatchPlan};
use crate::job::CancelToken;
use crate::messages::MessageKey;

#[derive(Clone, Debug)]
pub enum BatchCommand {
    /// The project files of a folder; `token` comes back with them.
    ListFolder {
        token: u64,
        dir: PathBuf,
        subfolders: bool,
    },
    Check {
        request_id: u64,
        projects: Vec<PathBuf>,
        options: BatchOptions,
    },
    /// Nothing of the last check is wanted any more.
    CancelCheck,
    /// Queues the ready projects of a checked list.
    Start(Box<BatchPlan>),
}

#[derive(Clone, Debug)]
pub enum BatchEvent {
    Listed {
        token: u64,
        projects: Vec<PathBuf>,
        /// Something could not be read, so projects may be missing.
        incomplete: bool,
    },
    Checked {
        request_id: u64,
        plan: Box<BatchPlan>,
        /// `LossesRead` follows.
        reading: bool,
    },
    /// The videos have been read.
    LossesRead {
        request_id: u64,
        /// What copies will lose, once each.
        warnings: Vec<MessageKey>,
    },
}

impl Controller {
    pub(super) fn batch_done(&mut self, event: BatchEvent) {
        (self.emit)(SessionEvent::Batch(event));
    }

    fn cancel_batch_check(&mut self) {
        if let Some(check) = self.batch_check.take() {
            check.cancel();
        }
    }

    pub(super) fn batch(&mut self, cmd: BatchCommand) {
        // Listing and checking touch many files, so neither runs on this thread.
        let tx = self.tx.clone();
        match cmd {
            BatchCommand::ListFolder {
                token,
                dir,
                subfolders,
            } => {
                thread::spawn(move || {
                    let found = batch::list_projects(&dir, subfolders);
                    let _ = tx.send(Msg::Batch(BatchEvent::Listed {
                        token,
                        projects: found.projects,
                        incomplete: found.incomplete,
                    }));
                });
            }
            BatchCommand::Check {
                request_id,
                projects,
                options,
            } => {
                let settings = self.settings.export.clone();
                // An older check is of no use once the options changed.
                if let Some(old) = self.batch_check.replace(CancelToken::new()) {
                    old.cancel();
                }
                let cancel = self.batch_check.clone().unwrap_or_default();
                thread::spawn(move || {
                    if let Some(plan) = batch::check_until(&projects, &options, &settings, &cancel)
                    {
                        let videos = batch::loss_reading(&plan);
                        let reading = !videos.is_empty();
                        // The list is shown while the videos are read.
                        let _ = tx.send(Msg::Batch(BatchEvent::Checked {
                            request_id,
                            plan: Box::new(plan),
                            reading,
                        }));
                        if reading {
                            let warnings = videos.read(&cancel);
                            if !cancel.is_cancelled() {
                                let _ = tx.send(Msg::Batch(BatchEvent::LossesRead {
                                    request_id,
                                    warnings,
                                }));
                            }
                        }
                    }
                });
            }
            BatchCommand::CancelCheck => self.cancel_batch_check(),
            BatchCommand::Start(plan) => {
                self.cancel_batch_check();
                if self.settings.after.batch != plan.options.after {
                    let mut s = self.settings.clone();
                    s.after.batch = plan.options.after;
                    self.update_settings(s);
                }
                // The queue must know them before a job starts.
                self.follow_open_sources();
                let specs = batch::jobs(&plan, &self.settings, self.export.executor());
                self.queue.push_run(specs);
                self.jobs_changed(None, None);
            }
        }
    }
}
