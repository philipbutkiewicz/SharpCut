//! Fetching a URL ahead of opening it, as a job.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use sharpcut_media::remote::{self, Credentials, RemoteError};

use crate::job::JobCtx;
use crate::jobs::{
    Downloaded, JobKind, JobSpec, Protected, Stage, TaskProgress, TaskReport, Transfer, Work,
};

/// Speed is taken over this long.
const WINDOW: Duration = Duration::from_secs(3);

pub fn job(url: PathBuf, login: Option<Credentials>) -> JobSpec {
    let title = remote::name(&url).to_string_lossy().into_owned();
    JobSpec {
        kind: JobKind::Download,
        title,
        inputs: Vec::new(),
        after: None,
        work: Box::new(DownloadWork { url, login }),
    }
}

struct DownloadWork {
    url: PathBuf,
    login: Option<Credentials>,
}

/// Bytes per second over the last few seconds.
#[derive(Default)]
struct Speed(Mutex<VecDeque<(Instant, u64)>>);

impl Speed {
    fn note(&self, done: u64) -> u64 {
        let now = Instant::now();
        let mut seen = self.0.lock().unwrap_or_else(|e| e.into_inner());
        seen.push_back((now, done));
        while seen
            .front()
            .is_some_and(|(t, _)| now.duration_since(*t) > WINDOW)
        {
            seen.pop_front();
        }
        match seen.front() {
            Some((t, d)) if now > *t => {
                let ms = now.duration_since(*t).as_millis().max(1) as u64;
                done.saturating_sub(*d) * 1000 / ms
            }
            _ => 0,
        }
    }
}

impl Work for DownloadWork {
    fn run(self: Box<Self>, ctx: &JobCtx<TaskProgress>, _: &Protected) -> TaskReport {
        let speed = Speed::default();
        let progress = |done: u64, total: Option<u64>| {
            let fraction = total
                .filter(|t| *t > 0)
                .map_or(0.0, |t| done as f32 / t as f32);
            ctx.progress(TaskProgress {
                fraction: fraction.min(1.0),
                stage: Stage::Downloading,
                item: 0,
                items: 1,
                transfer: Some(Transfer {
                    done,
                    total,
                    per_second: speed.note(done),
                }),
            });
        };
        let cancel = || ctx.cancel_check();
        let out = remote::download(&self.url, self.login.clone(), &progress, &cancel);
        report(self.url, out)
    }
}

fn report(url: PathBuf, out: Result<PathBuf, RemoteError>) -> TaskReport {
    let mut report = TaskReport::default();
    let error = match out {
        Ok(file) => {
            report.outputs.push(file);
            None
        }
        Err(RemoteError::Cancelled) => {
            report.cancelled = true;
            Some(RemoteError::Cancelled)
        }
        Err(e) => {
            report.error = Some(e.into());
            Some(e)
        }
    };
    report.downloaded = Some(Box::new(Downloaded { url, error }));
    report
}

/// Whether the address can be fetched ahead: only http and https.
pub fn can_download(url: &Path) -> bool {
    url.to_str().is_some_and(|s| {
        let s = s.to_ascii_lowercase();
        s.starts_with("http://") || s.starts_with("https://")
    })
}
