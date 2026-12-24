//! ort-sys watches `<target>/<profile>/deps/libwebgpu_dawn.so`, but puts it there only if that
//! folder exists, which current Cargo no longer makes. A watched file that is missing builds
//! ort and all that needs it again at every run.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(unix)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux")
        && std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("x86_64")
    {
        let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
        let profile = out.ancestors().find(|p| p.ends_with("build"));
        let Some(profile) = profile.and_then(|p| p.parent()) else {
            return;
        };
        let deps = profile.join("deps");
        let library = "libwebgpu_dawn.so";
        // Without the link the build only takes longer.
        let _ = std::fs::create_dir_all(&deps);
        let _ = std::os::unix::fs::symlink(
            std::path::Path::new("..").join(library),
            deps.join(library),
        );
    }
}
