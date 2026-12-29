# Third-party material

GPLv3 project (`LICENSE`). Everything below is GPLv3 compatible.

## Icons

Lucide (ISC), https://github.com/lucide-icons/lucide. SVG files in `crates/sharpcut-app/ui/icons/`, upstream names prefixed `lucide-`, stroke width normalised to 1.75, whitespace collapsed, play and pause filled. Registered in `crates/sharpcut-app/ui/icons.slint`.

lucide-check, lucide-chevron-down, lucide-chevron-right, lucide-chevron-up, lucide-circle-exclamation-point, lucide-download, lucide-eighth-notes, lucide-ellipsis, lucide-film, lucide-flag-triangle-left, lucide-flag-triangle-right, lucide-flag, lucide-folder-open, lucide-git-merge, lucide-grip-vertical, lucide-info, lucide-list, lucide-maximize, lucide-minus, lucide-pause, lucide-pencil, lucide-pin, lucide-play, lucide-plus, lucide-redo-2, lucide-save, lucide-scissors, lucide-settings, lucide-skip-back, lucide-skip-forward, lucide-speaker, lucide-step-back, lucide-step-forward, lucide-trash, lucide-triangle-exclamation-point, lucide-undo-2, lucide-upload, lucide-volume-2, lucide-volume-x, lucide-x

```
ISC License

Copyright (c) 2026 Lucide Icons and Contributors

Permission to use, copy, modify, and/or distribute this software for any
purpose with or without fee is hereby granted, provided that the above
copyright notice and this permission notice appear in all copies.

THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.
```

Icons derived from Feather (check, chevron-down, chevron-right, chevron-up, download, info, maximize, minus, plus, upload, x) are also under the MIT licence:

```
The MIT License (MIT) (for the icons listed above)

Copyright (c) 2013-present Cole Bemis

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

`crates/sharpcut-app/ui/icons/app.svg` (application icon) is original.

## FFmpeg

Linked as shared libraries (libavcodec, libavdevice, libavfilter, libavformat, libavutil, libswscale, libswresample) through `ffmpeg-next` and `ffmpeg-sys-next`; not in this repository. LGPL v2.1 or later, or GPL v2 or later with GPL components. SharpCut needs a GPL build (libx264 and libx265, also used by tests to generate samples), which is allowed for GPLv3.

The packages carry FFmpeg 8.1.4, GPL v3 or later as configured, not nonfree, built from pinned sources by `scripts/build-ffmpeg-macos.sh`, `-windows.sh` and `-linux.sh`. About 85 libraries are linked into it: codecs, text and subtitles, filters, protocols, DVD and Blu-ray (libdvdcss, libdvdread, libdvdnav, libbluray). `scripts/ffmpeg-libraries.sh` has the version, licence and source of each, and the code of others that a library brings along.

The build writes that list and the licence texts into the package's `licenses` folder (macOS: `Contents/Resources/licenses`, `.deb`: `/usr/share/doc/sharpcut`): `LIBRARY-SOURCES.txt`, and one folder per library. All of them are GPLv3 compatible: GPL-2.0-or-later, GPL-3.0-or-later, LGPL, MPL-2.0 (SRT, ZeroMQ), Apache-2.0 (OpenSSL, shaderc and others), and permissive ones (MIT, BSD, ISC, Zlib and the like).

What differs by system:

| Package | Has besides the common libraries |
| --- | --- |
| macOS arm64 | MoltenVK (Apache-2.0) and LLVM's OpenMP runtime (Apache-2.0 with LLVM exception) as `libMoltenVK.dylib` and `libomp.dylib`, proxy-libintl |
| Windows, both | libiconv, proxy-libintl, OpenCL headers and loader, libva, headers of AMD (AMF) and NVIDIA, MinGW-w64 runtime (ZPL-2.1 and others) |
| Windows x64 | libvpl (MIT), GCC runtime (GPL-3.0-or-later with the GCC Runtime Library Exception) |
| Windows ARM64 | LLVM runtime (Apache-2.0 with LLVM exception, MIT and NCSA): libc++, libunwind and compiler-rt linked in, `libomp.dll` as LLVM MinGW ships it |
| Linux, both | OpenCL headers and loader, headers of libva, libdrm, AMD (AMF) and NVIDIA, Implib.so (MIT) to open the system's libraries at run time, code from the headers of Ubuntu's PipeWire, PulseAudio, ALSA and Wayland, Ubuntu's libgomp (GPL-3.0-or-later with the GCC Runtime Library Exception); the AppImage also Ubuntu's libva and its own runtime |
| Linux x64 | libvpl (MIT), Dawn (see below) |

Rust's standard library (MIT or Apache-2.0) is in all of them, through librsvg and rav1e. The recipes and patches of [BtbN's FFmpeg-Builds](https://github.com/BtbN/FFmpeg-Builds) (MIT) were followed.

## ONNX Runtime

ONNX Runtime 1.31 (Microsoft, MIT), linked statically. `ort-sys` downloads pyke's prebuilt static library for the target at build time (`cdn.pyke.io`, SHA-256 pinned in the crate; `ORT_CACHE_DIR` chooses where it is kept). It contains its own third-party code, listed in ONNX Runtime's `ThirdPartyNotices.txt` (protobuf BSD-3-Clause, ONNX Apache-2.0, Abseil Apache-2.0, Eigen MPL-2.0, others permissive); the contents of the prebuilt library were not audited. The app carries them in its Licenses window (`crates/sharpcut-app/assets/licenses/onnxruntime.txt`, from the v1.31.0 tag; update it with `ort`).

The Linux x86_64 build uses pyke's WebGPU variant, which comes with Dawn v20260916.214021 (BSD-3-Clause, with Abseil Apache-2.0, SPIRV-Headers and Vulkan-Headers MIT) as `libwebgpu_dawn.so`. The Linux packages ship it in `lib/`, with its licences in `dawn/` next to the others (`packaging/linux/dawn/`; update them with `ort`).

On Windows, x64 and ARM64, the library links `DirectML.dll`, which is Microsoft proprietary. SharpCut relies on the copy that is part of Windows (System Library) and must not ship the redistributable one with a GPL build. CoreML is a macOS system framework.

## Microsoft Visual C++ runtime

Windows builds use `VCRUNTIME140.dll`, `VCRUNTIME140_1.dll`, `MSVCP140.dll` and `MSVCP140_1.dll` (Microsoft, proprietary); none is a SharpCut file. The installer carries Microsoft's unmodified `vc_redist.x64.exe`, on ARM64 `vc_redist.arm64.exe` (redistributable under the Visual Studio licence terms) and runs it only where the runtime is missing or too old. The zip does not carry it. SharpCut relies on GPLv3's System Library exception for it. Not reviewed by a lawyer.

## Pretrained models

Not in the repository and not shipped. The app downloads them only when asked.

| Model | Licence | From |
| --- | --- | --- |
| YOLOX Nano, Tiny, S, M, L, X (ONNX) | Apache-2.0 | https://github.com/Megvii-BaseDetection/YOLOX, release 0.1.1rc0 |
| NudeNet 320n | AGPL-3.0 | https://pypi.org/project/nudenet/ 3.4.2, the authors' wheel |
| UltraFace RFB-640 | MIT | https://github.com/Linzaer/Ultra-Light-Fast-Generic-Face-Detector-1MB, commit `dffdddd` |

- YOLOX, checked 2026-12-18: the repository `LICENSE` is Apache-2.0, the files are assets of its own release, linked from `demo/ONNXRuntime/README.md`, with no separate licence for the weights. Trained on COCO, whose annotations are CC BY 4.0 and whose images carry their own Flickr terms; upstream states nothing about what that means for the weights.
- NudeNet, checked 2026-12-18: the repository https://github.com/notAI-tech/NudeNet is AGPL-3.0, and the wheel ships that text as its `LICENSE`, though its metadata says MIT. AGPL is assumed. Its README says the model is based on Ultralytics YOLOv8 (also AGPL-3.0). GitHub asks for a login for the release assets (320n and 640m), so only the 320n in the wheel is offered. The training data and its terms are not stated.
- UltraFace, checked 2026-12-18: the repository `LICENSE` is MIT and holds the file; the same bytes are in the ONNX Model Zoo (`onnxmodelzoo/version-RFB-640`), whose model card states MIT. Trained on WIDER FACE, whose own terms are not addressed.

No Ultralytics code. The only AGPL weights are NudeNet's, run by SharpCut's own decoder.

## Direct Rust dependencies

From `cargo metadata`; for dual-licensed crates the GPLv3-compatible option is taken.

### sharpcut-app

| Crate | Version | Licence | Use |
| --- | --- | --- | --- |
| `ash` | 0.38.0 | MIT OR Apache-2.0 | normal, Linux |
| `dirs` | 6.0.0 | MIT OR Apache-2.0 | normal |
| `ffmpeg-next` | 9.1.0 | WTFPL | normal |
| `libc` | 0.2 | MIT OR Apache-2.0 | normal, Linux |
| `objc2` | 0.6.5 | MIT | normal, macOS |
| `objc2-io-surface` | 0.3.2 | Zlib OR Apache-2.0 OR MIT | normal, macOS |
| `objc2-metal` | 0.3.2 | Zlib OR Apache-2.0 OR MIT | normal, macOS |
| `pollster` | 1.0.3 | MIT OR Apache-2.0 | normal |
| `rfd` | 0.18.0 | MIT | normal |
| `slint` | 1.19.1 | GPL-3.0-only OR Slint Royalty-free 2.0 OR Slint Software 3.0 | normal |
| `sys-locale` | 0.3 | MIT OR Apache-2.0 | normal |
| `windows` | 0.62.2 | MIT OR Apache-2.0 | normal, Windows |
| `zbus` | 5.19.0 | MIT | normal, Linux |
| `slint-build` | 1.19.1 | GPL-3.0-only OR Slint Royalty-free 2.0 OR Slint Software 3.0 | build |

### sharpcut-engine

| Crate | Version | Licence | Use |
| --- | --- | --- | --- |
| `cpal` | 0.17.3 | Apache-2.0 | normal |
| `dirs` | 6.0.0 | MIT OR Apache-2.0 | normal |
| `json5` | 1.3.8 | MIT | normal |
| `objc2-core-audio` | 0.3.2 | Zlib OR Apache-2.0 OR MIT | normal, macOS |
| `objc2-core-audio-types` | 0.3.2 | Zlib OR Apache-2.0 OR MIT | normal, macOS |
| `objc2-core-foundation` | 0.3.2 | Zlib OR Apache-2.0 OR MIT | normal, macOS |
| `mio` | 1.2.6 | MIT | normal, Linux |
| `pollster` | 1.0.3 | MIT OR Apache-2.0 | normal, Linux |
| `pulseaudio` | 0.3.2 | MIT | normal, Linux |
| `ron` | 0.12.3 | MIT OR Apache-2.0 | normal |
| `rtrb` | 0.4.1 | MIT OR Apache-2.0 | normal |
| `serde` | 1.0.230 | MIT OR Apache-2.0 | normal |
| `serde_json` | 1.0.157 | MIT OR Apache-2.0 | normal |
| `trash` | 5.4.2 | MIT | normal |
| `unicode-normalization` | 0.1.26 | (MIT OR Apache-2.0) AND Unicode-3.0 | normal |
| `windows` | 0.62.2 | MIT OR Apache-2.0 | normal, Windows |

### sharpcut-media

| Crate | Version | Licence | Use |
| --- | --- | --- | --- |
| `dirs` | 6.0.0 | MIT OR Apache-2.0 | normal |
| `ffmpeg-next` | 9.1.0 | WTFPL | normal |
| `libc` | 0.2 | MIT OR Apache-2.0 | normal, Linux |
| `sharpcut-net` | workspace | GPL-3.0 | normal |
| `ureq` | 3.6.0 | MIT OR Apache-2.0 | normal |
| `url` | 2.5.9 | MIT OR Apache-2.0 | normal |

### sharpcut-ml

| Crate | Version | Licence | Use |
| --- | --- | --- | --- |
| `flate2` | 1.1.11 | MIT OR Apache-2.0 | normal |
| `ort` | 2.0.0-rc.15 | MIT OR Apache-2.0 | normal |
| `ring` | 0.17 | Apache-2.0 AND ISC | normal |
| `serde` | 1.0.230 | MIT OR Apache-2.0 | normal |
| `sharpcut-net` | workspace | GPL-3.0 | normal |
| `toml` | 1.x | MIT OR Apache-2.0 | normal |
| `ureq` | 3.6.0 | MIT OR Apache-2.0 | normal |

### sharpcut-train

| Crate | Version | Licence | Use |
| --- | --- | --- | --- |
| `libc` | 0.2 | MIT OR Apache-2.0 | normal, Unix |
| `png` | 0.18.1 | MIT OR Apache-2.0 | normal |
| `ring` | 0.17 | Apache-2.0 AND ISC | normal |
| `serde` | 1.0.230 | MIT OR Apache-2.0 | normal |
| `serde_json` | 1.0.157 | MIT OR Apache-2.0 | normal |
| `sharpcut-net` | workspace | GPL-3.0 | normal |
| `toml` | 1 | MIT OR Apache-2.0 | normal |
| `ureq` | 3.6.0 | MIT OR Apache-2.0 | normal |

### sharpcut-net

| Crate | Version | Licence | Use |
| --- | --- | --- | --- |
| `rustls` | 0.23.49 | Apache-2.0 OR ISC OR MIT | normal |
| `ureq` | 3.6.0 | MIT OR Apache-2.0 | normal |

### sharpcut-previews

| Crate | Version | Licence | Use |
| --- | --- | --- | --- |

## Training environment

Not part of SharpCut and not distributed with it: downloaded to the user's data directory, on request, by Train Model > Setup. `train.py` (GPLv3, ours) imports them in a separate process. No Ultralytics code or weights.

| Component | Version | Licence |
| --- | --- | --- |
| uv | 0.13.17 | MIT OR Apache-2.0 |
| CPython (python-build-standalone) | 3.12 | PSF-2.0; bundled libraries under their own |
| YOLOX (source archive) | 0.3.0 | Apache-2.0 |
| torch | 2.15.0 | BSD-3-Clause and others (Apache-2.0, BSD-2-Clause, BSL-1.0, ISC, MIT, Zlib). CUDA builds carry NVIDIA libraries under NVIDIA's licences |
| torchvision | 0.29.2 | BSD-3-Clause |
| numpy | 2.5.5 | BSD-3-Clause and others |
| opencv-python-headless | 5.1.0.95 | Apache-2.0; the wheel bundles FFmpeg (LGPL-2.1) |
| onnx | 1.23.2 | Apache-2.0 |
| pycocotools | 2.0.11 | BSD-2-Clause |
| thop, loguru, tabulate | | MIT |
| psutil | 7.2.2 | BSD-3-Clause |
| tqdm | 4.70.2 | MPL-2.0 AND MIT |

Licences of the Python packages are as their metadata declares, read from a macOS install; their files were not inspected.

### YOLOX COCO checkpoints: licence not stated

`yolox_nano.pth`, `yolox_tiny.pth`, `yolox_s.pth` from release [0.1.1rc0](https://github.com/Megvii-BaseDetection/YOLOX/releases/tag/0.1.1rc0), checked 2026-12-17:

- The repository's `LICENSE` is Apache-2.0. Neither it, the README nor the release notes say that it covers the checkpoints.
- Issues [#1865](https://github.com/Megvii-BaseDetection/YOLOX/issues/1865) and [#1915](https://github.com/Megvii-BaseDetection/YOLOX/issues/1915) ask exactly that. No maintainer has answered.
- They were trained on COCO (annotations CC BY 4.0; the images are Flickr photos under their authors' terms).

So the licence is unverified. SharpCut does not redistribute them; the user opts in to the download (off by default), and models fine-tuned from them get `LicenseRef-YOLOX-COCO-unstated` in their manifest. Training from scratch involves no third-party weights.

## Licenses window

Help > Licenses lists SharpCut, FFmpeg, every folder in the package's `licenses` folder, ONNX Runtime, Slint, the Rust crates and the icons. Nothing is to be kept up by hand: a new library appears with its folder. A build run from source has no such folder and shows only the texts compiled in: `LICENSE`, `NOTICE`, `crates/sharpcut-app/assets/licenses/` and, on Linux x86_64, `packaging/linux/dawn/licenses/`.

## Compatibility

- MIT, Zlib, WTFPL, Unicode, ISC and Apache-2.0 are GPLv3 compatible.
- Slint is offered as GPL-3.0-only, royalty-free or commercial. SharpCut uses GPL-3.0-only, so it must stay GPLv3.
- `hmac-sha256` (ISC) and `lzma-rust2` (Apache-2.0) are used by `ort-sys` at build time only.
- TLS: `ureq` with `rustls` on `ring` (Apache-2.0 AND ISC) and the system certificate verifier, set up once in `sharpcut-net` for every crate that downloads. No bundled certificate list and no `aws-lc-rs` in the app; `webpki-root-certs` (CDLA-Permissive-2.0, a data licence) is used by `ort-sys` at build time only.
- MPL-2.0: `option-ext` 0.2.0 (via `dirs-sys`). File-level copyleft, compatible; its source stays MPL-2.0.
- `r-efi` 7.2.0 is `MIT OR Apache-2.0 OR LGPL-2.1-or-later`; MIT taken.
- `clipboard-win` and `error-code` (BSL-1.0) are Windows only; `ksni` (Unlicense) and `alsa` apply to Linux only.
- No package lacks a licence field. Licence files and bundled code inside crates were not inspected.

Packages carry `RUST-CRATES.txt`, made by `scripts/third-party-licenses.py`. Texts that a published crate lacks are in `packaging/rust-licenses`; the script fails if one is missing.

## All dependencies (generated)

`scripts/licenses.sh` (`--list` for one line per package) reads `cargo metadata --offline` and covers normal and build dependencies of the product crates for all platforms, so the count (662 besides workspace crates) includes crates for targets SharpCut does not ship.

| Licence expression | Packages |
| --- | --- |
| MIT OR Apache-2.0 | 295 |
| MIT | 137 |
| Apache-2.0 OR MIT | 57 |
| Unicode-3.0 | 27 |
| MIT/Apache-2.0 | 21 |
| Apache-2.0 | 19 |
| Zlib OR Apache-2.0 OR MIT | 17 |
| GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0 | 15 |
| MIT OR Apache-2.0 OR Zlib | 8 |
| Unlicense OR MIT | 8 |
| Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | 7 |
| BSD-3-Clause | 6 |
| Apache-2.0/MIT | 4 |
| ISC | 4 |
| Zlib | 3 |
| (MIT OR Apache-2.0) AND Unicode-3.0 | 2 |
| Apache-2.0 OR ISC OR MIT | 2 |
| BSD-2-Clause OR Apache-2.0 OR MIT | 2 |
| BSD-3-Clause OR Apache-2.0 | 2 |
| BSD-3-Clause OR MIT OR Apache-2.0 | 2 |
| BSL-1.0 | 2 |
| CDLA-Permissive-2.0 | 2 |
| MIT OR Zlib OR Apache-2.0 | 2 |
| Unlicense/MIT | 2 |
| WTFPL | 2 |
| 0BSD OR MIT OR Apache-2.0 | 1 |
| Apache-2.0 / MIT | 1 |
| Apache-2.0 AND ISC | 1 |
| Apache-2.0 AND MIT | 1 |
| BSD-2-Clause | 1 |
| BSD-2-Clause OR MIT OR Apache-2.0 | 1 |
| CC0-1.0 OR Apache-2.0 | 1 |
| CC0-1.0 OR MIT-0 OR Apache-2.0 | 1 |
| ISC AND (Apache-2.0 OR ISC) | 1 |
| ISC AND (Apache-2.0 OR ISC) AND Apache-2.0 AND MIT AND BSD-3-Clause AND (Apache-2.0 OR ISC OR MIT) AND (Apache-2.0 OR ISC OR MIT-0) | 1 |
| MIT / Apache-2.0 | 1 |
| MIT OR Apache-2.0 OR LGPL-2.1-or-later | 1 |
| MPL-2.0 | 1 |
| Unlicense | 1 |
