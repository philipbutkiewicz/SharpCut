//! Loopback HTTP and FTP test doubles.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

#[derive(Default)]
pub struct State {
    files: Mutex<HashMap<String, Arc<Vec<u8>>>>,
    etags: Mutex<HashMap<String, u64>>,
    /// Ranges (HTTP) or REST (FTP) are refused.
    pub no_ranges: AtomicBool,
    /// Send nothing after accepting a request.
    pub stall: AtomicBool,
    /// Milliseconds slept before each 16 KiB of body.
    pub throttle_ms: AtomicU64,
    /// Hangs up on everyone. Dropping the server instead frees its port for another one.
    pub hang_up: AtomicBool,
    /// Body bytes sent.
    pub sent: AtomicU64,
    /// Close the connection after this many body bytes of a response; 0 is off.
    pub cut_after: AtomicU64,
    /// Once: stop sending after this many body bytes of a response and hold the connection open.
    pub stall_body_after: AtomicU64,
    /// Added to the announced length, so that it is wrong.
    pub length_skew: AtomicI64,
    /// No length is announced; the body ends with the connection.
    pub no_length: AtomicBool,
    redirects: Mutex<HashMap<String, String>>,
    /// `user:password` that must be given.
    auth: Mutex<Option<(String, String)>>,
    requests: Mutex<Vec<String>>,
    stop: AtomicBool,
}

impl State {
    pub fn put(&self, path: &str, data: Vec<u8>) {
        *self.etags.lock().unwrap().entry(path.into()).or_insert(0) += 1;
        self.files
            .lock()
            .unwrap()
            .insert(path.into(), Arc::new(data));
    }

    /// Requests for `from` are answered with a redirect to `to`.
    pub fn redirect(&self, from: &str, to: &str) {
        self.redirects
            .lock()
            .unwrap()
            .insert(from.into(), to.into());
    }

    pub fn require_login(&self, user: &str, password: &str) {
        *self.auth.lock().unwrap() = Some((user.into(), password.into()));
    }

    /// Request lines: `GET /a bytes=0-9` or FTP commands.
    pub fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }

    fn log(&self, line: String) {
        self.requests.lock().unwrap().push(line);
    }

    /// False when the connection has to end after the body.
    fn body(&self, out: &mut impl Write, data: &[u8]) -> bool {
        let cut = self.cut_after.load(Ordering::SeqCst);
        let (data, whole) = match cut {
            0 => (data, true),
            n => (
                &data[..data.len().min(n as usize)],
                data.len() <= n as usize,
            ),
        };
        let stall_at = self.stall_body_after.swap(0, Ordering::SeqCst) as usize;
        let mut sent = 0;
        for chunk in data.chunks(16 * 1024) {
            if stall_at > 0 && sent >= stall_at {
                while !self.stop.load(Ordering::SeqCst) {
                    thread::sleep(Duration::from_millis(20));
                }
                return false;
            }
            sent += chunk.len();
            let ms = self.throttle_ms.load(Ordering::SeqCst);
            if ms > 0 {
                thread::sleep(Duration::from_millis(ms));
            }
            if self.stop.load(Ordering::SeqCst) {
                return false;
            }
            // Ahead of the sending: a client can be done with it before the next line runs.
            self.sent.fetch_add(chunk.len() as u64, Ordering::SeqCst);
            if out.write_all(chunk).is_err() {
                return false;
            }
        }
        whole
    }
}

pub struct Server {
    pub state: Arc<State>,
    port: u16,
    scheme: &'static str,
}

impl std::ops::Deref for Server {
    type Target = State;
    fn deref(&self) -> &State {
        &self.state
    }
}

impl Server {
    pub fn http() -> Server {
        Server::start("http", serve_http)
    }

    pub fn ftp() -> Server {
        Server::start("ftp", serve_ftp)
    }

    fn start(scheme: &'static str, serve: fn(TcpStream, &State)) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(State::default());
        let shared = state.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                if shared.stop.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = stream else { continue };
                if shared.hang_up.load(Ordering::SeqCst) {
                    continue;
                }
                let state = shared.clone();
                thread::spawn(move || serve(stream, &state));
            }
        });
        Server {
            state,
            port,
            scheme,
        }
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}://127.0.0.1:{}{path}", self.scheme, self.port)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.state.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
    }
}

fn base64(data: &[u8]) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = c
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | u32::from(b) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= c.len() {
                T[(n >> (18 - 6 * i) & 63) as usize] as char
            } else {
                '='
            });
        }
    }
    out
}

fn stall(state: &State) {
    while state.stall.load(Ordering::SeqCst) && !state.stop.load(Ordering::SeqCst) {
        thread::sleep(Duration::from_millis(20));
    }
}

fn serve_http(stream: TcpStream, state: &State) {
    let mut out = stream.try_clone().unwrap();
    let mut input = BufReader::new(stream);
    loop {
        let mut head = Vec::new();
        loop {
            let mut line = String::new();
            if input.read_line(&mut line).unwrap_or(0) == 0 {
                return;
            }
            if line == "\r\n" {
                break;
            }
            head.push(line.trim_end().to_string());
        }
        if state.hang_up.load(Ordering::SeqCst) {
            return;
        }
        let header = |name: &str| {
            head.iter().find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.eq_ignore_ascii_case(name).then(|| v.trim().to_string())
            })
        };
        let path = head[0].split_whitespace().nth(1).unwrap_or("/").to_string();
        let range = header("range");
        state.log(format!("GET {path} {}", range.clone().unwrap_or_default()));
        stall(state);
        if let Some((u, p)) = state.auth.lock().unwrap().clone() {
            let want = format!("Basic {}", base64(format!("{u}:{p}").as_bytes()));
            if header("authorization") != Some(want) {
                let _ = out.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n");
                continue;
            }
        }
        let name = path.split('?').next().unwrap_or(&path);
        let target = state.redirects.lock().unwrap().get(name).cloned();
        if let Some(to) = target {
            let reply =
                format!("HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\n\r\n");
            let _ = out.write_all(reply.as_bytes());
            continue;
        }
        let Some(data) = state.files.lock().unwrap().get(name).cloned() else {
            let _ = out.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
            continue;
        };
        let etag = state.etags.lock().unwrap()[name];
        let len = data.len();
        let asked = range
            .filter(|_| !state.no_ranges.load(Ordering::SeqCst))
            .and_then(|r| {
                let (a, b) = r.strip_prefix("bytes=")?.split_once('-')?;
                let a: usize = a.parse().ok()?;
                let b = b.parse::<usize>().map_or(len, |b| b + 1).min(len);
                (a < b).then_some((a, b))
            });
        let common =
            format!("ETag: \"v{etag}\"\r\nLast-Modified: Wed, 21 Oct 2015 07:28:00 GMT\r\n");
        let (a, b, status) = match asked {
            Some((a, b)) => (
                a,
                b,
                format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {a}-{}/{len}\r\n",
                    b - 1
                ),
            ),
            None => (0, len, "HTTP/1.1 200 OK\r\n".into()),
        };
        let skewed = (b - a) as i64 + state.length_skew.load(Ordering::SeqCst);
        let length = if state.no_length.load(Ordering::SeqCst) {
            "Connection: close\r\n".to_string()
        } else {
            format!("Content-Length: {}\r\n", skewed.max(0))
        };
        let reply = format!("{status}{common}{length}\r\n");
        if out.write_all(reply.as_bytes()).is_err() {
            return;
        }
        let whole = state.body(&mut out, &data[a..b]);
        if !whole || state.no_length.load(Ordering::SeqCst) || skewed != (b - a) as i64 {
            let _ = out.shutdown(Shutdown::Both);
            return;
        }
    }
}

fn serve_ftp(stream: TcpStream, state: &State) {
    let mut out = stream.try_clone().unwrap();
    let mut input = BufReader::new(stream);
    let mut say = |s: &str| out.write_all(format!("{s}\r\n").as_bytes()).is_ok();
    say("220-test double\r\n220 ready");
    let (mut user, mut rest, mut data) = (String::new(), 0usize, None::<TcpListener>);
    loop {
        let mut line = String::new();
        if input.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let line = line.trim_end();
        state.log(line.to_string());
        stall(state);
        let (cmd, arg) = line.split_once(' ').unwrap_or((line, ""));
        let file = state.files.lock().unwrap().get(&format!("/{arg}")).cloned();
        let ok = match cmd {
            "USER" => {
                user = arg.into();
                say("331 password")
            }
            "PASS" => match state.auth.lock().unwrap().clone() {
                Some((u, p)) if u != user || p != arg => say("530 no"),
                _ => say("230 in"),
            },
            "TYPE" => say("200 ok"),
            "SIZE" => match file {
                Some(f) => say(&format!("213 {}", f.len())),
                None => say("550 no"),
            },
            "MDTM" => match file {
                Some(_) => say("213 20151021072800"),
                None => say("550 no"),
            },
            "EPSV" => {
                let l = TcpListener::bind("127.0.0.1:0").unwrap();
                let port = l.local_addr().unwrap().port();
                data = Some(l);
                say(&format!("229 ok (|||{port}|)"))
            }
            "REST" if state.no_ranges.load(Ordering::SeqCst) => say("502 no"),
            "REST" => {
                rest = arg.parse().unwrap_or(0);
                say("350 ok")
            }
            "RETR" => match (file, data.take()) {
                (Some(f), Some(l)) => {
                    say("150 sending");
                    if let Ok((mut s, _)) = l.accept() {
                        state.body(&mut s, &f[rest.min(f.len())..]);
                        let _ = s.shutdown(Shutdown::Write);
                        let _ = s.read(&mut [0]);
                    }
                    rest = 0;
                    say("226 done")
                }
                _ => say("550 no"),
            },
            "QUIT" => {
                say("221 bye");
                return;
            }
            _ => say("502 no"),
        };
        if !ok {
            return;
        }
    }
}
