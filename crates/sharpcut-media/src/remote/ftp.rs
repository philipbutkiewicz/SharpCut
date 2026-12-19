//! The few passive-mode commands needed to read a file from an offset. One
//! connection per request: a range is stopped by hanging up.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

use url::Url;

use super::guard;
use super::http::unix_ms;
use super::source::{Fetched, Transport, io_error};
use super::{Credentials, RemoteError, decode};

const CONNECT: Duration = Duration::from_secs(10);
const IO: Duration = Duration::from_secs(20);

pub(super) struct Ftp {
    host: String,
    port: u16,
    path: String,
    credentials: Credentials,
    /// Refuse this computer and link-local addresses.
    guarded: bool,
}

struct Control {
    lines: BufReader<TcpStream>,
    peer: SocketAddr,
}

fn connect(addr: SocketAddr) -> Result<TcpStream, RemoteError> {
    let s = TcpStream::connect_timeout(&addr, CONNECT).map_err(|e| io_error(&e))?;
    s.set_read_timeout(Some(IO)).map_err(|e| io_error(&e))?;
    s.set_write_timeout(Some(IO)).map_err(|e| io_error(&e))?;
    Ok(s)
}

impl Control {
    fn line(&mut self) -> Result<String, RemoteError> {
        let mut line = Vec::new();
        (&mut self.lines)
            .take(4096)
            .read_until(b'\n', &mut line)
            .map_err(|e| io_error(&e))?;
        if !line.ends_with(b"\n") {
            return Err(RemoteError::Server);
        }
        Ok(String::from_utf8_lossy(&line).trim_end().to_string())
    }

    fn reply(&mut self) -> Result<(u16, String), RemoteError> {
        let first = self.line()?;
        let code: u16 = first
            .get(..3)
            .and_then(|c| c.parse().ok())
            .ok_or(RemoteError::Server)?;
        let mut last = first;
        if last.as_bytes().get(3) == Some(&b'-') {
            let done = format!("{code} ");
            for _ in 0..200 {
                last = self.line()?;
                if last.starts_with(&done) {
                    return Ok((code, last[4..].to_string()));
                }
            }
            return Err(RemoteError::Server);
        }
        Ok((code, last.get(4..).unwrap_or_default().to_string()))
    }

    fn ask(&mut self, command: &str) -> Result<(u16, String), RemoteError> {
        self.lines
            .get_mut()
            .write_all(format!("{command}\r\n").as_bytes())
            .map_err(|e| io_error(&e))?;
        self.reply()
    }

    /// The data connection goes to the control connection's address whatever
    /// the reply says, so a server cannot point it elsewhere.
    fn data(&mut self) -> Result<TcpStream, RemoteError> {
        let (code, text) = self.ask("EPSV")?;
        let port = if code == 229 {
            text.split("|||")
                .nth(1)
                .and_then(|s| s.split('|').next())
                .and_then(|p| p.parse::<u16>().ok())
        } else {
            let (code, text) = self.ask("PASV")?;
            let inner = text.split(['(', ')']).nth(1).unwrap_or(&text);
            let n: Vec<u16> = inner
                .split(',')
                .filter_map(|p| p.trim().parse().ok())
                .collect();
            (code == 227 && n.len() == 6 && n[4] < 256 && n[5] < 256).then(|| n[4] * 256 + n[5])
        };
        let mut addr = self.peer;
        addr.set_port(port.ok_or(RemoteError::Server)?);
        connect(addr)
    }
}

/// The control connection stays open for as long as the data is read.
struct Body {
    data: TcpStream,
    _control: Control,
}

impl Read for Body {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.data.read(buf)
    }
}

impl Ftp {
    pub(super) fn new(
        url: &str,
        credentials: Option<Credentials>,
        guarded: bool,
    ) -> Result<Ftp, RemoteError> {
        let url = Url::parse(url).map_err(|_| RemoteError::NotFound)?;
        let path = decode(url.path().strip_prefix('/').unwrap_or(url.path()));
        if path.is_empty() || path.chars().any(char::is_control) {
            return Err(RemoteError::NotFound);
        }
        // Each is sent as part of a command line.
        if let Some(c) = &credentials
            && c.user
                .chars()
                .chain(c.password.chars())
                .any(char::is_control)
        {
            return Err(RemoteError::Auth);
        }
        Ok(Ftp {
            guarded,
            host: url
                .host_str()
                .ok_or(RemoteError::NotFound)?
                .trim_matches(['[', ']'])
                .to_string(),
            port: url.port().unwrap_or(21),
            path,
            credentials: credentials
                .unwrap_or_else(|| Credentials::new("anonymous".into(), "sharpcut@".into())),
        })
    }

    fn login(&self) -> Result<Control, RemoteError> {
        let mut addrs = (self.host.as_str(), self.port)
            .to_socket_addrs()
            .map_err(|_| RemoteError::Unreachable)?
            .collect::<Vec<_>>();
        if self.guarded {
            let found = !addrs.is_empty();
            addrs.retain(|a| !guard::local(a.ip()));
            if found && addrs.is_empty() {
                return Err(RemoteError::Confirm);
            }
        }
        let mut addrs = addrs.into_iter();
        let mut last = RemoteError::Unreachable;
        let (stream, peer) = addrs
            .find_map(|a| match connect(a) {
                Ok(s) => Some((s, a)),
                Err(e) => {
                    last = e;
                    None
                }
            })
            .ok_or(last)?;
        let mut c = Control {
            lines: BufReader::new(stream),
            peer,
        };
        if c.reply()?.0 != 220 {
            return Err(RemoteError::Server);
        }
        let (mut code, _) = c.ask(&format!("USER {}", self.credentials.user))?;
        if code == 331 {
            code = c.ask(&format!("PASS {}", self.credentials.password))?.0;
        }
        match code {
            230 => {}
            530 | 331 | 332 => return Err(RemoteError::Auth),
            _ => return Err(RemoteError::Server),
        }
        if c.ask("TYPE I")?.0 != 200 {
            return Err(RemoteError::Server);
        }
        Ok(c)
    }
}

impl Transport for Ftp {
    fn fetch(&self, from: u64, _end: Option<u64>, first: bool) -> Result<Fetched, RemoteError> {
        let mut c = self.login()?;
        let (code, text) = c.ask(&format!("SIZE {}", self.path))?;
        let size = (code == 213)
            .then(|| text.trim().parse::<u64>().ok())
            .flatten();
        let (code, text) = c.ask(&format!("MDTM {}", self.path))?;
        let stamp = (code == 213).then(|| text.trim().to_string());
        let mtime_ms = stamp
            .as_deref()
            .filter(|s| s.len() >= 14 && s.is_ascii())
            .and_then(|s| {
                let n = |a: usize, b: usize| s[a..b].parse::<i64>().ok();
                Some(unix_ms(
                    n(0, 4)?,
                    n(4, 6)?,
                    n(6, 8)?,
                    n(8, 10)?,
                    n(10, 12)?,
                    n(12, 14)?,
                ))
            })
            .unwrap_or(0);
        let data = c.data()?;
        // At the opening this also finds out whether REST is there.
        let ranged = (first || from > 0) && c.ask(&format!("REST {from}"))?.0 == 350;
        match c.ask(&format!("RETR {}", self.path))?.0 {
            125 | 150 => {}
            550 => return Err(RemoteError::NotFound),
            530 => return Err(RemoteError::Auth),
            _ => return Err(RemoteError::Server),
        }
        Ok(Fetched {
            ranged: ranged || from == 0 && !first,
            size,
            validator: stamp.unwrap_or_default(),
            mtime_ms,
            body: Box::new(Body { data, _control: c }),
        })
    }
}
