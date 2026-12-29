# Development

Commands, every environment variable and packaging: [OPERATIONS.md](OPERATIONS.md).

## Prerequisites

- Rust, version pinned in `rust-toolchain.toml`.
- FFmpeg 8 shared libraries and `pkg-config` (macOS: Homebrew, or [the packaging build](OPERATIONS.md#own-ffmpeg-macos); [Linux](#linux)).
- Network on the first build: `ort-sys` downloads ONNX Runtime (`ORT_CACHE_DIR`).
- `ffmpeg` and `ffprobe` with libx264 and libx265 for test media (`PATH` or `SHARPCUT_FFMPEG`).
- GNU gettext (`msgmerge`, `msgfmt`) and `perl` for `scripts/i18n.sh` (macOS and Linux).

## Linux

x64 and arm64. The app needs a Vulkan driver (without a GPU one it draws with Mesa's software driver, `mesa-vulkan-drivers`) and a Wayland or X11 session (X11 also needs `libxkbcommon-x11`, loaded at run time). Video is decoded through VAAPI and drawn without a copy where the GPU can, on NVIDIA through NVDEC and copied to memory, else in software. The build and the tests need no display or GPU.

On x86_64, detection on the GPU needs a Vulkan driver and `libwebgpu_dawn.so`: `cargo run` and `cargo test` find it because Cargo puts `target/<profile>` on the library path; `target/release/sharpcut-app` started directly does not, and detects on the CPU.

[packaging/linux/Dockerfile](../packaging/linux/Dockerfile) lists every package and builds FFmpeg with `scripts/build-ffmpeg-linux.sh`, which takes long. Ubuntu 24.04 (default) or newer: `--build-arg UBUNTU=26.04`; fewer jobs, for less memory: `--build-arg JOBS=4`. From the repository root:

```
docker build -t sharpcut-build -f packaging/linux/Dockerfile .
docker run --rm -u $(id -u):$(id -g) -e HOME=/tmp \
  -v "$PWD":/src sharpcut-build cargo test --workspace
```

Without Docker, install the same packages and Rust, and run `scripts/build-ffmpeg-linux.sh`; set `PKG_CONFIG_PATH` to `target/ffmpeg/lib/pkgconfig` and `LD_LIBRARY_PATH` to `target/ffmpeg/lib`. Ubuntu's FFmpeg is too old: with 26.04's 8.0, `aselect` drops nothing and several media tests fail.

Packages (AppImage, `.deb`): [OPERATIONS.md](OPERATIONS.md#linux-packages).

The Dockerfile and `package-linux.sh` build for the machine they run on. On arm64:

- FFmpeg has the same options, but for Intel's QSV (its library is x64 only). ONNX Runtime is the CPU build (there is no arm64 WebGPU one), so detection runs on the CPU and "Run on" is hidden.
- Hardware video is VAAPI, NVDEC and NVENC only. Boards that decode through V4L2 (Raspberry Pi, most with Mali GPUs) have no VAAPI driver: video is decoded in software.
- Model training is not supported.

Tests that need hardware decoding or zero-copy video print SKIPPED without a GPU, as in a container: run `cargo test -p sharpcut-media --test hw --test hw_refused -- --nocapture` and `cargo test -p sharpcut-app --lib gpu -- --nocapture` on a machine with a GPU and its VA driver. On an NVIDIA machine: `cargo test -p sharpcut-media --test nvdec -- --nocapture`. Detection on the GPU (x86_64, see above): `cargo test -p sharpcut-ml --test gpu --test gpu_fallback -- --nocapture`.

Linux helpers in the engine (FreeDesktop trash check in `disposal/linux.rs`, `renameat2` rename in `export/outputs.rs`), desktop integration files (file type, menu entry, `packaging/linux/install.sh`) are written. `install.sh` registered the file type and opened a project in a separate GNOME session; the trash was tried in containers only. The 26.04 `.deb` has been, on Ubuntu 26.04 GNOME (Wayland): start from the menu entry, open a video, open a `.sharpcut` project by double-click.

## Windows

x64 and ARM64, built natively: [OPERATIONS.md](OPERATIONS.md#windows). On ARM64 detection has DirectML as on x64, and model training is not supported.

## Tests

UI tests (`tests/*_ui.rs`, `tests/integration_ui.rs`) run the real window on Slint's testing backend and find elements by accessible label, so `build.rs` always embeds Slint debug info.

Test media and golden checks: `sharpcut-testmedia` (dev-only crate, used by the media, engine and app tests).

Preview reader interop: `SHARPCUT_REF_PREVIEW_PY=/path/to/SharpCutPreviewFile.py cargo test -p sharpcut-previews`

Hardware decode failures: `SHARPCUT_FFMPEG_LOG=verbose cargo test -p sharpcut-media --test hw -- --nocapture`

## Design system

`ui/theme.slint` (tokens), `ui/controls/`, `ui/icons/`; `ui/gallery.slint` shows every control in every state. The theme follows the OS scheme via `Palette.color-scheme`; set `Theme.dark` to override. Snapshot commands: [OPERATIONS.md](OPERATIONS.md).

Every modal dialog is a `DialogFrame` (`ui/controls/dialog-frame.slint`) around the visual `DialogCard`. The frame owns the scrim, swallows pointer and scroll events, takes the focus when it opens (and again when a dialog above it closes), and handles the keys: Esc cancels, Enter runs the primary action when the frame itself has focus (a text field or button takes Enter first), Tab leaves the dialog's controls to focus navigation. The X and Esc both emit `cancelled`; a click on the backdrop does nothing. To add a dialog:

1. Place `DialogFrame { open: State.shown; title: ...; primary-text: ...; accepted => {...} cancelled => {...} ... }` last in its layer, with the body as children. Cancel appears with a primary action; add `secondary-*` or `tertiary-*` for more buttons.
2. Options: `closable: false` (no X, Esc ignored), `enter-cancels` (Enter closes a dialog without an action), `enter-accepts: false` (a destructive action is never taken by Enter), `body-focus` (the dialog opens on a text field and grabs it itself), `refocus-on` (a value whose change returns the focus to the frame), `key` (a hook that sees every key first, returns true to take it), `top`, `cancel-text`.
3. A question that covers another dialog stays instantiated (`open:` bound to its flag, no `if`): a frame that vanishes while the dialog below refocuses takes the focus down with it.
4. Add the dialog to `tests/dialog_frame_ui.rs` (Esc, Enter, backdrop click, first focus) and to the lists in `tests/focus_trap_ui.rs`, and a scenario to `examples/support/real.rs`.

`OpeningDialog` and `ConnectingDialog` are the exceptions: they are not modal (playback keeps working) and use `DialogCard` alone.

## Localization

Every visible string is translatable: `@tr(...)` in Slint; for text Rust needs (file dialog titles, dropdown labels), add an `@tr` property on `AppState` and read it from Rust, like `settings-system-default-text` and `file-dialog-*`. Engine messages use `MessageKey`. `tests/i18n_lint.rs` fails on a visible Slint string without `@tr` (exceptions are in its allow-list) and on a `.pot` msgid missing, empty, fuzzy, with wrong plural forms or placeholders in any catalog.

Languages: en, de, es, fr, it, ja, ko, pl, zh-Hans (`i18n/<code>.po`, `Language` in `language.rs`). The picker lists English first, then the rest by ISO code, each by its native name; `Settings.language` stores the code. Chinese is Simplified only: `zh-TW`, `zh-HK` and `zh-Hant` fall back to English. To add a language: a `.po` with the right `Plural-Forms`, then `Language`, `build.rs`, `message_text.rs` (catalog and `plural_form`), `LANGS` in `tests/i18n_lint.rs` and `scripts/i18n.sh`.

## Conventions

- Comment only non-obvious constraints, never what the code says.
- UI strings are terse: no sentences where a label works.
- No task, plan or history references in docs or comments.
- No em dashes.
- Name tests by the behaviour they check.
- Translations live in `i18n/*.po` (engine messages and `@tr` strings); add new strings via `scripts/i18n.sh`.
