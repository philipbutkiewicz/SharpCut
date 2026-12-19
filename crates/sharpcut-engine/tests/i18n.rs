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

// Add a new variant to the match with the next index and bump VARIANT_COUNT;
// the guard test then fails until all_keys() lists a sample for it.
const VARIANT_COUNT: usize = 167;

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
        EditDuplicateStart => 8,
        EditLastSegmentOpen => 9,
        EditNothingSelected => 10,
        EditEndNotAfterStart => 12,
        EditPlayheadInEarlierClip => 149,
        EditStartAtOrAfterDuration => 13,
        EditSplitOutside => 78,
        SegmentsWithoutEnd { .. } => 14,
        TemplateUnknownVariable { .. } => 15,
        TemplateUnterminated { .. } => 16,
        TemplateEmpty { .. } => 17,
        TemplateDuplicateNames { .. } => 18,
        TemplateSameAsSource { .. } => 19,
        NamesDuplicate { .. } => 20,
        NamesSameAsSource => 21,
        NamesSourceHasNoName => 22,
        NameTooLongTruncated => 23,
        NameInvalidCharsReplaced => 24,
        PathTooLongBytes { .. } => 25,
        PathTooLongUtf16 { .. } => 26,
        FileTooLarge { .. } => 27,
        PreviewBadMagic => 28,
        PreviewBadHeader => 29,
        PreviewTruncated => 30,
        PreviewTooManyFrames { .. } => 31,
        PreviewInvalidFramesPerMinute => 32,
        PreviewIo => 33,
        AudioNoDevice => 34,
        AudioDeviceNotFound => 35,
        AudioOpenFailed => 36,
        AudioExclusiveBusy => 154,
        AudioExclusiveFailed => 155,
        MediaHwFailed => 37,
        MediaBadSpeed => 38,
        PlayerHwFallback => 39,
        PlayerAudioDeviceLost => 40,
        PlayerOpenFailed => 41,
        PlayerNoVideo => 42,
        PlayerEnded => 43,
        PlayerBadPlaylist => 44,
        PlayerDecodeFailed => 45,
        SessionBusyOpening => 46,
        SessionProjectUnreadable => 47,
        SessionAutosaveFailed => 48,
        SessionSaveFailed => 49,
        SessionSettingsSaveFailed => 50,
        SessionAddFailed => 53,
        SessionInternalError => 148,
        SessionSegmentsSkipped { .. } => 54,
        SessionExistingProjectBacked => 55,
        SessionSidecarNotWritable => 56,
        PlayerBadSpeed => 51,
        PlayerBadAudioTrack => 52,
        ExportUnavailable => 57,
        ExportNoSegments => 58,
        ExportOpenSegments { .. } => 59,
        ExportEmptySegment { .. } => 60,
        ExportMergeVideo { .. } => 61,
        ExportMergeAudio { .. } => 85,
        ExportMergeStreams { .. } => 79,
        ExportMergeRotation { .. } => 80,
        ExportMergeAspect { .. } => 81,
        ExportMergeColor { .. } => 82,
        ExportMergeOpenGop { .. } => 83,
        ExportExactOpenGop { .. } => 84,
        ExportStreamUnsupported { .. } => 62,
        ExportConsentRequired => 63,
        ExportSegmentUnsupported { .. } => 64,
        ExportNotEnoughSpace { .. } => 65,
        ExportDestReadOnly => 66,
        ExportWorkingFolderUnset => 67,
        WorkingFolderCreateFailed => 165,
        WorkingFolderReadOnly => 166,
        ExportSourceChanged { .. } => 68,
        ExportDiskFull => 69,
        ExportCancelled => 70,
        ExportFailed { .. } => 71,
        ExportChaptersSkipped { .. } => 72,
        ExportAvOffset { .. } => 73,
        ExportHdrNotice => 74,
        ExportContainerChanged { .. } => 161,
        ExportDone { .. } => 75,
        ExportUnsupportedMedia => 76,
        ExportMuxFailed => 77,
        ExportLogFailed { .. } => 11,
        SessionFolderSkipped { .. } => 86,
        SessionFolderNoVideos => 87,
        RemoteUnreachable => 88,
        RemoteTimeout => 89,
        RemoteAuth => 90,
        RemoteNotFound => 91,
        RemoteTls => 92,
        RemoteServer => 93,
        RemoteChanged => 94,
        RemoteCache => 95,
        UrlUnsupported => 96,
        CacheCleared => 97,
        RemoteConfirm => 98,
        ToolInputChanged { .. } => 99,
        ToolInputUnreadable { .. } => 100,
        ToolNeedsFolder => 101,
        ToolOutputIsSource { .. } => 102,
        ToolStreamUnsupported { .. } => 103,
        ToolStreamDropped { .. } => 104,
        ToolMergeNeedsTwo => 105,
        ToolNoSilenceEncoder { .. } => 106,
        ToolTrackIncompatible { .. } => 107,
        ToolTrackEmpty => 108,
        ToolMatchRules => 109,
        ToolHdrMix => 110,
        ToolNoEncoder { .. } => 111,
        ToolEncoderFailed { .. } => 112,
        ToolToneMapUnavailable => 113,
        ToolInterlaced { .. } => 114,
        ToolEstimateTooLarge => 115,
        ChaptersTooFew => 116,
        ChaptersTooShort { .. } => 117,
        ChaptersNotAtZero => 118,
        ChaptersMergedTimes => 119,
        JobFailed { .. } => 120,
        ToolContainerLoses { .. } => 121,
        ToolShapeUnsupported { .. } => 122,
        ToolNoVideo { .. } => 123,
        ToolHiddenFrames { .. } => 124,
        ToolClockRestart { .. } => 125,
        ToolNotCarried { .. } => 126,
        ToolChaptersNotCarried { .. } => 127,
        ToolDolbyVisionLost { .. } => 128,
        ToolToneMapped { .. } => 129,
        ToolPixelFormat { .. } => 130,
        ToolAudioResampled { .. } => 131,
        ToolTooManyChannels { .. } => 132,
        ToolNoTwoPass { .. } => 133,
        ToolSubtitleStyles { .. } => 134,
        ToolInputNotReady => 135,
        ToolReplaces { .. } => 136,
        ExportJoinMatched { .. } => 137,
        ExportDownmixed { .. } => 138,
        ToolMatchTarget { .. } => 139,
        ToolDownmixed { .. } => 140,
        ToolCopyMismatch { .. } => 141,
        DetectNoAudio { .. } => 150,
        ToolSdrToHdr => 142,
        ExportExactNoEncoder { .. } => 143,
        ExportExactFormat { .. } => 144,
        ExportExactDynamicHdr { .. } => 145,
        ExportExactMultiview { .. } => 146,
        ExportExactNoCleanStart { .. } => 147,
        MarkersFound { .. } => 151,
        MarkersNotSaved { .. } => 152,
        EditNothingLeft => 153,
        ObjectsModel => 156,
        ObjectsMedia => 157,
        LlcImported { .. } => 158,
        LlcUnusable { .. } => 159,
        ExportSkippedExisting { .. } => 160,
        CaptureFailed => 162,
        CaptureNotWritten => 163,
        CaptureSaved { .. } => 164,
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
        MediaNoStreams,
        MediaSeek,
        MediaDecode,
        MediaTruncatedPartial,
        MediaTruncated,
        MediaIo,
        MediaHwFailed,
        MediaBadSpeed,
        EditNoVideo,
        EditDuplicateStart,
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
        PlayerOpenFailed,
        PlayerNoVideo,
        PlayerEnded,
        PlayerBadPlaylist,
        PlayerDecodeFailed,
        SessionBusyOpening,
        SessionProjectUnreadable,
        SessionAutosaveFailed,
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
        ExportContainerChanged {
            wanted: s("a"),
            used: s("b"),
        },
        ExportDone { count: 2 },
        ExportUnsupportedMedia,
        ExportMuxFailed,
        ObjectsModel,
        ObjectsMedia,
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
        ToolDolbyVisionLost { name: s("a") },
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

// Msgids whose template reference is an export message or export UI file, or
// that mention exporting.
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
    // scripts/i18n.sh needs bash, perl and gettext: a macOS and Linux developer tool.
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
