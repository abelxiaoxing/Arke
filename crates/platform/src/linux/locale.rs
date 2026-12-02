//! The locale the desktop is in, from the environment, the way the C library reads it
//! (`LC_ALL`, then `LC_MESSAGES`, then `LANG`): the UI language Arke starts in, and the one the
//! system's own names are in. Variables are read on every call; no file is touched.

use crate::locales::{desktop_locale as desktop_locale_of, language_tag, locale_for};

/// The first of `LC_ALL`, `LC_MESSAGES` and `LANG` that is set and names a locale (`C` and
/// `POSIX` name none), as it is written (`zh_CN.UTF-8`). `None` when there is none.
fn from_env() -> Option<String> {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|name| std::env::var(name).ok())
        .map(|value| value.trim().to_owned())
        .filter(|value| {
            !value.is_empty()
                && !value.eq_ignore_ascii_case("C")
                && !value.eq_ignore_ascii_case("POSIX")
        })
}

/// The locale of the environment as a language tag (`zh-TW`, `en-US`), the shape Windows
/// reports its locales in; empty when there is none.
pub fn user_locale_name() -> String {
    from_env().map_or_else(String::new, |value| language_tag(&value))
}

/// UI language: `ARKE_LANG` wins, otherwise the desktop's locale ([`locale_for`]).
pub fn ui_locale() -> String {
    if let Ok(lang) = std::env::var("ARKE_LANG") {
        return lang;
    }
    locale_for(&user_locale_name()).to_owned()
}

/// The locale text is laid out in for UI language `ui` on a system whose locale is `system`
/// ([`crate::windows::text_locale`]). Linux's text system lays out in the system's locale only,
/// so that one is kept.
pub fn text_locale(_ui: &str, _system: &str) -> Option<&'static str> {
    None
}

/// [`system_display_locale`] for the locale name `value` names.
fn system_display_locale_for(value: &str) -> Option<&'static str> {
    let tag = language_tag(value);
    let locale = locale_for(&tag);
    let english = tag == "en" || tag.starts_with("en-");
    (locale != "en" || english).then_some(locale)
}

/// [`system_display_locale`] of the environment.
pub fn system_display_locale() -> Option<&'static str> {
    from_env().and_then(|value| system_display_locale_for(&value))
}

/// The locale as the desktop files name it in their translated keys (`zh_CN`, `en_US`): the
/// environment's language and region. Empty when there is none.
pub fn desktop_locale() -> String {
    from_env().map_or_else(String::new, |value| desktop_locale_of(&value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_desktop_locale_is_the_language_and_region_with_an_underscore() {
        assert_eq!(desktop_locale_of("zh_CN.UTF-8"), "zh_CN");
        assert_eq!(desktop_locale_of("pt_BR.UTF-8"), "pt_BR");
        assert_eq!(desktop_locale_of("de_DE@euro"), "de_DE");
    }

    /// A locale that names no language has Arke speak English, and the system's names too
    /// (Arke has no translation to pick for it).
    #[test]
    fn a_locale_that_names_no_language_is_english() {
        assert_eq!(locale_for(""), "en");
        assert_eq!(locale_for("C"), "en");
        assert_eq!(system_display_locale_for("C"), None);
        assert_eq!(system_display_locale_for("fr_FR.UTF-8"), None);
        assert_eq!(system_display_locale_for("en_GB.UTF-8"), Some("en"));
        assert_eq!(system_display_locale_for("zh_TW.UTF-8"), Some("zh-TW"));
    }
}
