//! Runs a child to the end, line by line; its whole tree can be paused or killed.

use std::io::{self, BufRead, BufReader, Read};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

#[derive(Debug)]
pub enum ProcessError {
    Cancelled,
    Io(io::Error),
}

const POLL: Duration = Duration::from_millis(100);
/// For output still in the pipes after the child has gone.
const DRAIN: Duration = Duration::from_millis(500);

fn read(stream: impl Read + Send + 'static, lines: Sender<String>) {
    std::thread::spawn(move || {
        let mut stream = BufReader::new(stream);
        let mut line = Vec::new();
        loop {
            line.clear();
            match stream.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
            let text = String::from_utf8_lossy(&line);
            if lines.send(text.trim_end().to_owned()).is_err() {
                return;
            }
        }
    });
}

#[cfg(unix)]
fn prepare(cmd: &mut Command) {
    std::os::unix::process::CommandExt::process_group(cmd, 0);
}

#[cfg(windows)]
fn prepare(cmd: &mut Command) {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    std::os::windows::process::CommandExt::creation_flags(cmd, CREATE_NO_WINDOW);
}

#[cfg(unix)]
fn kill_tree(child: &mut Child) {
    // SAFETY: kill has no memory effects; the child leads its own group and is
    // not yet waited for, so the id is still its own.
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
}

#[cfg(windows)]
fn kill_tree(child: &mut Child) {
    let mut kill = Command::new("taskkill");
    kill.args(["/T", "/F", "/PID", &child.id().to_string()]);
    prepare(&mut kill);
    let _ = kill.output();
    let _ = child.kill();
}

/// Stops or continues the child and its descendants.
#[cfg(unix)]
fn suspend_tree(child: &Child, suspend: bool) {
    let signal = if suspend {
        libc::SIGSTOP
    } else {
        libc::SIGCONT
    };
    // SAFETY: as in `kill_tree`.
    unsafe {
        libc::kill(-(child.id() as i32), signal);
    }
}

#[cfg(windows)]
fn suspend_tree(child: &Child, suspend: bool) {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32, Process32First, Process32Next,
        TH32CS_SNAPPROCESS, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::Threading::{
        OpenThread, ResumeThread, SuspendThread, THREAD_SUSPEND_RESUME,
    };

    fn snapshot(flags: u32) -> Option<HANDLE> {
        // SAFETY: no preconditions; the handle is closed by the caller.
        let handle = unsafe { CreateToolhelp32Snapshot(flags, 0) };
        (handle != INVALID_HANDLE_VALUE).then_some(handle)
    }

    let mut parents = Vec::new();
    if let Some(snap) = snapshot(TH32CS_SNAPPROCESS) {
        // SAFETY: the entry is plain data with its size set, as the calls require.
        unsafe {
            let mut entry: PROCESSENTRY32 = std::mem::zeroed();
            entry.dwSize = size_of::<PROCESSENTRY32>() as u32;
            let mut more = Process32First(snap, &mut entry);
            while more != 0 {
                parents.push((entry.th32ProcessID, entry.th32ParentProcessID));
                more = Process32Next(snap, &mut entry);
            }
            CloseHandle(snap);
        }
    }
    let mut tree = vec![child.id()];
    let mut next = 0;
    while next < tree.len() {
        let parent = tree[next];
        for &(id, of) in &parents {
            if of == parent && !tree.contains(&id) {
                tree.push(id);
            }
        }
        next += 1;
    }
    let Some(snap) = snapshot(TH32CS_SNAPTHREAD) else {
        return;
    };
    // SAFETY: as above; each opened thread handle is closed at once.
    unsafe {
        let mut entry: THREADENTRY32 = std::mem::zeroed();
        entry.dwSize = size_of::<THREADENTRY32>() as u32;
        let mut more = Thread32First(snap, &mut entry);
        while more != 0 {
            if tree.contains(&entry.th32OwnerProcessID) {
                let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                if !thread.is_null() {
                    if suspend {
                        SuspendThread(thread);
                    } else {
                        ResumeThread(thread);
                    }
                    CloseHandle(thread);
                }
            }
            more = Thread32Next(snap, &mut entry);
        }
        CloseHandle(snap);
    }
}

/// True when the child succeeded. Its stdin stays open until it ends, so a
/// child that watches stdin notices the app going away.
pub fn run(
    cmd: Command,
    cancel: &AtomicBool,
    on_line: &mut dyn FnMut(&str),
) -> Result<bool, ProcessError> {
    run_pausable(cmd, cancel, &AtomicBool::new(false), on_line)
}

/// [`run`] that keeps the tree suspended while `pause` is set.
pub fn run_pausable(
    mut cmd: Command,
    cancel: &AtomicBool,
    pause: &AtomicBool,
    on_line: &mut dyn FnMut(&str),
) -> Result<bool, ProcessError> {
    if cancel.load(Ordering::SeqCst) {
        return Err(ProcessError::Cancelled);
    }
    prepare(&mut cmd);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(ProcessError::Io)?;
    let (send, lines) = mpsc::channel();
    if let Some(out) = child.stdout.take() {
        read(out, send.clone());
    }
    if let Some(err) = child.stderr.take() {
        read(err, send.clone());
    }
    drop(send);
    let stdin = child.stdin.take();
    let mut ended = None;
    let mut suspended = false;
    loop {
        match lines.recv_timeout(POLL) {
            Ok(line) => on_line(&line),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                if ended.is_some() {
                    break;
                }
                std::thread::sleep(POLL);
            }
        }
        if cancel.load(Ordering::SeqCst) {
            if ended.is_none() {
                kill_tree(&mut child);
                let _ = child.wait();
            }
            return Err(ProcessError::Cancelled);
        }
        let wanted = pause.load(Ordering::SeqCst);
        if wanted != suspended && ended.is_none() {
            suspend_tree(&child, wanted);
            suspended = wanted;
        }
        match ended {
            // A grandchild may hold the pipes open: do not wait for their end.
            Some((_, at)) if Instant::now() - at > DRAIN => break,
            Some(_) => {}
            None => {
                if let Some(status) = child.try_wait().map_err(ProcessError::Io)? {
                    ended = Some((status.success(), Instant::now()));
                }
            }
        }
    }
    drop(stdin);
    Ok(ended.is_some_and(|(ok, _)| ok))
}
