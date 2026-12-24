//! Everything that asks a server runs on a worker; the command that needed the
//! answer is run once it is there.

use std::collections::HashMap;

use sharpcut_media::remote::RemoteError;

use crate::download;

use super::*;

/// URLs whose files are open and probed.
#[derive(Default)]
pub(super) struct Remotes {
    probed: HashMap<PathBuf, Checked>,
    /// Bumped to give up the request in flight.
    token: Arc<AtomicU64>,
    pending: bool,
    /// Runs once the login for this URL arrives.
    login: Option<(PathBuf, Box<UiCommand>)>,
    /// Downloads queued for an open that waits for them.
    downloads: HashMap<JobId, Awaited>,
}

/// Puts `DiscardThen` back around a command that goes on later.
fn rewrap(discard: Option<u64>, cmd: UiCommand) -> UiCommand {
    match discard {
        Some(edits) => UiCommand::DiscardThen {
            cmd: Box::new(cmd),
            edits: Some(edits),
        },
        None => cmd,
    }
}

struct Awaited {
    url: PathBuf,
    then: Box<UiCommand>,
    /// The open project when asked: another one since means the download is not opened.
    token: u64,
    /// Its first file; a reopen of the same project changes the token but not this.
    project: Option<PathBuf>,
    had_login: bool,
}

impl Remotes {
    pub(super) fn urls(&self) -> impl Iterator<Item = &PathBuf> {
        self.probed.keys()
    }
}

pub(super) struct Opened {
    token: u64,
    probed: Vec<(PathBuf, Checked)>,
    failed: Option<(PathBuf, Failure)>,
    /// Clips of a project that stay missing.
    dead: Vec<Failure>,
    had_login: bool,
    then: Box<UiCommand>,
}

enum Failure {
    Server(RemoteError),
    Media(MessageKey),
}

fn open_and_probe(url: &Path, login: Option<Credentials>) -> Result<Checked, Failure> {
    // A finished download that is still current replaces the server.
    if !remote::attach(url, login.clone()).map_err(Failure::Server)? {
        remote::open(url, login).map_err(Failure::Server)?;
    }
    let checked = check_media(url)
        .and_then(|c| match c.info.duration {
            Some(_) => Ok(c),
            None => Err(MessageKey::PlayerOpenFailed),
        })
        .map_err(|k| match remote::take_error() {
            Some(e) => Failure::Server(e),
            None => Failure::Media(k),
        });
    if checked.is_err() {
        remote::release(url);
    }
    checked
}

impl Controller {
    pub(super) fn checked(&self, path: &Path) -> Result<Checked, MessageKey> {
        if remote::is_remote(path) {
            return self
                .remote
                .probed
                .get(path)
                .cloned()
                .ok_or(MessageKey::PlayerOpenFailed);
        }
        check_media(path)
    }

    fn give_up(&mut self) {
        self.remote.token.fetch_add(1, Ordering::SeqCst);
        self.remote.login = None;
        self.end_wait();
    }

    pub(super) fn end_wait(&mut self) {
        if std::mem::take(&mut self.remote.pending) {
            self.emit(SessionEvent::RemoteOpening(false));
        }
    }

    /// Closes the URLs that neither the project nor `keep` uses.
    pub(super) fn release_remote(&mut self, keep: &[PathBuf]) {
        self.remote.probed.retain(|url, _| {
            let used = keep.contains(url);
            if !used {
                remote::release(url);
            }
            used
        });
    }

    /// `None` when the command has to wait for a server.
    pub(super) fn fetch_first(&mut self, mut cmd: UiCommand) -> Option<UiCommand> {
        let mut discard = None;
        if let UiCommand::DiscardThen { cmd: inner, edits } = cmd {
            discard = Some(edits.unwrap_or(self.edits));
            cmd = *inner;
        }
        // By address: a login is for one server and must not reach another.
        let mut logins = HashMap::new();
        match &mut cmd {
            UiCommand::OpenUrl {
                url,
                credentials,
                add,
                download,
            } => {
                let download = *download;
                // Takes a query typed into the address out of it.
                let Ok((entered, _)) = remote::parse_url(&url.to_string_lossy()) else {
                    self.reject(MessageKey::UrlUnsupported);
                    return None;
                };
                let login = credentials.take();
                let (asked, then) = match self.remote.login.take() {
                    Some((asked, then)) if remote::answers(&entered, &asked) => (asked, *then),
                    _ if *add => (entered.clone(), UiCommand::AddMedia(vec![entered])),
                    _ => (entered.clone(), UiCommand::OpenMedia(vec![entered])),
                };
                remote::approve(&asked);
                if download && download::can_download(&asked) {
                    self.give_up();
                    self.queue_download(asked, login, rewrap(discard, then));
                    // A job, not a wait: an answer to a prompt must be heard to be taken.
                    self.emit(SessionEvent::RemoteOpening(false));
                    return None;
                }
                if let Some(login) = login {
                    logins.insert(asked, login);
                }
                // A command that waited for this login keeps its own answer.
                cmd = match then {
                    UiCommand::DiscardThen { cmd: inner, edits } => {
                        discard = discard.or(edits);
                        *inner
                    }
                    then => then,
                };
            }
            UiCommand::CancelOpenUrl => {
                self.give_up();
                return None;
            }
            _ => {}
        }
        let mut wanted = Vec::new();
        match &mut cmd {
            UiCommand::OpenMedia(paths) | UiCommand::AddMedia(paths) => {
                for path in paths.iter_mut().filter(|p| remote::is_remote(p)) {
                    // The command line can carry a login in the address.
                    let Ok((url, inline)) = remote::parse_url(&path.to_string_lossy()) else {
                        self.reject(MessageKey::UrlUnsupported);
                        self.emit(SessionEvent::Opening(false));
                        return None;
                    };
                    remote::approve(&url);
                    if let Some(inline) = inline {
                        logins.entry(url.clone()).or_insert(inline);
                    }
                    *path = url.clone();
                    wanted.push(url);
                }
            }
            UiCommand::OpenProject(file) => {
                if let Ok(project) = Project::read(file) {
                    wanted.extend(
                        project
                            .clips
                            .into_iter()
                            .map(|c| c.path)
                            .filter(|p| remote::is_remote(p)),
                    );
                }
            }
            UiCommand::Recover(RecoveryAnswer::Restore) => {
                if let Some(copy) = self.offers.next() {
                    wanted.extend(
                        copy.project
                            .clips
                            .iter()
                            .map(|c| c.path.clone())
                            .filter(|p| remote::is_remote(p)),
                    );
                }
            }
            _ => {}
        }
        if matches!(
            cmd,
            UiCommand::OpenMedia(_)
                | UiCommand::OpenFolder { .. }
                | UiCommand::OpenProject(_)
                | UiCommand::Recover(RecoveryAnswer::Restore)
                | UiCommand::Close
        ) {
            self.give_up();
        }
        wanted.retain(|url| !self.remote.probed.contains_key(url));
        if wanted.is_empty() {
            return Some(rewrap(discard, cmd));
        }
        self.give_up();
        self.remote.pending = true;
        self.emit(SessionEvent::RemoteOpening(true));
        let token = self.remote.token.load(Ordering::SeqCst);
        let current = self.remote.token.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let mut had_login = false;
            let stop = Arc::new(move || current.load(Ordering::SeqCst) != token);
            let mut probed = Vec::new();
            let mut failed = None;
            let mut dead = Vec::new();
            // A project opens without the clips whose server has nothing to give.
            let keep_going = matches!(
                cmd,
                UiCommand::OpenProject(_) | UiCommand::Recover(RecoveryAnswer::Restore)
            );
            remote::with_cancel(stop, || {
                for url in wanted {
                    let login = logins.get(&url).cloned();
                    had_login = login.is_some();
                    match open_and_probe(&url, login) {
                        Ok(c) => probed.push((url, c)),
                        Err(f)
                            if keep_going
                                && !matches!(
                                    f,
                                    Failure::Server(RemoteError::Auth | RemoteError::Confirm)
                                ) =>
                        {
                            dead.push(f);
                        }
                        Err(f) => {
                            failed = Some((url, f));
                            break;
                        }
                    }
                }
            });
            let _ = tx.send(Msg::Remote(Opened {
                token,
                probed,
                failed,
                dead,
                had_login,
                then: Box::new(rewrap(discard, cmd)),
            }));
        });
        None
    }

    pub(super) fn remote_opened(&mut self, opened: Opened) {
        let used: Vec<PathBuf> = self
            .loaded
            .iter()
            .flat_map(|l| l.project.clips.iter().chain(&l.removed))
            .map(|c| c.path.clone())
            .collect();
        if opened.token != self.remote.token.load(Ordering::SeqCst) {
            for (url, _) in opened.probed {
                if !used.contains(&url) && !self.remote.probed.contains_key(&url) {
                    remote::release(&url);
                }
            }
            return;
        }
        self.remote.probed.extend(opened.probed);
        let Some((url, failure)) = opened.failed else {
            for f in opened.dead {
                match f {
                    Failure::Server(e) => self.reject(e.into()),
                    Failure::Media(k) => self.reject(k),
                }
            }
            if let Some(p) = &self.hooks.command_panics
                && p.swap(false, Ordering::SeqCst)
            {
                panic!("command panic injected by a test");
            }
            self.run_command(*opened.then);
            self.sync_appending();
            // Last: whoever waits for this must already know what it brought.
            return self.end_wait();
        };
        self.release_remote(&used);
        match failure {
            Failure::Server(RemoteError::Auth) => {
                self.remote.login = Some((url.clone(), opened.then));
                self.emit(SessionEvent::RemoteLogin {
                    url,
                    failed: opened.had_login,
                });
            }
            Failure::Server(RemoteError::Confirm) => {
                self.remote.login = Some((url.clone(), opened.then));
                self.reject(MessageKey::RemoteConfirm);
                self.emit(SessionEvent::RemoteAddress(url));
            }
            Failure::Server(e) => self.reject(e.into()),
            Failure::Media(k) => self.reject(k),
        }
        // Last, as above: a login or a new address may be wanted.
        self.end_wait();
    }

    fn queue_download(&mut self, url: PathBuf, login: Option<Credentials>, then: UiCommand) {
        let had_login = login.is_some();
        let id = self.queue.push(download::job(url.clone(), login));
        self.remote.downloads.insert(
            id,
            Awaited {
                url,
                then: Box::new(then),
                token: self.token.load(Ordering::SeqCst),
                project: self.first_file(),
                had_login,
            },
        );
        self.jobs_changed(None, None);
    }

    fn first_file(&self) -> Option<PathBuf> {
        let l = self.loaded.as_ref()?;
        l.project.clips.first().map(|c| c.path.clone())
    }

    /// Goes on with the open that waited for the download.
    pub(super) fn download_finished(&mut self, job: JobId, report: &TaskReport) {
        let Some(waited) = self.remote.downloads.remove(&job) else {
            return;
        };
        let Some(done) = report.downloaded.as_deref() else {
            return;
        };
        match done.error {
            None if waited.token == self.token.load(Ordering::SeqCst)
                || (waited.project.is_some() && waited.project == self.first_file()) =>
            {
                self.command(*waited.then);
            }
            Some(RemoteError::Auth) => {
                let url = waited.url;
                self.remote.login = Some((url.clone(), waited.then));
                self.emit(SessionEvent::RemoteLogin {
                    url,
                    failed: waited.had_login,
                });
            }
            Some(RemoteError::Confirm) => {
                let url = waited.url;
                self.remote.login = Some((url.clone(), waited.then));
                self.reject(MessageKey::RemoteConfirm);
                self.emit(SessionEvent::RemoteAddress(url));
            }
            _ => {}
        }
    }

    /// An edit snaps to frames; for a URL they may still have to be fetched,
    /// which this thread must not wait for.
    pub(super) fn wait_for_frames(&mut self, cmd: &UiCommand) -> bool {
        let at = match cmd {
            UiCommand::InsertCut
            | UiCommand::SplitCut
            | UiCommand::SetStart
            | UiCommand::SetEnd => self.playhead(),
            UiCommand::SetStartAt(t) | UiCommand::SetEndAt(t) => *t,
            UiCommand::SetBounds { id, start, end } => {
                let Some(e) = self.editor() else {
                    return false;
                };
                let Some(s) = e.segments().iter().find(|s| s.id == *id) else {
                    return false;
                };
                let t = match end {
                    Some(end) if *start == s.start => *end,
                    _ => *start,
                };
                e.to_timeline(s.clip, t)
            }
            _ => return false,
        };
        let playhead = self.playhead();
        let Some((frames, local)) = self.editor().and_then(|e| e.frames_at(at)) else {
            return false;
        };
        if frames.cached(local) {
            return false;
        }
        let token = self.token.load(Ordering::SeqCst);
        let current = self.token.clone();
        let (tx, cmd) = (self.tx.clone(), Box::new(cmd.clone()));
        thread::spawn(move || {
            let stop = Arc::new(move || current.load(Ordering::SeqCst) != token);
            let found = remote::with_cancel(stop, || !frames.around(local).is_empty());
            let _ = tx.send(Msg::Warmed {
                token,
                found,
                cmd,
                playhead,
            });
        });
        true
    }

    pub(super) fn warmed(&mut self, token: u64, found: bool, cmd: UiCommand, playhead: Timestamp) {
        if token != self.token.load(Ordering::SeqCst) {
            return;
        }
        if !found {
            let error = remote::take_error().map_or(MessageKey::MediaIo, Into::into);
            return self.reject(error);
        }
        // The edit applies where the playhead was when it was asked for.
        let before = self.playhead.replace(playhead);
        self.run_command(cmd);
        self.playhead = before;
    }
}
