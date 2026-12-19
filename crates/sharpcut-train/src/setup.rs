//! The private Python environment: what it takes, and how it gets there.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;

pub use crate::download::{download, sha256_file};
use crate::process::{self, ProcessError};

const UV_VERSION: &str = "0.13.17";
const PYTHON: &str = "3.12";
const YOLOX_URL: &str =
    "https://github.com/Megvii-BaseDetection/YOLOX/archive/refs/tags/0.3.0.tar.gz";
const YOLOX_SHA: &str = "972ddb9cb13d508fac3738e814449327cec29bc55fbd8a125c67d9080edfc02d";
const WEIGHTS_URL: &str =
    "https://github.com/Megvii-BaseDetection/YOLOX/releases/download/0.1.1rc0/";
pub const WEIGHTS: [(&str, &str); 3] = [
    (
        "yolox_nano.pth",
        "cd28f55fbbc1829f99d9ac9b38a16d259a22889739c8728ea877610201feff7b",
    ),
    (
        "yolox_tiny.pth",
        "9de513de589ac98bb92d3bca53b5af7b9acfa9b0bacb831f7999d0f7afaee8f0",
    ),
    (
        "yolox_s.pth",
        "f55ded7181e1b0c13285c56e7790b8f0e8f8db590fe4edb37f0b7f345c913a30",
    ),
];
const REQUIREMENTS: &str = "torch==2.15.0
torchvision==0.29.2
numpy==2.5.5
opencv-python-headless==5.1.0.95
loguru==0.8.0
tqdm==4.70.2
tabulate==0.10.0
psutil==7.2.2
pycocotools==2.0.11
thop==0.1.1.post2209072238
onnx==1.23.2
";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    MacArm64,
    WindowsX64,
    LinuxX64,
    /// The pinned PyTorch needs macOS 14.
    OldMac,
    /// PyTorch has no current build for it, or it has never been tried.
    Unsupported,
}

impl Platform {
    pub fn current() -> Platform {
        let version = cfg!(target_os = "macos")
            .then(|| {
                Command::new("/usr/bin/sw_vers")
                    .arg("-productVersion")
                    .output()
            })
            .and_then(Result::ok)
            .and_then(|o| String::from_utf8(o.stdout).ok());
        Platform::for_host(
            std::env::consts::OS,
            std::env::consts::ARCH,
            version.as_deref(),
        )
    }

    pub fn for_host(os: &str, arch: &str, os_version: Option<&str>) -> Platform {
        let major = os_version.and_then(|v| v.trim().split('.').next()?.parse::<u32>().ok());
        match (os, arch) {
            ("macos", "aarch64") if major.is_some_and(|m| m < 14) => Platform::OldMac,
            ("macos", "aarch64") => Platform::MacArm64,
            ("windows", "x86_64") => Platform::WindowsX64,
            ("linux", "x86_64") => Platform::LinuxX64,
            _ => Platform::Unsupported,
        }
    }

    fn uv(self) -> Option<(&'static str, &'static str)> {
        Some(match self {
            Platform::MacArm64 => (
                "uv-aarch64-apple-darwin.tar.gz",
                "12d7e5283a4107716389940d8b7b9eff3e5e8152edf3cf51b26d3a7b6736b4ab",
            ),
            Platform::WindowsX64 => (
                "uv-x86_64-pc-windows-msvc.zip",
                "36f0b1614657755db8782842a627bc56f293a6275cfc5d14fa2d62b215646a55",
            ),
            Platform::LinuxX64 => (
                "uv-x86_64-unknown-linux-gnu.tar.gz",
                "aed32e5d7f83da8d91dc5cd266791282eb2c4d0393ae825d26786d1cf72ac55c",
            ),
            Platform::OldMac | Platform::Unsupported => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Torch {
    /// The PyPI wheel (Metal on macOS).
    Default,
    Cpu,
    Cuda,
}

impl Torch {
    pub fn pick(platform: Platform, nvidia: bool) -> Torch {
        match platform {
            Platform::MacArm64 => Torch::Default,
            _ if nvidia => Torch::Cuda,
            _ => Torch::Cpu,
        }
    }

    fn backend(self) -> Option<&'static str> {
        match self {
            Torch::Default => None,
            Torch::Cpu => Some("cpu"),
            Torch::Cuda => Some("cu132"),
        }
    }
}

pub fn has_nvidia() -> bool {
    let mut cmd = Command::new("nvidia-smi");
    cmd.arg("-L");
    process::run(cmd, &AtomicBool::new(false), &mut |_| {}).unwrap_or(false)
}

#[derive(Clone, Debug)]
pub struct Part {
    /// A proper name, not translated.
    pub name: &'static str,
    pub download: u64,
    pub disk: u64,
    pub licence: &'static str,
}

const MB: u64 = 1_000_000;

/// Sizes are measured on macOS; the others are estimates from the wheel sizes.
pub fn plan(platform: Platform, torch: Torch, weights: bool) -> Vec<Part> {
    let part = |name, download, disk, licence| Part {
        name,
        download: download * MB,
        disk: disk * MB,
        licence,
    };
    let (torch_download, torch_disk) = match (platform, torch) {
        (_, Torch::Cuda) => (2150, 4800),
        (Platform::MacArm64, _) => (139, 580),
        _ => (130, 640),
    };
    let mut parts = vec![
        part("uv 0.13.17", 17, 30, "MIT OR Apache-2.0"),
        part("CPython 3.12", 25, 75, "PSF-2.0"),
        part(
            "PyTorch 2.15, torchvision",
            torch_download,
            torch_disk,
            "BSD-3-Clause",
        ),
        part(
            "OpenCV, NumPy, ONNX, pycocotools…",
            75,
            280,
            "Apache-2.0, BSD, MIT, MPL-2.0",
        ),
        part("YOLOX 0.3.0", 3, 5, "Apache-2.0"),
    ];
    if weights {
        parts.push(part(
            "YOLOX Nano, Tiny, S (COCO)",
            121,
            128,
            "not stated by the authors",
        ));
    }
    parts
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Uv,
    Python,
    Packages,
    Yolox,
    Weights,
}

pub fn steps(weights: bool) -> Vec<Step> {
    let mut steps = vec![Step::Uv, Step::Python, Step::Packages, Step::Yolox];
    if weights {
        steps.push(Step::Weights);
    }
    steps
}

#[derive(Debug)]
pub enum SetupError {
    Cancelled,
    Unsupported,
    /// Another failure of the transfer, with its text.
    Download(String),
    Offline,
    Timeout,
    Status(u16),
    DiskFull,
    Checksum,
    /// The last line of a tool that failed.
    Tool(String),
    Io(io::Error),
}

impl From<io::Error> for SetupError {
    fn from(e: io::Error) -> SetupError {
        SetupError::Io(e)
    }
}

#[derive(Clone, Debug)]
pub struct Env {
    root: PathBuf,
}

impl Env {
    pub fn new(root: PathBuf) -> Env {
        Env { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn python(&self) -> PathBuf {
        let venv = self.root.join("venv");
        if cfg!(windows) {
            venv.join("Scripts").join("python.exe")
        } else {
            venv.join("bin").join("python")
        }
    }

    pub fn yolox(&self) -> PathBuf {
        self.root.join("YOLOX-0.3.0")
    }

    pub fn weights(&self, file: &str) -> PathBuf {
        self.root.join("weights").join(file)
    }

    fn uv(&self) -> PathBuf {
        self.root
            .join("uv")
            .join(if cfg!(windows) { "uv.exe" } else { "uv" })
    }

    fn marker(&self, step: Step) -> PathBuf {
        self.root.join("done").join(format!("{step:?}"))
    }

    pub fn done(&self, step: Step) -> bool {
        self.marker(step).is_file()
    }

    pub fn mark(&self, step: Step) -> io::Result<()> {
        fs::create_dir_all(self.root.join("done"))?;
        fs::write(self.marker(step), "")
    }

    pub fn ready(&self) -> bool {
        steps(false).into_iter().all(|s| self.done(s))
    }

    pub fn has_weights(&self) -> bool {
        self.done(Step::Weights)
    }

    /// Deletes what `install` put into the environment folder, and the folder
    /// once it is empty.
    pub fn remove(&self) -> io::Result<()> {
        // Markers first: a half removed folder must not look ready.
        for name in [
            "done",
            "uv",
            "venv",
            "python",
            "cache",
            "weights",
            "YOLOX-0.3.0",
        ] {
            gone(fs::remove_dir_all(self.root.join(name)))?;
        }
        let platforms = [Platform::MacArm64, Platform::WindowsX64, Platform::LinuxX64];
        let archives = platforms.iter().filter_map(|p| Some(p.uv()?.0));
        for name in archives.chain(["yolox.tar.gz", "requirements.txt", "setup.log"]) {
            let file = self.root.join(name);
            gone(fs::remove_file(file.with_extension("part")))?;
            gone(fs::remove_file(file))?;
        }
        match fs::remove_dir(&self.root) {
            Err(e) if e.kind() == io::ErrorKind::DirectoryNotEmpty => Ok(()),
            other => gone(other),
        }
    }

    fn command(&self, program: PathBuf) -> Command {
        let mut cmd = Command::new(program);
        for (name, _) in std::env::vars_os() {
            let text = name.to_string_lossy();
            if text.starts_with("UV_") || text.starts_with("PYTHON") || text == "VIRTUAL_ENV" {
                cmd.env_remove(&name);
            }
        }
        cmd.env("UV_CACHE_DIR", self.root.join("cache"))
            .env("UV_PYTHON_INSTALL_DIR", self.root.join("python"))
            .env("UV_NO_CONFIG", "1");
        cmd
    }

    /// Runs the steps not yet done. `progress` gets the step, and the bytes so
    /// far for downloads of our own.
    pub fn install(
        &self,
        platform: Platform,
        torch: Torch,
        weights: bool,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(Step, u64),
        log: &mut dyn FnMut(&str),
    ) -> Result<(), SetupError> {
        let (uv_file, uv_sha) = platform.uv().ok_or(SetupError::Unsupported)?;
        fs::create_dir_all(&self.root)?;
        for step in steps(weights) {
            if self.done(step) {
                continue;
            }
            progress(step, 0);
            let mut bytes = |n| progress(step, n);
            match step {
                Step::Uv => {
                    let url = format!(
                        "https://github.com/astral-sh/uv/releases/download/{UV_VERSION}/{uv_file}"
                    );
                    let archive = self.root.join(uv_file);
                    download(&url, &archive, uv_sha, cancel, &mut bytes)?;
                    let dir = self.root.join("uv");
                    fs::create_dir_all(&dir)?;
                    extract(&archive, &dir, cancel, log)?;
                    // The tarballs hold a folder, the zips do not.
                    let inner = dir.join(uv_file.trim_end_matches(".tar.gz")).join("uv");
                    if inner.is_file() {
                        fs::rename(inner, self.uv())?;
                    }
                    fs::remove_file(archive)?;
                }
                Step::Python => {
                    let mut cmd = self.command(self.uv());
                    cmd.args(["venv", "--clear", "--managed-python", "--python", PYTHON])
                        .arg(self.root.join("venv"));
                    tool(cmd, cancel, log)?;
                }
                Step::Packages => {
                    let requirements = self.root.join("requirements.txt");
                    fs::write(&requirements, REQUIREMENTS)?;
                    let mut cmd = self.command(self.uv());
                    cmd.args(["pip", "install", "--only-binary", ":all:", "--python"])
                        .arg(self.python())
                        .arg("-r")
                        .arg(requirements);
                    if let Some(backend) = torch.backend() {
                        cmd.args(["--torch-backend", backend]);
                    }
                    tool(cmd, cancel, log)?;
                    let cache = self.root.join("cache");
                    if cache.is_dir() {
                        fs::remove_dir_all(cache)?;
                    }
                }
                Step::Yolox => {
                    let archive = self.root.join("yolox.tar.gz");
                    download(YOLOX_URL, &archive, YOLOX_SHA, cancel, &mut bytes)?;
                    extract(&archive, &self.root, cancel, log)?;
                    fs::remove_file(archive)?;
                }
                Step::Weights => {
                    fs::create_dir_all(self.root.join("weights"))?;
                    let mut before = 0;
                    for (file, sha) in WEIGHTS {
                        let to = self.weights(file);
                        let url = format!("{WEIGHTS_URL}{file}");
                        download(&url, &to, sha, cancel, &mut |n| bytes(before + n))?;
                        before += fs::metadata(to)?.len();
                    }
                }
            }
            self.mark(step)?;
        }
        Ok(())
    }
}

fn gone(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

fn tool(cmd: Command, cancel: &AtomicBool, log: &mut dyn FnMut(&str)) -> Result<(), SetupError> {
    let mut last = String::new();
    let ok = process::run(cmd, cancel, &mut |line| {
        log(line);
        if !line.trim().is_empty() {
            last = line.trim().to_owned();
        }
    });
    match ok {
        Ok(true) => Ok(()),
        Ok(false) => Err(SetupError::Tool(last)),
        Err(ProcessError::Cancelled) => Err(SetupError::Cancelled),
        Err(ProcessError::Io(e)) => Err(SetupError::Io(e)),
    }
}

/// The system's tar: bsdtar on macOS and Windows, which also reads zip.
fn extract(
    archive: &Path,
    to: &Path,
    cancel: &AtomicBool,
    log: &mut dyn FnMut(&str),
) -> Result<(), SetupError> {
    // By full path on Windows: another tar on PATH may not read zip.
    let tar = match std::env::var_os("SystemRoot") {
        Some(root) if cfg!(windows) => PathBuf::from(root).join("System32").join("tar.exe"),
        _ => PathBuf::from("tar"),
    };
    let mut cmd = Command::new(tar);
    cmd.arg("-xf").arg(archive).arg("-C").arg(to);
    tool(cmd, cancel, log)
}
