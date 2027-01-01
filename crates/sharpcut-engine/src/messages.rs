use sharpcut_media::MediaError;
use sharpcut_media::remote::RemoteError;
use sharpcut_previews::PreviewError;

use crate::fs_profile::{FileSizeProblem, LengthUnit, PathProblem};
use crate::naming::{NameProblem, NamesError, TemplateIssue, TemplateIssueKind};
use crate::segments::EditRejected;

// scripts/i18n.sh reads the arms of `msgid` and `plural_msgid` by regex: keep each as
// `MessageKey::Name .. => "literal"` or `Some("literal")`, no concatenation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MessageKey {
    RemoteUnreachable,
    RemoteTimeout,
    RemoteAuth,
    RemoteNotFound,
    RemoteTls,
    RemoteServer,
    RemoteChanged,
    RemoteCache,
    UrlUnsupported,
    CacheCleared,
    MarkersFound {
        count: usize,
    },
    MarkersNotSaved {
        name: String,
    },
    EditNothingLeft,
    RemoteConfirm,
    MediaOpen,
    MediaNotFound,
    MediaNoPermission,
    MediaUnrecognized,
    MediaNoStreams,
    MediaSeek,
    MediaDecode,
    MediaTruncatedPartial,
    MediaTruncated,
    MediaIo,
    MediaHwFailed,
    MediaBadSpeed,
    EditNoVideo,
    CaptureFailed,
    CaptureNotWritten,
    CaptureSaved {
        name: String,
    },
    EditLastSegmentOpen,
    EditNothingSelected,
    EditEndNotAfterStart,
    EditPlayheadInEarlierClip,
    EditStartAtOrAfterDuration,
    EditSplitOutside,
    SegmentsWithoutEnd {
        count: usize,
    },
    /// Byte offsets into the template.
    TemplateUnknownVariable {
        name: String,
        start: usize,
        end: usize,
    },
    TemplateUnterminated {
        start: usize,
        end: usize,
    },
    TemplateEmpty {
        start: usize,
        end: usize,
    },
    TemplateDuplicateNames {
        start: usize,
        end: usize,
    },
    TemplateSameAsSource {
        start: usize,
        end: usize,
    },
    NamesDuplicate {
        names: Vec<String>,
    },
    NamesSameAsSource,
    NamesSourceHasNoName,
    NameTooLongTruncated,
    NameInvalidCharsReplaced,
    PathTooLongBytes {
        limit: usize,
        actual: usize,
    },
    PathTooLongUtf16 {
        limit: usize,
        actual: usize,
    },
    FileTooLarge {
        limit: u64,
        actual: u64,
    },
    PreviewBadMagic,
    PreviewBadHeader,
    PreviewTruncated,
    PreviewTooManyFrames {
        count: usize,
    },
    PreviewInvalidFramesPerMinute,
    PreviewIo,
    AudioNoDevice,
    AudioDeviceNotFound,
    AudioOpenFailed,
    AudioExclusiveBusy,
    AudioExclusiveFailed,
    PlayerHwFallback,
    PlayerAudioDeviceLost,
    PlayerAudioUnplayable {
        channels: u16,
    },
    PlayerOpenFailed,
    PlayerNoVideo,
    PlayerBadPlaylist,
    PlayerDecodeFailed,
    PlayerBadSpeed,
    PlayerBadAudioTrack,
    SessionBusyOpening,
    SessionProjectUnreadable,
    SessionAutosaveFailed,
    SessionRecoveryFailed,
    SessionSaveFailed,
    SessionSettingsSaveFailed,
    SessionAddFailed,
    SessionInternalError,
    SessionSegmentsSkipped {
        count: usize,
    },
    SessionExistingProjectBacked,
    SessionSidecarNotWritable,
    LlcImported {
        name: String,
    },
    LlcUnusable {
        name: String,
    },
    SessionFolderSkipped {
        count: usize,
    },
    SessionFolderNoVideos,
    ExportUnavailable,
    ExportNoSegments,
    ExportOpenSegments {
        names: String,
        count: usize,
    },
    ExportEmptySegment {
        name: String,
    },
    /// `detail` is `"a / b"` in units that need no translation.
    ExportMergeVideo {
        clip: String,
        detail: String,
    },
    ExportMergeAudio {
        clip: String,
        detail: String,
    },
    ExportMergeStreams {
        clip: String,
    },
    ExportMergeRotation {
        clip: String,
    },
    ExportMergeAspect {
        clip: String,
    },
    ExportMergeColor {
        clip: String,
    },
    ExportMergeOpenGop {
        clip: String,
    },
    ExportExactOpenGop {
        name: String,
    },
    ExportExactNoEncoder {
        name: String,
    },
    ExportExactFormat {
        name: String,
    },
    ExportExactDynamicHdr {
        name: String,
    },
    ExportExactMultiview {
        name: String,
    },
    ExportExactNoCleanStart {
        name: String,
    },
    ExportStreamUnsupported {
        stream: String,
        codec: String,
        container: String,
    },
    ExportConsentRequired,
    ExportSegmentUnsupported {
        name: String,
    },
    ExportNotEnoughSpace {
        needed: String,
        free: String,
    },
    ExportDestReadOnly,
    ExportWorkingFolderUnset,
    WorkingFolderCreateFailed,
    WorkingFolderReadOnly,
    ExportSourceChanged {
        clip: String,
    },
    ExportDiskFull,
    ExportCancelled,
    ExportFailed {
        name: String,
    },
    ExportLogFailed {
        name: String,
    },
    ExportSkippedExisting {
        name: String,
    },
    ExportChaptersSkipped {
        container: String,
    },
    ExportAvOffset {
        ms: i64,
    },
    ExportHdrNotice,
    ExportCropShows {
        container: String,
    },
    ExportRotationLost {
        container: String,
    },
    ExportContainerChanged {
        wanted: String,
        used: String,
    },
    ExportDone {
        count: usize,
    },
    ExportUnsupportedMedia,
    ExportMuxFailed,
    ToolInputChanged {
        name: String,
    },
    ToolInputUnreadable {
        name: String,
    },
    ToolNeedsFolder,
    ToolOutputIsSource {
        name: String,
    },
    ToolStreamUnsupported {
        name: String,
        stream: String,
        container: String,
    },
    ToolStreamDropped {
        name: String,
        stream: String,
    },
    ToolMergeNeedsTwo,
    ToolNoSilenceEncoder {
        codec: String,
    },
    ToolTrackIncompatible {
        name: String,
        stream: String,
    },
    ToolTrackEmpty,
    ToolMatchRules,
    ToolHdrMix,
    ToolNoEncoder {
        codec: String,
    },
    ToolEncoderFailed {
        encoder: String,
    },
    ToolToneMapUnavailable,
    ToolInterlaced {
        name: String,
    },
    ToolEstimateTooLarge,
    ToolNoVideo {
        name: String,
    },
    ToolHiddenFrames {
        name: String,
    },
    ToolCropShows {
        name: String,
        container: String,
    },
    ToolClockRestart {
        name: String,
    },
    ToolNotCarried {
        name: String,
    },
    ToolChaptersNotCarried {
        name: String,
    },
    ChaptersTooFew,
    ChaptersTooShort {
        name: String,
    },
    ChaptersNotAtZero,
    ChaptersMergedTimes,
    JobFailed {
        name: String,
    },
    DetectNoAudio {
        name: String,
    },
    ToolContainerLoses {
        name: String,
        container: String,
    },
    ToolShapeUnsupported {
        name: String,
        container: String,
    },
    ToolTransformInterlaced {
        name: String,
    },
    ToolRotationIgnored {
        name: String,
        container: String,
        player: String,
    },
    ToolCropIgnored {
        name: String,
        player: String,
    },
    ToolDolbyVisionLost {
        name: String,
    },
    ToolSecondViewLost {
        name: String,
    },
    ToolToneMapped {
        name: String,
    },
    ToolPixelFormat {
        name: String,
        from: String,
        to: String,
    },
    ToolAudioResampled {
        name: String,
        rate: u32,
    },
    ToolTooManyChannels {
        name: String,
        codec: String,
    },
    ToolNoTwoPass {
        encoder: String,
    },
    ToolSubtitleStyles {
        name: String,
    },
    ToolInputNotReady,
    ToolReplaces {
        name: String,
    },
    ExportJoinMatched {
        clip: String,
    },
    ExportDownmixed {
        clip: String,
        from: u32,
        to: u32,
    },
    ToolMatchTarget {
        size: String,
        fps: String,
    },
    ToolDownmixed {
        name: String,
        channels: u32,
    },
    ToolCopyMismatch {
        name: String,
    },
    ToolSdrToHdr,
    ObjectsModel,
    ObjectsMedia,
    SplitNoKeyframe,
    SplitJumpsBack,
    SplitIncomplete,
    SplitTracksChange,
    /// `save`: a save the user asked for was refused, not an open.
    SessionProjectNewer {
        save: bool,
    },
    SplitTooShort,
}

/// The source is then kept, whatever the job was told to do with it.
pub const SOURCE_SHORT: MessageKey = MessageKey::MediaTruncatedPartial;

impl MessageKey {
    pub fn msgid(&self) -> &'static str {
        match self {
            MessageKey::MediaOpen => "The media file could not be opened",
            MessageKey::MediaNotFound => "The media file was not found",
            MessageKey::MediaNoPermission => "There is no permission to read the media file",
            MessageKey::MediaUnrecognized => "The file is not a supported media file or is damaged",
            MessageKey::MediaNoStreams => "The media file contains no audio or video streams",
            MessageKey::MediaSeek => "Seeking in the media file failed",
            MessageKey::MediaDecode => "A frame could not be decoded",
            MessageKey::MediaTruncatedPartial => {
                "The media file is damaged or cut short, only part of it could be read"
            }
            MessageKey::MediaTruncated => "The media file is damaged or cut short",
            MessageKey::MediaIo => "The media file could not be read",
            MessageKey::MediaHwFailed => "Hardware video decoding failed",
            MessageKey::MediaBadSpeed => "The playback speed is not supported",
            MessageKey::EditNoVideo => "There is no video to edit",
            MessageKey::CaptureFailed => "The frame could not be read",
            MessageKey::CaptureNotWritten => "The picture could not be saved",
            MessageKey::CaptureSaved { .. } => "Saved {name}",
            MessageKey::EditLastSegmentOpen => "The last segment has no end yet, set its end first",
            MessageKey::EditNothingSelected => "No segment is selected",
            MessageKey::EditEndNotAfterStart => "The end must be after the start of the segment",
            MessageKey::EditPlayheadInEarlierClip => {
                "The playhead is in a video before this segment"
            }
            MessageKey::EditStartAtOrAfterDuration => {
                "A segment cannot start at or after the end of the video"
            }
            MessageKey::EditSplitOutside => "Move the playhead inside a segment to split it",
            MessageKey::SegmentsWithoutEnd { .. } => "{count} segment has no end",
            MessageKey::TemplateUnknownVariable { .. } => {
                "The file name template uses an unknown variable: {name}"
            }
            MessageKey::TemplateUnterminated { .. } => {
                "A variable in the file name template is not closed"
            }
            MessageKey::TemplateEmpty { .. } => "The file name template is empty",
            MessageKey::TemplateDuplicateNames { .. } => {
                "The file name template gives several files the same name"
            }
            MessageKey::TemplateSameAsSource { .. } => {
                "The file name template produces the name of the source file"
            }
            MessageKey::NamesDuplicate { .. } => "{count} file name is used more than once",
            MessageKey::NamesSameAsSource => "An output file would overwrite the source file",
            MessageKey::NamesSourceHasNoName => "The source file has no usable name",
            MessageKey::NameTooLongTruncated => "A file name was too long and has been shortened",
            MessageKey::NameInvalidCharsReplaced => {
                "A file name contained characters that are not allowed and they were replaced"
            }
            MessageKey::PathTooLongBytes { .. } => {
                "The path is too long: it is {actual} bytes and the limit is {limit} bytes"
            }
            MessageKey::PathTooLongUtf16 { .. } => {
                "The path is too long: it is {actual} UTF-16 units and the limit is {limit} UTF-16 units"
            }
            MessageKey::FileTooLarge { .. } => {
                "The file would be {actual} bytes, but the file system allows at most {limit} bytes"
            }
            MessageKey::PreviewBadMagic => "This is not a SharpCut preview file",
            MessageKey::PreviewBadHeader => "The preview file header is not valid",
            MessageKey::PreviewTruncated => "The preview file is incomplete",
            MessageKey::PreviewTooManyFrames { .. } => {
                "The preview has {count} frame, which is too many for the file header"
            }
            MessageKey::PreviewInvalidFramesPerMinute => {
                "The number of preview frames per minute is not valid"
            }
            MessageKey::PreviewIo => "The preview file could not be read or written",
            MessageKey::AudioNoDevice => "No audio output device is available",
            MessageKey::AudioDeviceNotFound => "The selected audio output device was not found",
            MessageKey::AudioOpenFailed => "The audio output could not be started",
            MessageKey::AudioExclusiveBusy => {
                "The audio device is in use, playing through the system mixer"
            }
            MessageKey::AudioExclusiveFailed => {
                "Exclusive mode is not available, playing through the system mixer"
            }
            MessageKey::PlayerHwFallback => {
                "Hardware video decoding is not available, using software decoding"
            }
            MessageKey::RemoteUnreachable => "The server cannot be reached",
            MessageKey::RemoteTimeout => "The server did not answer in time",
            MessageKey::RemoteAuth => "The server rejected the login",
            MessageKey::RemoteNotFound => "The file was not found on the server",
            MessageKey::RemoteTls => "The server certificate is not trusted",
            MessageKey::RemoteServer => "The server returned an error",
            MessageKey::RemoteChanged => "The file on the server has changed",
            MessageKey::RemoteCache => "The cache could not be written",
            MessageKey::UrlUnsupported => "Only http, https and ftp addresses are supported",
            MessageKey::CacheCleared => "Cache cleared",
            MessageKey::MarkersFound { .. } => "{count} marker found",
            MessageKey::MarkersNotSaved { .. } => "{name}: markers could not be saved",
            MessageKey::EditNothingLeft => "Nothing would be left",
            MessageKey::RemoteConfirm => {
                "Confirm this address to open it. Anything after ? was not saved"
            }
            MessageKey::PlayerAudioDeviceLost => {
                "The audio output was lost, playing on the system clock without sound"
            }
            MessageKey::PlayerAudioUnplayable { .. } => {
                "No sound: this audio track's channel count ({channels}) is not supported"
            }
            MessageKey::PlayerOpenFailed => "The video could not be opened",
            MessageKey::PlayerNoVideo => "The file has no video stream",
            MessageKey::PlayerBadPlaylist => "The playlist change was rejected",
            MessageKey::PlayerDecodeFailed => "The video could not be decoded to the end",
            MessageKey::PlayerBadSpeed => "The playback speed must be between 0.25 and 4",
            MessageKey::PlayerBadAudioTrack => "The file has no such audio track",
            MessageKey::SessionBusyOpening => "The video is still opening",
            MessageKey::SessionProjectUnreadable => "The project file could not be read",
            MessageKey::SessionAutosaveFailed => "The project could not be saved automatically",
            MessageKey::SessionRecoveryFailed => "The recovery copy could not be written",
            MessageKey::SessionSaveFailed => "The project could not be saved",
            MessageKey::SessionSettingsSaveFailed => "The settings could not be saved",
            MessageKey::SessionAddFailed => "The video could not be added",
            MessageKey::SessionInternalError => {
                "Something went wrong. Save your work and restart SharpCut"
            }
            MessageKey::SessionSegmentsSkipped { .. } => {
                "{count} segment could not be restored and was skipped"
            }
            MessageKey::SessionFolderSkipped { .. } => "{count} file was skipped",
            MessageKey::SessionFolderNoVideos => "No videos in this folder",
            MessageKey::LlcImported { .. } => "Segments imported from {name}",
            MessageKey::LlcUnusable { .. } => "{name} could not be imported",
            MessageKey::SessionExistingProjectBacked => {
                "An existing project file was kept as a backup before it was replaced"
            }
            MessageKey::SessionSidecarNotWritable => {
                "The project could not be saved next to the video, it is kept in the app data folder instead"
            }
            MessageKey::ExportUnavailable => "An export is already running",
            MessageKey::ExportNoSegments => "There are no segments to export",
            MessageKey::ExportOpenSegments { .. } => "Segment {names} has no end",
            MessageKey::ExportEmptySegment { .. } => "Segment {name} contains no video",
            MessageKey::ExportMergeVideo { .. } => {
                "{clip} cannot be merged: its video format differs ({detail})"
            }
            MessageKey::ExportMergeAudio { .. } => {
                "{clip} cannot be merged: its audio format differs ({detail})"
            }
            MessageKey::ExportMergeStreams { .. } => {
                "{clip} cannot be merged: its streams differ in number or order"
            }
            MessageKey::ExportMergeRotation { .. } => {
                "{clip} cannot be merged: its rotation differs"
            }
            MessageKey::ExportMergeAspect { .. } => {
                "{clip} cannot be merged: its pixel aspect ratio differs"
            }
            MessageKey::ExportMergeColor { .. } => {
                "{clip} cannot be merged: its colour or HDR metadata differs"
            }
            MessageKey::ExportMergeOpenGop { .. } => {
                "{clip} cannot be merged: a part starts on an open GOP keyframe. Export the segments separately"
            }
            MessageKey::ExportExactOpenGop { .. } => {
                "Segment {name} cannot be cut exactly here (open GOP). Use a keyframe cut, or export it separately as MP4 or MOV"
            }
            MessageKey::ExportExactNoEncoder { .. } => {
                "Segment {name} cannot be cut exactly here (no encoder for this format). Use a keyframe cut, or export it separately as MP4 or MOV"
            }
            MessageKey::ExportExactFormat { .. } => {
                "Segment {name} cannot be cut exactly here (this video format cannot be matched). Use a keyframe cut, or export it separately as MP4 or MOV"
            }
            MessageKey::ExportExactDynamicHdr { .. } => {
                "Segment {name} cannot be cut exactly here (this kind of HDR metadata cannot be kept). Use a keyframe cut, or export it separately as MP4 or MOV"
            }
            MessageKey::ExportExactMultiview { .. } => {
                "Segment {name} cannot be cut exactly here (spatial video). Use a keyframe cut, or export it separately as MP4 or MOV"
            }
            MessageKey::ExportExactNoCleanStart { .. } => {
                "Segment {name} cannot be cut exactly here (no clean keyframe to join at). Use a keyframe cut, or export it separately as MP4 or MOV"
            }
            MessageKey::ExportStreamUnsupported { .. } => {
                "{stream} ({codec}) cannot be stored in {container}"
            }
            MessageKey::ExportConsentRequired => "Some segments need your decision before export",
            MessageKey::ExportSegmentUnsupported { .. } => {
                "Segment {name} cannot be cut exactly, use keyframe cutting for it"
            }
            MessageKey::ExportNotEnoughSpace { .. } => {
                "Not enough free space: {needed} needed, {free} free"
            }
            MessageKey::ExportDestReadOnly => "The destination is read-only",
            MessageKey::ExportWorkingFolderUnset => "Choose a working folder first",
            MessageKey::WorkingFolderCreateFailed => "This folder cannot be created",
            MessageKey::WorkingFolderReadOnly => "This folder is read-only",
            MessageKey::ExportSourceChanged { .. } => "{clip} changed since it was opened",
            MessageKey::ExportDiskFull => "The disk is full",
            MessageKey::ExportCancelled => "Export cancelled",
            MessageKey::ExportFailed { .. } => "Exporting {name} failed",
            MessageKey::ExportLogFailed { .. } => "Could not write the log for {name}",
            MessageKey::ExportSkippedExisting { .. } => {
                "{name} already exists, so nothing was exported"
            }
            MessageKey::ExportChaptersSkipped { .. } => {
                "{container} does not support chapters, they were left out"
            }
            MessageKey::ExportAvOffset { .. } => "Audio starts {ms} ms off from the video",
            MessageKey::ExportHdrNotice => "HDR metadata may be lost in MPEG-TS",
            MessageKey::ExportCropShows { .. } => "Cropped edges will show in {container}",
            MessageKey::ExportRotationLost { .. } => "{container} cannot keep the rotation",
            MessageKey::ExportContainerChanged { .. } => {
                "{wanted} cannot hold these streams, using {used}"
            }
            MessageKey::ExportDone { .. } => "{count} file exported",
            MessageKey::ExportUnsupportedMedia => "This media cannot be exported",
            MessageKey::ExportMuxFailed => "The output file could not be written",
            MessageKey::ToolInputChanged { .. } => "{name} changed since it was added",
            MessageKey::ToolInputUnreadable { .. } => "{name} could not be read",
            MessageKey::ToolNeedsFolder => "Choose an output folder for addresses",
            MessageKey::ToolOutputIsSource { .. } => {
                "{name} is a source file and is not overwritten"
            }
            MessageKey::ToolStreamUnsupported { .. } => {
                "{name}: {stream} cannot be stored in {container}"
            }
            MessageKey::ToolStreamDropped { .. } => "{name}: {stream} will be dropped",
            MessageKey::ToolMergeNeedsTwo => "Add at least two files",
            MessageKey::ToolNoSilenceEncoder { .. } => {
                "No encoder for {codec} silence. Choose another track layout or drop the track"
            }
            MessageKey::ToolTrackIncompatible { .. } => {
                "{name}: {stream} does not match the output track"
            }
            MessageKey::ToolTrackEmpty => "An output track has no source",
            MessageKey::ToolMatchRules => {
                "Black bars keep the aspect ratio, missing audio becomes silence"
            }
            MessageKey::ToolHdrMix => "HDR and SDR files are mixed",
            MessageKey::ToolNoEncoder { .. } => "No encoder for {codec} is available",
            MessageKey::ToolEncoderFailed { .. } => "The encoder {encoder} failed",
            MessageKey::ToolToneMapUnavailable => {
                "HDR cannot be converted to SDR: FFmpeg has no zscale filter"
            }
            MessageKey::ToolInterlaced { .. } => {
                "{name} is interlaced: turn on Deinterlace, or keep its size and use a software encoder"
            }
            MessageKey::ToolEstimateTooLarge => "The output may be too large for the destination",
            MessageKey::ToolNoVideo { .. } => "{name} has no video",
            MessageKey::ToolCropShows { .. } => "{name}: cropped edges will show in {container}",
            MessageKey::ToolHiddenFrames { .. } => {
                "{name} has frames hidden by an edit list and cannot be merged without re-encoding"
            }
            MessageKey::ToolClockRestart { .. } => {
                "{name} has timestamps that start over and cannot be merged without re-encoding"
            }
            MessageKey::ToolNotCarried { .. } => {
                "{name}: attachments and data streams will not be carried over"
            }
            MessageKey::ToolChaptersNotCarried { .. } => {
                "{name}: its chapters will not be carried over"
            }
            MessageKey::ChaptersTooFew => "YouTube needs at least 3 chapters",
            MessageKey::ChaptersTooShort { .. } => "{name} is shorter than 10 seconds",
            MessageKey::ChaptersNotAtZero => "The first chapter does not start at 0:00",
            MessageKey::ChaptersMergedTimes => "Times are for the merged output",
            MessageKey::JobFailed { .. } => "{name} failed",
            MessageKey::DetectNoAudio { .. } => "{name} has no audio",
            MessageKey::ObjectsModel => "The model could not be run.",
            MessageKey::ObjectsMedia => "The video could not be read.",
            MessageKey::SplitNoKeyframe => "The video has no keyframe to split at",
            MessageKey::SplitJumpsBack => "The timestamps jump back, remux the video first",
            MessageKey::SplitIncomplete => "The parts did not hold the whole video",
            MessageKey::SplitTracksChange => {
                "The tracks change midway, so the video cannot be split without damage"
            }
            MessageKey::SessionProjectNewer { .. } => {
                "This project was made with a newer version of SharpCut"
            }
            MessageKey::SplitTooShort => "The video is too short to split",
            MessageKey::ToolContainerLoses { .. } => {
                "{name}: {container} does not keep chapters, tags, titles or default flags"
            }
            MessageKey::ToolShapeUnsupported { .. } => {
                "{name}: {container} cannot keep the rotation or pixel aspect"
            }
            MessageKey::ToolTransformInterlaced { .. } => {
                "{name} is interlaced: use Transcode with Deinterlace"
            }
            MessageKey::ToolRotationIgnored { .. } => {
                "{name}: some players, such as {player}, ignore the rotation in {container}"
            }
            MessageKey::ToolCropIgnored { .. } => {
                "{name}: some players, such as {player}, still show some of the cropped edges"
            }
            MessageKey::ToolDolbyVisionLost { .. } => "{name}: Dolby Vision will be lost",
            MessageKey::ToolSecondViewLost { .. } => {
                "{name}: the second view or transparency will be lost"
            }
            MessageKey::ToolToneMapped { .. } => "{name}: HDR will be converted to SDR",
            MessageKey::ToolPixelFormat { .. } => "{name}: {from} video will become {to}",
            MessageKey::ToolAudioResampled { .. } => "{name}: audio will be resampled to {rate} Hz",
            MessageKey::ToolTooManyChannels { .. } => {
                "{name}: {codec} cannot hold this many channels"
            }
            MessageKey::ToolNoTwoPass { .. } => "{encoder} has no two-pass mode",
            MessageKey::ToolSubtitleStyles { .. } => {
                "{name}: subtitle styles differ from the first file and will not be kept"
            }
            MessageKey::ToolInputNotReady => "A file has not been read yet",
            MessageKey::ToolReplaces { .. } => "{name} will be replaced",
            MessageKey::ExportJoinMatched { .. } => {
                "{clip} will be converted to match the first file"
            }
            MessageKey::ExportDownmixed { .. } => {
                "{clip}: {from}-channel audio will be downmixed to {to}"
            }
            MessageKey::ToolMatchTarget { .. } => "Output is {size} at {fps} fps",
            MessageKey::ToolDownmixed { .. } => {
                "{name}: extra audio channels are mixed down to {channels}"
            }
            MessageKey::ToolCopyMismatch { .. } => "{name}: audio differs, it cannot be copied",
            MessageKey::ToolSdrToHdr => "SDR files are converted to HDR",
        }
    }

    pub fn plural_msgid(&self) -> Option<&'static str> {
        match self {
            MessageKey::MediaOpen
            | MessageKey::MediaNotFound
            | MessageKey::MediaNoPermission
            | MessageKey::MediaUnrecognized
            | MessageKey::MediaNoStreams
            | MessageKey::MediaSeek
            | MessageKey::MediaDecode
            | MessageKey::MediaTruncatedPartial
            | MessageKey::MediaTruncated
            | MessageKey::MediaIo
            | MessageKey::MediaHwFailed
            | MessageKey::MediaBadSpeed
            | MessageKey::EditNoVideo
            | MessageKey::CaptureFailed
            | MessageKey::CaptureNotWritten
            | MessageKey::CaptureSaved { .. }
            | MessageKey::EditLastSegmentOpen
            | MessageKey::EditNothingSelected
            | MessageKey::EditEndNotAfterStart
            | MessageKey::EditPlayheadInEarlierClip
            | MessageKey::EditStartAtOrAfterDuration
            | MessageKey::EditSplitOutside => None,
            MessageKey::SegmentsWithoutEnd { .. } => Some("{count} segments have no end"),
            MessageKey::MarkersFound { .. } => Some("{count} markers found"),
            MessageKey::ExportOpenSegments { .. } => Some("Segments {names} have no end"),
            MessageKey::TemplateUnknownVariable { .. }
            | MessageKey::TemplateUnterminated { .. }
            | MessageKey::TemplateEmpty { .. }
            | MessageKey::TemplateDuplicateNames { .. }
            | MessageKey::TemplateSameAsSource { .. } => None,
            MessageKey::NamesDuplicate { .. } => Some("{count} file names are used more than once"),
            MessageKey::NamesSameAsSource
            | MessageKey::NamesSourceHasNoName
            | MessageKey::NameTooLongTruncated
            | MessageKey::NameInvalidCharsReplaced
            | MessageKey::PathTooLongBytes { .. }
            | MessageKey::PathTooLongUtf16 { .. }
            | MessageKey::FileTooLarge { .. }
            | MessageKey::PreviewBadMagic
            | MessageKey::PreviewBadHeader
            | MessageKey::PreviewTruncated => None,
            MessageKey::PreviewTooManyFrames { .. } => {
                Some("The preview has {count} frames, which is too many for the file header")
            }
            MessageKey::PreviewInvalidFramesPerMinute
            | MessageKey::PreviewIo
            | MessageKey::AudioNoDevice
            | MessageKey::AudioDeviceNotFound
            | MessageKey::AudioOpenFailed
            | MessageKey::AudioExclusiveBusy
            | MessageKey::AudioExclusiveFailed
            | MessageKey::PlayerHwFallback
            | MessageKey::PlayerAudioDeviceLost
            | MessageKey::PlayerAudioUnplayable { .. }
            | MessageKey::RemoteUnreachable
            | MessageKey::RemoteTimeout
            | MessageKey::RemoteAuth
            | MessageKey::RemoteNotFound
            | MessageKey::RemoteTls
            | MessageKey::RemoteServer
            | MessageKey::RemoteChanged
            | MessageKey::RemoteCache
            | MessageKey::UrlUnsupported
            | MessageKey::CacheCleared
            | MessageKey::EditNothingLeft
            | MessageKey::MarkersNotSaved { .. }
            | MessageKey::LlcImported { .. }
            | MessageKey::LlcUnusable { .. }
            | MessageKey::RemoteConfirm
            | MessageKey::PlayerOpenFailed
            | MessageKey::PlayerNoVideo
            | MessageKey::PlayerBadPlaylist
            | MessageKey::PlayerDecodeFailed
            | MessageKey::PlayerBadSpeed
            | MessageKey::PlayerBadAudioTrack
            | MessageKey::SessionBusyOpening
            | MessageKey::SessionProjectUnreadable
            | MessageKey::SessionAutosaveFailed
            | MessageKey::SessionRecoveryFailed
            | MessageKey::SessionSaveFailed
            | MessageKey::SessionSettingsSaveFailed
            | MessageKey::SessionExistingProjectBacked
            | MessageKey::SessionSidecarNotWritable
            | MessageKey::SessionFolderNoVideos
            | MessageKey::SessionAddFailed
            | MessageKey::SessionInternalError
            | MessageKey::ExportUnavailable
            | MessageKey::ExportNoSegments
            | MessageKey::ExportEmptySegment { .. }
            | MessageKey::ExportMergeVideo { .. }
            | MessageKey::ExportMergeAudio { .. }
            | MessageKey::ExportMergeStreams { .. }
            | MessageKey::ExportMergeRotation { .. }
            | MessageKey::ExportMergeAspect { .. }
            | MessageKey::ExportMergeColor { .. }
            | MessageKey::ExportMergeOpenGop { .. }
            | MessageKey::ExportExactOpenGop { .. }
            | MessageKey::ExportExactNoEncoder { .. }
            | MessageKey::ExportExactFormat { .. }
            | MessageKey::ExportExactDynamicHdr { .. }
            | MessageKey::ExportExactMultiview { .. }
            | MessageKey::ExportExactNoCleanStart { .. }
            | MessageKey::ExportStreamUnsupported { .. }
            | MessageKey::ExportConsentRequired
            | MessageKey::ExportSegmentUnsupported { .. }
            | MessageKey::ExportNotEnoughSpace { .. }
            | MessageKey::ExportDestReadOnly
            | MessageKey::ExportWorkingFolderUnset
            | MessageKey::WorkingFolderCreateFailed
            | MessageKey::WorkingFolderReadOnly
            | MessageKey::ExportSourceChanged { .. }
            | MessageKey::ExportDiskFull
            | MessageKey::ExportCancelled
            | MessageKey::ExportFailed { .. }
            | MessageKey::ExportLogFailed { .. }
            | MessageKey::ExportSkippedExisting { .. }
            | MessageKey::ExportChaptersSkipped { .. }
            | MessageKey::ExportAvOffset { .. }
            | MessageKey::ExportHdrNotice
            | MessageKey::ExportCropShows { .. }
            | MessageKey::ExportRotationLost { .. }
            | MessageKey::ExportContainerChanged { .. }
            | MessageKey::ExportUnsupportedMedia
            | MessageKey::ExportMuxFailed
            | MessageKey::ObjectsModel
            | MessageKey::ObjectsMedia
            | MessageKey::SplitNoKeyframe
            | MessageKey::SplitJumpsBack
            | MessageKey::SplitIncomplete
            | MessageKey::SplitTracksChange
            | MessageKey::SessionProjectNewer { .. }
            | MessageKey::SplitTooShort
            | MessageKey::ToolInputChanged { .. }
            | MessageKey::ToolInputUnreadable { .. }
            | MessageKey::ToolNeedsFolder
            | MessageKey::ToolOutputIsSource { .. }
            | MessageKey::ToolStreamUnsupported { .. }
            | MessageKey::ToolStreamDropped { .. }
            | MessageKey::ToolMergeNeedsTwo
            | MessageKey::ToolNoSilenceEncoder { .. }
            | MessageKey::ToolTrackIncompatible { .. }
            | MessageKey::ToolTrackEmpty
            | MessageKey::ToolInputNotReady
            | MessageKey::ToolMatchRules
            | MessageKey::ToolHdrMix
            | MessageKey::ToolNoEncoder { .. }
            | MessageKey::ToolEncoderFailed { .. }
            | MessageKey::ToolToneMapUnavailable
            | MessageKey::ToolInterlaced { .. }
            | MessageKey::ToolEstimateTooLarge
            | MessageKey::ToolNoVideo { .. }
            | MessageKey::ToolHiddenFrames { .. }
            | MessageKey::ToolCropShows { .. }
            | MessageKey::ToolClockRestart { .. }
            | MessageKey::ToolNotCarried { .. }
            | MessageKey::ToolChaptersNotCarried { .. }
            | MessageKey::ChaptersTooFew
            | MessageKey::ChaptersTooShort { .. }
            | MessageKey::ChaptersNotAtZero
            | MessageKey::ChaptersMergedTimes
            | MessageKey::JobFailed { .. }
            | MessageKey::DetectNoAudio { .. }
            | MessageKey::ToolContainerLoses { .. }
            | MessageKey::ToolShapeUnsupported { .. }
            | MessageKey::ToolTransformInterlaced { .. }
            | MessageKey::ToolRotationIgnored { .. }
            | MessageKey::ToolCropIgnored { .. }
            | MessageKey::ToolDolbyVisionLost { .. }
            | MessageKey::ToolSecondViewLost { .. }
            | MessageKey::ToolToneMapped { .. }
            | MessageKey::ToolPixelFormat { .. }
            | MessageKey::ToolAudioResampled { .. }
            | MessageKey::ToolTooManyChannels { .. }
            | MessageKey::ToolSubtitleStyles { .. }
            | MessageKey::ToolReplaces { .. }
            | MessageKey::ExportJoinMatched { .. }
            | MessageKey::ExportDownmixed { .. }
            | MessageKey::ToolNoTwoPass { .. }
            | MessageKey::ToolMatchTarget { .. }
            | MessageKey::ToolDownmixed { .. }
            | MessageKey::ToolCopyMismatch { .. }
            | MessageKey::ToolSdrToHdr => None,
            MessageKey::SessionSegmentsSkipped { .. } => {
                Some("{count} segments could not be restored and were skipped")
            }
            MessageKey::ExportDone { .. } => Some("{count} files exported"),
            MessageKey::SessionFolderSkipped { .. } => Some("{count} files were skipped"),
        }
    }

    /// Must agree with `plural_msgid`: gettext picks the plural form from this number.
    pub fn plural_count(&self) -> Option<u64> {
        match self {
            MessageKey::SegmentsWithoutEnd { count } => Some(*count as u64),
            MessageKey::ExportOpenSegments { count, .. } => Some(*count as u64),
            MessageKey::NamesDuplicate { names } => Some(names.len() as u64),
            MessageKey::PreviewTooManyFrames { count } => Some(*count as u64),
            MessageKey::SessionSegmentsSkipped { count } => Some(*count as u64),
            MessageKey::SessionFolderSkipped { count } => Some(*count as u64),
            MessageKey::MarkersFound { count } => Some(*count as u64),
            MessageKey::ExportDone { count } => Some(*count as u64),
            MessageKey::MediaOpen
            | MessageKey::MediaNotFound
            | MessageKey::MediaNoPermission
            | MessageKey::MediaUnrecognized
            | MessageKey::MediaNoStreams
            | MessageKey::MediaSeek
            | MessageKey::MediaDecode
            | MessageKey::MediaTruncatedPartial
            | MessageKey::MediaTruncated
            | MessageKey::MediaIo
            | MessageKey::MediaHwFailed
            | MessageKey::MediaBadSpeed
            | MessageKey::EditNoVideo
            | MessageKey::CaptureFailed
            | MessageKey::CaptureNotWritten
            | MessageKey::CaptureSaved { .. }
            | MessageKey::EditLastSegmentOpen
            | MessageKey::EditNothingSelected
            | MessageKey::EditEndNotAfterStart
            | MessageKey::EditPlayheadInEarlierClip
            | MessageKey::EditStartAtOrAfterDuration
            | MessageKey::EditSplitOutside
            | MessageKey::TemplateUnknownVariable { .. }
            | MessageKey::TemplateUnterminated { .. }
            | MessageKey::TemplateEmpty { .. }
            | MessageKey::TemplateDuplicateNames { .. }
            | MessageKey::TemplateSameAsSource { .. }
            | MessageKey::NamesSameAsSource
            | MessageKey::NamesSourceHasNoName
            | MessageKey::NameTooLongTruncated
            | MessageKey::NameInvalidCharsReplaced
            | MessageKey::PathTooLongBytes { .. }
            | MessageKey::PathTooLongUtf16 { .. }
            | MessageKey::FileTooLarge { .. }
            | MessageKey::PreviewBadMagic
            | MessageKey::PreviewBadHeader
            | MessageKey::PreviewTruncated
            | MessageKey::PreviewInvalidFramesPerMinute
            | MessageKey::PreviewIo
            | MessageKey::AudioNoDevice
            | MessageKey::AudioDeviceNotFound
            | MessageKey::AudioOpenFailed
            | MessageKey::AudioExclusiveBusy
            | MessageKey::AudioExclusiveFailed
            | MessageKey::PlayerHwFallback
            | MessageKey::PlayerAudioDeviceLost
            | MessageKey::PlayerAudioUnplayable { .. }
            | MessageKey::RemoteUnreachable
            | MessageKey::RemoteTimeout
            | MessageKey::RemoteAuth
            | MessageKey::RemoteNotFound
            | MessageKey::RemoteTls
            | MessageKey::RemoteServer
            | MessageKey::RemoteChanged
            | MessageKey::RemoteCache
            | MessageKey::UrlUnsupported
            | MessageKey::CacheCleared
            | MessageKey::EditNothingLeft
            | MessageKey::MarkersNotSaved { .. }
            | MessageKey::LlcImported { .. }
            | MessageKey::LlcUnusable { .. }
            | MessageKey::RemoteConfirm
            | MessageKey::PlayerOpenFailed
            | MessageKey::PlayerNoVideo
            | MessageKey::PlayerBadPlaylist
            | MessageKey::PlayerDecodeFailed
            | MessageKey::PlayerBadSpeed
            | MessageKey::PlayerBadAudioTrack
            | MessageKey::SessionBusyOpening
            | MessageKey::SessionProjectUnreadable
            | MessageKey::SessionAutosaveFailed
            | MessageKey::SessionRecoveryFailed
            | MessageKey::SessionSaveFailed
            | MessageKey::SessionSettingsSaveFailed
            | MessageKey::SessionExistingProjectBacked
            | MessageKey::SessionSidecarNotWritable
            | MessageKey::SessionFolderNoVideos
            | MessageKey::SessionAddFailed
            | MessageKey::SessionInternalError
            | MessageKey::ExportUnavailable
            | MessageKey::ExportNoSegments
            | MessageKey::ExportEmptySegment { .. }
            | MessageKey::ExportMergeVideo { .. }
            | MessageKey::ExportMergeAudio { .. }
            | MessageKey::ExportMergeStreams { .. }
            | MessageKey::ExportMergeRotation { .. }
            | MessageKey::ExportMergeAspect { .. }
            | MessageKey::ExportMergeColor { .. }
            | MessageKey::ExportMergeOpenGop { .. }
            | MessageKey::ExportExactOpenGop { .. }
            | MessageKey::ExportExactNoEncoder { .. }
            | MessageKey::ExportExactFormat { .. }
            | MessageKey::ExportExactDynamicHdr { .. }
            | MessageKey::ExportExactMultiview { .. }
            | MessageKey::ExportExactNoCleanStart { .. }
            | MessageKey::ExportStreamUnsupported { .. }
            | MessageKey::ExportConsentRequired
            | MessageKey::ExportSegmentUnsupported { .. }
            | MessageKey::ExportNotEnoughSpace { .. }
            | MessageKey::ExportDestReadOnly
            | MessageKey::ExportWorkingFolderUnset
            | MessageKey::WorkingFolderCreateFailed
            | MessageKey::WorkingFolderReadOnly
            | MessageKey::ExportSourceChanged { .. }
            | MessageKey::ExportDiskFull
            | MessageKey::ExportCancelled
            | MessageKey::ExportFailed { .. }
            | MessageKey::ExportLogFailed { .. }
            | MessageKey::ExportSkippedExisting { .. }
            | MessageKey::ExportChaptersSkipped { .. }
            | MessageKey::ExportAvOffset { .. }
            | MessageKey::ExportHdrNotice
            | MessageKey::ExportCropShows { .. }
            | MessageKey::ExportRotationLost { .. }
            | MessageKey::ExportContainerChanged { .. }
            | MessageKey::ExportUnsupportedMedia
            | MessageKey::ExportMuxFailed
            | MessageKey::ObjectsModel
            | MessageKey::ObjectsMedia
            | MessageKey::SplitNoKeyframe
            | MessageKey::SplitJumpsBack
            | MessageKey::SplitIncomplete
            | MessageKey::SplitTracksChange
            | MessageKey::SessionProjectNewer { .. }
            | MessageKey::SplitTooShort
            | MessageKey::ToolInputChanged { .. }
            | MessageKey::ToolInputUnreadable { .. }
            | MessageKey::ToolNeedsFolder
            | MessageKey::ToolOutputIsSource { .. }
            | MessageKey::ToolStreamUnsupported { .. }
            | MessageKey::ToolStreamDropped { .. }
            | MessageKey::ToolMergeNeedsTwo
            | MessageKey::ToolNoSilenceEncoder { .. }
            | MessageKey::ToolTrackIncompatible { .. }
            | MessageKey::ToolTrackEmpty
            | MessageKey::ToolInputNotReady
            | MessageKey::ToolMatchRules
            | MessageKey::ToolHdrMix
            | MessageKey::ToolNoEncoder { .. }
            | MessageKey::ToolEncoderFailed { .. }
            | MessageKey::ToolToneMapUnavailable
            | MessageKey::ToolInterlaced { .. }
            | MessageKey::ToolEstimateTooLarge
            | MessageKey::ToolNoVideo { .. }
            | MessageKey::ToolHiddenFrames { .. }
            | MessageKey::ToolCropShows { .. }
            | MessageKey::ToolClockRestart { .. }
            | MessageKey::ToolNotCarried { .. }
            | MessageKey::ToolChaptersNotCarried { .. }
            | MessageKey::ChaptersTooFew
            | MessageKey::ChaptersTooShort { .. }
            | MessageKey::ChaptersNotAtZero
            | MessageKey::ChaptersMergedTimes
            | MessageKey::JobFailed { .. }
            | MessageKey::DetectNoAudio { .. }
            | MessageKey::ToolContainerLoses { .. }
            | MessageKey::ToolShapeUnsupported { .. }
            | MessageKey::ToolTransformInterlaced { .. }
            | MessageKey::ToolRotationIgnored { .. }
            | MessageKey::ToolCropIgnored { .. }
            | MessageKey::ToolDolbyVisionLost { .. }
            | MessageKey::ToolSecondViewLost { .. }
            | MessageKey::ToolToneMapped { .. }
            | MessageKey::ToolPixelFormat { .. }
            | MessageKey::ToolAudioResampled { .. }
            | MessageKey::ToolTooManyChannels { .. }
            | MessageKey::ToolSubtitleStyles { .. }
            | MessageKey::ToolReplaces { .. }
            | MessageKey::ExportJoinMatched { .. }
            | MessageKey::ExportDownmixed { .. }
            | MessageKey::ToolNoTwoPass { .. }
            | MessageKey::ToolMatchTarget { .. }
            | MessageKey::ToolDownmixed { .. }
            | MessageKey::ToolCopyMismatch { .. }
            | MessageKey::ToolSdrToHdr => None,
        }
    }

    pub fn args(&self) -> Vec<(&'static str, String)> {
        let n = |v: usize| v.to_string();
        match self {
            MessageKey::MediaOpen
            | MessageKey::MediaNotFound
            | MessageKey::MediaNoPermission
            | MessageKey::MediaUnrecognized
            | MessageKey::MediaNoStreams
            | MessageKey::MediaSeek
            | MessageKey::MediaDecode
            | MessageKey::MediaTruncatedPartial
            | MessageKey::MediaTruncated
            | MessageKey::MediaIo
            | MessageKey::MediaHwFailed
            | MessageKey::MediaBadSpeed
            | MessageKey::EditNoVideo
            | MessageKey::CaptureFailed
            | MessageKey::CaptureNotWritten
            | MessageKey::EditLastSegmentOpen
            | MessageKey::EditNothingSelected
            | MessageKey::EditEndNotAfterStart
            | MessageKey::EditPlayheadInEarlierClip
            | MessageKey::EditStartAtOrAfterDuration
            | MessageKey::EditSplitOutside
            | MessageKey::NamesSameAsSource
            | MessageKey::NamesSourceHasNoName
            | MessageKey::NameTooLongTruncated
            | MessageKey::NameInvalidCharsReplaced
            | MessageKey::PreviewBadMagic
            | MessageKey::PreviewBadHeader
            | MessageKey::PreviewTruncated
            | MessageKey::PreviewInvalidFramesPerMinute
            | MessageKey::PreviewIo
            | MessageKey::AudioNoDevice
            | MessageKey::AudioDeviceNotFound
            | MessageKey::AudioOpenFailed
            | MessageKey::AudioExclusiveBusy
            | MessageKey::AudioExclusiveFailed
            | MessageKey::PlayerHwFallback
            | MessageKey::PlayerAudioDeviceLost
            | MessageKey::RemoteUnreachable
            | MessageKey::RemoteTimeout
            | MessageKey::RemoteAuth
            | MessageKey::RemoteNotFound
            | MessageKey::RemoteTls
            | MessageKey::RemoteServer
            | MessageKey::RemoteChanged
            | MessageKey::RemoteCache
            | MessageKey::UrlUnsupported
            | MessageKey::CacheCleared
            | MessageKey::EditNothingLeft
            | MessageKey::RemoteConfirm
            | MessageKey::PlayerOpenFailed
            | MessageKey::PlayerNoVideo
            | MessageKey::PlayerBadPlaylist
            | MessageKey::PlayerDecodeFailed
            | MessageKey::PlayerBadSpeed
            | MessageKey::PlayerBadAudioTrack
            | MessageKey::SessionBusyOpening
            | MessageKey::SessionProjectUnreadable
            | MessageKey::SessionAutosaveFailed
            | MessageKey::SessionRecoveryFailed
            | MessageKey::SessionSaveFailed
            | MessageKey::SessionSettingsSaveFailed
            | MessageKey::SessionExistingProjectBacked
            | MessageKey::SessionSidecarNotWritable
            | MessageKey::SessionFolderNoVideos
            | MessageKey::SessionAddFailed
            | MessageKey::SessionInternalError
            | MessageKey::ExportUnavailable
            | MessageKey::ExportNoSegments
            | MessageKey::ExportConsentRequired
            | MessageKey::ExportDestReadOnly
            | MessageKey::ExportWorkingFolderUnset
            | MessageKey::WorkingFolderCreateFailed
            | MessageKey::WorkingFolderReadOnly
            | MessageKey::ExportDiskFull
            | MessageKey::ExportCancelled
            | MessageKey::ExportHdrNotice
            | MessageKey::ExportUnsupportedMedia
            | MessageKey::ExportMuxFailed
            | MessageKey::ObjectsModel
            | MessageKey::ObjectsMedia
            | MessageKey::SplitNoKeyframe
            | MessageKey::SplitJumpsBack
            | MessageKey::SplitIncomplete
            | MessageKey::SplitTracksChange
            | MessageKey::SessionProjectNewer { .. }
            | MessageKey::SplitTooShort
            | MessageKey::ToolNeedsFolder
            | MessageKey::ToolMergeNeedsTwo
            | MessageKey::ToolTrackEmpty
            | MessageKey::ToolInputNotReady
            | MessageKey::ToolMatchRules
            | MessageKey::ToolHdrMix
            | MessageKey::ToolToneMapUnavailable
            | MessageKey::ToolEstimateTooLarge
            | MessageKey::ChaptersTooFew
            | MessageKey::ChaptersNotAtZero
            | MessageKey::ChaptersMergedTimes => Vec::new(),
            MessageKey::ToolInputChanged { name }
            | MessageKey::CaptureSaved { name }
            | MessageKey::ToolInputUnreadable { name }
            | MessageKey::ToolOutputIsSource { name }
            | MessageKey::ToolInterlaced { name }
            | MessageKey::ToolTransformInterlaced { name }
            | MessageKey::ToolNoVideo { name }
            | MessageKey::ToolSubtitleStyles { name }
            | MessageKey::ToolReplaces { name }
            | MessageKey::ToolHiddenFrames { name }
            | MessageKey::ToolClockRestart { name }
            | MessageKey::ToolNotCarried { name }
            | MessageKey::ToolChaptersNotCarried { name }
            | MessageKey::ChaptersTooShort { name }
            | MessageKey::JobFailed { name }
            | MessageKey::MarkersNotSaved { name }
            | MessageKey::DetectNoAudio { name }
            | MessageKey::LlcImported { name }
            | MessageKey::LlcUnusable { name } => vec![("name", name.clone())],
            MessageKey::ExportJoinMatched { clip } => vec![("clip", clip.clone())],
            MessageKey::ExportDownmixed { clip, from, to } => vec![
                ("clip", clip.clone()),
                ("from", from.to_string()),
                ("to", to.to_string()),
            ],
            MessageKey::ExportCropShows { container }
            | MessageKey::ExportRotationLost { container } => {
                vec![("container", container.clone())]
            }
            MessageKey::ToolContainerLoses { name, container }
            | MessageKey::ToolShapeUnsupported { name, container }
            | MessageKey::ToolCropShows { name, container } => {
                vec![("name", name.clone()), ("container", container.clone())]
            }
            MessageKey::ToolRotationIgnored {
                name,
                container,
                player,
            } => vec![
                ("name", name.clone()),
                ("container", container.clone()),
                ("player", player.clone()),
            ],
            MessageKey::ToolCropIgnored { name, player } => {
                vec![("name", name.clone()), ("player", player.clone())]
            }
            MessageKey::ToolStreamUnsupported {
                name,
                stream,
                container,
            } => vec![
                ("name", name.clone()),
                ("stream", stream.clone()),
                ("container", container.clone()),
            ],
            MessageKey::ToolDolbyVisionLost { name }
            | MessageKey::ToolSecondViewLost { name }
            | MessageKey::ToolToneMapped { name } => {
                vec![("name", name.clone())]
            }
            MessageKey::ToolPixelFormat { name, from, to } => vec![
                ("name", name.clone()),
                ("from", from.clone()),
                ("to", to.clone()),
            ],
            MessageKey::ToolAudioResampled { name, rate } => {
                vec![("name", name.clone()), ("rate", rate.to_string())]
            }
            MessageKey::ToolTooManyChannels { name, codec } => {
                vec![("name", name.clone()), ("codec", codec.clone())]
            }
            MessageKey::ToolNoTwoPass { encoder } => vec![("encoder", encoder.clone())],
            MessageKey::ToolMatchTarget { size, fps } => {
                vec![("size", size.clone()), ("fps", fps.clone())]
            }
            MessageKey::PlayerAudioUnplayable { channels } => {
                vec![("channels", channels.to_string())]
            }
            MessageKey::ToolDownmixed { name, channels } => {
                vec![("name", name.clone()), ("channels", channels.to_string())]
            }
            MessageKey::ToolCopyMismatch { name } => vec![("name", name.clone())],
            MessageKey::ToolSdrToHdr => Vec::new(),
            MessageKey::ToolStreamDropped { name, stream }
            | MessageKey::ToolTrackIncompatible { name, stream } => {
                vec![("name", name.clone()), ("stream", stream.clone())]
            }
            MessageKey::ToolNoSilenceEncoder { codec } | MessageKey::ToolNoEncoder { codec } => {
                vec![("codec", codec.clone())]
            }
            MessageKey::ToolEncoderFailed { encoder } => vec![("encoder", encoder.clone())],
            MessageKey::SegmentsWithoutEnd { count } => vec![("count", n(*count))],
            MessageKey::SessionSegmentsSkipped { count }
            | MessageKey::SessionFolderSkipped { count }
            | MessageKey::MarkersFound { count } => vec![("count", n(*count))],
            MessageKey::TemplateUnknownVariable { name, start, end } => {
                vec![
                    ("name", name.clone()),
                    ("start", n(*start)),
                    ("end", n(*end)),
                ]
            }
            MessageKey::TemplateUnterminated { start, end }
            | MessageKey::TemplateEmpty { start, end }
            | MessageKey::TemplateDuplicateNames { start, end }
            | MessageKey::TemplateSameAsSource { start, end } => {
                vec![("start", n(*start)), ("end", n(*end))]
            }
            MessageKey::NamesDuplicate { names } => {
                vec![("count", n(names.len())), ("names", names.join(", "))]
            }
            MessageKey::PathTooLongBytes { limit, actual }
            | MessageKey::PathTooLongUtf16 { limit, actual } => {
                vec![("limit", n(*limit)), ("actual", n(*actual))]
            }
            MessageKey::FileTooLarge { limit, actual } => {
                vec![("limit", limit.to_string()), ("actual", actual.to_string())]
            }
            MessageKey::PreviewTooManyFrames { count } => vec![("count", n(*count))],
            MessageKey::ExportOpenSegments { names, .. } => vec![("names", names.clone())],
            MessageKey::ExportEmptySegment { name }
            | MessageKey::ExportSegmentUnsupported { name }
            | MessageKey::ExportExactOpenGop { name }
            | MessageKey::ExportExactNoEncoder { name }
            | MessageKey::ExportExactFormat { name }
            | MessageKey::ExportExactDynamicHdr { name }
            | MessageKey::ExportExactMultiview { name }
            | MessageKey::ExportExactNoCleanStart { name }
            | MessageKey::ExportFailed { name }
            | MessageKey::ExportLogFailed { name }
            | MessageKey::ExportSkippedExisting { name } => vec![("name", name.clone())],
            MessageKey::ExportMergeVideo { clip, detail }
            | MessageKey::ExportMergeAudio { clip, detail } => {
                vec![("clip", clip.clone()), ("detail", detail.clone())]
            }
            MessageKey::ExportMergeStreams { clip }
            | MessageKey::ExportMergeRotation { clip }
            | MessageKey::ExportMergeAspect { clip }
            | MessageKey::ExportMergeColor { clip }
            | MessageKey::ExportMergeOpenGop { clip } => vec![("clip", clip.clone())],
            MessageKey::ExportStreamUnsupported {
                stream,
                codec,
                container,
            } => vec![
                ("stream", stream.clone()),
                ("codec", codec.clone()),
                ("container", container.clone()),
            ],
            MessageKey::ExportNotEnoughSpace { needed, free } => {
                vec![("needed", needed.clone()), ("free", free.clone())]
            }
            MessageKey::ExportSourceChanged { clip } => vec![("clip", clip.clone())],
            MessageKey::ExportChaptersSkipped { container } => {
                vec![("container", container.clone())]
            }
            MessageKey::ExportAvOffset { ms } => vec![("ms", ms.to_string())],
            MessageKey::ExportContainerChanged { wanted, used } => {
                vec![("wanted", wanted.clone()), ("used", used.clone())]
            }
            MessageKey::ExportDone { count } => vec![("count", n(*count))],
        }
    }
}

impl From<RemoteError> for MessageKey {
    fn from(e: RemoteError) -> Self {
        match e {
            RemoteError::Unreachable => MessageKey::RemoteUnreachable,
            RemoteError::Timeout => MessageKey::RemoteTimeout,
            RemoteError::Auth => MessageKey::RemoteAuth,
            RemoteError::NotFound => MessageKey::RemoteNotFound,
            RemoteError::Tls => MessageKey::RemoteTls,
            RemoteError::Server => MessageKey::RemoteServer,
            RemoteError::Changed => MessageKey::RemoteChanged,
            RemoteError::Cache => MessageKey::RemoteCache,
            RemoteError::Cancelled => MessageKey::MediaIo,
            RemoteError::DiskFull => MessageKey::ExportDiskFull,
            RemoteError::Confirm => MessageKey::RemoteConfirm,
        }
    }
}

impl From<MediaError> for MessageKey {
    fn from(e: MediaError) -> Self {
        match e {
            MediaError::Open => MessageKey::MediaOpen,
            MediaError::NotFound => MessageKey::MediaNotFound,
            MediaError::Denied => MessageKey::MediaNoPermission,
            MediaError::Unrecognized => MessageKey::MediaUnrecognized,
            MediaError::NoStreams | MediaError::NoVideo => MessageKey::MediaNoStreams,
            MediaError::Seek => MessageKey::MediaSeek,
            MediaError::Decode => MessageKey::MediaDecode,
            MediaError::Truncated { partial: true } => MessageKey::MediaTruncatedPartial,
            MediaError::Truncated { partial: false } => MessageKey::MediaTruncated,
            MediaError::Io => MessageKey::MediaIo,
            MediaError::HwFailed => MessageKey::MediaHwFailed,
            MediaError::BadSpeed => MessageKey::MediaBadSpeed,
            MediaError::Cancelled => MessageKey::ExportCancelled,
            MediaError::DiskFull => MessageKey::ExportDiskFull,
            MediaError::Unsupported => MessageKey::ExportUnsupportedMedia,
            MediaError::Mux => MessageKey::ExportMuxFailed,
            // The caller knows the file's name and says so with the Tool keys.
            MediaError::HiddenFrames { .. } | MediaError::ClockRestart { .. } => {
                MessageKey::ExportUnsupportedMedia
            }
        }
    }
}

impl From<EditRejected> for MessageKey {
    fn from(e: EditRejected) -> Self {
        match e {
            EditRejected::NoVideo => MessageKey::EditNoVideo,
            EditRejected::LastSegmentOpen => MessageKey::EditLastSegmentOpen,
            EditRejected::NothingSelected => MessageKey::EditNothingSelected,
            EditRejected::EndNotAfterStart => MessageKey::EditEndNotAfterStart,
            EditRejected::PlayheadInEarlierClip => MessageKey::EditPlayheadInEarlierClip,
            EditRejected::StartAtOrAfterDuration => MessageKey::EditStartAtOrAfterDuration,
            EditRejected::NotInsideSegment => MessageKey::EditSplitOutside,
            EditRejected::NothingLeft => MessageKey::EditNothingLeft,
            EditRejected::NoSplitPoint => MessageKey::SplitNoKeyframe,
        }
    }
}

impl From<TemplateIssue> for MessageKey {
    fn from(issue: TemplateIssue) -> Self {
        let (start, end) = (issue.span.start, issue.span.end);
        match issue.kind {
            TemplateIssueKind::UnknownVariable(name) => {
                MessageKey::TemplateUnknownVariable { name, start, end }
            }
            TemplateIssueKind::Unterminated => MessageKey::TemplateUnterminated { start, end },
            TemplateIssueKind::Empty => MessageKey::TemplateEmpty { start, end },
            TemplateIssueKind::DuplicateNames => MessageKey::TemplateDuplicateNames { start, end },
            TemplateIssueKind::SameAsSource => MessageKey::TemplateSameAsSource { start, end },
        }
    }
}

impl From<NamesError> for MessageKey {
    fn from(e: NamesError) -> Self {
        match e {
            NamesError::Template(issue) => issue.into(),
            NamesError::DuplicateNames { names } => MessageKey::NamesDuplicate { names },
            NamesError::SameAsSource => MessageKey::NamesSameAsSource,
            NamesError::SourceHasNoName => MessageKey::NamesSourceHasNoName,
        }
    }
}

impl From<NameProblem> for MessageKey {
    fn from(p: NameProblem) -> Self {
        match p {
            NameProblem::TooLongTruncated => MessageKey::NameTooLongTruncated,
            NameProblem::InvalidCharsReplaced => MessageKey::NameInvalidCharsReplaced,
        }
    }
}

impl From<PathProblem> for MessageKey {
    fn from(p: PathProblem) -> Self {
        match p {
            PathProblem::TooLong {
                unit: LengthUnit::Utf8Bytes,
                limit,
                actual,
            } => MessageKey::PathTooLongBytes { limit, actual },
            PathProblem::TooLong {
                unit: LengthUnit::Utf16Units,
                limit,
                actual,
            } => MessageKey::PathTooLongUtf16 { limit, actual },
        }
    }
}

impl From<FileSizeProblem> for MessageKey {
    fn from(p: FileSizeProblem) -> Self {
        match p {
            FileSizeProblem::TooLarge { limit, actual } => {
                MessageKey::FileTooLarge { limit, actual }
            }
        }
    }
}

impl From<PreviewError> for MessageKey {
    fn from(e: PreviewError) -> Self {
        match e {
            PreviewError::BadMagic => MessageKey::PreviewBadMagic,
            PreviewError::BadHeader => MessageKey::PreviewBadHeader,
            PreviewError::Truncated => MessageKey::PreviewTruncated,
            PreviewError::HeaderTooLarge { frames } => {
                MessageKey::PreviewTooManyFrames { count: frames }
            }
            PreviewError::InvalidFramesPerMinute => MessageKey::PreviewInvalidFramesPerMinute,
            PreviewError::Io(_) => MessageKey::PreviewIo,
        }
    }
}
