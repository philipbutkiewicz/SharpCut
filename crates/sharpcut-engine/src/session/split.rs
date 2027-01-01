use std::panic::{self, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

use sharpcut_media::export::split::part_count;
use sharpcut_media::{Timestamp, remote};

use super::{Controller, Msg, SessionEvent};
use crate::job::CancelToken;
use crate::messages::MessageKey;
use crate::segments::{ClipId, Editor, Segment};
use crate::settings::Settings;
use crate::split::{self, SplitOptions, SplitPlan};

pub(super) struct Every {
    pub(super) cancel: CancelToken,
    token: u64,
    clip: ClipId,
    clips: Vec<ClipId>,
    segments: Vec<Segment>,
}

fn segments_of(editor: &Editor, clip: ClipId) -> Vec<Segment> {
    let all = editor.segments().iter();
    all.filter(|s| s.clip == clip).cloned().collect()
}

#[derive(Clone, Debug)]
pub enum SplitCommand {
    ListFolder {
        token: u64,
        dir: PathBuf,
        subfolders: bool,
    },
    Check {
        request_id: u64,
        files: Vec<PathBuf>,
        options: SplitOptions,
    },
    CancelCheck,
    Start(Box<SplitPlan>),
}

#[derive(Clone, Debug)]
pub enum SplitEvent {
    Listed {
        token: u64,
        files: Vec<PathBuf>,
        incomplete: bool,
    },
    Checked {
        request_id: u64,
        plan: Box<SplitPlan>,
    },
}

impl Controller {
    fn cancel_split_check(&mut self) {
        if let Some(check) = self.split_check.take() {
            check.cancel();
        }
    }

    fn part_seconds(&self, minutes: u32) -> u32 {
        let asked = minutes.saturating_mul(60);
        self.hooks.split_seconds.unwrap_or(asked)
    }

    fn store_split(&mut self, change: impl FnOnce(&mut Settings)) {
        let mut s = self.settings.clone();
        change(&mut s);
        if s != self.settings {
            self.update_settings(s);
        }
    }

    pub(super) fn cancel_split_every(&mut self) {
        if let Some(every) = self.split_every.take() {
            every.cancel.cancel();
        }
    }

    fn split_target(&mut self) -> Option<(Every, PathBuf, Timestamp)> {
        let at = self.edit_time();
        let l = self.loaded.as_ref()?;
        let editor = l.editor.as_ref()?;
        let (clip, _) = editor.resolve(at)?;
        let duration = editor.clips().iter().find(|c| c.id == clip)?.duration;
        let path = l.project.clips.iter().find(|c| c.id == clip)?.path.clone();
        let asked = Every {
            cancel: CancelToken::new(),
            token: self.token.load(Ordering::SeqCst),
            clip,
            clips: editor.clips().iter().map(|c| c.id).collect(),
            segments: segments_of(editor, clip),
        };
        Some((asked, path, duration))
    }

    pub(super) fn split_every(&mut self, minutes: u32) {
        self.cancel_split_every();
        self.store_split(|s| s.split_minutes = minutes);
        let length_s = self.part_seconds(minutes);
        let Some((asked, path, duration)) = self.split_target() else {
            self.reject(self.no_editor());
            return self.emit(SessionEvent::SplitEveryDone);
        };
        if remote::is_remote(&path) || part_count(duration, length_s) < 2 {
            return self.emit(SessionEvent::SplitEveryDone);
        }
        let (cancel, token) = (asked.cancel.clone(), asked.token);
        self.split_every = Some(asked);
        let (tx, current) = (self.tx.clone(), self.token.clone());
        let delay = self.hooks.scan_delay;
        let panics = self.hooks.scan_panics.clone();
        let read = self.hooks.after_split_scan.clone();
        thread::spawn(move || {
            let stop = || cancel.is_cancelled() || current.load(Ordering::SeqCst) != token;
            let end = Instant::now() + delay;
            while Instant::now() < end && !stop() {
                thread::sleep(Duration::from_millis(5));
            }
            // Answer even on a panic, or the dialog waits for good.
            let points = panic::catch_unwind(AssertUnwindSafe(|| {
                if panics.as_ref().is_some_and(|p| p.load(Ordering::SeqCst)) {
                    panic!("scan panic injected by a test");
                }
                split::points_of(&path, length_s, duration, &cancel, &stop)
            }))
            .unwrap_or(Err(MessageKey::SessionInternalError));
            if let Some(hook) = read {
                hook();
            }
            let _ = tx.send(Msg::SplitEvery(cancel, points));
        });
    }

    pub(super) fn split_every_done(
        &mut self,
        cancel: &CancelToken,
        points: Result<Vec<Timestamp>, MessageKey>,
    ) {
        // Cancelled or replaced: nobody waits for it.
        if cancel.is_cancelled() {
            return;
        }
        let Some(asked) = self.split_every.take() else {
            return;
        };
        let current = asked.token == self.token.load(Ordering::SeqCst);
        // An edit made meanwhile is not to be overwritten.
        let unchanged = self.editor().is_some_and(|e| {
            let clips = e.clips().iter().map(|c| c.id);
            clips.eq(asked.clips) && segments_of(e, asked.clip) == asked.segments
        });
        if current && unchanged {
            match points {
                Ok(points) => self.edit(move |e, _| e.split_clip_at(asked.clip, &points)),
                Err(key) => self.reject(key),
            }
        }
        self.emit(SessionEvent::SplitEveryDone);
    }

    pub(super) fn split(&mut self, cmd: SplitCommand) {
        // Listing and checking touch many files, so neither runs on this thread.
        let tx = self.tx.clone();
        match cmd {
            SplitCommand::ListFolder {
                token,
                dir,
                subfolders,
            } => {
                thread::spawn(move || {
                    let (files, incomplete) = split::list_videos(&dir, subfolders);
                    let _ = tx.send(Msg::Split(SplitEvent::Listed {
                        token,
                        files,
                        incomplete,
                    }));
                });
            }
            SplitCommand::Check {
                request_id,
                files,
                options,
            } => {
                // An older check is of no use once the options changed.
                self.cancel_split_check();
                let cancel = CancelToken::new();
                self.split_check = Some(cancel.clone());
                let length_s = self.part_seconds(options.minutes);
                thread::spawn(move || {
                    if let Some(plan) = split::check(&files, &options, length_s, &cancel) {
                        let _ = tx.send(Msg::Split(SplitEvent::Checked {
                            request_id,
                            plan: Box::new(plan),
                        }));
                    }
                });
            }
            SplitCommand::CancelCheck => self.cancel_split_check(),
            SplitCommand::Start(plan) => {
                self.cancel_split_check();
                self.store_split(|s| {
                    s.split_minutes = plan.options.minutes;
                    s.after.split = plan.options.after;
                });
                // The queue must know them before a job starts.
                self.follow_open_sources();
                let length_s = self.part_seconds(plan.options.minutes);
                let specs = split::jobs(&plan, length_s, &self.settings, self.export.executor());
                self.queue.push_run(specs);
                self.jobs_changed(None, None);
            }
        }
    }
}
