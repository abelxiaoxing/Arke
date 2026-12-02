//! Locale names as the systems report them (`zh-TW` on Windows, `zh_TW.UTF-8` on Linux), and
//! the one of Arke's UI languages (`zh-TW`, `zh-CN`, `ja`, `de`, `es`, `pt-BR`, `en`) each reads
//! as. Pure string work, for every system.

/// Arke's locale for the user's locale name: Traditional Chinese ones (TW, HK, MO, Hant) map to
/// zh-TW, other Chinese ones (CN, SG, Hans, plain `zh`) to zh-CN, Japanese, German, Spanish and
/// Portuguese ones to `ja`, `de`, `es` and `pt-BR`, everything else to English.
pub(crate) fn locale_for(system: &str) -> &'static str {
    let lower = language_tag(system);
    // Traditional first: "zh-Hant-CN" style names would otherwise look Simplified.
    if lower.starts_with("zh-tw")
        || lower.starts_with("zh-hk")
        || lower.starts_with("zh-mo")
        || lower.contains("hant")
    {
        "zh-TW"
    } else if lower == "zh" || lower.starts_with("zh-") {
        // zh-CN, zh-SG, zh-Hans-*, and plain zh default to Simplified.
        "zh-CN"
    } else if is_language(&lower, "ja") {
        "ja"
    } else if is_language(&lower, "de") {
        "de"
    } else if is_language(&lower, "es") {
        "es"
    } else if is_language(&lower, "pt") {
        // Portugal's Portuguese reads Brazilian text far better than English.
        "pt-BR"
    } else {
        "en"
    }
}

/// Whether the language tag is `code` itself or one of its regions (`de`, `de-AT`).
pub(crate) fn is_language(tag: &str, code: &str) -> bool {
    tag.strip_prefix(code)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
}

/// A locale name in lower case as a language tag: `zh_TW.UTF-8` and `zh_TW@pinyin` (Unix),
/// `zh-TW` (Windows) to `zh-tw`, with the encoding and the modifier taken off.
pub(crate) fn language_tag(name: &str) -> String {
    let name = name
        .split(['.', '@'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    name.replace('_', "-")
}

/// The language and region of a locale name as desktop files spell their translated keys
/// (`zh_CN`, `pt_BR`; the Desktop Entry Specification's `localestring`): no encoding, no
/// modifier, an underscore between the parts. Lower case, empty when the name is.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn desktop_locale(name: &str) -> String {
    name.split(['.', '@'])
        .next()
        .unwrap_or_default()
        .replace('-', "_")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locale_names_of_both_kinds_read_as_their_language() {
        // Windows' names.
        assert_eq!(locale_for("zh-TW"), "zh-TW");
        assert_eq!(locale_for("zh-HK"), "zh-TW");
        assert_eq!(locale_for("zh-Hant"), "zh-TW");
        assert_eq!(locale_for("zh-Hans-CN"), "zh-CN");
        assert_eq!(locale_for("zh-CN"), "zh-CN");
        assert_eq!(locale_for("zh"), "zh-CN");
        assert_eq!(locale_for("ja-JP"), "ja");
        assert_eq!(locale_for("de-AT"), "de");
        assert_eq!(locale_for("pt-BR"), "pt-BR");
        assert_eq!(locale_for("fr-CA"), "en");
        // Unix's names: the encoding and the modifier are no part of the language.
        assert_eq!(locale_for("zh_TW.UTF-8"), "zh-TW");
        assert_eq!(locale_for("zh_HK"), "zh-TW");
        assert_eq!(locale_for("zh_CN.utf8"), "zh-CN");
        assert_eq!(locale_for("zh_SG"), "zh-CN");
        assert_eq!(locale_for("zh"), "zh-CN");
        assert_eq!(locale_for("ja_JP.UTF-8"), "ja");
        assert_eq!(locale_for("de_DE@euro"), "de");
        assert_eq!(locale_for("pt_BR.UTF-8"), "pt-BR");
        assert_eq!(locale_for("pt_PT.UTF-8"), "pt-BR");
        assert_eq!(locale_for("en_US.UTF-8"), "en");
        assert_eq!(locale_for("C"), "en");
        assert_eq!(locale_for(""), "en");
    }

    #[test]
    fn desktop_keys_name_the_locale_with_an_underscore() {
        assert_eq!(desktop_locale("zh_CN.UTF-8"), "zh_CN");
        assert_eq!(desktop_locale("pt-BR"), "pt_BR");
        assert_eq!(desktop_locale("de_DE@euro"), "de_DE");
        assert_eq!(desktop_locale("C"), "C");
        assert_eq!(desktop_locale(""), "");
    }

    #[test]
    fn a_language_is_itself_or_its_regions() {
        assert!(is_language("de", "de"));
        assert!(is_language("de-at", "de"));
        assert!(!is_language("de", "d"));
        // Not a prefix by letters only.
        assert!(!is_language("desk", "de"));
    }
}
