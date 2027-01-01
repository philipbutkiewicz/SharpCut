# 2.1.1

SharpCut can now split long videos into parts without re-encoding: many files at once, or one video as segments on the timeline.

## New

- Tools > Split Videos: cuts the videos of a list or folder into parts of a chosen length (60 minutes by default) at keyframes, named `name_part0`, `name_part1` and so on. Existing files are not overwritten
- Segments > Split Every: replaces the segments of the video under the playhead with segments of a chosen length, to adjust and export
- SharpCut says when a project was made with a newer version, also when you open its video, and leaves that project as it is
- Settings > General > Cache folder: keeps the cache on another drive. Previews move there; while the drive is not connected, SharpCut uses the default folder

## Better

- Previews can use all of the cache size limit; before, 90 % of it was kept for videos opened by URL. Settings says that the limit is a share of the disk, and when free space holds it down
- Estimated sizes in quality mode fit the chosen encoder and the source; HEVC and AV1 were shown several times too large
- Thumbnails and waveforms jump around the file far less, which is faster on hard disks, above all for MP4 and MOV; Pre-cache Media Previews reads from start to end

## Fixed

- Touching segments no longer repeat or lose picture and sound in a keyframe export, unless one lies between two keyframes
- Batch Export remembers "After finishing" when the Jobs panel is closed
- When a project cannot be saved automatically, SharpCut asks before you quit or open something else

## Good to know

- Split Videos and Split Every work on local files, not URLs
- Split Videos skips files with more than one video track
- Split Videos does not carry chapters into the parts, and says so
- A video counts as already split when any of its parts exists, for example after a crash: delete the parts to split it again
- A short remainder stays in the last part
- A video that would give only one part is skipped (under 90 minutes with 60-minute parts)
- A file whose timestamps jump back has to go through Remux first
- A file with no keyframe to split at, or whose tracks change midway, cannot be split: SharpCut says why and keeps it

## Installing

The builds are not signed, so macOS and Windows warn before opening them.

- macOS 13.4 or later, Apple Silicon: drag SharpCut to Applications. On first start open System Settings > Privacy & Security and click Open Anyway.
- Windows 10 22H2 or later on x64, Windows 11 on ARM: click More info, then Run anyway. Take the `arm64` file for a computer with an ARM processor, else the `x64` one.
- Ubuntu: `sudo apt install ./sharpcut_2.1.1.ubuntu24.04_amd64.deb`, with the file for your release (24.04 or 26.04) and processor (amd64 or arm64). Other distributions: make the AppImage executable and start it.

# 2.1.0

SharpCut now runs on Linux and on Windows on ARM, and has three new tools for changing the picture: Rotate, Crop and Resize.

## New

- Linux: AppImage and `.deb` packages for Ubuntu 24.04 and 26.04, x64 and ARM, with hardware decoding and encoding where the graphics driver offers it
- Windows on ARM: installer and `.zip`
- Tools > Transformation: Rotate, Crop and Resize. Rotating and cropping work without re-encoding where the file allows it, and the dialog says which files have to be re-encoded
- Tools > Other > Pre-cache Media Previews makes thumbnails and waveforms for a whole folder
- Recovery copy: with project autosave off, unsaved changes survive a crash or a logout and are offered at the next start
- Export from the command line with `--export`
- Object detection runs on the graphics card on Linux (x64)

## Better

- 4K video plays much more smoothly when the graphics card cannot decode it, and the picture stays with the sound on slow computers
- Stepping backwards is much faster
- A source that is damaged or cut short is named after an export and kept, also with "delete sources" (not every kind of damage is noticed)
- Re-encoding a 3D (spatial) video or one with transparency says so when the second view or the transparency will be lost
- Playback follows the system's default sound output when it changes or is unplugged, also after one that could not be used
- Opening a file shows a progress window at once, and errors say what went wrong
- The window fits smaller screens
- The FFmpeg in the packages has the same wide set of formats and filters on every system
- Hardware HEVC export on AMD, Intel and NVIDIA aims for smaller files at the same quality setting

## Fixed

- HEVC export in software works on computers with 19 or more processor threads
- Capture Frame takes the right picture near the start of MPEG-TS files
- Windows: video keeps playing while a menu is open or the window is moved
- Windows: SharpCut now opens on a computer without a working graphics driver for video, and decodes in software
- PCM sound in MKV and AVI files is no longer silent
- Waveforms and sound of MP3, Opus and AC-3 are in the right place
- H.264 recordings with open GOPs no longer show damaged pictures after a jump. On Windows a picture can still repeat once
- Temporary files a two-pass export left behind are removed at the next start
- Interlaced video that is marked as turned no longer comes out damaged when re-encoded
- Full-range video has the right colours on the graphics card
- A login prompt for an address stays when the hardware decoding setting changes

## Good to know

- When source files are deleted after an export, a file the trash refuses is now deleted permanently. The question says so
- A crop stored in a MOV, MP4 or MKV file is now respected. An export preset that cut the same edges by hand now cuts into the picture
- Edges hidden by a crop without re-encoding stay in the file and can be recovered. Re-encode to remove them
- Interlaced video that is marked as turned needs Deinterlace to be re-encoded
- Windows: H.264 recordings with intra refresh can still show damaged pictures after a jump. Turning off hardware decoding in the settings avoids it
- On x64 computers, SharpCut needs a processor with AVX2
- Training a model is not available on Windows on ARM and Linux on ARM
- Linux: decoding and encoding on NVIDIA cards has not been tried on a real card, and the ARM packages not on a real computer
- Windows on ARM: tried in a virtual machine only, so hardware decoding and encoding have not been tried

## Installing

The builds are not signed, so macOS and Windows warn before opening them.

- macOS 13.4 or later, Apple Silicon: drag SharpCut to Applications. On first start open System Settings > Privacy & Security and click Open Anyway.
- Windows 10 22H2 or later on x64, Windows 11 on ARM: click More info, then Run anyway. Take the `arm64` file for a computer with an ARM processor, else the `x64` one.
- Ubuntu: `sudo apt install ./sharpcut_2.1.0.ubuntu24.04_amd64.deb`, with the file for your release (24.04 or 26.04) and processor (amd64 or arm64). Other distributions: make the AppImage executable and start it.

# 2.0.0

SharpCut 2 is a new application, rewritten from scratch in Rust for macOS and Windows. It cuts video without re-encoding, though in this new version re-encoding is also added as an option, along with a general purpose transcode tool.

While currently only builds for macOS (arm64) and Windows (x86_64) are available, in later updates builds for Linux (x86_64/arm64) and Windows (arm64) will be made available.

## Highlights

- Frame-accurate seeking and stepping, keyframe or exact cuts
- Export segments as separate files or one merged file, with optional chapters and re-encode
- Multi-file timeline with thumbnails and waveform
- Projects saved next to the video, with import of v1 and LosslessCut projects
- Merge, remux, transcode, batch export and chapter export
- Detection of blank, frozen, silent and low-motion ranges
- Object detection with downloadable or your own ONNX models, and training your own YOLOX model
- Remappable shortcuts, dark and light appearance, nine interface languages (the non-English ones are machine drafts)

## Coming from v1

- Most keyboard shortcuts are different.
- Plugins are gone, their tools are built in. The media helper has not been carried over.
- v1 settings are not imported.
- Open URL supports HTTP, HTTPS and FTP only.

v1 stays available as [1.4.11](https://github.com/philipbutkiewicz/SharpCut/releases/tag/v1.4.11), source in the `legacy_v1` branch.

## Requirements

- macOS 13.4 or later, Apple Silicon. Training a model needs macOS 14... With that being said, if you're on Apple Sillicon and you're not at least on macOS 15 you're doing something wrong.
- Windows 10 22H2 or later, x64.

## Installing

The builds are not signed, so both systems warn before opening them.

- macOS: drag SharpCut to Applications. On first start open System Settings > Privacy & Security and click Open Anyway.
- Windows: click More info, then Run anyway.
