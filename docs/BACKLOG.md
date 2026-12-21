# Backlog

Open items and unverified behaviour.

## Performance tests (on hold)

- Scrub with persistent decoder and keyframe seeks, 1080p and 4K, on macOS and Windows.
- Windows: 109 to 116 ms UI stall at frame 90; about 480 ms first-frame gap.
- 60 s zero-copy runs: 4K HEVC10 on Mac, 4K H.264 and HEVC10 on Windows.
- Mac 4K H.264; background jobs competing with playback on two cores; Windows IME.

## Player and audio

- Output latency: only what cpal reports is compensated, not a Bluetooth device's own delay.

## Seek and stepping

- A back step past the last 16 frames (fewer above 1080p) still decodes from the keyframe: about 0.2 s in software and 0.6 s in hardware deep in a 250-frame 1080p GOP.
- MPEG-TS at about 1 fps, or across a large timestamp gap, can still give the wrong previous frame before the frame list is ready.
- Before the frame list is ready `leaves_clip` uses the average frame period (`seek.rs`, `Pipeline::leaves_clip`), so on variable frame rate files a forward step a few frames before a clip end can skip frames.

## Multi-clip

- Audio decoders open about 0.9 s before a boundary; a corrupt payload after a valid demux shows only at play time.

- Gaps under 40 ms are butt-joined. A first clip without audio runs on the free clock.
- After undoing an add the stale two-clip implicit project stays until the next change.

## UI

- `ModalQueue` drops modals beyond 8 waiting plus the active one. Intended cap, kept: drops and file actions are refused while a dialog is open, so it is hardly reachable.

## GPU and Windows

- A 4K RGBA texture (about 33 MB) is allocated per software frame, no pooling.
- Windows: releasing the title bar within about 1 s of a paint stall can leave the picture still for about 4 s (Windows refuses frames). Audio continues.
- Windows: a paused first frame that the GPU refuses for 5 s is given up: the open ends with no picture until the next seek.
- Windows: odd-sized hardware video shows a 1 px padding edge (`gpu/hw_win.rs`, `gpu/yuv.rs`).
- A hardware decoder change applies only at the next open while the project has unsaved changes, files are still arriving, a server is being asked or a file is opening (`bind/settings.rs`).

## i18n

- All non-English catalogs are machine drafts, unreviewed by native speakers.
- A toast on screen during a language switch stays in the old language until it expires (10 s at most). Native menu refresh on a switch unverified.

- `scripts/i18n.sh` has no Windows equivalent.

## Tests

- About 155 `sleep` calls in player tests make them timing dependent.
- Weak: boundary tests under load.
- Windows (one machine): `download::nothing_is_listening_means_offline` (sharpcut-train) fails with a timeout.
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

## Not built

- Floating panels.
- Windows ARM.
- The app on Linux.
- Notarisation and signing.

## Parked

- Renderer setting: both choices resolve to the same backend per platform, so the row is hidden.
- Frame number next to the time (the clock event has no frame index).

## Unverified

Verified on one Windows machine (AMD integrated GPU, 150 percent scaling): clean start and shutdown, 1080p H.264, 4K H.264 and 4K HEVC 10-bit with correct colours and no dropped frames, clock tracks real time, Japanese and Polish glyphs, keyboard shortcuts.

- Windows: audible audio, D3D11VA on a second GPU, 125 percent scaling.
- Audio device switching, Test button with a second device, Bluetooth latency.
- Tab focus rings, dropdown keyboard handling, tooltip flip on macOS.
- macOS: About icon at small sizes, window size restore, dock icon.
- Windows taskbar icon.
