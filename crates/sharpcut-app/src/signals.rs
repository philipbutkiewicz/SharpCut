//! SIGTERM, SIGHUP and SIGINT: a logout, a system shutdown or a closed terminal.

use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{FromRawFd, IntoRawFd};
use std::sync::atomic::{AtomicI32, Ordering};
use std::thread;

static WAKE: AtomicI32 = AtomicI32::new(-1);

/// Runs between any two instructions of any thread: only what is safe there.
extern "C" fn wake(_: libc::c_int) {
    // SAFETY: `write` and errno may be used in a handler; the descriptor is never closed.
    unsafe {
        let errno = libc::__errno_location();
        let before = *errno;
        let one = 1u64;
        libc::write(WAKE.load(Ordering::SeqCst), (&raw const one).cast(), 8);
        *errno = before;
    }
}

/// Calls `quit` on a thread of its own at each of these signals, instead of ending the process.
/// Children get the default back when they start: no signal is blocked, which they would inherit.
pub fn on_quit_signal(quit: impl Fn() + Send + 'static) -> io::Result<()> {
    // SAFETY: a new descriptor, owned by the file.
    let mut woken = unsafe {
        let fd = libc::eventfd(0, libc::EFD_CLOEXEC);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        File::from_raw_fd(fd)
    };
    WAKE.store(woken.try_clone()?.into_raw_fd(), Ordering::SeqCst);
    thread::Builder::new()
        .name("sharpcut-signals".into())
        .spawn(move || {
            while woken.read_exact(&mut [0; 8]).is_ok() {
                quit();
            }
        })?;
    for signal in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
        // SAFETY: both structs are valid, and `wake` is safe as a handler.
        unsafe {
            let mut old: libc::sigaction = std::mem::zeroed();
            libc::sigaction(signal, std::ptr::null(), &mut old);
            // As under nohup.
            if old.sa_sigaction == libc::SIG_IGN {
                continue;
            }
            let mut new: libc::sigaction = std::mem::zeroed();
            new.sa_sigaction = wake as extern "C" fn(libc::c_int) as libc::sighandler_t;
            new.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut new.sa_mask);
            if libc::sigaction(signal, &new, std::ptr::null_mut()) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::process::{Child, ChildStdout, Command, Stdio};
    use std::time::{Duration, Instant};

    use super::*;

    const CHILD: &str = "SHARPCUT_TEST_SIGNALS";

    /// Not a test by itself: the process the others send signals to.
    #[test]
    fn child() {
        if std::env::var_os(CHILD).is_none() {
            return;
        }
        let (send, quits) = std::sync::mpsc::channel();
        on_quit_signal(move || {
            let _ = send.send(());
        })
        .unwrap();
        let status = Command::new("/bin/cat").arg("/proc/self/status").output();
        let status = String::from_utf8(status.unwrap().stdout).unwrap();
        for line in status.lines().filter(|l| l.starts_with("Sig")) {
            println!("CHILD {line}");
        }
        println!("READY");
        // Sleeping in a system call, as the event loop does.
        let quit = quits.recv_timeout(Duration::from_secs(20)).is_ok();
        // While the app saves, more of them come: systemd sends SIGHUP after SIGTERM.
        std::thread::sleep(Duration::from_millis(300));
        println!("ENDED {quit}");
    }

    fn start(before: impl Fn() + Send + Sync + 'static) -> Child {
        let mut c = Command::new(std::env::current_exe().unwrap());
        c.args(["--exact", "signals::tests::child", "--nocapture"])
            .env(CHILD, "1")
            .stdout(Stdio::piped());
        // SAFETY: only `signal` is called.
        unsafe {
            c.pre_exec(move || {
                // A shell ignores SIGINT for what it runs in the background.
                for signal in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
                    libc::signal(signal, libc::SIG_DFL);
                }
                before();
                Ok(())
            })
        };
        c.spawn().unwrap()
    }

    /// Everything the child printed up to `READY`.
    fn ready(child: &mut Child) -> (String, ChildStdout) {
        let mut out = child.stdout.take().unwrap();
        let mut text = String::new();
        while !text.contains("READY") {
            let mut byte = [0];
            assert_eq!(out.read(&mut byte).unwrap(), 1, "ended early: {text}");
            text.push(char::from(byte[0]));
        }
        (text, out)
    }

    fn send(child: &Child, signal: libc::c_int) {
        // SAFETY: the child has not been waited for, so the id is its own.
        assert_eq!(unsafe { libc::kill(child.id() as i32, signal) }, 0);
    }

    #[test]
    fn each_signal_quits_once_and_more_of_them_do_not_cut_it_short() {
        for signal in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
            let mut child = start(|| ());
            let (_, mut out) = ready(&mut child);
            send(&child, signal);
            thread::sleep(Duration::from_millis(100));
            for again in [libc::SIGHUP, libc::SIGTERM, libc::SIGTERM] {
                send(&child, again);
            }
            let mut rest = String::new();
            out.read_to_string(&mut rest).unwrap();
            let status = child.wait().unwrap();
            assert!(status.success(), "{signal}: {status}");
            assert!(rest.contains("ENDED true"), "{signal}: {rest}");
        }
    }

    #[test]
    fn children_get_no_mask_and_no_ignored_signal() {
        let mut child = start(|| ());
        let (text, _out) = ready(&mut child);
        send(&child, libc::SIGTERM);
        child.wait().unwrap();
        let of = |name: &str| {
            let line = text.lines().find(|l| l.contains(name)).unwrap();
            u64::from_str_radix(line.split_whitespace().last().unwrap(), 16).unwrap()
        };
        let ours = [libc::SIGTERM, libc::SIGHUP, libc::SIGINT];
        for name in ["SigBlk", "SigIgn", "SigCgt"] {
            let set = of(name);
            assert!(
                ours.iter().all(|s| set & (1 << (s - 1)) == 0),
                "{name} {set:x}"
            );
        }
    }

    #[test]
    fn a_signal_ignored_from_outside_stays_ignored() {
        let mut child = start(|| {
            // SAFETY: may be called between fork and exec.
            unsafe { libc::signal(libc::SIGHUP, libc::SIG_IGN) };
        });
        let (_, _out) = ready(&mut child);
        send(&child, libc::SIGHUP);
        let until = Instant::now() + Duration::from_millis(500);
        while Instant::now() < until {
            assert!(child.try_wait().unwrap().is_none());
            thread::sleep(Duration::from_millis(20));
        }
        send(&child, libc::SIGTERM);
        let status = child.wait().unwrap();
        assert_eq!((status.signal(), status.code()), (None, Some(0)));
    }
}
