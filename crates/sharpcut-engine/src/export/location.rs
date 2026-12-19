use std::path::{Path, PathBuf};

use sharpcut_media::remote;

use super::types::{Blocker, BlockerKind, DestInfo, OutputLocation};
use crate::fs_detect::VolumeProbe;
use crate::fs_profile::{LengthUnit, PathProblem};
use crate::messages::MessageKey;

use super::outputs::part_name;

const SPACE_MARGIN_BYTES: u64 = 16 * 1024 * 1024;

pub fn resolve_dir(
    loc: OutputLocation,
    working: Option<&Path>,
    clip_path: &Path,
) -> Result<PathBuf, MessageKey> {
    // There is no folder next to a URL.
    let loc = if remote::is_remote(clip_path) {
        OutputLocation::WorkingFolder
    } else {
        loc
    };
    match loc {
        OutputLocation::NextToSource => Ok(match clip_path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
            _ => PathBuf::from("."),
        }),
        OutputLocation::WorkingFolder => working
            .map(Path::to_path_buf)
            .ok_or(MessageKey::ExportWorkingFolderUnset),
    }
}

pub fn required_bytes(est: &[u64]) -> u64 {
    let sum: u64 = est.iter().sum();
    sum.saturating_add(sum / 50)
        .saturating_add(SPACE_MARGIN_BYTES)
}

pub fn format_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

/// Probes only; creates nothing.
pub fn check_destination(
    probe: &dyn VolumeProbe,
    dir: &Path,
    est: &[u64],
    names: &[String],
) -> (Option<DestInfo>, Vec<Blocker>) {
    let mut blockers = Vec::new();
    let vol = match probe.probe(dir) {
        Ok(v) => v,
        Err(_) => {
            blockers.push(Blocker {
                kind: BlockerKind::ReadOnlyDestination,
                message: MessageKey::ExportDestReadOnly,
            });
            return (None, blockers);
        }
    };
    let info = DestInfo {
        dir: dir.to_path_buf(),
        fs_label: vol.label.clone(),
        free_bytes: vol.free_bytes,
        read_only: vol.read_only,
        max_file_bytes: vol.profile.max_file_size,
    };
    if vol.read_only {
        blockers.push(Blocker {
            kind: BlockerKind::ReadOnlyDestination,
            message: MessageKey::ExportDestReadOnly,
        });
    }
    let needed = required_bytes(est);
    if needed > vol.free_bytes {
        blockers.push(Blocker {
            kind: BlockerKind::NotEnoughSpace,
            message: MessageKey::ExportNotEnoughSpace {
                needed: format_bytes(needed),
                free: format_bytes(vol.free_bytes),
            },
        });
    }
    if let Some(&worst) = est.iter().max()
        && let Err(crate::fs_profile::FileSizeProblem::TooLarge { limit, actual }) =
            vol.profile.check_file_size(worst)
    {
        blockers.push(Blocker {
            kind: BlockerKind::FileTooLarge,
            message: MessageKey::FileTooLarge { limit, actual },
        });
    }
    let part = (!names.is_empty()).then(|| part_name(0));
    for n in names.iter().chain(&part) {
        if let Err(PathProblem::TooLong {
            unit,
            limit,
            actual,
        }) = vol.profile.check_path_len(dir, n, vol.long_paths)
        {
            let message = match unit {
                LengthUnit::Utf8Bytes => MessageKey::PathTooLongBytes { limit, actual },
                LengthUnit::Utf16Units => MessageKey::PathTooLongUtf16 { limit, actual },
            };
            blockers.push(Blocker {
                kind: BlockerKind::PathTooLong,
                message,
            });
            break;
        }
    }
    (Some(info), blockers)
}
