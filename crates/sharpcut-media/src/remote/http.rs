use std::io::Read;
use std::time::Duration;

use ureq::Agent;
use ureq::unversioned::transport::DefaultConnector;

use super::guard::{Blocked, Guard};
use super::source::{Fetched, Transport};
use super::{Credentials, RemoteError};

const CHUNK_BODY: Duration = Duration::from_secs(120);
/// The opening request can turn into the whole download.
const WHOLE_BODY: Duration = Duration::from_secs(6 * 3600);

pub(super) struct Http {
    agent: Agent,
    url: String,
    authorization: Option<String>,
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

impl Http {
    pub(super) fn new(
        url: &str,
        credentials: Option<Credentials>,
        guarded: bool,
    ) -> Result<Http, RemoteError> {
        let config = sharpcut_net::config()
            .https_only(url.starts_with("https:"))
            .http_status_as_error(false)
            .build();
        Ok(Http {
            agent: Agent::with_parts(config, DefaultConnector::default(), Guard::new(guarded)),
            url: url.to_string(),
            authorization: credentials.map(|c| {
                format!(
                    "Basic {}",
                    base64(format!("{}:{}", c.user, c.password).as_bytes())
                )
            }),
        })
    }
}

fn failure(e: ureq::Error) -> RemoteError {
    match e {
        ureq::Error::Timeout(_) => RemoteError::Timeout,
        ureq::Error::Other(e) if e.is::<Blocked>() => RemoteError::Confirm,
        ureq::Error::Tls(_) | ureq::Error::Rustls(_) => RemoteError::Tls,
        ureq::Error::Io(e) if e.to_string().contains("certificate") => RemoteError::Tls,
        ureq::Error::Io(e) => super::source::io_error(&e),
        ureq::Error::Protocol(_) => RemoteError::Server,
        _ => RemoteError::Unreachable,
    }
}

/// `Wed, 21 Oct 2015 07:28:00 GMT`, the only form servers may still send.
fn http_date(s: &str) -> Option<i64> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let mut it = s.split_whitespace().skip(1);
    let day: i64 = it.next()?.parse().ok()?;
    let month = it.next()?;
    let month = MONTHS.iter().position(|m| *m == month)? as i64 + 1;
    let year: i64 = it.next()?.parse().ok()?;
    let mut time = it.next()?.split(':').map(|p| p.parse::<i64>().ok());
    let (h, m, sec) = (time.next()??, time.next()??, time.next()??);
    let sane = (1..=9999).contains(&year)
        && [(day, 31), (h, 23), (m, 59), (sec, 60)]
            .iter()
            .all(|&(v, max)| (0..=max).contains(&v));
    if !sane {
        return None;
    }
    Some(unix_ms(year, month, day, h, m, sec))
}

pub(super) fn unix_ms(y: i64, m: i64, d: i64, h: i64, min: i64, s: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    (days * 86_400 + h * 3600 + min * 60 + s).saturating_mul(1000)
}

impl Transport for Http {
    fn fetch(&self, from: u64, end: Option<u64>, first: bool) -> Result<Fetched, RemoteError> {
        let range = match end {
            Some(end) => format!("bytes={from}-{}", end - 1),
            None => format!("bytes={from}-"),
        };
        let mut request = self
            .agent
            .get(&self.url)
            .header("Range", &range)
            .header("Accept-Encoding", "identity");
        if let Some(a) = &self.authorization {
            request = request.header("Authorization", a);
        }
        let body_time = if first || end.is_none() {
            WHOLE_BODY
        } else {
            CHUNK_BODY
        };
        let response = request
            .config()
            .timeout_recv_body(Some(body_time))
            .build()
            .call()
            .map_err(failure)?;
        let status = response.status().as_u16();
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        let (ranged, size) = match status {
            206 => {
                let range = header("content-range").unwrap_or_default();
                let (span, total) = range
                    .strip_prefix("bytes ")
                    .and_then(|r| r.split_once('/'))
                    .ok_or(RemoteError::Server)?;
                if span.split('-').next().and_then(|a| a.parse().ok()) != Some(from) {
                    return Err(RemoteError::Server);
                }
                // Without the total the answer cannot be told from the whole file.
                (true, Some(total.parse().map_err(|_| RemoteError::Server)?))
            }
            200 => (
                false,
                header("content-length").and_then(|v| v.parse::<u64>().ok()),
            ),
            401 | 407 => return Err(RemoteError::Auth),
            403 | 404 | 410 => return Err(RemoteError::NotFound),
            _ => return Err(RemoteError::Server),
        };
        let modified = header("last-modified").unwrap_or_default();
        let mtime_ms = http_date(&modified).unwrap_or(0);
        let validator = header("etag").unwrap_or(modified);
        let body: Box<dyn Read + Send> = Box::new(response.into_body().into_reader());
        Ok(Fetched {
            ranged,
            size,
            validator,
            mtime_ms,
            body,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_become_unix_milliseconds() {
        assert_eq!(
            http_date("Wed, 21 Oct 2015 07:28:00 GMT"),
            Some(1_445_412_480_000)
        );
        assert_eq!(unix_ms(1970, 1, 1, 0, 0, 0), 0);
        assert_eq!(unix_ms(2000, 3, 1, 0, 0, 0), 951_868_800_000);
        assert_eq!(http_date("yesterday"), None);
    }
}
