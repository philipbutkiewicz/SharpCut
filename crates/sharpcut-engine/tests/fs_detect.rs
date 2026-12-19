use sharpcut_engine::fs_detect::{Caps, profile_from_fs};
use sharpcut_engine::fs_profile::{FsKind, FsProfile, HostOs, LengthUnit};

fn caps() -> Caps {
    Caps {
        case_sensitive: None,
        name_max: None,
        remote: false,
    }
}

fn kind(name: &str) -> FsKind {
    profile_from_fs(name, caps(), HostOs::MacOs).kind
}

#[test]
fn mapping_table_matches_spec() {
    for (name, expected) in [
        ("apfs", FsKind::Apfs),
        ("hfs", FsKind::HfsPlus),
        ("exfat", FsKind::ExFat),
        ("fat32", FsKind::Fat32),
        ("ntfs", FsKind::Ntfs),
        ("zfs", FsKind::Zfs),
        ("ext4", FsKind::Ext4),
        ("btrfs", FsKind::Ext4),
        ("xfs", FsKind::Ext4),
        ("f2fs", FsKind::Ext4),
        ("ext2", FsKind::Ext4),
        ("ext3", FsKind::Ext4),
        ("refs", FsKind::Ntfs),
        ("smbfs", FsKind::Smb),
        ("cifs", FsKind::Smb),
        ("nfs", FsKind::Nfs),
        ("hpfs", FsKind::Unknown),
        ("fat16", FsKind::Unknown),
        ("udf", FsKind::Unknown),
        ("ufs", FsKind::Unknown),
        ("somethingelse", FsKind::Unknown),
    ] {
        assert_eq!(kind(name), expected, "{name}");
    }
    assert_eq!(kind("APFS"), FsKind::Apfs);
    assert_eq!(
        profile_from_fs("refs", caps(), HostOs::MacOs).max_file_size,
        None
    );
    assert!(
        profile_from_fs("fat32", caps(), HostOs::MacOs)
            .max_file_size
            .is_some()
    );
}

#[test]
fn smb_is_ntfs_like_with_host_path_limit() {
    let mac = profile_from_fs("smbfs", caps(), HostOs::MacOs);
    assert!(mac.case_insensitive);
    assert!(mac.reserved_device_names);
    assert_eq!(mac.limits, FsProfile::ntfs().limits);
    assert_eq!(mac.max_path, Some((LengthUnit::Utf8Bytes, 1024)));
    let win = profile_from_fs("smbfs", caps(), HostOs::Windows);
    assert_eq!(win.max_path, Some((LengthUnit::Utf16Units, 260)));
}

#[test]
fn nfs_uses_reported_name_max_else_unknown() {
    let c = Caps {
        name_max: Some(100),
        ..caps()
    };
    let p = profile_from_fs("nfs", c, HostOs::MacOs);
    assert_eq!(p.kind, FsKind::Nfs);
    assert_eq!(p.limits, vec![(LengthUnit::Utf8Bytes, 100)]);
    let none = profile_from_fs("nfs", caps(), HostOs::MacOs);
    assert_eq!(none.limits, FsProfile::strictest().limits);
}

#[test]
fn case_sensitive_apfs_detected_from_caps() {
    let sensitive = Caps {
        case_sensitive: Some(true),
        ..caps()
    };
    assert!(!profile_from_fs("apfs", sensitive, HostOs::MacOs).case_insensitive);
    let insensitive = Caps {
        case_sensitive: Some(false),
        ..caps()
    };
    assert!(profile_from_fs("apfs", insensitive, HostOs::MacOs).case_insensitive);
    assert!(profile_from_fs("apfs", caps(), HostOs::MacOs).case_insensitive);
}

#[test]
fn unknown_is_strictest_with_no_size_limit() {
    let p = profile_from_fs("udf", caps(), HostOs::MacOs);
    assert_eq!(p, FsProfile::strictest());
    assert_eq!(p.max_file_size, None);
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod probe {
    use super::*;
    use sharpcut_engine::fs_detect::system_probe;
    #[cfg(target_os = "macos")]
    use std::path::Path;

    #[test]
    fn probe_of_tempdir_reports_a_known_kind() {
        let dir = tempfile::tempdir().unwrap();
        let info = system_probe().probe(dir.path()).unwrap();
        assert_ne!(info.profile.kind, FsKind::Unknown, "{}", info.label);
        assert!(!info.read_only);
        assert!(!info.long_paths);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn probe_of_tempdir_is_case_sensitive() {
        let dir = tempfile::tempdir().unwrap();
        let info = system_probe().probe(dir.path()).unwrap();
        assert!(!info.profile.case_insensitive, "{}", info.label);
    }

    #[test]
    fn probe_walks_up_to_existing_ancestor() {
        let dir = tempfile::tempdir().unwrap();
        let deep = dir.path().join("a/b/c");
        let a = system_probe().probe(dir.path()).unwrap();
        let b = system_probe().probe(&deep).unwrap();
        assert_eq!(a.label, b.label);
        assert_eq!(a.profile, b.profile);
    }

    #[test]
    fn probe_reports_free_space_within_10_percent_of_df() {
        let dir = tempfile::tempdir().unwrap();
        let info = system_probe().probe(dir.path()).unwrap();
        let out = std::process::Command::new("df")
            .arg("-k")
            .arg(dir.path())
            .output()
            .unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        let line = text.lines().nth(1).unwrap();
        let avail_kb: f64 = line.split_whitespace().nth(3).unwrap().parse().unwrap();
        let df = avail_kb * 1024.0;
        let ours = info.free_bytes as f64;
        assert!(
            (ours - df).abs() <= df * 0.1 + 64.0 * 1024.0 * 1024.0,
            "ours {ours} df {df}"
        );
    }

    #[test]
    fn probe_reports_total_capacity() {
        let dir = tempfile::tempdir().unwrap();
        let info = system_probe().probe(dir.path()).unwrap();
        assert!(info.total_bytes >= info.free_bytes && info.total_bytes > 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn exfat_volume_probes_as_exfat() {
        let Some(vol) = std::env::var_os("SHARPCUT_TEST_EXFAT_DIR") else {
            eprintln!("skipped: SHARPCUT_TEST_EXFAT_DIR is not set");
            return;
        };
        let info = system_probe().probe(Path::new(&vol)).unwrap();
        assert_eq!(
            info.profile.kind,
            FsKind::ExFat,
            "SHARPCUT_TEST_EXFAT_DIR is on {}",
            info.label
        );
        assert!(info.free_bytes > 0);
    }
}

#[cfg(unix)]
#[test]
fn folder_without_write_permission_is_read_only() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let locked = dir.path().join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
    let probe = sharpcut_engine::fs_detect::system_probe();
    let direct = probe.probe(&locked).unwrap().read_only;
    let below = probe.probe(&locked.join("new")).unwrap().read_only;
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(direct && below);
    assert!(!probe.probe(&locked).unwrap().read_only);
    assert_eq!(std::fs::read_dir(&locked).unwrap().count(), 0);
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
#[test]
fn file_in_place_of_a_folder_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("f");
    std::fs::write(&file, b"x").unwrap();
    let probe = sharpcut_engine::fs_detect::system_probe();
    assert!(probe.probe(&file.join("sub")).is_err());
}

#[test]
fn zfs_compares_normalised_names() {
    let p = profile_from_fs("zfs", caps(), HostOs::MacOs);
    assert_eq!(p.name_key("\u{e9}"), p.name_key("e\u{301}"));
}

#[cfg(windows)]
#[test]
fn folder_denied_by_acl_is_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let locked = dir.path().join("locked");
    std::fs::create_dir(&locked).unwrap();
    let icacls = |args: &[&str]| {
        let out = std::process::Command::new("icacls")
            .arg(&locked)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    icacls(&["/deny", "*S-1-1-0:(WD,AD)"]);
    let probe = sharpcut_engine::fs_detect::system_probe();
    let direct = probe.probe(&locked).unwrap().read_only;
    let below = probe.probe(&locked.join("new")).unwrap().read_only;
    // CreateDirectoryW asks for backup intent, so an elevated session (sshd) with
    // SeRestorePrivilege makes folders despite the deny entry. Files get no such pass.
    let made = locked.join("made");
    let can_mkdir = std::fs::create_dir(&made).is_ok();
    if can_mkdir {
        std::fs::remove_dir(&made).unwrap();
    }
    icacls(&["/remove:d", "*S-1-1-0"]);
    assert!(direct, "file creation is denied");
    assert_eq!(below, !can_mkdir, "probe disagrees with create_dir");
    assert!(!probe.probe(&locked).unwrap().read_only);
    assert_eq!(std::fs::read_dir(&locked).unwrap().count(), 0);
}

#[test]
fn nfs_takes_the_host_path_limit() {
    for name_max in [None, Some(100)] {
        let limit = |host| FsProfile::nfs(name_max, false).for_host(host).max_path;
        assert_eq!(limit(HostOs::MacOs), Some((LengthUnit::Utf8Bytes, 1024)));
        assert_eq!(limit(HostOs::Linux), Some((LengthUnit::Utf8Bytes, 4096)));
        assert_eq!(limit(HostOs::Windows), Some((LengthUnit::Utf16Units, 260)));
    }
}
