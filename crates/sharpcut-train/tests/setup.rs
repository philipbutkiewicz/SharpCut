use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::AtomicBool;

use sharpcut_train::setup::{
    Env, Platform, SetupError, Step, Torch, download, plan, sha256_file, steps,
};

fn serve(body: &'static [u8]) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/f", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let _ = stream.read(&mut [0; 2048]);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body);
        }
    });
    url
}

const ABC_SHA: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

#[test]
fn a_download_is_checked_before_it_gets_its_name() {
    let dir = tempfile::tempdir().unwrap();
    let to = dir.path().join("f");
    let url = serve(b"abc");
    let off = AtomicBool::new(false);
    let mut seen = 0;
    download(&url, &to, ABC_SHA, &off, &mut |n| seen = n).unwrap();
    assert_eq!(std::fs::read(&to).unwrap(), b"abc");
    assert_eq!(seen, 3);
    assert_eq!(sha256_file(&to).unwrap(), ABC_SHA);

    let bad = dir.path().join("g");
    let r = download(&url, &bad, &"0".repeat(64), &off, &mut |_| {});
    assert!(matches!(r, Err(SetupError::Checksum)));
    assert!(!bad.exists());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn a_cancelled_download_leaves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let url = serve(b"abc");
    let r = download(
        &url,
        &dir.path().join("f"),
        ABC_SHA,
        &AtomicBool::new(true),
        &mut |_| {},
    );
    assert!(matches!(r, Err(SetupError::Cancelled)));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn the_plan_lists_every_part_with_sizes_and_licences() {
    let parts = plan(Platform::MacArm64, Torch::Default, false);
    assert!(
        parts
            .iter()
            .all(|p| p.download > 0 && p.disk > 0 && !p.licence.is_empty())
    );
    assert!(parts.iter().all(|p| !p.name.contains("COCO")));
    let base: u64 = parts.iter().map(|p| p.download).sum();
    assert!((150_000_000..400_000_000).contains(&base), "{base}");

    let with = plan(Platform::MacArm64, Torch::Default, true);
    assert!(with.iter().any(|p| p.name.contains("COCO")));

    let cuda: u64 = plan(Platform::WindowsX64, Torch::Cuda, false)
        .iter()
        .map(|p| p.download)
        .sum();
    assert!(cuda > 2_000_000_000);
}

#[test]
fn the_linux_plan_matches_what_was_measured() {
    for (torch, download, disk) in [
        (Torch::Cpu, 374_000_000, 1_345_000_000),
        (Torch::Cuda, 3_180_000_000, 5_980_000_000),
    ] {
        let parts = plan(Platform::LinuxX64, torch, false);
        let near = |sum: u64, real: u64| sum.abs_diff(real) < real / 20;
        let sum: u64 = parts.iter().map(|p| p.download).sum();
        assert!(near(sum, download), "{torch:?} download {sum}");
        let sum: u64 = parts.iter().map(|p| p.disk).sum();
        assert!(near(sum, disk), "{torch:?} disk {sum}");
    }
}

#[test]
fn torch_build_follows_the_platform() {
    assert_eq!(Torch::pick(Platform::MacArm64, true), Torch::Default);
    assert_eq!(Torch::pick(Platform::WindowsX64, true), Torch::Cuda);
    assert_eq!(Torch::pick(Platform::WindowsX64, false), Torch::Cpu);
    assert_eq!(Torch::pick(Platform::LinuxX64, false), Torch::Cpu);
}

#[test]
fn finished_steps_are_remembered_and_weights_are_optional() {
    assert!(!steps(false).contains(&Step::Weights));
    assert!(steps(true).contains(&Step::Weights));
    let dir = tempfile::tempdir().unwrap();
    let env = Env::new(dir.path().join("env"));
    assert!(!env.ready());
    for step in steps(false) {
        env.mark(step).unwrap();
    }
    assert!(env.ready());
    assert!(!env.has_weights());
    env.mark(Step::Weights).unwrap();
    assert!(env.has_weights());
}

#[test]
fn removing_touches_only_the_environment() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("datasets")).unwrap();
    let env = Env::new(dir.path().join("env"));
    env.mark(Step::Uv).unwrap();
    env.remove().unwrap();
    assert!(!dir.path().join("env").exists());
    assert!(dir.path().join("datasets").exists());
    env.remove().unwrap();
}

#[test]
fn removing_keeps_what_the_app_did_not_put_there() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("env");
    let env = Env::new(root.clone());
    env.mark(Step::Uv).unwrap();
    for ours in ["uv", "venv", "python", "cache", "weights", "YOLOX-0.3.0"] {
        std::fs::create_dir_all(root.join(ours).join("sub")).unwrap();
    }
    for ours in ["requirements.txt", "setup.log", "yolox.tar.part"] {
        std::fs::write(root.join(ours), "").unwrap();
    }
    std::fs::write(root.join("mine.txt"), "keep").unwrap();
    env.remove().unwrap();
    let left: Vec<_> = std::fs::read_dir(&root)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left, ["mine.txt"]);
    assert!(!env.ready());
}

#[test]
fn torch_needs_macos_14() {
    let on = |version| Platform::for_host("macos", "aarch64", version);
    assert_eq!(on(Some("13.6.1")), Platform::OldMac);
    assert_eq!(on(Some("14.0")), Platform::MacArm64);
    assert_eq!(on(Some("27.2\n")), Platform::MacArm64);
    // Unknown is let through: the package step still says why it failed.
    assert_eq!(on(None), Platform::MacArm64);
    assert_eq!(
        Platform::for_host("windows", "x86_64", None),
        Platform::WindowsX64
    );
}

#[test]
fn linux_and_windows_are_supported_on_x64_only() {
    for (os, x64) in [
        ("linux", Platform::LinuxX64),
        ("windows", Platform::WindowsX64),
    ] {
        assert_eq!(Platform::for_host(os, "x86_64", None), x64);
        assert_eq!(
            Platform::for_host(os, "aarch64", None),
            Platform::Unsupported
        );
    }
}
