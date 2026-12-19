use sharpcut_engine::settings::Settings;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    En,
    De,
    Es,
    Fr,
    It,
    Ja,
    Ko,
    Pl,
    ZhHans,
}

impl Language {
    /// English first (the fallback and index 0), the rest by ISO code: this is the picker order.
    pub const ALL: [Language; 9] = [
        Language::En,
        Language::De,
        Language::Es,
        Language::Fr,
        Language::It,
        Language::Ja,
        Language::Ko,
        Language::Pl,
        Language::ZhHans,
    ];

    pub fn code(self) -> &'static str {
        match self {
            Language::En => "en",
            Language::De => "de",
            Language::Es => "es",
            Language::Fr => "fr",
            Language::It => "it",
            Language::Ja => "ja",
            Language::Ko => "ko",
            Language::Pl => "pl",
            Language::ZhHans => "zh-Hans",
        }
    }

    /// Shown in its own language in every UI language.
    pub fn native_name(self) -> &'static str {
        match self {
            Language::En => "English",
            Language::De => "Deutsch",
            Language::Es => "Español",
            Language::Fr => "Français",
            Language::It => "Italiano",
            Language::Ja => "日本語",
            Language::Ko => "한국어",
            Language::Pl => "Polski",
            Language::ZhHans => "简体中文",
        }
    }

    /// Empty keeps the platform default. Simplified Chinese needs an explicit family: the default
    /// fallback for Han picks a Japanese font that lacks many simplified-only characters.
    pub fn ui_font_family(self) -> &'static str {
        match self {
            Language::ZhHans if cfg!(target_os = "windows") => "Microsoft YaHei UI",
            Language::ZhHans if cfg!(target_os = "macos") => "PingFang SC",
            _ => "",
        }
    }

    pub fn index(self) -> usize {
        Language::ALL.iter().position(|l| *l == self).unwrap_or(0)
    }

    /// `None` for tags that are not supported (including `C`, `POSIX` and empty).
    /// Chinese is Simplified only: Traditional tags (`zh-TW`, `zh-HK`, `zh-Hant`) are unsupported.
    pub fn parse(tag: &str) -> Option<Language> {
        let lower = tag.trim().to_ascii_lowercase();
        let mut parts = lower.split(['-', '_', '.', '@']);
        let primary = parts.next().unwrap_or_default();
        match primary {
            "en" => Some(Language::En),
            "de" => Some(Language::De),
            "es" => Some(Language::Es),
            "fr" => Some(Language::Fr),
            "it" => Some(Language::It),
            "ja" => Some(Language::Ja),
            "ko" => Some(Language::Ko),
            "pl" => Some(Language::Pl),
            "zh" => {
                let rest: Vec<&str> = parts.collect();
                let traditional = rest
                    .iter()
                    .any(|p| matches!(*p, "hant" | "tw" | "hk" | "mo"));
                (!traditional).then_some(Language::ZhHans)
            }
            _ => None,
        }
    }

    pub fn from_tag(tag: &str) -> Language {
        Language::parse(tag).unwrap_or(Language::En)
    }
}

/// What the machine offers, in the order of precedence after the user's own setting.
#[derive(Clone, Debug, Default)]
pub struct Environment {
    pub sharpcut_lang: Option<String>,
    pub os_locales: Vec<String>,
    /// `LC_ALL`, `LC_MESSAGES`, `LANG` in that order.
    pub posix: [Option<String>; 3],
}

impl Environment {
    pub fn read() -> Environment {
        let var = |name: &str| std::env::var(name).ok();
        Environment {
            sharpcut_lang: var("SHARPCUT_LANG"),
            os_locales: sys_locale::get_locales().collect(),
            posix: [var("LC_ALL"), var("LC_MESSAGES"), var("LANG")],
        }
    }
}

/// A source whose value is unsupported is skipped, so the next one still gets its say.
pub fn resolve(setting: Option<&str>, env: &Environment) -> Language {
    setting
        .and_then(Language::parse)
        .or_else(|| env.sharpcut_lang.as_deref().and_then(Language::parse))
        .or_else(|| env.os_locales.iter().find_map(|t| Language::parse(t)))
        .or_else(|| {
            env.posix
                .iter()
                .flatten()
                .find(|s| !s.is_empty())
                .and_then(|s| Language::parse(s))
        })
        .unwrap_or(Language::En)
}

pub fn detect() -> Language {
    resolve(None, &Environment::read())
}

pub fn effective(settings: &Settings) -> Language {
    resolve(settings.language.as_deref(), &Environment::read())
}

/// Switches the strings compiled into the UI and the engine messages at once.
/// Needs a Slint component to exist: the bundle registers itself on construction.
pub fn apply(language: Language) {
    crate::message_text::set_language(language);
    let _ = slint::select_bundled_translation(language.code());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(sharpcut: Option<&str>, os: &[&str], posix: [Option<&str>; 3]) -> Environment {
        Environment {
            sharpcut_lang: sharpcut.map(String::from),
            os_locales: os.iter().map(|s| s.to_string()).collect(),
            posix: posix.map(|v| v.map(String::from)),
        }
    }

    #[test]
    fn tags() {
        for (tag, want) in [
            ("pl", Language::Pl),
            ("pl-PL", Language::Pl),
            ("pl_PL.UTF-8", Language::Pl),
            ("PL_pl", Language::Pl),
            ("ja-JP", Language::Ja),
            ("ja_JP", Language::Ja),
            ("JA", Language::Ja),
            ("en-US", Language::En),
            ("en_GB.UTF-8", Language::En),
            ("C", Language::En),
            ("POSIX", Language::En),
            ("", Language::En),
            ("pt-BR", Language::En),
            ("polish", Language::En),
            ("p", Language::En),
            ("it_IT", Language::It),
            ("it-IT", Language::It),
            ("de-DE", Language::De),
            ("de_AT.UTF-8", Language::De),
            ("fr_CA", Language::Fr),
            ("fr-FR", Language::Fr),
            ("es-419", Language::Es),
            ("es_ES", Language::Es),
            ("ko_KR", Language::Ko),
            ("ko-KR", Language::Ko),
            ("zh", Language::ZhHans),
            ("zh_CN", Language::ZhHans),
            ("zh-CN", Language::ZhHans),
            ("zh_CN.UTF-8", Language::ZhHans),
            ("zh-SG", Language::ZhHans),
            ("zh-Hans", Language::ZhHans),
            ("zh-Hans-CN", Language::ZhHans),
            ("zh_Hans_SG", Language::ZhHans),
            ("zh_TW", Language::En),
            ("zh-TW", Language::En),
            ("zh-HK", Language::En),
            ("zh-Hant", Language::En),
            ("zh-Hant-TW", Language::En),
            ("zh_TW.UTF-8", Language::En),
            ("pt_BR", Language::En),
        ] {
            assert_eq!(Language::from_tag(tag), want, "{tag}");
        }
        assert_eq!(Language::parse("C"), None);
        assert_eq!(Language::parse("pt"), None);
    }

    #[test]
    fn every_source_alone() {
        let none = [None, None, None];
        assert_eq!(resolve(Some("ja"), &env(None, &[], none)), Language::Ja);
        assert_eq!(resolve(None, &env(Some("pl"), &[], none)), Language::Pl);
        assert_eq!(resolve(None, &env(None, &["ja-JP"], none)), Language::Ja);
        assert_eq!(
            resolve(None, &env(None, &[], [None, None, Some("pl_PL.UTF-8")])),
            Language::Pl
        );
        assert_eq!(resolve(None, &env(None, &[], none)), Language::En);
    }

    #[test]
    fn precedence_over_every_combination() {
        let langs = [None, Some("pl"), Some("ja"), Some("xx")];
        let want = |setting: Option<&str>, s: Option<&str>, os: Option<&str>, p: Option<&str>| {
            [setting, s, os, p]
                .into_iter()
                .flatten()
                .find_map(Language::parse)
                .unwrap_or(Language::En)
        };
        for setting in langs {
            for s in langs {
                for os in langs {
                    for p in langs {
                        let os_list: Vec<&str> = os.into_iter().collect();
                        let e = env(s, &os_list, [None, None, p]);
                        assert_eq!(
                            resolve(setting, &e),
                            want(setting, s, os, p),
                            "{setting:?} {s:?} {os:?} {p:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn user_setting_beats_everything() {
        let e = env(Some("ja"), &["pl-PL"], [Some("pl"), None, None]);
        assert_eq!(resolve(Some("en"), &e), Language::En);
        assert_eq!(resolve(None, &e), Language::Ja);
    }

    #[test]
    fn an_unknown_setting_falls_through() {
        let e = env(None, &["pl-PL"], [None; 3]);
        assert_eq!(resolve(Some("xx"), &e), Language::Pl);
    }

    #[test]
    fn the_first_supported_preferred_language_wins() {
        let e = env(None, &["pt-BR", "pl-PL", "ja-JP"], [None; 3]);
        assert_eq!(resolve(None, &e), Language::Pl);
        let e = env(None, &["pt-BR", "ru-RU"], [None, None, Some("ja_JP")]);
        assert_eq!(resolve(None, &e), Language::Ja);
        let e = env(None, &["en-US", "pl-PL"], [None; 3]);
        assert_eq!(resolve(None, &e), Language::En);
    }

    #[test]
    fn posix_variables_use_the_first_non_empty_one() {
        let e = env(None, &[], [Some(""), Some("ja_JP"), Some("pl")]);
        assert_eq!(resolve(None, &e), Language::Ja);
        let e = env(None, &[], [Some("C"), Some("pl"), None]);
        assert_eq!(resolve(None, &e), Language::En);
    }

    #[test]
    fn codes_round_trip_and_the_picker_order_is_stable() {
        for l in Language::ALL {
            assert_eq!(Language::parse(l.code()), Some(l));
            assert_eq!(Language::ALL[l.index()], l);
        }
        let codes: Vec<_> = Language::ALL.iter().map(|l| l.code()).collect();
        assert_eq!(
            codes,
            ["en", "de", "es", "fr", "it", "ja", "ko", "pl", "zh-Hans"]
        );
        assert_eq!(Language::ALL[0], Language::En);
        assert_eq!(codes, sharpcut_engine::settings::LANGUAGES);
    }

    #[test]
    fn a_traditional_chinese_os_falls_through_to_the_next_source() {
        let e = env(None, &["zh-Hant-TW", "ja-JP"], [None; 3]);
        assert_eq!(resolve(None, &e), Language::Ja);
        let e = env(None, &["zh-TW"], [None; 3]);
        assert_eq!(resolve(None, &e), Language::En);
    }

    #[test]
    fn only_simplified_chinese_overrides_the_ui_font() {
        for l in Language::ALL {
            let family = l.ui_font_family();
            if l == Language::ZhHans && cfg!(any(target_os = "windows", target_os = "macos")) {
                assert!(!family.is_empty());
            } else {
                assert_eq!(family, "", "{l:?}");
            }
        }
    }
}
