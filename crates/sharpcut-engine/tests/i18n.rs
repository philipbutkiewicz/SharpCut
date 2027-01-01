use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;

use sharpcut_engine::MessageKey;

const LANGS: [&str; 3] = ["en", "pl", "ja"];

fn nplurals(lang: &str) -> usize {
    match lang {
        "en" => 2,
        "pl" => 3,
        "ja" => 1,
        _ => unreachable!(),
    }
}

#[derive(Debug)]
struct Entry {
    ctx: Option<String>,
    msgid: String,
    plural: Option<String>,
    msgstr: Vec<String>,
    fuzzy: bool,
}

struct Catalog {
    header: String,
    entries: Vec<Entry>,
}

fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('"') => out.push('"'),
            Some('\\') => out.push('\\'),
            other => panic!("unsupported escape \\{other:?}"),
        }
    }
    out
}

fn quoted(rest: &str) -> String {
    let rest = rest.trim();
    assert!(
        rest.len() >= 2 && rest.starts_with('"') && rest.ends_with('"'),
        "bad string literal: {rest}"
    );
    unescape(&rest[1..rest.len() - 1])
}

fn parse(path: &PathBuf) -> Result<Catalog, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut entries: Vec<Entry> = Vec::new();
    let mut cur: Option<Entry> = None;
    let mut fuzzy_next = false;
    let mut ctx: Option<String> = None;
    // 0 = msgid, 1 = msgid_plural, 2 = msgstr[idx]
    let mut target: Option<(u8, usize)> = None;
    let flush = |cur: &mut Option<Entry>, entries: &mut Vec<Entry>| {
        if let Some(e) = cur.take() {
            entries.push(e);
        }
    };
    for (n, line) in text.lines().enumerate() {
        let err = |m: &str| format!("{}:{}: {m}", path.display(), n + 1);
        let line = line.trim_end();
        if line.is_empty() {
            flush(&mut cur, &mut entries);
            target = None;
            fuzzy_next = false;
        } else if let Some(c) = line.strip_prefix('#') {
            if cur.is_some() && target.is_some() {
                flush(&mut cur, &mut entries);
                fuzzy_next = false;
            }
            if c.starts_with(',') && c.contains("fuzzy") {
                fuzzy_next = true;
            }
        } else if let Some(rest) = line.strip_prefix("msgid_plural ") {
            let e = cur
                .as_mut()
                .ok_or_else(|| err("msgid_plural without msgid"))?;
            e.plural = Some(quoted(rest));
            target = Some((1, 0));
        } else if let Some(rest) = line.strip_prefix("msgctxt ") {
            flush(&mut cur, &mut entries);
            ctx = Some(quoted(rest));
            target = None;
        } else if let Some(rest) = line.strip_prefix("msgid ") {
            flush(&mut cur, &mut entries);
            cur = Some(Entry {
                ctx: ctx.take(),
                msgid: quoted(rest),
                plural: None,
                msgstr: Vec::new(),
                fuzzy: fuzzy_next,
            });
            target = Some((0, 0));
        } else if let Some(rest) = line.strip_prefix("msgstr[") {
            let (idx, val) = rest.split_once("] ").ok_or_else(|| err("bad msgstr[n]"))?;
            let idx: usize = idx.parse().map_err(|_| err("bad plural index"))?;
            let e = cur.as_mut().ok_or_else(|| err("msgstr without msgid"))?;
            if idx != e.msgstr.len() {
                return Err(err("plural indexes out of order"));
            }
            e.msgstr.push(quoted(val));
            target = Some((2, idx));
        } else if let Some(rest) = line.strip_prefix("msgstr ") {
            let e = cur.as_mut().ok_or_else(|| err("msgstr without msgid"))?;
            e.msgstr.push(quoted(rest));
            target = Some((2, 0));
        } else if line.starts_with('"') {
            let e = cur
                .as_mut()
                .ok_or_else(|| err("continuation without entry"))?;
            let piece = quoted(line);
            match target.ok_or_else(|| err("continuation without keyword"))? {
                (0, _) => e.msgid.push_str(&piece),
                (1, _) => e.plural.as_mut().unwrap().push_str(&piece),
                (_, i) => e.msgstr[i].push_str(&piece),
            }
        } else {
            return Err(err("unrecognised line"));
        }
    }
    flush(&mut cur, &mut entries);
    let first = entries.first().ok_or("empty catalog")?;
    if !first.msgid.is_empty() {
        return Err(format!("{}: missing header entry", path.display()));
    }
    let header = first.msgstr.first().cloned().unwrap_or_default();
    entries.remove(0);
    for e in &entries {
        let expect = if e.plural.is_some() { None } else { Some(1) };
        if e.msgstr.is_empty() || expect.is_some_and(|x| e.msgstr.len() != x) {
            return Err(format!(
                "{}: bad msgstr count for {:?}",
                path.display(),
                e.msgid
            ));
        }
    }
    Ok(Catalog { header, entries })
}

fn catalog_path(file: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../i18n")
        .join(file)
}

fn load(lang: &str) -> Catalog {
    parse(&catalog_path(&format!("{lang}.po"))).unwrap_or_else(|e| panic!("{e}"))
}

fn placeholders(s: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut rest = s;
    while let Some(i) = rest.find('{') {
        let after = &rest[i + 1..];
        if let Some(j) = after.find('}') {
            let name = &after[..j];
            if !name.is_empty() && name.chars().all(|c| c.is_ascii_lowercase() || c == '_') {
                out.insert(name.to_string());
            }
            rest = &after[j + 1..];
        } else {
            break;
        }
    }
    out
}

// A new variant gets an arm with the next index and bumps this; then `all_keys()` needs a sample.
const VARIANT_COUNT: usize = 183;

fn variant_index(k: &MessageKey) -> usize {
    use MessageKey::*;
    match k {
        MediaOpen => 0,
        MediaNoStreams => 1,
        MediaSeek => 2,
        MediaDecode => 3,
        MediaTruncatedPartial => 4,
        MediaTruncated => 5,
        MediaIo => 6,
        EditNoVideo => 7,
        EditLastSegmentOpen => 8,
        EditNothingSelected => 9,
        EditEndNotAfterStart => 11,
        EditPlayheadInEarlierClip => 148,
        EditStartAtOrAfterDuration => 12,
        EditSplitOutside => 77,
        SegmentsWithoutEnd { .. } => 13,
        TemplateUnknownVariable { .. } => 14,
        TemplateUnterminated { .. } => 15,
        TemplateEmpty { .. } => 16,
        TemplateDuplicateNames { .. } => 17,
        TemplateSameAsSource { .. } => 18,
        NamesDuplicate { .. } => 19,
        NamesSameAsSource => 20,
        NamesSourceHasNoName => 21,
        NameTooLongTruncated => 22,
        NameInvalidCharsReplaced => 23,
        PathTooLongBytes { .. } => 24,
        PathTooLongUtf16 { .. } => 25,
        FileTooLarge { .. } => 26,
        PreviewBadMagic => 27,
        PreviewBadHeader => 28,
        PreviewTruncated => 29,
        PreviewTooManyFrames { .. } => 30,
        PreviewInvalidFramesPerMinute => 31,
        PreviewIo => 32,
        AudioNoDevice => 33,
        AudioDeviceNotFound => 34,
        AudioOpenFailed => 35,
        AudioExclusiveBusy => 153,
        AudioExclusiveFailed => 154,
        MediaHwFailed => 36,
        MediaBadSpeed => 37,
        PlayerHwFallback => 38,
        PlayerAudioDeviceLost => 39,
        PlayerAudioUnplayable { .. } => 170,
        PlayerOpenFailed => 40,
        PlayerNoVideo => 41,
        MediaNotFound => 42,
        MediaNoPermission => 166,
        MediaUnrecognized => 167,
        PlayerBadPlaylist => 43,
        PlayerDecodeFailed => 44,
        SessionBusyOpening => 45,
        SessionProjectUnreadable => 46,
        SessionAutosaveFailed => 47,
        SessionRecoveryFailed => 171,
        SessionSaveFailed => 48,
        SessionSettingsSaveFailed => 49,
        SessionAddFailed => 52,
        SessionInternalError => 147,
        SessionSegmentsSkipped { .. } => 53,
        SessionExistingProjectBacked => 54,
        SessionSidecarNotWritable => 55,
        PlayerBadSpeed => 50,
        PlayerBadAudioTrack => 51,
        ExportUnavailable => 56,
        ExportNoSegments => 57,
        ExportOpenSegments { .. } => 58,
        ExportEmptySegment { .. } => 59,
        ExportMergeVideo { .. } => 60,
        ExportMergeAudio { .. } => 84,
        ExportMergeStreams { .. } => 78,
        ExportMergeRotation { .. } => 79,
        ExportMergeAspect { .. } => 80,
        ExportMergeColor { .. } => 81,
        ExportMergeOpenGop { .. } => 82,
        ExportExactOpenGop { .. } => 83,
        ExportStreamUnsupported { .. } => 61,
        ExportConsentRequired => 62,
        ExportSegmentUnsupported { .. } => 63,
        ExportNotEnoughSpace { .. } => 64,
        ExportDestReadOnly => 65,
        ExportWorkingFolderUnset => 66,
        WorkingFolderCreateFailed => 164,
        WorkingFolderReadOnly => 165,
        ExportSourceChanged { .. } => 67,
        ExportDiskFull => 68,
        ExportCancelled => 69,
        ExportFailed { .. } => 70,
        ExportChaptersSkipped { .. } => 71,
        ExportAvOffset { .. } => 72,
        ExportHdrNotice => 73,
        ExportCropShows { .. } => 168,
        ExportRotationLost { .. } => 175,
        ExportContainerChanged { .. } => 160,
        ExportDone { .. } => 74,
        ExportUnsupportedMedia => 75,
        ExportMuxFailed => 76,
        ExportLogFailed { .. } => 10,
        SessionFolderSkipped { .. } => 85,
        SessionFolderNoVideos => 86,
        RemoteUnreachable => 87,
        RemoteTimeout => 88,
        RemoteAuth => 89,
        RemoteNotFound => 90,
        RemoteTls => 91,
        RemoteServer => 92,
        RemoteChanged => 93,
        RemoteCache => 94,
        UrlUnsupported => 95,
        CacheCleared => 96,
        RemoteConfirm => 97,
        ToolInputChanged { .. } => 98,
        ToolInputUnreadable { .. } => 99,
        ToolNeedsFolder => 100,
        ToolOutputIsSource { .. } => 101,
        ToolStreamUnsupported { .. } => 102,
        ToolStreamDropped { .. } => 103,
        ToolMergeNeedsTwo => 104,
        ToolNoSilenceEncoder { .. } => 105,
        ToolTrackIncompatible { .. } => 106,
        ToolTrackEmpty => 107,
        ToolMatchRules => 108,
        ToolHdrMix => 109,
        ToolNoEncoder { .. } => 110,
        ToolEncoderFailed { .. } => 111,
        ToolToneMapUnavailable => 112,
        ToolInterlaced { .. } => 113,
        ToolEstimateTooLarge => 114,
        ChaptersTooFew => 115,
        ChaptersTooShort { .. } => 116,
        ChaptersNotAtZero => 117,
        ChaptersMergedTimes => 118,
        JobFailed { .. } => 119,
        ToolContainerLoses { .. } => 120,
        ToolShapeUnsupported { .. } => 121,
        ToolTransformInterlaced { .. } => 172,
        ToolRotationIgnored { .. } => 173,
        ToolCropIgnored { .. } => 174,
        ToolNoVideo { .. } => 122,
        ToolHiddenFrames { .. } => 123,
        ToolCropShows { .. } => 169,
        ToolClockRestart { .. } => 124,
        ToolNotCarried { .. } => 125,
        ToolChaptersNotCarried { .. } => 126,
        ToolDolbyVisionLost { .. } => 127,
        ToolSecondViewLost { .. } => 176,
        ToolToneMapped { .. } => 128,
        ToolPixelFormat { .. } => 129,
        ToolAudioResampled { .. } => 130,
        ToolTooManyChannels { .. } => 131,
        ToolNoTwoPass { .. } => 132,
        ToolSubtitleStyles { .. } => 133,
        ToolInputNotReady => 134,
        ToolReplaces { .. } => 135,
        ExportJoinMatched { .. } => 136,
        ExportDownmixed { .. } => 137,
        ToolMatchTarget { .. } => 138,
        ToolDownmixed { .. } => 139,
        ToolCopyMismatch { .. } => 140,
        DetectNoAudio { .. } => 149,
        ToolSdrToHdr => 141,
        ExportExactNoEncoder { .. } => 142,
        ExportExactFormat { .. } => 143,
        ExportExactDynamicHdr { .. } => 144,
        ExportExactMultiview { .. } => 145,
        ExportExactNoCleanStart { .. } => 146,
        MarkersFound { .. } => 150,
        MarkersNotSaved { .. } => 151,
        EditNothingLeft => 152,
        ObjectsModel => 155,
        ObjectsMedia => 156,
        SplitNoKeyframe => 177,
        SplitJumpsBack => 178,
        SplitIncomplete => 179,
        SplitTracksChange => 180,
        SessionProjectNewer { .. } => 181,
        SplitTooShort => 182,
        LlcImported { .. } => 157,
        LlcUnusable { .. } => 158,
        ExportSkippedExisting { .. } => 159,
        CaptureFailed => 161,
        CaptureNotWritten => 162,
        CaptureSaved { .. } => 163,
    }
}

fn variant_name(k: &MessageKey) -> String {
    format!("{k:?}")
}

fn all_keys() -> Vec<MessageKey> {
    use MessageKey::*;
    let s = |t: &str| t.to_string();
    vec![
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
        EditLastSegmentOpen,
        EditNothingSelected,
        EditEndNotAfterStart,
        EditPlayheadInEarlierClip,
        EditStartAtOrAfterDuration,
        EditSplitOutside,
        SegmentsWithoutEnd { count: 2 },
        TemplateUnknownVariable {
            name: s("X"),
            start: 0,
            end: 4,
        },
        TemplateUnterminated { start: 0, end: 4 },
        TemplateEmpty { start: 0, end: 0 },
        TemplateDuplicateNames { start: 0, end: 4 },
        TemplateSameAsSource { start: 0, end: 4 },
        NamesDuplicate {
            names: vec![s("a"), s("b")],
        },
        NamesSameAsSource,
        NamesSourceHasNoName,
        NameTooLongTruncated,
        NameInvalidCharsReplaced,
        PathTooLongBytes {
            limit: 255,
            actual: 300,
        },
        PathTooLongUtf16 {
            limit: 260,
            actual: 300,
        },
        FileTooLarge {
            limit: 10,
            actual: 20,
        },
        PreviewBadMagic,
        PreviewBadHeader,
        PreviewTruncated,
        PreviewTooManyFrames { count: 70000 },
        PreviewInvalidFramesPerMinute,
        PreviewIo,
        AudioNoDevice,
        AudioDeviceNotFound,
        AudioOpenFailed,
        AudioExclusiveBusy,
        AudioExclusiveFailed,
        PlayerHwFallback,
        PlayerAudioDeviceLost,
        PlayerAudioUnplayable { channels: 9 },
        PlayerOpenFailed,
        PlayerNoVideo,
        PlayerBadPlaylist,
        PlayerDecodeFailed,
        SessionBusyOpening,
        SessionProjectUnreadable,
        SessionAutosaveFailed,
        SessionRecoveryFailed,
        SessionSaveFailed,
        SessionSettingsSaveFailed,
        SessionAddFailed,
        SessionInternalError,
        SessionSegmentsSkipped { count: 2 },
        SessionExistingProjectBacked,
        SessionSidecarNotWritable,
        SessionFolderSkipped { count: 2 },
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
        RemoteConfirm,
        SessionFolderNoVideos,
        PlayerBadSpeed,
        PlayerBadAudioTrack,
        ExportUnavailable,
        ExportNoSegments,
        ExportOpenSegments {
            names: s("a, b"),
            count: 2,
        },
        ExportEmptySegment { name: s("a") },
        ExportMergeVideo {
            clip: s("a"),
            detail: s("b"),
        },
        ExportMergeAudio {
            clip: s("a"),
            detail: s("b"),
        },
        ExportMergeStreams { clip: s("a") },
        ExportMergeRotation { clip: s("a") },
        ExportMergeAspect { clip: s("a") },
        ExportMergeColor { clip: s("a") },
        ExportMergeOpenGop { clip: s("a") },
        ExportExactOpenGop { name: s("a") },
        ExportExactNoEncoder { name: s("a") },
        ExportExactFormat { name: s("a") },
        ExportExactDynamicHdr { name: s("a") },
        ExportExactMultiview { name: s("a") },
        ExportExactNoCleanStart { name: s("a") },
        MarkersFound { count: 2 },
        MarkersNotSaved { name: s("a") },
        EditNothingLeft,
        ExportStreamUnsupported {
            stream: s("a"),
            codec: s("b"),
            container: s("c"),
        },
        ExportConsentRequired,
        ExportSegmentUnsupported { name: s("a") },
        ExportNotEnoughSpace {
            needed: s("1 GB"),
            free: s("0 GB"),
        },
        ExportDestReadOnly,
        ExportWorkingFolderUnset,
        WorkingFolderCreateFailed,
        WorkingFolderReadOnly,
        ExportSourceChanged { clip: s("a") },
        ExportDiskFull,
        ExportCancelled,
        ExportFailed { name: s("a") },
        ExportLogFailed { name: s("a") },
        ExportSkippedExisting { name: s("a") },
        ExportChaptersSkipped { container: s("a") },
        ExportAvOffset { ms: 12 },
        ExportHdrNotice,
        ExportCropShows { container: s("a") },
        ExportRotationLost { container: s("a") },
        ExportContainerChanged {
            wanted: s("a"),
            used: s("b"),
        },
        ExportDone { count: 2 },
        ExportUnsupportedMedia,
        ExportMuxFailed,
        ObjectsModel,
        ObjectsMedia,
        SplitNoKeyframe,
        SplitJumpsBack,
        SplitIncomplete,
        SplitTracksChange,
        SessionProjectNewer { save: false },
        SplitTooShort,
        LlcImported { name: s("a") },
        LlcUnusable { name: s("a") },
        CaptureFailed,
        CaptureNotWritten,
        CaptureSaved { name: s("a") },
        ToolInputChanged { name: s("a") },
        ToolInputUnreadable { name: s("a") },
        ToolNeedsFolder,
        ToolOutputIsSource { name: s("a") },
        ToolStreamUnsupported {
            name: s("a"),
            stream: s("a"),
            container: s("a"),
        },
        ToolStreamDropped {
            name: s("a"),
            stream: s("a"),
        },
        ToolMergeNeedsTwo,
        ToolNoSilenceEncoder { codec: s("a") },
        ToolTrackIncompatible {
            name: s("a"),
            stream: s("a"),
        },
        ToolTrackEmpty,
        ToolMatchRules,
        ToolHdrMix,
        ToolNoEncoder { codec: s("a") },
        ToolEncoderFailed { encoder: s("a") },
        ToolToneMapUnavailable,
        ToolInterlaced { name: s("a") },
        ToolEstimateTooLarge,
        ToolNoVideo { name: s("a") },
        ToolHiddenFrames { name: s("a") },
        ToolCropShows {
            name: s("a"),
            container: s("a"),
        },
        ToolClockRestart { name: s("a") },
        ToolNotCarried { name: s("a") },
        ToolChaptersNotCarried { name: s("a") },
        ChaptersTooFew,
        ChaptersTooShort { name: s("a") },
        ChaptersNotAtZero,
        ChaptersMergedTimes,
        JobFailed { name: s("a") },
        DetectNoAudio { name: s("a") },
        ToolContainerLoses {
            name: s("a"),
            container: s("a"),
        },
        ToolShapeUnsupported {
            name: s("a"),
            container: s("a"),
        },
        ToolTransformInterlaced { name: s("a") },
        ToolRotationIgnored {
            name: s("a"),
            container: s("b"),
            player: s("c"),
        },
        ToolCropIgnored {
            name: s("a"),
            player: s("c"),
        },
        ToolDolbyVisionLost { name: s("a") },
        ToolSecondViewLost { name: s("a") },
        ToolToneMapped { name: s("a") },
        ToolPixelFormat {
            name: s("a"),
            from: s("a"),
            to: s("a"),
        },
        ToolAudioResampled {
            name: s("a"),
            rate: 1,
        },
        ToolTooManyChannels {
            name: s("a"),
            codec: s("a"),
        },
        ToolNoTwoPass { encoder: s("a") },
        ToolSubtitleStyles { name: s("a") },
        ToolInputNotReady,
        ToolReplaces { name: s("a") },
        ExportJoinMatched { clip: s("a") },
        ExportDownmixed {
            clip: s("a"),
            from: 2,
            to: 1,
        },
        ToolMatchTarget {
            size: s("a"),
            fps: s("a"),
        },
        ToolDownmixed {
            name: s("a"),
            channels: 1,
        },
        ToolCopyMismatch { name: s("a") },
        ToolSdrToHdr,
    ]
}

#[test]
fn all_keys_covers_every_variant_exactly_once() {
    let mut indexes: Vec<usize> = all_keys().iter().map(variant_index).collect();
    indexes.sort_unstable();
    assert_eq!(indexes, (0..VARIANT_COUNT).collect::<Vec<_>>());
}

#[test]
fn every_message_key_has_an_entry_in_each_catalog() {
    let mut missing = Vec::new();
    for lang in LANGS {
        let cat = load(lang);
        for k in all_keys() {
            let found = cat
                .entries
                .iter()
                .find(|e| e.msgid == k.msgid() && e.plural.as_deref() == k.plural_msgid());
            match found {
                None => missing.push(format!("{lang}: {} ({:?})", variant_name(&k), k.msgid())),
                Some(e) if e.msgstr.iter().any(|m| m.is_empty()) => {
                    missing.push(format!("{lang}: {} is untranslated", variant_name(&k)))
                }
                _ => {}
            }
        }
    }
    assert!(
        missing.is_empty(),
        "missing entries:\n{}",
        missing.join("\n")
    );
}

#[test]
fn args_cover_msgid_placeholders() {
    for k in all_keys() {
        let have: BTreeSet<String> = k.args().into_iter().map(|(n, _)| n.to_string()).collect();
        let mut need = placeholders(k.msgid());
        if let Some(p) = k.plural_msgid() {
            need.extend(placeholders(p));
        }
        assert!(
            need.is_subset(&have),
            "{}: {need:?} vs {have:?}",
            variant_name(&k)
        );
    }
}

#[test]
fn catalogs_parse() {
    for lang in LANGS {
        load(lang);
    }
    parse(&catalog_path("sharpcut.pot")).unwrap_or_else(|e| panic!("{e}"));
}

#[test]
fn placeholders_match_source() {
    for lang in LANGS {
        for e in load(lang).entries {
            let mut want = placeholders(&e.msgid);
            if let Some(p) = &e.plural {
                want.extend(placeholders(p));
            }
            for (i, m) in e.msgstr.iter().enumerate() {
                let got = placeholders(m);
                assert_eq!(
                    got, want,
                    "{lang}: placeholders differ in {:?} form {i}",
                    e.msgid
                );
            }
        }
    }
}

#[test]
fn plural_forms_declared() {
    let expect = [
        ("en", "nplurals=2; plural=(n != 1);"),
        (
            "pl",
            "nplurals=3; plural=(n==1 ? 0 : n%10>=2 && n%10<=4 && (n%100<10 || n%100>=20) ? 1 : 2);",
        ),
        ("ja", "nplurals=1; plural=0;"),
    ];
    for (lang, forms) in expect {
        let cat = load(lang);
        let line = cat
            .header
            .lines()
            .find_map(|l| l.strip_prefix("Plural-Forms:"))
            .unwrap_or_else(|| panic!("{lang}: no Plural-Forms"));
        assert_eq!(line.trim().trim_end_matches('\n'), forms, "{lang}");
        for e in cat.entries.iter().filter(|e| e.plural.is_some()) {
            assert_eq!(e.msgstr.len(), nplurals(lang), "{lang}: {:?}", e.msgid);
        }
    }
}

#[test]
fn japanese_and_polish_are_not_just_english_copies() {
    for lang in ["pl", "ja"] {
        let cat = load(lang);
        let entries = &cat.entries;
        let differ = entries.iter().filter(|e| e.msgstr[0] != e.msgid).count();
        assert!(
            differ * 100 >= entries.len() * 90,
            "{lang}: only {differ} of {} entries differ from the source",
            entries.len()
        );
        assert!(
            cat.entries.iter().all(|e| !e.fuzzy),
            "{lang}: fuzzy entries"
        );
    }
}

fn export_msgids() -> BTreeSet<String> {
    let pot = std::fs::read_to_string(catalog_path("sharpcut.pot")).unwrap();
    pot.split("\n\n")
        .filter_map(|block| {
            let msgid = quoted(block.lines().find_map(|l| l.strip_prefix("msgid "))?);
            let export_ref = block
                .lines()
                .any(|l| l.starts_with("#:") && (l.contains("(Export") || l.contains("export")));
            (export_ref || msgid.contains("Export")).then_some(msgid)
        })
        .filter(|id| !id.is_empty())
        .collect()
}

fn same_as_english_allowed(lang: &str, msgid: &str) -> bool {
    matches!(msgid, "MKV" | "MOV" | "MP4" | "MPEG-TS" | "WebM")
        || matches!(
            (lang, msgid),
            ("de" | "es" | "fr" | "it", "Audio")
                | ("de" | "it", "Video")
                | ("de", "Keyframe" | "Container")
                | ("it", "Output {}")
                | ("fr", "Mode")
                | ("it" | "ja" | "ko" | "pl" | "zh-Hans", "{}%")
        )
}

#[test]
fn export_messages_are_translated_in_every_language() {
    let ids = export_msgids();
    assert!(ids.len() > 80, "only {} export msgids found", ids.len());
    let mut bad = Vec::new();
    for lang in ["de", "es", "fr", "it", "ja", "ko", "pl", "zh-Hans"] {
        let cat = load(lang);
        for id in &ids {
            let Some(e) = cat.entries.iter().find(|e| &e.msgid == id) else {
                bad.push(format!("{lang}: missing {id:?}"));
                continue;
            };
            let english = |s: &String| *s == e.msgid || e.plural.as_ref() == Some(s);
            let untranslated = e.msgstr.iter().any(|s| s.is_empty() || english(s));
            if e.fuzzy || (untranslated && !same_as_english_allowed(lang, id)) {
                bad.push(format!("{lang}: {id:?}"));
            }
        }
    }
    assert!(bad.is_empty(), "not translated:\n{}", bad.join("\n"));
}

#[test]
fn no_duplicate_msgids() {
    for lang in LANGS {
        let mut seen = HashSet::new();
        for e in load(lang).entries {
            assert!(
                seen.insert((e.ctx.clone(), e.msgid.clone())),
                "{lang}: duplicate {:?}",
                e.msgid
            );
        }
    }
    let mut seen = HashSet::new();
    for k in all_keys() {
        assert!(
            seen.insert(k.msgid()),
            "two keys share msgid {:?}",
            k.msgid()
        );
    }
}

#[test]
fn plural_messages_expose_a_count() {
    for k in all_keys() {
        assert_eq!(
            k.plural_msgid().is_some(),
            k.plural_count().is_some(),
            "{}",
            variant_name(&k)
        );
    }
}

#[test]
fn template_lists_every_message_key() {
    let pot = parse(&catalog_path("sharpcut.pot")).unwrap_or_else(|e| panic!("{e}"));
    for k in all_keys() {
        assert!(
            pot.entries
                .iter()
                .any(|e| e.msgid == k.msgid() && e.plural.as_deref() == k.plural_msgid()),
            "run scripts/i18n.sh: {} missing from sharpcut.pot",
            variant_name(&k)
        );
    }
}

#[test]
fn extraction_script_handles_slint_plural_and_context() {
    // scripts/i18n.sh needs bash, perl and gettext.
    if cfg!(windows) {
        eprintln!(
            "SKIPPED extraction_script_handles_slint_plural_and_context: scripts/i18n.sh runs on macOS and Linux only"
        );
        return;
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let out = std::process::Command::new("bash")
        .arg(root.join("scripts/i18n.sh"))
        .arg("--self-test")
        .current_dir(&root)
        .output()
        .expect("run scripts/i18n.sh");
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
