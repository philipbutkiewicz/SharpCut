# Development

Commands, every environment variable and packaging: [OPERATIONS.md](OPERATIONS.md).

## Prerequisites

- Rust, version pinned in `rust-toolchain.toml`.
- FFmpeg 8 shared libraries and `pkg-config` (macOS: Homebrew, or [the packaging build](OPERATIONS.md#own-ffmpeg-macos); [Linux](#linux)).
- Network on the first build: `ort-sys` downloads ONNX Runtime (`ORT_CACHE_DIR`).
- `ffmpeg` and `ffprobe` with libx264 and libx265 for test media (`PATH` or `SHARPCUT_FFMPEG`).
- GNU gettext (`msgmerge`, `msgfmt`) and `perl` for `scripts/i18n.sh` (macOS and Linux).

## Linux

Build and tests only: the x64 app does not start yet (no GPU video path). No display or GPU needed.

[packaging/linux/Dockerfile](../packaging/linux/Dockerfile) lists every package (Ubuntu 26.04) and builds FFmpeg. From the repository root:

```
docker build -t sharpcut-build - < packaging/linux/Dockerfile
docker run --rm -u $(id -u):$(id -g) -e HOME=/tmp \
  -v "$PWD":/src sharpcut-build cargo test --workspace
```

Without Docker, install the same packages and Rust, and build FFmpeg as the Dockerfile does. Ubuntu's FFmpeg 8.0 is too old: its `aselect` drops nothing and several media tests fail.

Tests that need zero-copy video or hardware decoding are ignored.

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
