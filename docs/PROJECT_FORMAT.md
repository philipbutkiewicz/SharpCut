# Project file format (version 1)

RON text file: the clips on the timeline in order, the segments cut from them, and the markers detection found. Media is referenced by path.

- Times are `(pts, (num, den))`: tick count and time base in seconds. `(100, (1, 25))` is 4 s. No floats.
- Unknown fields are ignored on read. A `format_version` that is missing, 0 or above 1 is refused; a file above 1 comes from a newer version, is reported as that and is never written over, renamed or removed. A new optional field does not change the version; only a change old builds would misread does.
- Writes are atomic (temp file, sync, rename).
- A segment belongs to one clip and never crosses its boundary.

## Location

| Kind | Path |
| --- | --- |
| Sidecar | `<stem>.sharpcut` next to the first clip, created at the first cut when `autosave_project` is on. Taken names get `-2`, `-3`. Not writable: falls back to implicit, one notice once written. Reopening the media prefers it. |
| Implicit | `<data>/SharpCut/implicit/<key>.sharpcut`, key hashed from the ordered media identities. |
| Recovery copy | `<data>/SharpCut/recovery/<id>.ron`: `original` (project file, also an implicit one), `base` (hash of that file as the changes found it, if it existed), `saved_unix_ms`, `project` (the format below as a string, media paths absolute). |
| Explicit | Save As, anywhere. |

A project whose first clip is a URL gets no sidecar.

Detection on a file that is not open writes its markers into that file's project, creating one if needed.

## Fields

Top level:

| Field | Type | Meaning |
| --- | --- | --- |
| `format_version` | integer | 1 |
| `clips` | list | Timeline order. |
| `segments` | list | List order is export order. |
| `audio_track` | optional integer | Selected audio track, `None` for default. Optional on read. |
| `view` | struct | `zoom` (float, 1.0 is the whole timeline) and `scroll` (float, left edge as a fraction). Optional on read, clamped to what the media and window allow. A view change alone creates no file: it goes out with the next write, or on close into an existing one. |
| `markers` | optional list | Detection results. Absent when empty. Builds without markers ignore the field and drop it on save. |
| `working_folder` | optional string | Where exports go when Save to is Working folder. Absent when unset, and then the default in Settings applies. Inside the project file's folder (or that folder itself, `"."`) it is stored relative to it, else absolute; a path with a root but no drive letter counts as absolute. Builds without it ignore the field and drop it on save. |

Clip (`MediaRef`):

| Field | Type | Meaning |
| --- | --- | --- |
| `id` | integer | Referenced by segments. |
| `path` | string | UTF-8. A file path, or an `http`, `https` or `ftp` URL without user, password and query; `#q` and four hex digits mark a dropped query. Other schemes are refused. |
| `size` | integer | Bytes when last seen; detects changes. |
| `mtime_unix_ms` | integer | Modification time when last seen. URL: `Last-Modified` (FTP `MDTM`), else a hash of the `ETag`, else 0. |
| `duration` | optional time | `None` if unknown. Optional on read. |

Segment (`SegmentData`):

| Field | Type | Meaning |
| --- | --- | --- |
| `clip` | integer | Clip id. |
| `start` | time | Clip-local, `0 <= start < duration`. |
| `end` | `At(time)`, `Open`, `ToMediaEnd` | `At`: `start < end <= duration`. `Open`: no end yet, blocks export. `ToMediaEnd`: resolved to the clip duration on load. |
| `name` | string | May be empty. |
| `color` | `(r, g, b)` | 0 to 255. |

Marker (`MarkerData`):

| Field | Type | Meaning |
| --- | --- | --- |
| `clip` | integer | Clip id. Unknown ids are not shown, and are dropped on the next save. |
| `marker.kind` | `Blank`, `Frozen`, `LowMotion`, `Quiet`, `Object` | |
| `marker.start`, `marker.end` | `(num: n, den: d)` | Seconds from the start of the file. |
| `marker.label` | string | May be empty. |
| `marker.confidence` | float | 0 to 1. |

Segments that break the rules (unknown clip, start at or past the duration, end not after start, end past the duration, duplicate start within a clip) are skipped on load and reported. Before the first autosave over a file that lost segments, the original is copied to `<name>.bak` (`.bak2`, `.bak3` when taken).

## Example

```ron
(
    format_version: 1,
    clips: [
        (
            id: 1,
            path: "/動画/映画 一.mp4",
            size: 734003200,
            mtime_unix_ms: 1700000000000,
            duration: Some((250, (1, 25))),
        ),
        (
            id: 2,
            path: "/動画/映画 二.mkv",
            size: 412345678,
            mtime_unix_ms: 1700000100000,
            duration: Some((150, (1, 25))),
        ),
    ],
    segments: [
        (
            clip: 1,
            start: (0, (1, 25)),
            end: At((100, (1, 25))),
            name: "導入",
            color: (231, 76, 60),
        ),
        (
            clip: 1,
            start: (100, (1, 25)),
            end: Open,
            name: "本編",
            color: (52, 152, 219),
        ),
        (
            clip: 2,
            start: (25, (1, 25)),
            end: ToMediaEnd,
            name: "終わり",
            color: (46, 204, 113),
        ),
    ],
    audio_track: Some(1),
    view: (
        zoom: 2.5,
        scroll: 0.25,
    ),
    markers: [
        (
            clip: 1,
            marker: (
                kind: Quiet,
                start: (num: 3, den: 2),
                end: (num: 4, den: 1),
                label: "",
                confidence: 1.0,
            ),
        ),
    ],
)
```
