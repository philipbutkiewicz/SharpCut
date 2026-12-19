use std::path::Path;

use unicode_normalization::UnicodeNormalization;

const NAME_LIMIT_APFS_BYTES: usize = 255;
const NAME_LIMIT_WINDOWS_UTF16: usize = 255;
const MAX_PATH_APFS_BYTES: usize = 1024;
const MAX_PATH_WINDOWS_UTF16: usize = 260;
const MAX_PATH_EXT4_BYTES: usize = 4096;
const FAT32_MAX_FILE_BYTES: u64 = 4 * 1024 * 1024 * 1024 - 1;
const MAX_PATH_LINUX_BYTES: usize = 4096;
const APFS_FORBIDDEN: [char; 3] = ['/', ':', '\0'];
const EXT4_FORBIDDEN: [char; 2] = ['/', '\0'];
const WINDOWS_FORBIDDEN: [char; 9] = ['\\', '/', ':', '*', '?', '"', '<', '>', '|'];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FsKind {
    Apfs,
    HfsPlus,
    Zfs,
    Ext4,
    Ntfs,
    ExFat,
    Fat32,
    Smb,
    Nfs,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostOs {
    MacOs,
    Windows,
    Linux,
}

pub type ZfsHost = HostOs;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NormForm {
    Nfc,
    Nfd,
    Nfkc,
    Nfkd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZfsCase {
    Sensitive,
    Insensitive,
    /// Compared as insensitive, which is the safe side for duplicate checks.
    Mixed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileSizeProblem {
    TooLarge { limit: u64, actual: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LengthUnit {
    Utf8Bytes,
    Utf16Units,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathProblem {
    TooLong {
        unit: LengthUnit,
        limit: usize,
        actual: usize,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FsProfile {
    pub kind: FsKind,
    /// Every limit must hold at once.
    pub limits: Vec<(LengthUnit, usize)>,
    pub case_insensitive: bool,
    /// Names that normalise to the same string are one name. Canonical forms
    /// give the same equivalence classes, so Nfc and Nfd are interchangeable for keys.
    pub normalization: Option<NormForm>,
    /// HFS+ stores names decomposed, so lengths are measured after normalising.
    pub limits_measured_on: Option<NormForm>,
    pub forbidden: Vec<char>,
    pub reserved_device_names: bool,
    pub trim_trailing_dot_space: bool,
    pub max_path: Option<(LengthUnit, usize)>,
    pub max_file_size: Option<u64>,
}

pub fn measure(unit: LengthUnit, s: &str) -> usize {
    match unit {
        LengthUnit::Utf8Bytes => s.len(),
        LengthUnit::Utf16Units => s.encode_utf16().count(),
    }
}

fn normalise(name: &str, form: Option<NormForm>) -> String {
    match form {
        None => name.to_string(),
        Some(NormForm::Nfc) => name.nfc().collect(),
        Some(NormForm::Nfd) => name.nfd().collect(),
        Some(NormForm::Nfkc) => name.nfkc().collect(),
        Some(NormForm::Nfkd) => name.nfkd().collect(),
    }
}

fn add_forbidden(into: &mut Vec<char>, extra: &[char]) {
    for c in extra {
        if !into.contains(c) {
            into.push(*c);
        }
    }
}

fn windows_forbidden() -> Vec<char> {
    let mut v: Vec<char> = WINDOWS_FORBIDDEN.to_vec();
    v.extend((0u8..0x20).map(char::from));
    v
}

impl FsProfile {
    pub fn apfs(case_insensitive: bool) -> FsProfile {
        FsProfile {
            kind: FsKind::Apfs,
            limits: vec![(LengthUnit::Utf8Bytes, NAME_LIMIT_APFS_BYTES)],
            case_insensitive,
            normalization: Some(NormForm::Nfc),
            limits_measured_on: None,
            forbidden: APFS_FORBIDDEN.to_vec(),
            reserved_device_names: false,
            trim_trailing_dot_space: false,
            max_path: Some((LengthUnit::Utf8Bytes, MAX_PATH_APFS_BYTES)),
            max_file_size: None,
        }
    }

    pub fn ntfs() -> FsProfile {
        FsProfile {
            kind: FsKind::Ntfs,
            limits: vec![(LengthUnit::Utf16Units, NAME_LIMIT_WINDOWS_UTF16)],
            case_insensitive: true,
            normalization: None,
            limits_measured_on: None,
            forbidden: windows_forbidden(),
            reserved_device_names: true,
            trim_trailing_dot_space: true,
            max_path: Some((LengthUnit::Utf16Units, MAX_PATH_WINDOWS_UTF16)),
            max_file_size: None,
        }
    }

    pub fn exfat() -> FsProfile {
        FsProfile {
            kind: FsKind::ExFat,
            ..FsProfile::ntfs()
        }
    }

    pub fn hfs_plus(case_sensitive: bool) -> FsProfile {
        FsProfile {
            kind: FsKind::HfsPlus,
            limits: vec![
                (LengthUnit::Utf16Units, NAME_LIMIT_WINDOWS_UTF16),
                (LengthUnit::Utf8Bytes, NAME_LIMIT_APFS_BYTES),
            ],
            case_insensitive: !case_sensitive,
            normalization: Some(NormForm::Nfd),
            // Deliberately conservative: kept until verified on a real HFS+ volume.
            limits_measured_on: Some(NormForm::Nfd),
            forbidden: APFS_FORBIDDEN.to_vec(),
            reserved_device_names: false,
            trim_trailing_dot_space: false,
            max_path: Some((LengthUnit::Utf8Bytes, MAX_PATH_APFS_BYTES)),
            max_file_size: None,
        }
    }

    pub fn zfs(case: ZfsCase, normalization: Option<NormForm>, host: ZfsHost) -> FsProfile {
        let max_path = match host {
            HostOs::MacOs => (LengthUnit::Utf8Bytes, MAX_PATH_APFS_BYTES),
            HostOs::Linux => (LengthUnit::Utf8Bytes, MAX_PATH_LINUX_BYTES),
            HostOs::Windows => (LengthUnit::Utf16Units, MAX_PATH_WINDOWS_UTF16),
        };
        FsProfile {
            kind: FsKind::Zfs,
            limits: vec![(LengthUnit::Utf8Bytes, NAME_LIMIT_APFS_BYTES)],
            case_insensitive: case != ZfsCase::Sensitive,
            normalization,
            limits_measured_on: None,
            forbidden: EXT4_FORBIDDEN.to_vec(),
            reserved_device_names: false,
            trim_trailing_dot_space: false,
            max_path: Some(max_path),
            max_file_size: None,
        }
    }

    pub fn fat32() -> FsProfile {
        FsProfile {
            kind: FsKind::Fat32,
            max_file_size: Some(FAT32_MAX_FILE_BYTES),
            ..FsProfile::ntfs()
        }
    }

    pub fn ext4(case_insensitive: bool) -> FsProfile {
        FsProfile {
            kind: FsKind::Ext4,
            limits: vec![(LengthUnit::Utf8Bytes, NAME_LIMIT_APFS_BYTES)],
            case_insensitive,
            normalization: None,
            limits_measured_on: None,
            forbidden: EXT4_FORBIDDEN.to_vec(),
            reserved_device_names: false,
            trim_trailing_dot_space: false,
            max_path: Some((LengthUnit::Utf8Bytes, MAX_PATH_EXT4_BYTES)),
            max_file_size: None,
        }
    }

    /// The host adds forbidden characters and path rules. It never changes name limits or case rules.
    pub fn for_host(mut self, host: HostOs) -> FsProfile {
        if matches!(self.kind, FsKind::Smb | FsKind::Nfs) {
            self.max_path = Some(match host {
                HostOs::MacOs => (LengthUnit::Utf8Bytes, MAX_PATH_APFS_BYTES),
                HostOs::Linux => (LengthUnit::Utf8Bytes, MAX_PATH_LINUX_BYTES),
                HostOs::Windows => (LengthUnit::Utf16Units, MAX_PATH_WINDOWS_UTF16),
            });
        }
        match host {
            HostOs::MacOs => add_forbidden(&mut self.forbidden, &[':']),
            HostOs::Linux => {}
            HostOs::Windows => {
                add_forbidden(&mut self.forbidden, &windows_forbidden());
                self.reserved_device_names = true;
                self.trim_trailing_dot_space = true;
                self.max_path = Some((LengthUnit::Utf16Units, MAX_PATH_WINDOWS_UTF16));
            }
        }
        self
    }

    /// `max_path` is the Windows default until `for_host` is applied.
    pub fn smb() -> FsProfile {
        // The client and protocol enforce Windows rules whatever the server stores.
        FsProfile {
            kind: FsKind::Smb,
            ..FsProfile::ntfs()
        }
    }

    /// `name_max` above 255 is clamped. None means the mount reported nothing,
    /// so names fall back to the strictest rules.
    /// `max_path` is the Windows default until `for_host` is applied.
    pub fn nfs(name_max: Option<usize>, case_insensitive: bool) -> FsProfile {
        match name_max {
            None => FsProfile {
                kind: FsKind::Nfs,
                ..FsProfile::strictest()
            },
            Some(n) => FsProfile {
                kind: FsKind::Nfs,
                limits: vec![(LengthUnit::Utf8Bytes, n.clamp(1, NAME_LIMIT_APFS_BYTES))],
                max_path: Some((LengthUnit::Utf16Units, MAX_PATH_WINDOWS_UTF16)),
                ..FsProfile::ext4(case_insensitive)
            },
        }
    }

    pub fn check_file_size(&self, bytes: u64) -> Result<(), FileSizeProblem> {
        match self.max_file_size {
            Some(limit) if bytes > limit => Err(FileSizeProblem::TooLarge {
                limit,
                actual: bytes,
            }),
            _ => Ok(()),
        }
    }

    pub fn strictest() -> FsProfile {
        let mut forbidden = windows_forbidden();
        forbidden.push('\0');
        FsProfile {
            kind: FsKind::Unknown,
            limits: vec![
                (LengthUnit::Utf8Bytes, NAME_LIMIT_APFS_BYTES),
                (LengthUnit::Utf16Units, NAME_LIMIT_WINDOWS_UTF16),
            ],
            case_insensitive: true,
            normalization: Some(NormForm::Nfc),
            limits_measured_on: Some(NormForm::Nfd),
            forbidden,
            reserved_device_names: true,
            trim_trailing_dot_space: true,
            max_path: Some((LengthUnit::Utf16Units, MAX_PATH_WINDOWS_UTF16)),
            max_file_size: None,
        }
    }

    pub fn fits_name(&self, name: &str) -> bool {
        let measured = normalise(name, self.limits_measured_on);
        self.limits
            .iter()
            .all(|&(unit, limit)| measure(unit, &measured) <= limit)
    }

    pub fn name_key(&self, name: &str) -> String {
        let normalised = normalise(name, self.normalization);
        if self.case_insensitive {
            // Defensive: no known input changes after folding, but folding is not guaranteed to preserve the form.
            normalise(&normalised.to_lowercase(), self.normalization)
        } else {
            normalised
        }
    }

    /// `long_paths_enabled` only lifts the classic Windows limit.
    pub fn check_path_len(
        &self,
        dir: &Path,
        file_name: &str,
        long_paths_enabled: bool,
    ) -> Result<(), PathProblem> {
        let Some((unit, limit)) = self.max_path else {
            return Ok(());
        };
        if long_paths_enabled && unit == LengthUnit::Utf16Units {
            return Ok(());
        }
        let full = format!("{}/{}", dir.to_string_lossy(), file_name);
        let actual = measure(unit, &full);
        if actual > limit {
            return Err(PathProblem::TooLong {
                unit,
                limit,
                actual,
            });
        }
        Ok(())
    }
}
