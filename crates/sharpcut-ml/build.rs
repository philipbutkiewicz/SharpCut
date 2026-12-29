//! ort-sys watches `deps/libwebgpu_dawn.so`; while it is missing, every build rebuilds `ort`.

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
        let _ = std::fs::create_dir_all(&deps);
        let _ = std::os::unix::fs::symlink(
            std::path::Path::new("..").join(library),
            deps.join(library),
        );
    }
}
