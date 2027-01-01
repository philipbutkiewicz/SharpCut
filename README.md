# SharpCut v2

Lossless video trimmer. Mark segments, cut without re-encoding. A Rust and Slint rewrite of [SharpCut](https://github.com/philipbutkiewicz/SharpCut) for macOS 13.4 or later (Apple Silicon), Windows (10 22H2 or later on x64, 11 on ARM64) and Linux with glibc 2.39 or later (x64, arm64). On x64, Windows and Linux need a processor with AVX2. Training a model needs macOS 14, or Windows or Linux on x64.

![](docs/ui/main-dark@1x.png)
![](docs/ui/main-light@1x.png)

## Build

Prerequisites:

- Rust (version pinned in `rust-toolchain.toml`)
- FFmpeg 8 shared libraries and `pkg-config`
- macOS: Xcode Command Line Tools and `brew install ffmpeg pkg-config` (no `zscale`: HDR to SDR tone mapping needs the own build, see [OPERATIONS](docs/OPERATIONS.md))
- Windows: MSVC build tools, `FFMPEG_DIR` pointing at an FFmpeg 8 shared development build, `LIBCLANG_PATH` pointing at libclang; `scripts\win-build.bat <command>` sets up the shell. ARM64 also needs LLVM's `clang` on `PATH`
- Linux: a container with everything, or the packages it lists and FFmpeg from `scripts/build-ffmpeg-linux.sh`; see [DEVELOPMENT](docs/DEVELOPMENT.md#linux)
- Tests: the `ffmpeg` and `ffprobe` programs

Environment variables: [OPERATIONS](docs/OPERATIONS.md#environment-variables).

The first build downloads ONNX Runtime.

```
cargo build --release -p sharpcut-app                                        # macOS, Linux
scripts\win-build.bat cargo build --release -p sharpcut-app                  # Windows
cargo run -p sharpcut-app -- [--no-audio] [--quit-after SECONDS] [FILE]
cargo test --workspace
```

Packages ([details](docs/OPERATIONS.md#packaging)): `.dmg` for macOS, installer and `.zip` for Windows, AppImage and `.deb` (Ubuntu 24.04 and 26.04) for Linux, each with FFmpeg. They are not signed by a developer certificate or notarized: macOS and Windows warn before opening them.

```
scripts/package-macos.sh <output folder>                                     # macOS
scripts\win-package.bat <test video>                                         # Windows
scripts/package-linux.sh <output folder>                                     # Ubuntu
```

More in [docs/](docs/): [DEVELOPMENT](docs/DEVELOPMENT.md), [OPERATIONS](docs/OPERATIONS.md), [ARCHITECTURE](docs/ARCHITECTURE.md), [BACKLOG](docs/BACKLOG.md).

## Status

Works: playback with audio, frame-accurate seek and stepping, segment editing with undo (B splits), Split Every (segments of a chosen length), segment navigation, projects (auto-saved to a `.sharpcut` next to the media, relink, v1 and LosslessCut import, automatic for an `.llc` beside the video), multi-file timeline with zoom and scroll, thumbnails and waveform (local files only), Open Folder, Open URL (HTTP, HTTPS, FTP, streamed through a disk cache), settings (general, video, audio, export, remappable shortcuts), About, update check (notifies only), UI in English, German, Spanish, French, Italian, Japanese, Korean, Polish and Simplified Chinese.

Export: keyframe (default) or exact cut, separate or merged output, chapters, re-encode toggle, MP4, MOV, MKV, WebM, TS, name templates.

Tools (Tools menu): Merge (lossless, track layout), Batch Export (many projects, one job each), Split Videos (long videos into parts of a chosen length without re-encoding), Remux, Transcode (H.264, HEVC, AV1, VP9, MPEG-2, MPEG-4, ProRes, DNxHR, MJPEG, FFV1, GIF; built-in and saved presets, DVD-Video output), Rotate, Crop and Resize (Tools > Transformation; rotate and crop without re-encoding where the file allows it), Export Chapters (YouTube, CSV). Jobs run one at a time in a queue; the Jobs panel pauses, resumes and aborts them.

Detect Objects (Tools > Machine Learning): an ONNX model (YOLOX, YOLOv8 and others, [docs/MODELS.md](docs/MODELS.md)) over a video, on CoreML, DirectML, WebGPU (Linux x64) or the CPU, with boxes over the picture and a model manager. Detect (Tools menu) marks blank, frozen, low-motion and silent ranges; create, skip or keep segments from the markers. Signal and object detection run in the queue.

Train Model (Tools > Machine Learning): label frames, set up the training environment (downloaded on request) and train a YOLOX model.

Limits:

- Windows ARM64 and Linux arm64: no model training. Linux arm64 detects objects on the CPU only.
- Windows ARM64 was tried in a virtual machine only, without hardware video. Hardware video on Linux was not tried on a real NVIDIA card.
- Where hardware video fails, decoding falls back to software, and a failed export offers to retry in software. Settings > Video turns hardware decoding off.

## FAQ

**A segment starts at 00:00:00.009, not 0. Why?**
Some files start their video a few milliseconds after their audio (here the first frame is at 0.009 s). The first frame is the earliest picture the file has, so In on it is 0.009 and the timeline cannot go earlier. The cut is still from the first keyframe.

## Licence

GPLv3, see [LICENSE](LICENSE). Third-party licences: [docs/THIRD_PARTY.md](docs/THIRD_PARTY.md).

Copyright © 2021-2026 Conflagrate
