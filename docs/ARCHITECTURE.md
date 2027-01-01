# Architecture

## Crates

| Crate | Role |
| --- | --- |
| `sharpcut-media` | FFmpeg wrapper: probe, demux, keyframe index, video decode (software and hardware), audio decode, tempo filter, rational timestamps, export cut, copy, mux, boundary re-encode, remux, lossless join, `transcode` (decode, filter, encode, mux) and URL holds. No UI. Threads only for URL reads and holds (`remote`). |
| `sharpcut-previews` | `.scpreview` thumbnail and `.scwave` peak files (layout in `scwave.rs`), cache folder with LRU eviction. |
| `sharpcut-net` | The one HTTP client setup (`ureq` on `ring`, system certificate verification, `SharpCut/<version>` User-Agent, redirect limit, connect and answer timeouts). Media, ml and train build their agents from it. |
| `sharpcut-ml` | Object detection: model spec ([MODELS.md](MODELS.md)), installed models, ONNX Runtime session, model downloads. |
| `sharpcut-train` | Training datasets (COCO), the private Python environment, the YOLOX sidecar (`python/train.py`) and its model export. No FFmpeg, no UI. |
| `sharpcut-engine` | Player, audio output, clock, segment editor with undo, project model and storage, settings, v1 importer, export planner and writer, job queue, tools, file name rules, message keys. |
| `sharpcut-testmedia` | Dev-only: fixture generator and golden verifier. |
| `sharpcut-app` | Slint app: window, GPU presenter, UI bindings, design system, translations. |

```mermaid
graph TD
    app[sharpcut-app] --> engine[sharpcut-engine]
    app --> media[sharpcut-media]
    engine --> media
    engine --> previews[sharpcut-previews]
    engine --> ml[sharpcut-ml]
    ml --> ort[(ONNX Runtime)]
    app --> train[sharpcut-train]
    media --> net[sharpcut-net]
    ml --> net
    train --> net
    train --> python[(Python sidecar)]
    media --> ffmpeg[(FFmpeg 8)]
    app --> slint[(Slint, wgpu)]
    engine --> cpal[(cpal)]
    engine --> pulse[(PipeWire, PulseAudio)]
```

## Time

Times are exact rationals `Timestamp { pts, time_base }`; no floating point seconds in the model or project file. `TIMELINE_BASE` is 1/1,000,000. Clips keep their own time bases. A clip's timeline offset is the sum of the previous clip durations, each rounded to microseconds (`next_clip_offset`). Segments are clip-local; seeks, clock and ruler use timeline time.

## Player (`sharpcut-engine::player`)

Commands in via `Player::send(Command)`, `Event`s out: `OpenStarted`, `Opened(Vec<ClipSpan>)`, `PlaylistChanged`, `KeyframesReady`, `FrameIndexReady`, `Clock`, `Notice`, `Error`, `Ended`.

Threads per opened file set: control, demux (routes packets), video (decode and present), audio worker (decode, resample, time-stretch into the device ring), event delivery (so a slow callback cannot stall decoding), and a background scan building the frame index. Queues: video 64 packets, audio 128 packets, audio ring 64 items.

- **Seek generation.** A shared `Gate` (mutex and condvar) holds `seek_gen`, `epoch`, the pending request and the goal. A seek bumps the generation and clears both queues before publishing. Every stage tags work with the generation and drops older work. Threads poll the gate with bounded waits.
- **One setup at a time.** `training/env.lock` carries a system file lock, which the system releases when the app dies. Set up, reinstall and uninstall hold it exclusively (`Env::lock`), a training run shared until Python has ended (`Env::lock_shared`): several copies of the app can train at once, and none while another sets up. A refused copy says whether another one sets up or trains. Where the file cannot be created or locked (full disk, share without locks) both go on without a lock. The file is beside the environment folder and is never deleted: a lock file removed by an uninstall could be locked twice.
- **Downloads (training setup).** `sharpcut-train::download` runs the request and body reads on a worker thread and polls a channel every 200 ms: Cancel is seen within a poll, and no bytes for 20 s is a timeout (the stuck thread is abandoned and ends with its connection). Data goes to `<name>.part`; a stall or broken connection retries twice with `Range`, a cancel or exhausted retries keep the part for the next call, and the file gets its name by rename only after the SHA-256 matches. A bad checksum after a resume restarts clean once.
- **Audio is the master clock.** `PlaybackClock` is advanced by the audio callback under an epoch (generation of the last seek or pause), so a callback in flight during a seek cannot move it. After a change of speed or audio track new sound goes on from the last sound the device was given, which with a long latency is far ahead of the clock. The clock counts what the device still holds at the speeds it was made at. With no audio device the clock falls back to `ClockMode::System` and emits a notice.
- **Lost output.** The device callback or listener that notices it only sends the control thread a message. With the system default selected the output is reopened and playback goes on, without a notice. A chosen output, a failed reopen, or an output that never asked for sound is announced and the clock falls back. With the system default selected, each of the last two goes on listening: the next default is tried without another notice, until the file is closed, the output suspended or one opened. The listener belongs to the failed open (`audio::Failed`), lives on the backend's thread and only sends the message.
- **Changed default output.** With the system default selected, playback moves to the new one, also when the old device stays; a chosen output never moves. cpal and WASAPI keep a stream on the endpoint it opened, so `audio/coreaudio.rs` (property listener, mixer and exclusive) and `audio/wasapi.rs` (`IMMNotificationClient`) report the change; Linux needs neither while a stream plays. Each report makes the control thread reopen, and late ones are ignored. On macOS hogging the default makes the system move it: that first move is not followed, and releasing a device that was following the default restores it only if nobody changed it since. A parked default that disappears is not such a change. A change reported before a hogging output has asked for sound may be that hog's doing, so it is followed once and not again from the output opened for it. A failed open is announced only after the changes reported during it have been tried. A chosen exclusive device that was the default gets the default back on release, also over a change made meanwhile. cpal reports no loss of a default device either, so the same macOS listener watches that.
- **Exclusive mode.** Off by default: cpal plays through the system mixer. On, a `HwDriver` (`audio/coreaudio.rs`: hog mode, physical format, IOProc; `audio/wasapi.rs`: event-driven exclusive) takes the device, and any refusal falls back to the mixer with a notice. macOS keeps a changed format after a crash, so `audio-restore.json` in the config folder records it until it is restored.
- **Linux output.** `audio/pulse.rs` speaks the PulseAudio protocol to PipeWire or PulseAudio; without either, cpal plays to the ALSA default device. The server moves a stream on the default sink by itself, and it is followed; a chosen device that disappears is a loss, although the server moves the stream. The server's dummy sink (`auto_null`) is no default output. Without a stream, `Subscription` asks the server to tell of changes, over a connection of its own; without a server nothing tells, so a failed ALSA default stays silent. No exclusive mode, so its settings are hidden.
- **Hold clock.** After a seek the clock stays at the target until the first frame of that generation is shown, then `settle` moves it onto that frame. Only then does the frame count as answered, both under the seek lock, so a step cannot come in between. Scrub seeks hold the clock and are silent; the final exact seek of a scrub is mandatory to restore audio.
- **Seek goals.** `Exact`: first frame at or after the target. `Scrub`: first frame decoded after the keyframe at or before the target. `Before`: last frame before the target (stepping back without a frame index).
- **Late playback.** A due frame is decoded but not converted to a picture (conversion costs the most in software) until the next one is seen: if that one is not due yet, the held one is converted and shown after all, else it is passed over, except ten a second, so the video keeps moving. At 100 ms behind (by the average frame rate) the decoder also leaves out unreferenced frames (H.264, HEVC without temporal layers, MPEG-2; not interlaced) until on time again, unless that leaves under ten a second. The last frame the decoder puts out is always made; an unreferenced final frame may have been left out before. Only while playing: seek goals, steps, scrubs and pictures while paused are decoded in full. A pause keeps the held frame unless the next one is due too: it goes up if the clock is on it, else it waits for playback to go on. A held or left-out frame empties the back-step history and ends the run a forward step may decode on. Video under 10 fps shows every frame.
- **Software pictures.** The video thread has swscale convert each frame to RGBA on half of the cores, at most 8, from 640x360 up; the rest is for the decoder and the sound. The threads belong to the converter and stay from frame to frame. Pictures are the same as on one thread.
- **Gapless multi-clip.** Demux opens the next clip's demuxer and video decoder within 1.5 s of the boundary (scaled by speed); audio decoders on the clip's first packet. Gaps under 40 ms are butt-joined. `SetPlaylist` may append clips or remove from the end during playback; anything else fails with `PlayerBadPlaylist`.

## Session (`sharpcut-engine::session`)

The only object the UI talks to. One controller thread; the UI sends `UiCommand`s and receives `SessionEvent`s through the callback in `SessionDeps` (runs on the controller thread, must not block); workers post back to the controller and never call it. Player events share the channel, so commands and player events are handled in order.

- **Editing:** `Loaded` project with an `Editor` (segments, undo and redo, frame-snapped edits) and the player's `ClipSpan`s. Prev and next cut go through `Editor::resolve` first, so repeated moves advance monotonically at fractional frame rates.
- **Autosave:** 300 ms after the last edit, at most 2 s after the first unsaved edit (`DEBOUNCE`, `MAX_DELAY`). Atomic write (temp file, sync, rename). Close and shutdown flush. Nothing is written before the first change (segments, markers, clips, names, order); view and audio track are saved only with a changed project. A failure is told once per opened project and retried every 2 s. Until a write works the project counts as unsaved, as with autosave off (`Unsaved`), so the window asks before a quit or a replacement. Save there tries the file again; an implicit project that still cannot be written gets Save As (`SaveAsNeeded`, `SaveAsThen`).
- **Recovery copy:** with autosave off, unsaved changes of a saved project, and after a failed autosave those of any project, go to `<data>/recovery/` on the same debounce (`recovery.rs`). A copy that cannot be written is retried every 2 s and reported once, until one has been written again. Removed once saved, discarded through the question, or undone to the saved state. The next start offers copies whose lock file nobody holds, so also after a crash, a kill or a logout; files there that nobody holds and that are no copy are removed. A restored project replaces its file without a `.bak` only while the file still hashes to the copy's `base`. A Discard before a replacement (`DiscardThen`) takes effect only when the project is dropped. Only the window asks for this (`CheckRecovery`); command line runs neither write nor offer.
- **Segment navigation:** `GoToSegmentStart` and `GoToSegmentEnd` pick the start or end of the segment under the playhead, or of the neighbouring one when already on it (`Editor::segment_boundary`), select it and seek. No target: no-op.
- **OpenStarted counting:** player events carry no open id. Each `Open` yields exactly one `OpenStarted`, queued behind all events of the previous open. While opens sent differ from `OpenStarted` seen, other events belong to an older open and are dropped.
- **Clip scan worker:** `AddMedia` probes on the controller, then scans packets for the frame index on a worker thread, one job at a time. Jobs carry a token; Close, OpenMedia, OpenProject and reload bump it, clear the queue and stop the running scan, and results with an older token are ignored. Undo, redo and edits work while a scan is pending. If the player refuses a playlist change after the editor changed, the Session reloads the project from its clip list.
- **Open Folder:** `folder::list_videos` (no subfolders or hidden files, natural order). The first video opens alone; the scan worker appends the rest in chunks once the editor exists, outside undo history. A saved project made of the folder's videos (sidecar, else implicit) opens its clips at once; videos it lacks are appended after them.
- **Settings and recents:** `Settings` (RON, atomic write; keys in [OPERATIONS.md](OPERATIONS.md)) and `ProjectStore` (implicit projects, `recents.ron`). An unreadable implicit project is set aside as `.bad` before the first autosave.

## Detection (`sharpcut-engine::detect`)

Detection is a `JobKind::Detect` job in the queue (`detect::job`). `sharpcut-media::sample_pictures` decodes one clip and hands out one upright picture per interval, `sharpcut-ml` turns it into boxes, and hits are merged into `Marker`s (`markers.rs`, clip-local seconds). The app keeps results per file in memory and draws the boxes of the sample under the playhead.

"Automatic" runs on CoreML, DirectML or, on Linux x64, WebGPU (Dawn on Vulkan), else on the CPU; a model whose session cannot be made or first run on the GPU is loaded on the CPU instead. A GPU that fails later, during a run, fails the detection. `libwebgpu_dawn.so` is loaded at run time (`sharpcut-ml/src/dawn.rs`), so the app starts without it, and WebGPU is used only if the adapter Dawn picks is not a software driver.

## Previews (`sharpcut-engine::previews`)

`PreviewService` is separate from the Session: the app feeds it from Session events (`bind/previews.rs`) and polls `revision()` to redraw. No call blocks; cancelling never joins.

- URLs get none: reading them would download.
- Thumbnails run on one low priority thread (key frame seeks, one decode thread); they make 48 pictures across each file first, then the visible part, then the rest, each in order of time. Pre-caching (`precache`) skips the 48 and goes from start to end.
- Waveform: 10 s blocks, visible part first, then on to the end, then from the start. One thread reads (several would make a hard disk jump) and hands packets to up to 8 decoder threads (cores minus 2), at normal priority while idle. While playing: low priority, paced.
- They wait 300 ms after a seek, pause briefly per unit while playing, and stop while the player indexes or an export runs.
- A file without a seek index is read once, front to back, only while paused and after 2 s without seeks.
- Cache: `<OS cache>/SharpCut/previews`, `<key>.scpreview` and `<key>-a<track>.scwave`, key over path, size and mtime. Limit: `cache_limit_percent`, one limit with the URL cache (`share_limit`). Another `cache_folder` (`cache::use_folder`): previews move on a thread, newest first; URL data is removed.

## Remote media (`sharpcut-media::remote`)

A URL is a path: `probe::open` hands `http`, `https` and `ftp` paths to a custom AVIO over `Source`, a sparse file plus block map (256 KiB blocks). Every FFmpeg open in the app goes through it, so player, frame scan and export share the cache. Other schemes are refused there, in the dialog and on project load; `io_open` is refused so remote playlists cannot reach files or hosts.

- `remote::open` is the only call that starts talking to a server; the Session runs it on a worker (`session/remote_open.rs`) and then runs the command that needed it.
- Missing blocks are fetched in runs (512 KiB, doubling to 8 MiB while sequential) with read-ahead. No range support (or no `REST`): one in-order download.
- The Session thread reads with `set_nonblocking`: an edit whose frame times are not cached is run after a worker fetched them.
- Reads stop on `with_cancel` (scan, export), `release` (project closed) or after 20 s without bytes.
- **Download first** (`remote/download.rs`, `engine/download.rs`): a `JobKind::Download` job fetches an http(s) file whole into `downloads/` (`.part`, renamed when the size matches; resumes with the same ETag or `Last-Modified` and size), then the session runs the open that waited. The project keeps the URL. While a finished copy is registered (`attach`, after a check that size and validators still match; a server that cannot be asked keeps it), `probe::open`, exports, tools and `fetch_all` read the copy and never the network. A changed file deletes the copy.
- Identity: size and `Last-Modified` (else a hash of the `ETag`; FTP: `MDTM`). The cache is reused only when size and validator still match.
- Logins and queries stay in memory. Project files hold the URL without them; after a restart the address is asked for again.
- A URL from a project file cannot reach loopback or link-local addresses (redirects and DNS included) until the user enters it. LAN addresses are allowed.

## Project model

- Project = **clips** (`MediaRef`: id, path, size, mtime, duration) + **segments** (`SegmentData`: clip id, clip-local start, end, name, colour). Segments never cross a clip. End is `At(time)`, `Open` (blocks export) or `ToMediaEnd`. Segment list order is export order. One project-wide audio track. Format: [PROJECT_FORMAT.md](PROJECT_FORMAT.md).
- **Implicit projects:** opening media with no sidecar uses `implicit/<key>.sharpcut` in the data directory. Key is a hand-rolled FNV-1a hash over the ordered media identities (canonical path, size, mtime), so it never changes. Changed files are reported as stale.
- **Sidecar:** with `Settings.autosave_project` on, the first segment of an implicit project moves it to `<stem>.sharpcut` next to the first clip (`<stem>-2`, `-3` if taken), which becomes the autosave target. One attempt per project: a read-only directory keeps the implicit store and shows one notice once the project is written there. Opening media prefers the first matching sidecar (same clips in order) over the implicit file.
- **Explicit projects:** Save As writes a `.sharpcut` elsewhere and it becomes the autosave target. Opening one checks each clip and goes to a relink state if media is missing or changed.
- **Import** of v1 and LosslessCut `.json` and `.llc`: BOM stripped, `cutSegments` and `mediaFileName` required. Seconds snap to the nearest frame (ties to the earlier). Missing end becomes the media end; end at or before start stays open; end past duration is clamped; start at or past duration is dropped. Colour from the file or a seeded generator. Dropped, clamped and missing-media notices are shown. The new `.sharpcut` is written at the first change or Save; recents list the imported file until then.
- **LosslessCut file beside a video:** a video with no `.sharpcut` takes the segments of `<stem>-proj.llc` or `<stem>.llc` when `mediaFileName` matches it. Applies to opened, folder and added videos. The `.llc` is only read, and nothing is saved until an edit. Once converted (`<stem>-proj.sharpcut` beside the video), that file is the video's project and the `.llc` is not read again.

## UI (`sharpcut-app`)

- **Startup** (`main.rs`): select the GPU backend (before any media opens on Windows), create the window, start `AppHandle` (wraps `Session`), bind the UI, run the loop. Shutdown flushes autosave.
- **Update check** (`sharpcut-engine::update`, `bind/update.rs`): the system `curl` (`-q`, User-Agent `SharpCut`) reads the GitHub releases list; only 2.x and later releases above the running version count. Nothing is downloaded or installed. `--quit-after` runs skip the check at start. Help > Licenses lists the texts compiled into the binary (SharpCut, FFmpeg, ONNX Runtime, Slint, icons) and, in a package, every folder in its `licenses` folder; a text is read when it is chosen.
- **State:** `AppState` (`ui/state.slint`) is the main Slint global for UI state and callbacks; each dialog has its own state global (`BatchState`, `JobsState`, `MergeState` and so on). `bind/*.rs` write properties from `SessionEvent`s (`bind::on_event`) and turn callbacks into `UiCommand`s (`bind::bind_all`), one module per area. `events.rs` keeps only the newest `Clock` per UI turn.
- **Timeline lanes:** overlapping segments are packed greedily (`pack_lanes`, `timeline_model.rs`). One lane draws full blocks, two or more compact blocks, five or more bars without text. Unnamed segments show "Segment N"; the stored name stays empty.
- **Modal and focus:** `AppState.modal-open` is derived from all dialogs. While true, shortcuts and menu actions do nothing; when it clears, the main key scope regains focus. `ModalQueue` shows one prompt at a time.
- **Quit from outside:** macOS asks the app at a logout (`mac_open.rs`), with its questions. On Linux SIGTERM, SIGHUP and SIGINT end the event loop (`signals.rs`): no question, then the normal shutdown.
- **Translations:** engine messages are `MessageKey`s with English msgids, looked up in embedded `.po` catalogs at runtime (`message_text.rs`). Slint `@tr` strings use catalogs bundled at build time (`build.rs`), switched with `slint::select_bundled_translation`. Language resolution (`language.rs`), first match wins, unsupported values fall through: `language` setting, `SHARPCUT_LANG`, OS locale list (`sys-locale`), `LC_ALL`, `LC_MESSAGES`, `LANG`, English. Recomputed on every settings change.

## Export (`sharpcut-media::export`, `sharpcut-engine::export`)

Pipeline: `ExportService::prepare` (scan packet indexes on workers) → `planner::plan` (pure: `ExportRequest` → `ExportPlan`) → `start` → queued as a `JobKind::Export` `Work` → `MediaExecutor::run` → `ExportDone`.

| Module | Role |
| --- | --- |
| `types` | `ExportRequest`, `ExportPlan`, `OutputPlan`, `PartPlan`, `Blocker`, `ConsentItem`. |
| `planner` | Blockers, consent needs, collisions, space and path checks, chapters. No I/O writes. |
| `same_source` | `ExportRequest.same_as_source`: the first clip's container (extension, else probed format), or the nearest one (`fallbacks`) that holds every kept stream; the plan warns `ExportContainerChanged`. Also used by Merge and Batch. |
| `names` | Template expansion, reserved names, collision suffixes. |
| `location` | Destination resolution, free space (estimate + 2 % + margin), path length, file size limits. |
| `run` | Writes outputs. The plan is authoritative: nothing is decided here. |
| `outputs` | `OutputSet`: part files, commit, discard. |
| `service` | Session side: submits to the job queue, cancel, close. |

- **Cut methods** (`VideoMethod`): `Copy`, `KeyframeSnap`, `EditList` (MP4/MOV, lead-in hidden), `BoundaryReencode` (H.264 to libx264, HEVC to libx265 under unused parameter set ids, `splice.rs`, `hevc.rs`). Exact cut in MKV uses `BoundaryReencode`, with consent (`ExportRequest.consent`); `UseKeyframe` falls back to keyframe cut and is reported.
- **Merge:** a copied part that starts on a non-IDR keyframe cannot join another part: blocked (`MergeIncompatible`).
- **Touching segments** (keyframe cut without re-encoding, any snap, separate or merged): where one segment of a clip ends exactly where another starts, the first ends at the keyframe the second starts at (`planner::share_keyframes`), and a sound packet goes to the part its start lies in. If that would leave the first without picture, the pair is cut as if apart. Segments that do not touch, overlapping ones and exact cuts are unaffected.
- **Job runner** (`job.rs`): one job at a time (`JobBusy`), run by the job queue. Progress throttled to 100 ms, phase changes sent at once. Cancel is checked between parts. A panic yields `Job::failed()`.
- **Part files:** `sc-<8 hex>.part` next to the final file, created exclusively, renamed on success (`RENAME_EXCL` on macOS, `MoveFileExW` on Windows, `renameat2` with `RENAME_NOREPLACE` on Linux, check-then-rename where the file system has none of these). Failed, cancelled or dropped outputs remove their part. Close or cancel leaves none.
- **Protected names:** every project media path, clip path and the project file. The planner rejects them as output names; `run` refuses to write or rename onto them.
- **Collisions:** `on_exists = auto_number` writes `name (n).ext`; `overwrite` replaces. A file created after planning is handled the same way at commit.
- **Disk full** stops the remaining outputs. Other failures fail that output; in merge mode the whole export reports the error.

## Job queue (`sharpcut-engine::jobs`)

- One FIFO queue for Export, Remux, Merge, Transcode, Split, Detect and Download (`JobKind`). One job at a time, on a thread at lowered priority.
- A job is a `Work`: `run(ctx, protected)`, optional `software_retry`.
- Stages: `Waiting`, `Downloading`, `Analyzing`, `Copying`, `Encoding`, `Finalizing`.
- Listed inputs stay protected while the job is pending: no output may overwrite them.
- Not persisted: quit with jobs running asks to cancel them.
- Cancel and failure leave no part files. Failed hardware encodes offer Retry with Software.

## Sources after a job (`sharpcut-engine::disposal`)

A `JobSpec` may carry `After` (mode and the sources it consumes). `Queue::push_run` groups the jobs one dialog starts; `take_ended_runs` hands over a run once none of its jobs is pending, with one `Outcome` each (sources, outputs, clean or not, a source damaged or not). `assess` (pure, no UI) turns outcomes and a `World` (open files, inputs of pending jobs, session outputs) into candidates and kept files with a `Keep` reason. `write_list` writes the delete list; `remove` rechecks every candidate and moves it to the trash through a `Trasher` (`SystemTrash` uses the `trash` crate; macOS goes through NSFileManager, not Finder); a file whose volume has no trash, or that the trash refuses, is deleted for good. The Session assesses on a worker, emits `DisposalEvent`s and waits for `DisposalCommand::Answer` before touching anything.

**Damaged sources** (`sharpcut-media`, `extent.rs`): libav reads a cut off or holed file to a clean end. Every read is compared with what the file promises: the sample index of MP4 and MOV, the stated length of the others (1 s of tolerance), and pictures missing where bytes were skipped. The job then warns `SOURCE_SHORT` and its sources are kept. Export judges only the parts it took. Not judged: files that state no length (MPEG-TS, MPEG-PS, live recordings), see BACKLOG.

## Tools (`sharpcut-engine::tools`)

- Tools menu: Merge, Remux, Transcode, Transformation (Rotate, Crop, Resize), Batch Export, Split Videos; Export Chapters (YouTube, CSV), Detect; Machine Learning (Detect Objects, Models, Train Model); Jobs.
- Planners (`plan`) return a preview and boxed jobs. Probing and planning run on workers (`ToolMsg`), never on the controller thread.
- Inputs: headers only, no full scan when a file is added.
- URLs: a whole-file tool downloads the file into the URL cache first (`Downloading`).
- Presets: `presets.ron` in the config folder ([OPERATIONS.md](OPERATIONS.md)).
- Estimates: quality mode `~`, by encoder and bits per pixel of the source, never blocks; bitrate mode blocks on size and free space.
- Chapters: source timeline only for one clip with ascending starts; otherwise merged, and the dialog says which.

## Batch export (`sharpcut-engine::batch`, `session/batch.rs`)

- `list_projects` and `check` (read every project, plan names) run on workers and post their result to the controller. A new check cancels the previous one.
- `BatchPlan` is exactly what gets queued: `Start` turns each ready item into one `JobKind::Export` job (`BatchWork`), which reads and plans when its turn comes. Workflow in [OPERATIONS.md](OPERATIONS.md).

## Split (`sharpcut-engine::split`, `session/split.rs`, `sharpcut-media::export::split`)

- `list_videos` and `check` (headers only) run on workers. Split Videos queues one `JobKind::Split` job per ready file; Split Every puts segments at the same points on the timeline (`Editor::split_clip_at`). Workflow in [OPERATIONS.md](OPERATIONS.md#split-videos).
- **Scan** (`index::scan_file`): the job and Split Every read every packet. A window read does not tell which keyframes are clean, or whether the tracks change midway.
- **Split points** (`split_points`): N = round(length / part length). Cut i is the first clean keyframe at or after i x part length with no leading pictures (shown before it, stored after it), if one comes before the next multiple, else the first clean one. Never the file's first keyframe; timestamps that jump back are refused.
- **Clean** keyframe (`export/start.rs`): decoding can start there with what the part holds. H.264: IDR, or a recovery point with count 0, or without that message all slices intra. HEVC: a random access picture. H.264, HEVC and MPEG-1/2: every parameter set the later pictures use is in the file's header (where the part gets it) or sent again from that keyframe on. Other codecs are taken at their keyframe flag.
- **Job:** a separate-files keyframe export of touching segments, `all_or_none`: no renumbering, the first failed output ends it. It ends clean only if the packets each part took cover the scan (sound once, video twice only at an open keyframe) and the files are still those it wrote; else its parts are removed.

## Transcode and remux (`sharpcut-media`)

- `export::remux`: copy streams into another container. `export::join`: lossless join of whole files (no packet index).
- `export::reshape`: turns or crops the video of such a copy, see below.
- `transcode::transcode`: decode, filter, encode, mux. No threads; cancel by callback.
- Video: H.264, HEVC, AV1, VP9. Audio: AAC, Opus, MP3, AC-3, FLAC.
- Rate: quality 0 to 100 (mapped per encoder), or bitrate with optional two-pass (x264, x265, VP9). HEVC on AMF, NVENC, QSV and VAAPI takes the libx265 number, 5 above H.264; VideoToolbox and Media Foundation have scales of their own.
- HDR: keep, or tone map (`zscale`, `tonemap`, libzimg). `can_tone_map()` checks at runtime; without it the SDR choice is disabled.
- Hardware encoders found at runtime (`detect_encoders`). Linux: VAAPI (`transcode/vaapi.rs` uploads the pictures) and NVENC, untested. Software encoders use `max(1, cores - 2)` threads; Windows priority does not reach them.
- The crop a container carries (MP4 `clap`, Matroska PixelCrop) is applied in one place, `crop::PictureDecoder`: playback, thumbnails, frame capture, detection and transcode. Stated sizes are the cropped ones. Stream copies and exact cuts keep whole pictures and the crop. MPEG-TS, M2TS, FLV, WMV, MPG, AVI and OGV cannot hold it: Export, Batch Export, Remux, Merge and `--export` warn (`Container::loses_crop`). A crop inside the video stream stays.
- A copy keeps the display matrix in MP4, MOV, MKV and WebM only (`Container::loses_rotation`, measured by `which_copies_lose_the_rotation`). Into the others Export, Batch Export and `--export` warn, Remux and Merge refuse. Into TS, Remux also refuses a pixel aspect that only the container states, if it is off by more than one percent.
- Batch Export reads the streams after its check for both warnings; Start waits for that only when there is something to read, which is when an output can be a container that loses a rotation and a video can carry one.
- A second view or transparency that a re-encode drops is warned about, in Transcode, Merge, Export, `--export` and Transformation (`SourceStream::beside`). Undecoded, so always lost: every second HEVC layer (MV-HEVC, alpha), alpha of VP8 and VP9 in Matroska. Alpha in the pixel format stays in FFV1 and GIF, without detelecine, noise reduction, combed-only deinterlacing or tone mapping (`keeps_alpha`); ProRes 4444 is written without it. GIF decodes to a format with alpha always, so its first picture is looked at.
- Rotation is baked into re-encoded pixels. Interlaced stays interlaced; scaling it needs Deinterlace.

## Rotate, Crop, Resize (`sharpcut-engine::tools::transform`)

One planner for the three, per file: copy with the change in the headers (`remux_reshaped`), or re-encode through `transcode`. `TransformPlan` says which, with sizes and the crop in square pixels, upright. A crop arrives as shares of the picture as shown and is rounded down to what can be cut (2 pixels, 4 rows if interlaced).

- **Rotation** is added to the display matrix in MP4, MOV and MKV, whose packets stay as they are.
- A rotation stated only inside the video (display orientation SEI) is followed by the FFmpeg CLI, not by the app, VLC, QuickTime and Chrome. The plan ignores it, the copy drops it, and the re-encode is told to (`TranscodeJob::planned`, which also names the video stream). Transcode follows it.
- **Crop** needs H.264 or HEVC with one layer. The right and bottom go into every sequence parameter set (`spscrop.rs`), in headers and packets. The left and top go into the container's crop, together with those the video stream had: most players start at the coded top left corner whatever the set says, so an offset there shows the wrong part of the picture. TS, M2TS, FLV and AVI have no such crop, so a file that loses its left or top is re-encoded.
- **Re-encode:** the source's codec if there is an encoder (MPEG-2 has one for DVD only), else H.264; the source's container or the nearest that holds the result; hardware first, but not for 10 bit it lacks or interlaced video. Resize fills the size without black bars (`VideoTarget::stretch`).

What the copy relies on, tested in December 2026 (macOS 27.2, no window). No: the whole picture shows. Wrong: the new size from the old corner.

| Player | Rotation MP4, MOV | Rotation MKV | Crop in the video, right and bottom | Crop in the video, left and top | Crop MP4, MOV | Crop MKV |
| --- | --- | --- | --- | --- | --- | --- |
| SharpCut, FFmpeg 8.1 CLI | yes | yes | yes | yes | yes | yes |
| QuickTime (AVFoundation) | yes | not opened | yes | wrong | yes | not opened |
| VLC 3.0.24 | yes | no | yes | wrong | no | yes |
| Chrome 159 | yes | yes | yes | wrong | no | no |

AVFoundation was asked for pictures (`AVAssetImageGenerator`). It gives them cropped by `clap`, but the track keeps the size without it, and a video composition (editors) shows the difference as a black band.

A player that does not follow the copy is named in the preview (`ToolRotationIgnored`, `ToolCropIgnored`).

## GPU path

Hardware frames become wgpu textures with no CPU copy, drawn by Slint's femtovg-wgpu renderer. Software decode uploads RGBA buffers through the same presenter.

- **macOS:** VideoToolbox IOSurface frames wrapped as Metal textures (`gpu/hw_mac.rs`), YUV to RGBA in a wgpu pass (`gpu/yuv.rs`).
- **Windows:** D3D11VA. One D3D11 device on the wgpu DX12 adapter (same LUID, multithread protection on) is registered with `set_shared_d3d11_device` before any decode. One GPU to GPU copy per frame. Where the adapter cannot do that (no driver, a virtual machine), `hw::use_software_only` turns hardware decoding off. Without a DX12 graphics card Slint's software renderer draws the window: Windows' own software adapter took 1.45 s per picture in a virtual machine. It cannot turn pictures, so `gpu/presenter.rs` does, and it scales them without smoothing.
- **Linux:** without a GPU adapter the window is drawn by Mesa's software Vulkan driver (the app sets `SLINT_WGPU_CPU`, which Slint asks for). VAAPI on the DRM render node of the wgpu Vulkan adapter, registered with `hw::set_renderer` before any decode. `gpu/vaapi.rs` waits for the surface, exports it as a dma-buf and imports it as one Vulkan image per plane, which holds the frame until wgpu is done. When Vulkan refuses a surface, at the first frame or later, the stream is decoded in software: copying through the CPU was slower. Without a render node or VAAPI (NVIDIA's driver has none) an NVIDIA card decodes through NVDEC, on one CUDA device for the process, and each picture is copied to memory (`HwBackend::copies`); without such a card decoding is in software. While scrubbing only the keyframe is decoded (`delays_pictures`). AV1 uses FFmpeg's own decoder in hardware, libdav1d in software.
- **Entering a stream in hardware:** nothing before the first keyframe is decoded. At an H.264 keyframe that is no IDR picture (open groups) it takes a new decoder, as a flushed one shows damaged pictures (`OpenGroups`); on Windows not for intra refresh.
- **Crop:** a hardware frame's size has the right and bottom taken off; the left and top stay in `crop_left` and `crop_top`. Importers draw `shown_area` and pick the matrix with `frame_uses_bt709`.
- **Frame lifetime:** a hardware frame pins a decoder surface until replaced. The presenter holds at most `MAX_HELD` = 3 (plus one in Slint), below the decoder pool `EXTRA_HW_FRAMES` = 32 (compile-time assert). When full it waits up to 2 s for a slot, then refuses the frame: during playback it is dropped, but a seek, step or paused picture is offered again (`VideoSink::try_present`), for a few seconds at most.
