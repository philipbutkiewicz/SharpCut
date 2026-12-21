use std::cmp::Ordering;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "m4v", "mov", "qt", "mkv", "mk3d", "webm", "avi", "divx", "ts", "mts", "m2ts", "mpg",
    "mpeg", "mpe", "m2v", "vob", "flv", "f4v", "wmv", "asf", "rm", "rmvb", "dav", "3gp", "3g2",
    "ogv", "ogm", "mxf",
];

/// A choice in the open dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaFilter {
    Video(&'static [&'static str]),
    All,
}

/// macOS derives the allowed types from the filters: any filter greys out the other files and `*` hides them all, so it gets none and every file can be picked. Elsewhere Video comes first and All files after it.
pub fn media_filters(macos: bool) -> &'static [MediaFilter] {
    const OTHER: &[MediaFilter] = &[MediaFilter::Video(VIDEO_EXTENSIONS), MediaFilter::All];
    if macos { &[] } else { OTHER }
}

#[derive(Debug, Default)]
pub struct FolderListing {
    pub videos: Vec<PathBuf>,
    /// Visible files that are not videos.
    pub skipped: usize,
}

/// The videos of `dir`, and of the folders below it when `recursive`. Linked and hidden folders
/// are not entered, and one that cannot be read is passed over.
pub fn videos_under(dir: &Path, recursive: bool) -> io::Result<Vec<PathBuf>> {
    let mut videos = list_videos(dir)?.videos;
    if recursive {
        let mut below: Vec<PathBuf> = fs::read_dir(dir)?
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()) && !is_hidden(e))
            .map(|e| e.path())
            .collect();
        below.sort();
        for folder in below {
            videos.extend(videos_under(&folder, true).unwrap_or_default());
        }
    }
    Ok(videos)
}

/// The videos directly in `dir`, in natural name order. Subfolders, hidden files and project files are not counted as skipped.
pub fn list_videos(dir: &Path) -> io::Result<FolderListing> {
    let mut out = FolderListing::default();
    // One bad entry must not hide the folder's other videos.
    for entry in fs::read_dir(dir)?.flatten() {
        let path = entry.path();
        // Only a link needs a `stat`, which is slow on a network share.
        let is_dir = entry
            .file_type()
            .is_ok_and(|t| t.is_dir() || (t.is_symlink() && path.is_dir()));
        if is_dir || is_hidden(&entry) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if name.ends_with(".sharpcut") || name.contains(".sharpcut.bak") {
            continue;
        }
        let video = path.extension().is_some_and(|e| {
            VIDEO_EXTENSIONS.contains(&e.to_string_lossy().to_lowercase().as_str())
        });
        if video {
            out.videos.push(path);
        } else {
            out.skipped += 1;
        }
    }
    out.videos
        .sort_by(|a, b| natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
    Ok(out)
}

pub(crate) fn is_hidden(entry: &fs::DirEntry) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const HIDDEN: u32 = 0x2;
        if entry
            .metadata()
            .is_ok_and(|m| m.file_attributes() & HIDDEN != 0)
        {
            return true;
        }
    }
    entry.file_name().to_string_lossy().starts_with('.')
}

/// Case-insensitive, with runs of digits compared as numbers.
pub(crate) fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (la, lb) = (a.to_lowercase(), b.to_lowercase());
    let (mut x, mut y) = (la.as_str(), lb.as_str());
    loop {
        let (Some(p), Some(q)) = (x.chars().next(), y.chars().next()) else {
            return x.len().cmp(&y.len()).then_with(|| a.cmp(b));
        };
        if p.is_ascii_digit() && q.is_ascii_digit() {
            let digits = |s: &str| s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
            let (m, n) = (digits(x), digits(y));
            let (v, w) = (
                x[..m].trim_start_matches('0'),
                y[..n].trim_start_matches('0'),
            );
            let order = v.len().cmp(&w.len()).then_with(|| v.cmp(w));
            if order != Ordering::Equal {
                return order;
            }
            (x, y) = (&x[m..], &y[n..]);
        } else {
            if p != q {
                return p.cmp(&q);
            }
            (x, y) = (&x[p.len_utf8()..], &y[q.len_utf8()..]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn videos_under_enters_subfolders_only_when_asked() {
        let dir = tempfile::tempdir().unwrap();
        for name in [
            "a.mp4",
            "sub/b.mkv",
            "sub/deeper/c.mov",
            ".hidden/d.mp4",
            "sub/e.txt",
        ] {
            let path = dir.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"x").unwrap();
        }
        let names = |recursive| -> Vec<String> {
            videos_under(dir.path(), recursive)
                .unwrap()
                .iter()
                .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
                .collect()
        };
        assert_eq!(names(false), ["a.mp4"]);
        assert_eq!(names(true), ["a.mp4", "b.mkv", "c.mov"]);
    }

    fn names(l: &FolderListing) -> Vec<String> {
        l.videos
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn videos_are_listed_in_natural_order() {
        let d = tempfile::tempdir().unwrap();
        for n in [
            "clip10.mp4",
            "Clip2.MOV",
            "clip1.mkv",
            "b.mp4",
            "clip02b.mp4",
        ] {
            fs::write(d.path().join(n), b"x").unwrap();
        }
        let l = list_videos(d.path()).unwrap();
        assert_eq!(
            names(&l),
            [
                "b.mp4",
                "clip1.mkv",
                "Clip2.MOV",
                "clip02b.mp4",
                "clip10.mp4"
            ]
        );
        assert_eq!(l.skipped, 0);
    }

    #[test]
    fn hidden_files_subfolders_and_project_files_are_ignored_and_others_counted() {
        let d = tempfile::tempdir().unwrap();
        for n in [
            "a.mp4",
            ".hidden.mp4",
            "._a.mp4",
            ".DS_Store",
            "a.sharpcut",
            "a.sharpcut.bak2",
            "notes.txt",
            "photo.jpg",
        ] {
            fs::write(d.path().join(n), b"x").unwrap();
        }
        fs::create_dir(d.path().join("sub.mp4")).unwrap();
        fs::write(d.path().join("sub.mp4/inner.mp4"), b"x").unwrap();
        let l = list_videos(d.path()).unwrap();
        assert_eq!(names(&l), ["a.mp4"]);
        assert_eq!(l.skipped, 2);
    }
}
