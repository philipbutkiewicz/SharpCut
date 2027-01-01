# Backlog

Open items and unverified behaviour.

## Performance tests (on hold)

- Scrub with persistent decoder and keyframe seeks, 1080p and 4K, on macOS and Windows.
- Windows: 109 to 116 ms UI stall at frame 90; about 480 ms first-frame gap.
- 60 s zero-copy runs: 4K HEVC10 on Mac, 4K H.264 and HEVC10 on Windows.
- Mac 4K H.264; background jobs competing with playback on two cores; Windows IME.

## Player and audio

- Output latency: only what cpal reports is compensated, not a Bluetooth device's own delay.
- Back steps: the cache holds about 15 frames at 4K and about 3 at 8K (512 MB bound), so a cold decode still comes about every 64 back steps at 1080p and every 15 at 4K. The depth is sized from the clip header, not the decoded picture size.
- Windows: after a seek into an open group the hardware decoder sometimes repeats the keyframe in place of the picture after it, and H.264 with intra refresh is damaged (measured on a Radeon 780M; D3D11VA reports neither). Other GPUs and scrubbing in field-coded MPEG-TS with open groups not measured.
- macOS: scrubbing decodes past the keyframe; stopping there, as on Linux, took a third of the time in a test (`delays_pictures`).
- Scrubbing shows only keyframes that decode within about 16 ms: a new seek drops the one before. 4K H.264 at 720 Mbit/s took about 35 ms on a Radeon 780M.
- Back steps on Windows hardware (pooled surfaces) keep 16 cached frames and miss every 16 steps; raising it needs a larger EXTRA_HW_FRAMES.

- A flip in the display matrix (mirrored files) is not shown: the player, thumbnails and `sample_pictures` only turn. Transcode, Rotate, Crop and Resize keep it, and the pictures of those dialogs mirror it.

## Multi-clip

- Audio decoders open about 0.9 s before a boundary; a corrupt payload after a valid demux shows only at play time.

- Gaps under 40 ms are butt-joined. A first clip without audio runs on the free clock.

## UI

- `ModalQueue` drops modals beyond 8 waiting plus the active one. Intended cap, kept: drops and file actions are refused while a dialog is open, so it is hardly reachable.

## URL cache

- URL cache: two copies of the program (the app and `--export`) share it, but not the list of open files. If one evicts a file the other has open, the other's last map can end up beside a new, partly filled file. By reading, not seen.

## GPU and Windows

- A 4K RGBA texture (about 33 MB) is allocated per software frame, no pooling.
- Windows: releasing the title bar within about 1 s of a paint stall can leave the picture still for about 4 s (Windows refuses frames). Audio continues.
- Windows: a container crop on a hardware frame (`gpu/hw_win.rs`) was written by reading and has never run on a real decoder. It compiles.
- Windows: the hardware crop for odd-sized video is unverified on a real decoder: the last chroma row of a picture inside a padded texture (for example 1080 in 1088) can blend about 25 percent from the padding row if the padding holds garbage (`gpu/yuv.rs`).

## Disposal (owner decision)

- A file whose volume check fails still goes to the trash if it can, and is deleted for good if that fails. Decided: keep it that way.

## Damaged sources

- Not noticed, so the source can be deleted after a job: MPEG-TS, MPEG-PS and fragmented MP4 without a stated length that are cut off; a hole in MPEG-PS or fragmented MP4; an FLV without sound that is cut off; pictures the decoder drops one by one while re-encoding. MP4 and MOV with overwritten stretches keep all their samples: a copy holds the same damage.

## i18n

- All non-English catalogs are machine drafts, unreviewed by native speakers.
- Native menu refresh on a language switch unverified.

- `scripts/i18n.sh` has no Windows equivalent.

## Tests

- About 78 `sleep` calls remain in `player_*.rs` tests (`player_audio.rs` has 30) and 57 in `session*.rs` tests. What is left is the poll interval inside deadline loops, negative windows (nothing more arrives), real-time pacing or rate measurement, and settles with nothing to observe.
- Weak: boundary tests under load.
- Windows: `download::nothing_is_listening_means_offline` (sharpcut-train) timed out; test changed to allow Windows' slow refusal, unverified on Windows until run there.
- `transcode::two_pass_hits_bitrate_within_10pct_and_removes_stats` fails only in full runs under load; not reproduced on the Mac.
- `export_splice::splice_interlaced_keeps_field_order` failed once on Linux and passed 18 times after; cause unknown.
- No UI test drives a real window on macOS or Windows.

## Export

Parked:

- HEVC exact cut: refused for Dolby Vision other than single-layer profile 8, compressed or back-referencing RPUs, HDR Vivid, spatial video, interlaced, 12-bit, non-IRAP keyframes. No real camera or phone clip tried (no iPhone 8.4, no HDR10+ phone); Windows and Apple player playback of the result unchecked.
- Dolby Vision profile 5 exact cut: not tried, refused.
- A back-referencing RPU between keyframes is only seen during the export, which then fails.
- Dolby Vision into MPEG-TS: libav writes no descriptor (stream copy too), so players see only the base layer. Dolby Vision from MPEG-TS sources untested.
- Dolby Vision, TS output, segment with no keyframe after its start: libav misses the RPU of the file's last frame (the end of sequence follows it).
- Dolby Vision, MP4 or MKV output later rewrapped to TS: the last re-encoded frame's RPU moves past the end of sequence.
- HEVC exact cut output is not readable by dovi_tool or hdr10plus_tool: their parser needs consecutive PPS ids, ours start at 15.
- Open-GOP merge joins: blocked (`MergeIncompatible`).
- NFS and ZFS: no real NFS or ZFS volume tried on macOS or Windows; only the classifier is unit tested.
- A normal export from 0 leaves out sound that lies wholly before the first picture (one 21 ms packet in an FFmpeg-made TS). Split Videos keeps it.
- MKV whose sound ends early: a normal export loses its last two sound packets.
- H.264 or HEVC TS whose parameter sets change under the same id: a normal export can show damaged pictures, and "After finishing" can then delete the source. VVC in TS the same (by reading).
- Batch Export lists a project of a newer version as unreadable.
- Outputs are not synced to disk before a source is deleted.
- Next and previous cut stop at explicit segment ends only. v1 stopped at the automatic duration end of an unfinished segment; v2 skips it. Decided: keep v2.

Later:

- Single-stream re-encode, hardware boundary encoders.
- Windows: a program started during the first pass of a two-pass export keeps the encoder's files open, and they stay in `%TEMP%\sharpcut-pass-*` until the next start.

## Autosave

- A quit or open before the first failed autosave is known (300 ms after an edit, up to 2 s while editing without a pause) does not ask. The edits are offered at the next start; they are lost only if the recovery copy cannot be written either. The app could flush and ask first.
- Restoring a recovery copy of a project without a file leaves a `.bak` in the data folder when an older implicit project was there.
- When autosave and recovery copy both fail for a second project in one run, only the autosave message shows.
- Open Folder on the same single video, after Save As from the question, opens it without the edits; they are in the chosen file.

## Split

- Open-GOP H.264 without recovery point messages cannot be split in MPEG-TS (only the first picture is flagged as a keyframe).
- Sound that starts late and runs to the end makes the job fail with a general reason.
- H.264 or HEVC in MPG or VOB always fails to split, with a poor reason.
- MPEG-1 with B-frames in MP4 or MOV plays one picture short per part.
- An MP4 misnamed `.ts` skips the header check.
- Recordings whose tracks change midway cannot be split (needs a header per part).
- Chapters are not carried into the parts (warned).
- A name too long for `_part<n>` shows Ready and then fails with the duplicate-names message.

## Tools

- Merge: MKV attachments and data streams not carried (warned). Silence fill: no HE-AAC, TrueHD, DTS, Vorbis; Copy cannot fill silence.
- Merge: A/V error up to half a packet per join. Clock restarts fail the job, not the preview.
- Merge: MKV source chapters lost (warned). HDR and URL inputs untested.
- Remux: pictures that an edit list hides (the start and end of an exact MP4 or MOV cut) show in other containers, without a warning. Merge refuses such files.
- Remux to TS: chapters, tags, titles and dispositions lost (warned). MP4 chapter text track skipped. A turned file is refused in TS, M2TS, MPG, AVI, FLV, WMV and OGV, which cannot keep the rotation; Export warns. A container's crop is lost (warned): the cut off edges show again. Also in FLV, WMV, MPG, AVI and OGV (warned).
- Tone mapping tested only with the own build. Dolby Vision warning untested.
- VideoToolbox HEVC files are 2 to 5 times the size of libx265 ones at quality 70 (H.264: 1.7 to 2.5 times libx264), measured on generated test clips only. Left as is; Media Foundation not measured.
- NVENC, QSV and Windows hardware encoders untested. NVENC on Linux: offered when the card and driver are found, untested.
- VAAPI tested on AMD only. Speed has no effect: drivers number their quality levels differently. Encoders an Intel GPU has only in low-power mode are not offered. With several GPUs the first one that has the encoder is used: tested with one GPU only.
- AV1 through VAAPI on AMD: some heights come out larger (1080 as 1082), cropped by the file. Players that ignore the crop show the extra rows.
- Range subtitles look back 60 s only. bwdif runs before rotation.
- Windows: low priority does not reach encoder threads.
- Quality-mode estimates are approximate (`~`); hardware encoders other than VideoToolbox are guesses.
- Cache folder: quitting while previews move from one chosen folder to another leaves the rest in the old one (from the default folder they go on at the next start). Linux: an unmounted mount point that can be written to passes for the drive.
- The estimate falls below the fold in short windows.
- Tab does nothing in the Remux and Export dialogs: not reproduced headless (tests walk both), unchecked in a real window.
- Quit with a live queue: exercised on macOS only.
- Linux: a real logout with unsaved changes has not been tried (the recovery copy is tested with a killed process).
- `--export` on the command line: Ctrl+C or SIGTERM leaves its part file (macOS and Linux).

## Not built

- Floating panels.
- Notarisation and signing.
- Model training on Windows ARM64 and Linux arm64.
- Previews of an open video: thumbnails and waveform are made side by side, so a hard disk jumps between the two. One after the other may be faster there, but one of them shows later; not measured.

## Packaged FFmpeg

SharpCut itself uses none of the parts named here, except hardware video and SVT-AV1.

- macOS: `prores_ks_vulkan` writes damaged video through MoltenVK, without an error. The H.264, HEVC, AV1 and FFV1 Vulkan encoders are refused there.
- `hflip_vulkan` is one pixel off, with a black column at the edge (seen on macOS; the fault is in FFmpeg's shader).
- macOS: with a home folder that cannot be written to, Fontconfig prints three messages and takes 3 s.
- macOS: MoltenVK has not been run on macOS 13.
- Windows: the frei0r filter looks for plugins in `C:\usr\lib\frei0r-1`, a folder any user can create, unless `FREI0R_PATH` is set (upstream).
- Windows ARM64: soxr, Xvid, davs2 and xavs2 have no fast code for it, libjxl and SVT-AV1 only part of theirs.
- Windows ARM64: NVIDIA decoding asks for `nvcuvid.dll`; NVIDIA's guide names `nvcuvida64.dll`.
- Linux: the certificate folders of Arch and openSUSE are set by reading only.
- Not run on any system: a real DVD or Blu-ray, ARIB captions, real LCEVC data, AviSynth and VapourSynth scripts.

## Parked

- Renderer setting: both choices resolve to the same backend per platform, so the row is hidden.
- Frame number next to the time (the clock event has no frame index).

## Unverified

Verified on one Windows machine (AMD integrated GPU, 150 percent scaling): clean start and shutdown, 1080p H.264, 4K H.264 and 4K HEVC 10-bit with correct colours and no dropped frames, clock tracks real time, Japanese and Polish glyphs, keyboard shortcuts.

- Windows: audible audio, D3D11VA on a second GPU, 125 percent scaling.
- Release workflow: never run on GitHub. Its Windows and arm64 steps have not run anywhere. Whether the build fits the 14 GB disk of the Windows ARM64 runner is not known.
- Audio device switching, Test button with a second device, Bluetooth latency.
- Linux audio: a real suspend, USB and Bluetooth devices, ALSA without a sound server.
- A sound output that goes away: unplugging on macOS and Windows (shared and exclusive), and on Linux hardware; tried with stand-ins and null sinks only.
- Sound that comes back with the next default after a failed open: tried with stand-ins only, on Linux with null sinks.
- macOS exclusive: when an open fails and the system moves the default only later, that counts as the user's change, so playback could reopen in rounds. Only a device can show it.
- A changed default output: macOS and Windows, shared and exclusive; tried with stand-ins only, the Windows listener only type-checked.
- Tab focus rings, dropdown keyboard handling, tooltip flip on macOS.
- macOS: About icon at small sizes, window size restore, dock icon.
- Windows taskbar icon.
- Windows ARM64: hardware decoding and encoding (Direct3D, Media Foundation, AMF, NVIDIA) and sound; tried in a virtual machine without a graphics card: tests, packages, playback and an export.
- Windows without a DX12 graphics card: video is scaled without smoothing, and Settings > Video > Filtering does nothing.
- Windows: where the software adapter is listed before a working card, the window is drawn in software (by reading).
- Windows: if the first hardware picture cannot be drawn although the importer was made, the picture stays black (by reading; no such PC known).
- Windows: installing the ARM64 package over the x64 one or the other way round. The other one's own files (`libomp.dll`, licences) stay until SharpCut is uninstalled.
- Windows: the installer removes no old licence folders, so after an update the Licenses window still lists a library that is no longer shipped.
- Linux: the AppImage and the 24.04 `.deb` have not been tried on a desktop; the AppImage ran on Fedora, Debian, Arch and openSUSE in containers only.
- Linux arm64: containers only; the window opens and shows a video on a software Vulkan driver. No desktop, GPU or sound tried.
- Linux: decoding on an NVIDIA card (NVDEC): no real card tried, only stand-in driver libraries. A suspend not tried at all; if the card is lost, later files are decoded in software until a restart (by reading).
- Linux: with `libcuda` but no `libnvcuvid` every file starts on the NVIDIA card and is opened again in software.
- Linux: a stream that changes to an odd size while it plays on an NVIDIA card gets an extra column or wrong colours in its last row (by reading). One that starts with it is decoded in software.
- Linux: hardware decoding through VAAPI with the packaged FFmpeg, which opens libva at run time, on a real GPU.
- Linux: hardware decoding and zero-copy video on Intel GPUs and after a suspend (seen on one AMD GPU, GNOME on Wayland); two GPUs; a Vulkan adapter that cannot present to the window (Slint panics there).
- macOS: back steps with many held IOSurfaces (4K HEVC 10-bit, Intel Macs, several players); the hardware history is bytes-bound only.
- Windows: app shutdown sometimes takes about 2 s (12 to 190 ms otherwise); not investigated.
- Windows: audio during a title-bar drag in playback, and whether the odd-size VP9 clip used the hardware decoder, were not confirmed.
- A file whose video starts after its audio (for example first frame at 0.009 s) puts In at 00:00:00.009 on the first frame, and the timeline cannot go earlier. Decided: leave it, and leave old project files as they are.
