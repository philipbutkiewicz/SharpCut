//! Looks for a newer release. Nothing is downloaded or installed.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;

pub const RELEASES_API: &str =
    "https://api.github.com/repos/philipbutkiewicz/SharpCut/releases?per_page=30";
pub const RELEASES_PAGE: &str = "https://github.com/philipbutkiewicz/SharpCut/releases";
const REPOSITORY: &str = "https://github.com/philipbutkiewicz/SharpCut/";

const NOTES_LIMIT: usize = 8000;
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub notes: String,
    pub page: String,
}

#[derive(Debug)]
pub struct CheckFailed;

#[derive(Deserialize)]
struct Listed {
    tag_name: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
}

fn version(text: &str) -> Option<[u32; 3]> {
    let mut out = [0; 3];
    let mut parts = text.strip_prefix('v').unwrap_or(text).split('.');
    for (slot, part) in out.iter_mut().zip(parts.by_ref()) {
        *slot = part.parse().ok()?;
    }
    parts.next().is_none().then_some(out)
}

fn plain(notes: &str) -> String {
    let text = notes
        .lines()
        .map(|l| {
            let l = l.trim_end();
            match l.trim_start_matches('#') {
                rest if rest.len() < l.len() && rest.starts_with(' ') => rest.trim_start(),
                _ => l,
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        .replace("**", "");
    let text = text.trim();
    match text.char_indices().nth(NOTES_LIMIT) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

/// The link is handed to the system's opener, so only a plain address inside the repository passes.
fn page(url: &str) -> String {
    let safe = url.starts_with(REPOSITORY)
        && url
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/-._:".contains(c));
    if safe { url } else { RELEASES_PAGE }.to_string()
}

/// The highest published release above `current`. The C# 1.x releases never count.
pub fn newest(json: &str, current: &str) -> Result<Option<Release>, CheckFailed> {
    let listed: Vec<Listed> = serde_json::from_str(json).map_err(|_| CheckFailed)?;
    let current = version(current).ok_or(CheckFailed)?;
    Ok(listed
        .into_iter()
        .filter(|r| !r.draft && !r.prerelease)
        .filter_map(|r| Some((version(&r.tag_name)?, r)))
        .filter(|(v, _)| v[0] >= 2 && *v > current)
        .max_by_key(|(v, _)| *v)
        .map(|([a, b, c], r)| Release {
            version: format!("{a}.{b}.{c}"),
            notes: plain(r.body.as_deref().unwrap_or_default()),
            page: page(&r.html_url),
        }))
}

/// The system's own curl, so TLS, certificates and proxies are the system's.
fn curl() -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let mut c = Command::new(Path::new(&root).join(r"System32\curl.exe"));
        c.creation_flags(CREATE_NO_WINDOW);
        c
    }
    #[cfg(not(windows))]
    Command::new("/usr/bin/curl")
}

/// Blocks for up to 20 seconds.
pub fn check(url: &str, current: &str) -> Result<Option<Release>, CheckFailed> {
    // `-q` must come first: a .curlrc could add identifying headers.
    let out = curl()
        .args(["-q", "--silent", "--fail", "--location"])
        .args(["--proto", "=https,http", "--proto-redir", "=https"])
        .args(["--connect-timeout", "10", "--max-time", "20"])
        .args(["--max-filesize", "2000000"])
        .args(["--user-agent", "SharpCut"])
        .arg(url)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|_| CheckFailed)?;
    if !out.status.success() {
        return Err(CheckFailed);
    }
    newest(&String::from_utf8_lossy(&out.stdout), current)
}

/// True at most once a day. The attempt is recorded in `stamp`, so failures count too.
pub fn claim_daily(stamp: &Path, now: SystemTime) -> bool {
    let now = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let last = std::fs::read_to_string(stamp)
        .ok()
        .and_then(|t| t.trim().parse::<u64>().ok());
    if last.is_some_and(|last| now >= last && now - last < DAY.as_secs()) {
        return false;
    }
    stamp
        .parent()
        .is_none_or(|dir| std::fs::create_dir_all(dir).is_ok())
        && std::fs::write(stamp, now.to_string()).is_ok()
}
