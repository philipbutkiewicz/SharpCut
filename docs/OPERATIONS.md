# Operations

## Commands

```
cargo run -p sharpcut-app -- [--no-audio] [--quit-after SECONDS] [FILE]
cargo run -p sharpcut-app -- --export-smoke DIR FILE
cargo run -p sharpcut-app -- --export PROJECT.sharpcut [DIR]
cargo test --workspace
cargo test -p sharpcut-engine --test session
cargo fmt --all
cargo clippy --workspace --all-targets
```

Real training setup and a tiny run (downloads about 250 MB, 370 MB with weights; a few minutes on Apple Silicon):

```
SHARPCUT_TRAIN_E2E=<folder> SHARPCUT_TRAIN_E2E_WEIGHTS=1 cargo test -p sharpcut-train --test e2e -- --ignored --nocapture
```

Without `_WEIGHTS` it trains from scratch; `SHARPCUT_TRAIN_E2E_EPOCHS` (default 20) sets the length.

`--export` exports a project's segments without a window. Every choice of the Export dialog is a flag (`--help` lists them); what is not given stays as saved, and nothing is saved. It prints the files written and `EXPORT_RESULT ok=… failed=…`; exit 1 on failure, 2 on a wrong option. `--after delete` needs `--yes`. Packaged: `SharpCut.app/Contents/MacOS/sharpcut-app`; on Windows redirect the output, `SharpCut.exe` has no console.

`--quit-after` exits after the given time and prints presenter statistics and shutdown time (smoke test). Player and session tests use real threads and timing: rerun a failure alone before suspecting a bug.

Builds cost several GB per checkout. With several worktrees, share one directory: `export CARGO_TARGET_DIR=/path/to/shared/target`.

## Environment variables

Every variable the build, the tests, the scripts and the app read. All are optional unless noted.

### Build

| Variable | Effect |
| --- | --- |
| `CARGO_TARGET_DIR` | Cargo's build directory. |
| `PKG_CONFIG_PATH` | macOS: where to find another FFmpeg than the default one. |
| `FFMPEG_DIR` | Windows, required: FFmpeg 8 shared development build (`include`, `lib`, `bin`). |
| `LIBCLANG_PATH` | Windows: folder with `libclang.dll`, needed without an LLVM install. |
| `ORT_CACHE_DIR` | Where `ort-sys` keeps the downloaded ONNX Runtime. |
| `MACOSX_DEPLOYMENT_TARGET` | Set to `13.4` when building against the own FFmpeg. |

### Tests

| Variable | Effect |
| --- | --- |
| `SHARPCUT_FFMPEG` | `ffmpeg` program that generates test media. Default: `ffmpeg` on `PATH`. `ffprobe` must be next to it. |
| `SHARPCUT_ALLOW_NO_X264` | `1` skips cases that need libx264 when it is missing. |
| `SHARPCUT_ALLOW_NO_X265` | The same for libx265. |
| `SHARPCUT_SCRATCH` | Absolute folder for generated test media. Default: the system temp folder. |
| `SHARPCUT_TEST_EXFAT_DIR` | A folder on an exFAT volume; the exFAT probe test is skipped when unset. |
| `SHARPCUT_REF_PREVIEW_PY` | Path of the reference `SharpCutPreviewFile.py`; the interop test (needs Python) is skipped when unset. |
| `SHARPCUT_BENCH_MEDIA` | File the `previews_latency` test measures. |
| `SHARPCUT_BENCH_WAVE` | Files, separated by `;`, that the ignored `wave_bench` test times: first visible peaks, whole waveform, CPU, plus demux-only and demux+decode passes. Run it with `--release --ignored --nocapture`. A cold file needs the OS cache emptied first (`purge` needs root; reading other large files works). |
| `SHARPCUT_DOG_RGB` | [Real model test](#real-model-test). |
| `SHARPCUT_TRAIN_E2E`, `_WEIGHTS`, `_EPOCHS` | [Training test](#commands). |

### App

| Variable | Effect |
| --- | --- |
| `SHARPCUT_LANG` | UI language code. Below the `language` setting, above the OS locale. |
| `SHARPCUT_CONFIG_DIR` | Replaces the config directory. |
| `SHARPCUT_DATA_DIR` | Replaces the data directory. |
| `SHARPCUT_CACHE_DIR` | Replaces the cache directory; previews go in `previews/` below it. |
| `SHARPCUT_FFMPEG_LOG` | libav log level: `quiet` (default), `error`, `verbose`. |
| `SNAPSHOT_SMALL`, `SNAPSHOT_SCHEME` | [UI snapshots](#ui-snapshots). |

### Packaging

| Variable | Effect |
| --- | --- |
| `SHARPCUT_FFMPEG_PREFIX` | `package-macos.sh`: [own FFmpeg](#own-ffmpeg-macos). Default `target/ffmpeg`, else Homebrew. |
| `HOMEBREW_PREFIX` | `bundle-dylibs.py`: Homebrew location. Default `brew --prefix`. |
| `SHARPCUT_VCVARS` | `win-env.bat`: path of `vcvars64.bat`. Default: found with `vswhere`. |
| `SHARPCUT_VCREDIST` | `win-package.ps1` (`-VCRedist`): `vc_redist.x64.exe` for the installer. Default: the one of the Build Tools. |
| `SHARPCUT_ISCC` | `win-package.ps1`: Inno Setup 6 `ISCC.exe`. Default: `PATH`, then the usual install folders. |
| `SHARPCUT_PKG_DIR` | `win-package.ps1`: output folder. Default `package` in the target directory. |
| `SHARPCUT_PKG_NOTICES` | `win-package.ps1`: folder with ready `RUST-CRATES.txt` and `SOURCE.txt`, instead of making them with Git and Python. |

Settings keys:

| Key | Values | Default |
| --- | --- | --- |
| `hardware_decode` | bool | true |
| `video_scaling` | `fit`, `fill`, `original`, `stretch` | `fit` |
| `video_filtering` | `linear`, `nearest` | `linear` |
| `renderer` | `auto`, `metal`, `dx12`; read at start | `auto` |
| `autosave_project` | bool; write a sidecar project at the first cut | true |
| `wheel_step_ms` | playhead move per wheel notch (Settings > General) | 1000 |
| `wheel_reverse` | bool; wheel up goes back instead of forward (Settings > General, Reverse mouse wheel); applies at once | false |
| `select_cut_under_playhead` | bool; the playhead selects the cut it moves over | true |
| `download_first` | bool; Open URL, "Download first": fetch the whole http(s) file as a job, then open the copy | false |
| `check_for_updates` | bool; look for a new release at start, at most daily (Settings > General) | true |
| `show_thumbnails` | bool; filmstrip and pointer preview | true |
| `show_waveform` | bool; audio peaks lane | true |
| `show_detection_boxes` | bool; View > Show Detection Boxes | true |
| `segments_collapsed` | bool; segments panel | false |
| `jobs_collapsed` | bool; jobs panel | true |
| `timeline_collapsed` | bool | false |
| `cache_limit_percent` | share of the cache disk (at most free space; 5 GB if the size is unknown), a tenth for previews, the rest for URLs; longest unused removed first; Settings > General offers 1, 2, 5, 10, 20, 30 | 5 |
| `keymap` | action id to keys; overrides only, empty unassigns (ids: [SHORTCUTS.md](SHORTCUTS.md)) | none |
| `color_scheme` | `red`, `blue_green`; unknown or missing is `red` | `red` |
| `language` | `en`, `de`, `es`, `fr`, `it`, `ja`, `ko`, `pl`, `zh-Hans`; unset follows the system | unset |
| `hardware_encode` | bool; hardware encoders for tool and export re-encodes (Settings > Video, Hardware encoding) | true |
| `chapters_start_name` | name of the chapter at 0:00 in Export Chapters; empty is the localized "Start" | empty |
| `export` | group, see below | defaults below |
| `after` | group: last "After finishing" choice per dialog | all `keep` |

Unknown values read as the default. Keys are RON `export: (...)`.

| After key | Values | Default |
| --- | --- | --- |
| `export`, `batch`, `remux`, `merge`, `transcode` | `keep`, `list` (save delete list), `delete` | `keep` |

| Export key | Values | Default |
| --- | --- | --- |
| `output_mode` | `separate`, `merge` | `merge` |
| `cut_mode` | `keyframe`, `exact` | `keyframe` |
| `snap` | `before`, `nearest`, `after`; keyframe cut start is the keyframe before, nearest or after the cut | `before` |
| `container` | `mp4`, `mov`, `mkv`, `webm`, `ts`; unset is the source container (MP4, MOV, MKV, WebM, MPEG-TS, M2TS, MPG/VOB, AVI, FLV, WMV, OGV), or MKV or the nearest one that holds its streams, said in the dialog; the Export dialog remembers its pick | unset |
| `chapters_merge` | bool; chapters in merged output (MP4, MOV, MKV only) | true |
| `chapters_separate` | bool; chapters in separate files (MP4, MOV, MKV only) | false |
| `template_cut` | name template for separate files | `${FILENAME}-${CUT_FROM}-${CUT_TO}${SEG_SUFFIX}${EXT}` |
| `template_cut_merged` | name template for merged output | `${FILENAME}-cut-merged-${EPOCH_MS}${EXT}` |
| `location` | `next_to_source`, `working_folder` | `next_to_source` |
| `working_folder` | path; the default for projects without their own working folder (see below), used when `location` is `working_folder` | unset |
| `on_exists` | `auto_number` (`name (n).ext`), `overwrite` | `auto_number` |
| `write_log` | bool; `<output>.log` next to each exported file; the export dialog stores the last choice | false |
| `capture_format` | `png`, `jpeg`; picture format of Capture Frame | `png` |

Throwaway run: `SHARPCUT_CONFIG_DIR=$(mktemp -d) SHARPCUT_DATA_DIR=$(mktemp -d) cargo run -p sharpcut-app -- sample.mp4`

## Working folder

File > Working Folder (`Mod+Shift+W`), or Choose folder in the Export dialog when Save to is Working folder, sets the open project's own working folder (stored in the `.sharpcut` file, see PROJECT_FORMAT.md; Clear removes it). Export, Capture Frame and Batch export use it where they save to the working folder; a project without one uses the `working_folder` setting, else nothing. The folder must exist or be creatable below one that does, and be writable. A missing one is created when the export starts. In Batch export each project uses its own folder, and the Fallback folder serves those without. Merge, Remux and Transcode have their own folder choice. URL downloads stay in the cache.

## Capture frame

File > Capture Frame (`Mod+Shift+G`) saves the frame on screen at full source resolution, upright and in square pixels, as `<video>-<hh-mm-ss.mmm>.png` (time from the start of that file; the clip under the playhead in a multi-clip project; while playing, the frame shown now). Taken names get `-2`, `-3`; nothing is overwritten. It goes next to the source, or to the working folder when `location` is `working_folder`; an address uses the working folder, else the Pictures folder. SDR is saved as it plays (the tagged matrix, else BT.709 from 720 lines up). HDR (PQ, HLG) is tone mapped to SDR sRGB with a built-in curve, without `zscale`. The toast offers Show in folder.

## Batch export

Tools > Batch Export. Add `.sharpcut` files or folders (or drop them). Each project becomes one job that joins its segments.

- Location, container, cut mode and name template start from the Export settings. A merged template left at its default loses `${EPOCH_MS}`: `${FILENAME}-cut-merged${EXT}`.
- A project whose output exists is skipped, so an interrupted batch resumes. "Export everything again" numbers new copies, or overwrites if `on_exists` says so.
- With `${EPOCH_MS}` or `$(Timestamp)` in the template every run gets new names: nothing is skipped.
- Projects with the same output name are numbered in path order. Removing the first from the list between runs shifts the names.
- Not queued: unreadable project, missing or changed video (URLs count as missing), no complete segment, an unfinished segment, output that would be a video of the batch.
- Outputs are written as `.part` files and renamed when complete.
- A folder that cannot be read is reported in the dialog. Linked folders are not searched.
- An output that appears after the check is left as is, and the job says so.

## After finishing

Export, Batch Export, Remux, Merge and Transcode have "After finishing": keep the sources (default), save a delete list, or delete the sources. All jobs a dialog starts form one run; when the last one ended the sources are judged.

- A source qualifies only when every job that read it is Done with no failed, skipped or cancelled part and every output exists and is not empty. In a batch each project is judged on its own; a video shared by two projects needs both.
- Kept, with the reason shown: a source that is also an output (of this run or earlier in the session), open in the editor, read by another queued or running job, a URL, missing, not a plain file (folders, links), or with a name holding a line break.
- Exporting the open project keeps its source, as it is open. Close the project before the export ends to include it.
- Delete list: `<first output name>-delete-list.txt` in the first output's folder, UTF-8, one absolute path per line, `\n` line ends. An existing list is never overwritten: `-delete-list (2).txt`. Nothing is deleted.
- Delete sources: a question lists the names, count and total size. Only "Delete" acts; X, Cancel and Esc delete nothing and write no list. It waits as long as needed (the Jobs panel says "Waiting for confirmation"). Files go to the Trash (macOS) or Recycle Bin (Windows). A file on a drive without a trash is deleted permanently, and the question says how many. A failed move never falls back to permanent deletion on a drive that has a trash.
- Just before moving, each file is checked again (unchanged, not opened meanwhile). One failure never stops the others; the result lists every file.

## Files

`<config>` and `<data>` come from `dirs`, plus a `SharpCut` folder: `~/Library/Application Support` on macOS, `%APPDATA%` on Windows.

| Item | Location |
| --- | --- |
| Last update check | `<config>/SharpCut/update-check` (Unix seconds). |
| Settings | `<config>/SharpCut/settings.ron`. Corrupt: moved to `settings.ron.bad`, defaults used. |
| Implicit projects | `<data>/SharpCut/implicit/<key>.sharpcut`. Unreadable: set aside as `.bad`. A file this session did not load or write is copied to `.bak` before autosave replaces it. |
| Sidecar project | `<stem>.sharpcut` next to the first clip, see [PROJECT_FORMAT.md](PROJECT_FORMAT.md). |
| URL cache | `~/Library/Caches/SharpCut/remote` (macOS), `%LOCALAPPDATA%\SharpCut\remote` (Windows). Least recently used files go first; open ones stay even above the limit. Clear: Settings > General. |
| URL downloads | `downloads/` in the cache folder: `<name>-<8 hex>.<ext>`, `.meta` beside it, `.part` while unfinished. Not subject to the cache limit; Clear removes those not in use. An unfinished one resumes where the server allows ranges. |
| Recents | `<data>/SharpCut/recents.ron`, 12 entries. Corrupt: moved to `recents.ron.bad`. |
| Models | `<data>/SharpCut/models/<id>/`, see [MODELS.md](MODELS.md). |
| Tool presets | `<config>/SharpCut/presets.ron`: saved Transcode option sets by name (built-ins are in the app, not here). Corrupt: moved to `presets.ron.bad` (then `.bad2`, ...), list starts empty. |
| Training environment | `<data>/SharpCut/training/env`, about 1 GB (several with CUDA). `setup.log` inside. Remove: Train Model > Setup. |
| Datasets | `<data>/SharpCut/training/datasets/<name>` or a chosen folder: `annotations.json` (COCO), `images/`. A COCO file from another tool with more fields is first copied to `annotations.json.orig`. |
| Training runs | `<data>/SharpCut/training/runs/<time>-<name>`: `log.txt`, `config.json`, `out/last.pth`, `model/` to import. Kept until deleted by hand. |

## Windows

On Windows, in any checkout:

```
set FFMPEG_DIR=<FFmpeg build>
scripts\win-build.bat cargo test --workspace
```

`win-env.bat` sets up MSVC and FFmpeg in the current shell; `win-build.bat` does that and runs a command. Rust and the MSVC build tools are needed.

GPU tests on Windows serialise with a lock.

## Real model test

Downloads every catalog model (about 1 GB), checks YOLOX finds the objects in its sample picture and the others load and run:

```
curl -LO https://raw.githubusercontent.com/Megvii-BaseDetection/YOLOX/main/assets/dog.jpg
ffmpeg -i dog.jpg -f rawvideo -pix_fmt rgb24 dog.rgb
SHARPCUT_DOG_RGB=$PWD/dog.rgb cargo test -p sharpcut-ml --test yolox -- --ignored --nocapture
```

## UI snapshots

Software-rendered PNGs, no display needed. Output defaults to `target/ui-snapshots/<name>-<scheme>@<scale>x.png`; the README's are in `docs/ui/`. They show a Slint-drawn menu bar instead of the native one.

```
cargo run -p sharpcut-app --example snapshot -- <gallery|mock> <dark|light> <1|2> [out.png]
cargo run -p sharpcut-app --example snapshot -- real <scenario> <dark|light> <1|2> <WxH> <language code> <out.png>
cargo run -p sharpcut-app --example gallery -- [dark|light|mock]
```

Scenarios: `main`, `empty`, `long`, `many`, `unnamed`, `overlap`, `chain`, `narrow`, `stacked`, `stacked8` (5 and 8 lanes), and dialogs `rename`, `renameunnamed`, `typed`, `prompt`, `notices`, `settings`, `shortcuts`, `about`, `update`, `licenses`, `detect` (object detection), `models`, `boxes`, `train-label`, `train-setup`, `train-run`, `disposal-one`, `disposal-many`, `disposal-permanent`, `disposal-report`, `disposal-waiting`, `toasts`, `export-delete`, `batch-delete`, `transcode-list`, `remux-delete`, `merge-delete`, `working-folder`, `working-folder-default`, `working-folder-error`, `export-working-folder`. Sample data: `crates/sharpcut-app/examples/support/real.rs`. `SNAPSHOT_KEYS="Tab Tab Return"` presses keys first (`real` only); `SNAPSHOT_POINTER="move 400 295"` moves or clicks (`click x y`); `SNAPSHOT_SMALL=1` shrinks files; `SNAPSHOT_SCHEME=blue_green` renders the other color scheme.

## Translations

macOS and Linux only. Needs `bash`, `perl`, `msgmerge` and `msgfmt` (GNU gettext) on `PATH`; the i18n test runs this script.

1. Add the message: engine messages are variants in `crates/sharpcut-engine/src/messages.rs`; UI strings are `@tr("...")` in `.slint` files.
2. `scripts/i18n.sh` regenerates `i18n/sharpcut.pot`, merges into every `i18n/*.po`, prints untranslated and fuzzy counts, and exits non-zero while a non-English catalog is incomplete.
3. Translate and clear fuzzy marks; rerun until it exits 0. On merge conflicts in `.po` files keep both sides (`msgcat --use-first`), then rerun.
4. `scripts/i18n.sh --self-test` checks extraction against `scripts/tests/i18n_fixture.slint`.

Rebuild after editing a catalog.

## Packaging

```
scripts/package-macos.sh <output folder> [test video]    # on macOS
scripts\win-package.bat <test video>                     # on Windows
```

macOS: `SharpCut.app` and `.dmg`, FFmpeg bundled: from the own build below if present, else Homebrew (minimum macOS then that of the build machine's bottles, and no `zscale`). Ad-hoc signed, not notarized: after downloading, `xattr -dr com.apple.quarantine /Applications/SharpCut.app`, or allow it in System Settings > Privacy & Security.

Windows: portable `.zip` and Inno Setup 6 installer (install and uninstall are tested; the script stops if SharpCut is already installed there) with FFmpeg from `FFMPEG_DIR` (a BtbN `gpl-shared` build). It needs `FFMPEG_DIR`, Git, Python and Inno Setup 6, and writes to `package` in the target directory. The installer carries Microsoft's `vc_redist.x64.exe` and runs it only where the Visual C++ runtime is missing; the zip says to install it. It comes from the Build Tools' `VC\Redist\MSVC` folder, or `SHARPCUT_VCREDIST` (from https://aka.ms/vs/17/release/vc_redist.x64.exe; do not commit it). A new FFmpeg build needs `packaging/windows/LIBRARY-SOURCES.txt` updated. Licences of the libraries inside the FFmpeg DLLs: `scripts/ffmpeg-static-licenses.py` (also for a new FFmpeg build). `SharpCut.exe` has no console: redirect to see `--version` or `--export-smoke` output.

Before publishing a release:

- Push the source of the commit named in `licenses/SOURCE.txt` to GitHub.
- Keep copies of the sources listed in `LIBRARY-SOURCES.txt` for three years; BtbN removes old builds.

### Own FFmpeg (macOS)

FFmpeg 8.1.4 with `zscale` (libzimg 3.0.6), pinned sources, built for macOS 13; the app itself needs 13.4 (ONNX Runtime) and model training macOS 14 (PyTorch). HDR to SDR tone mapping needs it: Homebrew `ffmpeg` has no `zscale`, so the SDR choice is disabled there. Windows: the BtbN build has `zscale`.

```
brew install cmake meson ninja pkgconf autoconf automake libtool    # and Xcode command line tools
scripts/build-ffmpeg-macos.sh [prefix] [work folder]
```

Defaults: `target/ffmpeg`, `$TMPDIR/sharpcut-ffmpeg`. The work folder must not contain spaces; the prefix may. For a prefix elsewhere, set `SHARPCUT_FFMPEG_PREFIX` for `package-macos.sh`. To develop against it:

```
FF=<prefix>
scripts/build-ffmpeg-macos.sh "$FF"
SHARPCUT_FFMPEG_PREFIX="$FF" scripts/package-macos.sh <output folder> [test video]
PKG_CONFIG_PATH="$FF/lib/pkgconfig" MACOSX_DEPLOYMENT_TARGET=13.4 SHARPCUT_FFMPEG="$FF/bin/ffmpeg" \
  cargo test --workspace
```

Without `PKG_CONFIG_PATH` developer builds use Homebrew.

## App icon

`scripts/make-app-icons.sh` writes `target/app-icons/AppIcon.ico` and, on macOS, `AppIcon.icns` from `crates/sharpcut-app/assets`. Not wired into the bundle.
