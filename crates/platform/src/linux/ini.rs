//! The INI-style files of the desktop: `.desktop` entries and `mimeapps.list` (the Desktop
//! Entry Specification's file format). A file is groups of `key=value` lines. A value may go on
//! on the next line after a backslash, and has the specification's escapes (`\s` a space, `\n`,
//! `\t`, `\r`, `\\`). A key may be written for a language (`Name[zh_CN]`): of those, the one
//! that fits the user's locale best is read in place of the plain key.

/// A file: its groups, in order.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Ini {
    groups: Vec<(String, Group)>,
}

/// A group: its keys and values, in order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Group {
    entries: Vec<(String, String)>,
}

impl Ini {
    /// Reads `text`. What isn't a group header or an entry is passed over: a broken line
    /// doesn't take the rest of the file with it.
    pub(crate) fn parse(text: &str) -> Self {
        let mut ini = Self::default();
        let mut current: Option<(String, Group)> = None;
        let mut pending = String::new();
        let mut continuing = false;
        for line in text.lines() {
            let line = if continuing {
                continuing = false;
                format!("{pending}{line}")
            } else {
                line.to_owned()
            };
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            // An odd number of backslashes at the end continues the value on the next line.
            let backslashes = line
                .trim_end()
                .bytes()
                .rev()
                .take_while(|b| *b == b'\\')
                .count();
            if backslashes % 2 == 1 {
                // Without the backslash that continues the value.
                let kept = &line.trim_end()[..line.trim_end().len() - 1];
                pending.clear();
                pending.push_str(kept);
                continuing = true;
                continue;
            }
            if let Some(header) = trimmed.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
                if let Some(group) = current.take() {
                    ini.groups.push(group);
                }
                current = Some((header.to_owned(), Group::default()));
                continue;
            }
            // An entry: only inside a group, and only with its `=`.
            let Some(group) = current.as_mut() else {
                continue;
            };
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            if !key.trim().is_empty() {
                group
                    .1
                    .entries
                    .push((key.trim().to_owned(), unescape(value)));
            }
        }
        if let Some(group) = current {
            ini.groups.push(group);
        }
        ini
    }

    /// The group `name` ([`Desktop Entry`] here is written without its brackets).
    pub(crate) fn group(&self, name: &str) -> Option<&Group> {
        self.groups
            .iter()
            .find(|(header, _)| header == name)
            .map(|(_, group)| group)
    }
}

impl Group {
    /// The value of `key` for `locale` (`zh_CN`, as the files spell it): that of the key written
    /// for the locale, else for its language alone, else of the plain key. `None` without one.
    pub(crate) fn get(&self, key: &str, locale: &str) -> Option<&str> {
        let language = locale.split(['.', '@']).next().unwrap_or_default();
        let wanted = [
            Some(format!("{key}[{language}]")),
            language
                .split('_')
                .next()
                .filter(|part| !part.is_empty() && *part != language)
                .map(|part| format!("{key}[{part}]")),
            Some(key.to_owned()),
        ];
        wanted.into_iter().flatten().find_map(|wanted| {
            self.entries
                .iter()
                .rev()
                .find(|(written, _)| *written == wanted)
                .map(|(_, value)| value.as_str())
        })
    }

    /// The value of `key` as a list: the items between `;` (`\;` is an item's own), empty ones
    /// left out.
    pub(crate) fn get_list(&self, key: &str, locale: &str) -> Vec<String> {
        let Some(value) = self.get(key, locale) else {
            return Vec::new();
        };
        let mut items = Vec::new();
        let mut item = String::new();
        let mut chars = value.chars();
        while let Some(c) = chars.next() {
            match c {
                ';' => items.push(std::mem::take(&mut item)),
                '\\' if matches!(chars.clone().next(), Some(';')) => {
                    chars.next();
                    item.push(';');
                }
                _ => item.push(c),
            }
        }
        items.push(item);
        items.into_iter().filter(|item| !item.is_empty()).collect()
    }

    /// The value of `key` as the specification's boolean (`true` or `false`); anything else and
    /// a missing key are `None`.
    pub(crate) fn get_bool(&self, key: &str, locale: &str) -> Option<bool> {
        match self.get(key, locale)? {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        }
    }
}

/// The escapes of a value: `\s`, `\n`, `\t`, `\r` and `\\`; a backslash before anything else is
/// a backslash.
fn unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') | None => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENTRY: &str = "
[Desktop Entry]
Type=Application
Name=Text Editor
Name[zh_CN]=文本编辑器
Name[zh_TW]=文字編輯器
Exec=gedit %U
# a comment that is no entry
Comment=First line \\\nand the second, with a escaped \\\\ backslash and a \\s space
MimeType=text/plain;application/x-desktop\\;x-scheme/should-not-split;
NoDisplay=false
Broken line without an equal sign
[Other Group]
Key=value
";

    #[test]
    fn groups_entries_and_comments_read() {
        let ini = Ini::parse(ENTRY);
        let entry = ini.group("Desktop Entry").unwrap();
        assert_eq!(entry.get("Type", ""), Some("Application"));
        assert_eq!(entry.get("NoDisplay", ""), Some("false"));
        assert_eq!(entry.get_bool("NoDisplay", ""), Some(false));
        assert_eq!(entry.get_bool("Type", ""), None);
        assert_eq!(entry.get("Missing", ""), None);
        assert_eq!(
            ini.group("Other Group").unwrap().get("Key", ""),
            Some("value")
        );
        assert_eq!(ini.group("Nowhere"), None);
    }

    #[test]
    fn the_key_of_the_users_locale_is_read() {
        let ini = Ini::parse(ENTRY);
        let entry = ini.group("Desktop Entry").unwrap();
        assert_eq!(entry.get("Name", "zh_CN"), Some("文本编辑器"));
        assert_eq!(entry.get("Name", "zh_TW.UTF-8"), Some("文字編輯器"));
        // A language alone is no other region's key: there is `Name[zh_CN]`, and no `Name[zh]`.
        assert_eq!(entry.get("Name", "zh"), Some("Text Editor"));
        assert_eq!(entry.get("Name", "zh_SG"), Some("Text Editor"));
        assert_eq!(entry.get("Name", "de_DE"), Some("Text Editor"));
        assert_eq!(entry.get("Name", ""), Some("Text Editor"));
        assert_eq!(entry.get("Exec", "zh_CN"), Some("gedit %U"));
    }

    #[test]
    fn values_continue_and_unescape() {
        let ini = Ini::parse(ENTRY);
        let entry = ini.group("Desktop Entry").unwrap();
        assert_eq!(
            entry.get("Comment", ""),
            Some("First line and the second, with a escaped \\ backslash and a   space")
        );
    }

    #[test]
    fn lists_split_between_semicolons() {
        let ini = Ini::parse(ENTRY);
        let entry = ini.group("Desktop Entry").unwrap();
        assert_eq!(
            entry.get_list("MimeType", ""),
            [
                "text/plain",
                "application/x-desktop;x-scheme/should-not-split"
            ]
        );
        assert_eq!(entry.get_list("Type", ""), ["Application"]);
        assert!(entry.get_list("Nothing", "").is_empty());
    }

    #[test]
    fn a_file_of_nothing_is_empty() {
        assert_eq!(Ini::parse(""), Ini::default());
        assert_eq!(
            Ini::parse("[Only a header]").group("Only a header"),
            Some(&Group::default())
        );
    }
}
