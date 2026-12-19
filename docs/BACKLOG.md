# Backlog

Open items and unverified behaviour.

## Performance tests (on hold)

- Scrub with persistent decoder and keyframe seeks, 1080p and 4K, on macOS and Windows.
- Windows: 109 to 116 ms UI stall at frame 90; about 480 ms first-frame gap.
- 60 s zero-copy runs: 4K HEVC10 on Mac, 4K H.264 and HEVC10 on Windows.
- Mac 4K H.264; background jobs competing with playback on two cores; Windows IME.

## Player and audio

- `MessageKey::PlayerEnded` is never emitted.
- `SetHardwareDecode` applies at the next open.
- Output latency: only what cpal reports is compensated, not a Bluetooth device's own delay.

## Seek and stepping

- Step before the frame list is ready can be off by one; back steps re-decode from the keyframe every time.


## Multi-clip

- Audio decoders open about 0.9 s before a boundary; a corrupt payload after a valid demux shows only at play time.

- Gaps under 40 ms are butt-joined. A first clip without audio runs on the free clock.
- After undoing an add the stale two-clip implicit project stays until the next change.

## UI

- Drop handling does `is_dir` on the UI thread; a drop while Settings is open discards the reload flow.
- `ModalQueue` drops modals beyond 8 waiting plus the active one.

- Windows: an open native menu blocks the event loop (video freezes, `present()` blocks up to 2 s per frame, `--quit-after` fires late). Cause undiagnosed.
- Five or more timeline lanes show bars without text.

## GPU and Windows

- `hw_win` polls with `Wait` and no timeout under the ring mutex; `hw_mac` chroma plane wrong for odd dimensions; `set_shared_d3d11_device` returns one `Decode` error for every cause.
- A 4K RGBA texture (about 33 MB) is allocated per software frame, no pooling.

- GPU pass assumes limited range; full-range is rejected on the Windows hardware path.

## i18n

- All non-English catalogs are machine drafts, unreviewed by native speakers (pl and ja: inconsistent 0.25 and 0,25; mixed 動画, 映像, ビデオ).
- Status text rendered before a language switch stays in the old language; native menu and window title refresh unverified.
- `message_text` .po parser: `trim_end_matches` strips every trailing quote, `msgctxt` unparsed.

- `scripts/i18n.sh` has no Windows equivalent.

## Tests

- About 155 `sleep` calls in player tests make them timing dependent.
- Weak: boundary tests under load.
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
- A HEVC part copied from a CRA after a copied part in an export merge is not blocked (only H.264 is).
- Open-GOP merge joins: blocked (`MergeIncompatible`).
- Disk-full: untested.
- `check_path_len` and `check_file_size` are not called from name generation.
- NFS and ZFS detection gaps.
- `next_cut_location` can return the automatic duration end; v1 parity unverified.

Later:

- Single-stream re-encode, hardware boundary encoders.

## Tools

- Merge: MKV attachments and data streams not carried (warned). Silence fill: no HE-AAC, TrueHD, DTS, Vorbis; Copy cannot fill silence.
- Merge: A/V error up to half a packet per join. Clock restarts fail the job, not the preview.
- Merge: MKV source chapters lost (warned). HDR and URL inputs untested.
- Remux to TS: chapters, tags, titles and dispositions lost (warned). MP4 chapter text track skipped. TS with rotation unsupported.
- Tone mapping tested only with the own build. Dolby Vision warning untested.
- NVENC, QSV and Windows hardware encoders untested.
- Range subtitles look back 60 s only. bwdif runs before rotation.
- Windows: low priority does not reach encoder threads.
- Quality-mode estimates are approximate (`~`). Estimate falls below the fold in short windows.
- Tab does nothing in the Remux and Export dialogs: not reproduced headless (tests walk both), unchecked in a real window.
- Quit with a live queue: exercised on macOS only.

## Engine leftovers

- `open()` maps every failure to `MediaError::Open`.

## Not built

- Floating panels.
- Windows ARM.
- The app on Linux.
- Notarisation and signing.

## Parked

- Relicense to BSD-3: needs an LGPL-only FFmpeg build (no software x264/x265), Slint Royalty-Free licence with AboutSlint in the About dialog, and third-party notices in release binaries.
- Renderer setting: both choices resolve to the same backend per platform, so the row is hidden.
- Selected orange segment has a low-contrast red border in the red scheme.
- Native speaker review of the de, es, fr, it, ko, zh-Hans catalogs.
- Frame number next to the time (the clock event has no frame index).

## Unverified

Verified on one Windows machine (AMD integrated GPU, 150 percent scaling): clean start and shutdown, 1080p H.264, 4K H.264 and 4K HEVC 10-bit with correct colours and no dropped frames, clock tracks real time, Japanese and Polish glyphs, keyboard shortcuts.

- Windows: audible audio, D3D11VA on a second GPU, 125 percent scaling.
- Colour-scheme detection via `Palette.color-scheme` on both platforms.
- macOS native menu bar in a real window (shortcut glyphs, role placement, language switch); native file dialogs on both platforms.
- Real drag and drop on either platform.
- Audio device switching, Test button with a second device, Bluetooth latency.
- Japanese IME on Windows.
- Tab focus rings, dropdown keyboard handling, tooltip flip on macOS.
- macOS: About icon at small sizes, window size restore, dock icon.
- Windows taskbar icon.
- Software versus GPU colour agreement was checked numerically, not by eye.
- Update check against the real GitHub releases, on Windows (system `curl.exe`), and opening the download page.
