//! Engine messages are not Slint `@tr` strings: their msgids live in `messages.rs` and the
//! catalogs under `i18n/`. The catalogs are embedded and looked up at runtime, with the
//! English msgid as the fallback so a missing entry never yields an empty string.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

use sharpcut_engine::MessageKey;
use slint::SharedString;

use crate::language::Language;

const EN: &str = include_str!("../../../i18n/en.po");
const DE: &str = include_str!("../../../i18n/de.po");
const ES: &str = include_str!("../../../i18n/es.po");
const FR: &str = include_str!("../../../i18n/fr.po");
const IT: &str = include_str!("../../../i18n/it.po");
const JA: &str = include_str!("../../../i18n/ja.po");
const KO: &str = include_str!("../../../i18n/ko.po");
const PL: &str = include_str!("../../../i18n/pl.po");
const ZH_HANS: &str = include_str!("../../../i18n/zh-Hans.po");

type Catalog = HashMap<String, Vec<String>>;

fn unquote(s: &str) -> String {
    let inner = s.trim().trim_start_matches('"').trim_end_matches('"');
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

/// Maps each msgid to its msgstr forms. Fuzzy and empty entries are skipped.
fn parse(po: &str) -> Catalog {
    enum Field {
        Id,
        Plural,
        Str(usize),
    }
    let mut map = Catalog::new();
    let mut id = String::new();
    let mut forms: Vec<String> = Vec::new();
    let mut field = Field::Id;
    let mut fuzzy = false;
    let mut flush = |id: &mut String, forms: &mut Vec<String>, fuzzy: &mut bool| {
        if !id.is_empty() && !*fuzzy && forms.iter().all(|f| !f.is_empty()) && !forms.is_empty() {
            map.insert(std::mem::take(id), std::mem::take(forms));
        }
        id.clear();
        forms.clear();
        *fuzzy = false;
    };
    for line in po.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            flush(&mut id, &mut forms, &mut fuzzy);
        } else if let Some(c) = line.strip_prefix('#') {
            if c.starts_with(',') && c.contains("fuzzy") {
                fuzzy = true;
            }
        } else if line.starts_with("msgid_plural ") {
            field = Field::Plural;
        } else if let Some(r) = line.strip_prefix("msgid ") {
            if !forms.is_empty() {
                flush(&mut id, &mut forms, &mut fuzzy);
            }
            id = unquote(r);
            field = Field::Id;
        } else if let Some(r) = line.strip_prefix("msgstr[") {
            let (n, val) = r.split_once("] ").unwrap_or(("0", ""));
            let n = n.parse().unwrap_or(0);
            forms.resize(n + 1, String::new());
            forms[n] = unquote(val);
            field = Field::Str(n);
        } else if let Some(r) = line.strip_prefix("msgstr ") {
            forms = vec![unquote(r)];
            field = Field::Str(0);
        } else if line.starts_with('"') {
            let piece = unquote(line);
            match field {
                Field::Id => id.push_str(&piece),
                Field::Plural => {}
                Field::Str(n) => forms[n].push_str(&piece),
            }
        }
    }
    flush(&mut id, &mut forms, &mut fuzzy);
    map
}

fn catalog(lang: &str) -> Option<&'static Catalog> {
    static CATALOGS: [OnceLock<Catalog>; 9] = [const { OnceLock::new() }; 9];
    let (slot, source) = match lang {
        "en" => (0, EN),
        "de" => (1, DE),
        "es" => (2, ES),
        "fr" => (3, FR),
        "it" => (4, IT),
        "ja" => (5, JA),
        "ko" => (6, KO),
        "pl" => (7, PL),
        "zh-Hans" => (8, ZH_HANS),
        _ => return None,
    };
    Some(CATALOGS[slot].get_or_init(|| parse(source)))
}

/// Mirrors the Plural-Forms header of each catalog.
fn plural_form(lang: &str, n: u64) -> usize {
    match lang {
        "pl" => {
            if n == 1 {
                0
            } else if (2..=4).contains(&(n % 10)) && !(10..20).contains(&(n % 100)) {
                1
            } else {
                2
            }
        }
        "ja" | "ko" | "zh-Hans" => 0,
        "fr" => usize::from(n > 1),
        _ => usize::from(n != 1),
    }
}

pub fn message_text_in(lang: &str, key: &MessageKey) -> String {
    let fallback = match (key.plural_msgid(), key.plural_count()) {
        (Some(plural), Some(n)) if plural_form("en", n) == 1 => plural,
        _ => key.msgid(),
    };
    let mut text = catalog(lang)
        .and_then(|c| c.get(key.msgid()))
        .and_then(|forms| {
            let n = key.plural_count().map_or(0, |n| plural_form(lang, n));
            forms.get(n).or(forms.first())
        })
        .map_or_else(|| fallback.to_string(), |s| s.clone());
    for (name, value) in key.args() {
        text = text.replace(&format!("{{{name}}}"), &value);
    }
    text
}

static CURRENT: AtomicU8 = AtomicU8::new(0);

pub fn set_language(language: Language) {
    CURRENT.store(language.index() as u8, Ordering::Relaxed);
}

pub fn language() -> Language {
    Language::ALL
        .get(CURRENT.load(Ordering::Relaxed) as usize)
        .copied()
        .unwrap_or(Language::En)
}

/// Sets the language from the system before the stored setting is known.
pub fn select_ui_language() {
    crate::language::apply(crate::language::detect());
}

pub fn message_text(key: &MessageKey) -> SharedString {
    message_text_in(language().code(), key).into()
}

/// 1-based character column of byte offset `byte` in a name template.
pub fn template_column(template: &str, byte: usize) -> i32 {
    let before = template.char_indices().take_while(|(i, _)| *i < byte);
    before.count() as i32 + 1
}

#[cfg(test)]
mod tests {
    use super::*;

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
            ExportLogFailed { name: s("a") },
            ExportSkippedExisting { name: s("a") },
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
            MarkersFound { count: 2 },
            MarkersNotSaved { name: s("a") },
            EditNothingLeft,
            LlcImported { name: s("a") },
            LlcUnusable { name: s("a") },
            CaptureFailed,
            CaptureNotWritten,
            CaptureSaved { name: s("a") },
        ]
    }

    // Adding a MessageKey variant breaks this match, which is the reminder to extend all_keys().
    fn variant_slot(k: &MessageKey) -> usize {
        use MessageKey::*;
        match k {
            MediaOpen => 0,
            MediaNoStreams => 1,
            MediaSeek => 2,
            MediaDecode => 3,
            MediaTruncatedPartial => 4,
            MediaTruncated => 5,
            MediaIo => 6,
            MediaHwFailed => 7,
            MediaBadSpeed => 8,
            EditNoVideo => 9,
            EditDuplicateStart => 10,
            EditLastSegmentOpen => 11,
            EditNothingSelected => 12,
            EditEndNotAfterStart => 14,
            EditPlayheadInEarlierClip => 149,
            EditStartAtOrAfterDuration => 15,
            EditSplitOutside => 78,
            SegmentsWithoutEnd { .. } => 16,
            TemplateUnknownVariable { .. } => 17,
            TemplateUnterminated { .. } => 18,
            TemplateEmpty { .. } => 19,
            TemplateDuplicateNames { .. } => 20,
            TemplateSameAsSource { .. } => 21,
            NamesDuplicate { .. } => 22,
            NamesSameAsSource => 23,
            NamesSourceHasNoName => 24,
            NameTooLongTruncated => 25,
            NameInvalidCharsReplaced => 26,
            PathTooLongBytes { .. } => 27,
            PathTooLongUtf16 { .. } => 28,
            FileTooLarge { .. } => 29,
            PreviewBadMagic => 30,
            PreviewBadHeader => 31,
            PreviewTruncated => 32,
            PreviewTooManyFrames { .. } => 33,
            PreviewInvalidFramesPerMinute => 34,
            PreviewIo => 35,
            AudioNoDevice => 36,
            AudioDeviceNotFound => 37,
            AudioOpenFailed => 38,
            AudioExclusiveBusy => 154,
            AudioExclusiveFailed => 155,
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
            ExportLogFailed { .. } => 13,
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

    #[test]
    fn the_key_list_covers_every_variant_once() {
        let mut slots: Vec<usize> = all_keys().iter().map(variant_slot).collect();
        slots.sort_unstable();
        assert_eq!(slots, (0..167).collect::<Vec<_>>());
    }

    #[test]
    fn every_key_has_text_in_every_language_without_leftover_placeholders() {
        for lang in Language::ALL.map(Language::code) {
            for k in all_keys() {
                let t = message_text_in(lang, &k);
                assert!(!t.is_empty(), "{lang} {k:?}");
                assert!(!t.contains('{') && !t.contains('}'), "{lang} {k:?}: {t}");
            }
        }
    }

    #[test]
    fn english_matches_the_msgid_with_arguments_filled_in() {
        assert_eq!(
            message_text_in("en", &MessageKey::EditNoVideo),
            "There is no video to edit"
        );
        assert_eq!(
            message_text_in("en", &MessageKey::SegmentsWithoutEnd { count: 1 }),
            "1 segment has no end"
        );
        assert_eq!(
            message_text_in("en", &MessageKey::SegmentsWithoutEnd { count: 3 }),
            "3 segments have no end"
        );
    }

    #[test]
    fn polish_uses_its_plural_forms_and_differs_from_english() {
        let one = message_text_in("pl", &MessageKey::SegmentsWithoutEnd { count: 1 });
        let few = message_text_in("pl", &MessageKey::SegmentsWithoutEnd { count: 3 });
        let many = message_text_in("pl", &MessageKey::SegmentsWithoutEnd { count: 5 });
        assert_eq!(one, "1 segment nie ma ustawionego końca");
        assert_eq!(few, "3 segmenty nie mają ustawionego końca");
        assert_eq!(many, "5 segmentów nie ma ustawionego końca");
    }

    #[test]
    fn an_unknown_language_falls_back_to_english() {
        assert_eq!(
            message_text_in("xx", &MessageKey::PlayerEnded),
            "Playback reached the end"
        );
    }

    fn header(lang: &str) -> String {
        let po = std::fs::read_to_string(format!(
            "{}/../../i18n/{lang}.po",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap();
        po.lines()
            .find_map(|l| l.strip_prefix("\"Plural-Forms: "))
            .unwrap()
            .trim_end_matches("\\n\"")
            .to_string()
    }

    #[test]
    fn every_catalog_header_matches_the_runtime_plural_rule() {
        for (lang, header_text) in [
            ("en", "nplurals=2; plural=(n != 1);"),
            ("de", "nplurals=2; plural=(n != 1);"),
            ("es", "nplurals=2; plural=(n != 1);"),
            ("it", "nplurals=2; plural=(n != 1);"),
            ("fr", "nplurals=2; plural=(n > 1);"),
            ("ja", "nplurals=1; plural=0;"),
            ("ko", "nplurals=1; plural=0;"),
            ("zh-Hans", "nplurals=1; plural=0;"),
        ] {
            assert_eq!(header(lang), header_text, "{lang}");
        }
        for n in [0u64, 1, 2, 5, 11, 21, 100] {
            assert_eq!(plural_form("fr", n), usize::from(n > 1), "fr {n}");
            for lang in ["en", "de", "es", "it"] {
                assert_eq!(plural_form(lang, n), usize::from(n != 1), "{lang} {n}");
            }
            for lang in ["ja", "ko", "zh-Hans"] {
                assert_eq!(plural_form(lang, n), 0, "{lang} {n}");
            }
        }
    }

    #[test]
    fn plural_messages_follow_each_languages_rule() {
        let at = |lang, count| message_text_in(lang, &MessageKey::SegmentsWithoutEnd { count });
        assert_eq!(at("fr", 0), "0 segment n'a pas de fin");
        assert_eq!(at("fr", 1), "1 segment n'a pas de fin");
        assert_eq!(at("fr", 2), "2 segments n'ont pas de fin");
        assert_eq!(at("it", 1), "1 segmento non ha una fine");
        assert_eq!(at("it", 0), "0 segmenti non hanno una fine");
        assert_eq!(at("de", 1), "1 Segment hat kein Ende");
        assert_eq!(at("es", 2), "2 segmentos no tienen final");
        assert_eq!(at("ko", 1), at("ko", 5).replace('5', "1"));
        assert_eq!(at("zh-Hans", 3), "有 3 个片段没有结束点");
    }

    #[test]
    fn a_catalog_with_the_wrong_plural_count_would_be_caught_by_the_parser_shape() {
        for lang in Language::ALL
            .map(Language::code)
            .into_iter()
            .filter(|l| *l != "en")
        {
            let forms = match lang {
                "ja" | "ko" | "zh-Hans" => 1,
                "pl" => 3,
                _ => 2,
            };
            let key = MessageKey::SegmentsWithoutEnd { count: 1 };
            let c = catalog(lang).unwrap();
            assert_eq!(c.get(key.msgid()).map(Vec::len), Some(forms), "{lang}");
        }
    }
}
