//! Where the GPU cannot be used, detection runs on the CPU.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::process::Command;

use sharpcut_ml::{Accel, Detector, Provider, testmodel};

const CHILD: &str = "SHARPCUT_TEST_GPU_CHILD";

/// The child's exit code when "Automatic" took the GPU.
const ON_GPU: i32 = 10;

fn child(role: &str, envs: &[(&str, &str)]) -> Option<i32> {
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "a_missing_library_or_driver_means_cpu"])
        .env(CHILD, role)
        .envs(envs.iter().copied())
        .status()
        .unwrap()
        .code()
}

/// What the loader and Vulkan offer is fixed at process start, hence a process per case.
#[test]
fn a_missing_library_or_driver_means_cpu() {
    if let Some(role) = std::env::var_os(CHILD) {
        let dir = tempfile::tempdir().unwrap();
        testmodel::write(dir.path()).unwrap();
        let mut d = Detector::load(dir.path(), Accel::Auto).unwrap();
        let white = d.detect(&vec![255; 32 * 32 * 3], 32, 32, 0.5).unwrap();
        assert_eq!(white.len(), 1);
        if role == "expect-cpu" {
            assert_eq!(d.provider(), Provider::Cpu);
        } else if d.provider() != Provider::Cpu {
            std::process::exit(ON_GPU);
        }
        return;
    }
    // Where this gets the CPU anyway, the cases below would prove nothing.
    match child("control", &[]) {
        Some(ON_GPU) => {}
        Some(0) => {
            eprintln!("SKIPPED a_missing_library_or_driver_means_cpu: no GPU");
            return;
        }
        code => panic!("control: {code:?}"),
    }
    let mut cases = vec![
        // The test finds Dawn only through this.
        ("LD_LIBRARY_PATH", ""),
        ("VK_DRIVER_FILES", "/dev/null"),
    ];
    // Mesa's software driver, where installed.
    let software = "/usr/share/vulkan/icd.d/lvp_icd.json";
    if std::path::Path::new(software).exists() {
        cases.push(("VK_DRIVER_FILES", software));
    }
    for case in cases {
        assert_eq!(child("expect-cpu", &[case]), Some(0), "{case:?}");
    }
}
