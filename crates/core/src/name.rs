//! File names as Arke keeps them, and as the file system has them.
//!
//! An [`Entry`](crate::Entry)'s name is text: it is sorted, filtered, searched and drawn as
//! text, and an item's path is made from its folder and that name again. On Windows a name is
//! UTF-16 and is kept as its text. On Unix a name is bytes, and a file that came from elsewhere
//! can have a name that is no UTF-8: one written in the bytes of GBK, say, by a program that
//! doesn't know the locale. Writing such a name as text with replacement characters loses which
//! file it was: two different names then read the same, and a path made from the text names no
//! file at all.
//!
//! So on Unix the bytes of a name that are no character are kept in the text: each run of them
//! is a `U+FFFD`, as the usual replacement rendering has it, followed by as many variation
//! selectors as there were bytes, each naming its byte, and by an end mark. All of these are
//! invisible default-ignorable characters, so the text reads like the replacement rendering,
//! and the file's own name can be had again exactly ([`decode`]): the file system layer and the
//! platform's shell decode every path they are given ([`decode_path`]).
//!
//! A replacement character of the name's own is written twice, to tell it from one of ours.
//!
//! On Windows names are kept as they were, with replacement characters for the few that are no
//! text (lone surrogates): they are rare enough there to leave as they are for now.

use std::borrow::Cow;
use std::ffi::OsStr;
#[cfg(unix)]
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The character the text shows for a run of bytes that are no character.
#[cfg(unix)]
const REPLACEMENT: char = '\u{FFFD}';

/// The character that ends ours: a default-ignorable format character (a language tag), so
/// that a selector of the name's own right after one of ours isn't read as ours too.
#[cfg(unix)]
const END: char = '\u{E0001}';

/// A file name as Arke keeps it: the name the file system gave, as text that keeps all of it.
#[cfg(unix)]
pub fn encode(name: &OsStr) -> String {
    use std::os::unix::ffi::OsStrExt as _;
    encode_bytes(name.as_bytes())
}

/// A file name as Arke keeps it: on Windows, its text.
#[cfg(not(unix))]
pub fn encode(name: &OsStr) -> String {
    name.to_string_lossy().into_owned()
}

/// [`encode`] of a path the file system gave (a change notification's, a link's target): the
/// same text Arke makes the path's of, so that it compares equal to them.
#[cfg(unix)]
pub fn encode_path(path: &Path) -> PathBuf {
    use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
    PathBuf::from(OsString::from_vec(
        encode_bytes(path.as_os_str().as_bytes()).into_bytes(),
    ))
}

/// [`encode_path`]: a path is kept as it is on this system.
#[cfg(not(unix))]
pub fn encode_path(path: &Path) -> PathBuf {
    path.to_path_buf()
}

/// [`encode`] of a path's last part, or of the whole path when it has none.
pub fn encode_name(path: &Path) -> String {
    encode(path.file_name().unwrap_or(path.as_os_str()))
}

/// The file's own name again, exactly as the file system has it. Borrowed when the text keeps
/// all of it, as it does for every name that is UTF-8.
#[cfg(unix)]
pub fn decode(name: &str) -> Cow<'_, OsStr> {
    use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
    match decode_bytes(name) {
        Cow::Borrowed(text) => Cow::Borrowed(OsStr::from_bytes(text)),
        Cow::Owned(bytes) => Cow::Owned(OsString::from_vec(bytes)),
    }
}

/// The name as it is: nothing was changed of it on this system.
#[cfg(not(unix))]
pub fn decode(name: &str) -> Cow<'_, OsStr> {
    Cow::Borrowed(OsStr::new(name))
}

/// [`decode`] of a path: the path made of the names it was made of. A path that is no UTF-8
/// (given by the system or the command line, not made from names) is given back as it is.
#[cfg(unix)]
pub fn decode_path(path: &Path) -> Cow<'_, Path> {
    use std::os::unix::ffi::OsStringExt as _;
    let Some(text) = path.to_str() else {
        return Cow::Borrowed(path);
    };
    match decode_bytes(text) {
        Cow::Borrowed(_) => Cow::Borrowed(path),
        Cow::Owned(bytes) => Cow::Owned(PathBuf::from(OsString::from_vec(bytes))),
    }
}

/// [`decode_path`]: nothing was changed of paths on this system.
#[cfg(not(unix))]
pub fn decode_path(path: &Path) -> Cow<'_, Path> {
    Cow::Borrowed(path)
}

/// The name as it reads when drawn: each run of bytes that is no character as one replacement
/// character, and nothing of what keeps them.
#[cfg(unix)]
pub fn display(name: &str) -> Cow<'_, str> {
    match decode_bytes(name) {
        Cow::Borrowed(_) => Cow::Borrowed(name),
        Cow::Owned(bytes) => Cow::Owned(String::from_utf8_lossy(&bytes).into_owned()),
    }
}

/// The name as it is: nothing of it is hidden on this system.
#[cfg(not(unix))]
pub fn display(name: &str) -> Cow<'_, str> {
    Cow::Borrowed(name)
}

/// The selector that names `byte`: the first 16 bytes have the variation selectors of the Basic
/// Multilingual Plane, the rest those of the Supplementary Planes.
#[cfg(unix)]
fn selector(byte: u8) -> char {
    let point = if byte < 16 {
        0xFE60 + u32::from(byte)
    } else {
        0xE0100 + u32::from(byte) - 16
    };
    char::from_u32(point).unwrap_or(REPLACEMENT)
}

/// The byte a character names, if it is one of the selectors.
#[cfg(unix)]
fn selected(c: char) -> Option<u8> {
    let point = u32::from(c);
    let byte = match point {
        0xFE60..=0xFE6F => point - 0xFE60,
        0xE0100..=0xE01EF => point - 0xE0100 + 16,
        _ => return None,
    };
    u8::try_from(byte).ok()
}

/// [`encode`] of a name's bytes.
#[cfg(unix)]
fn encode_bytes(mut bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    while !bytes.is_empty() {
        let (valid, rest, bad) = match std::str::from_utf8(bytes) {
            Ok(text) => (text, &[][..], 0),
            Err(error) => {
                let (valid, rest) = bytes.split_at(error.valid_up_to());
                // All that follows is no character when the text ends in the middle of one.
                let bad = error.error_len().unwrap_or(rest.len());
                (std::str::from_utf8(valid).unwrap_or(""), rest, bad)
            }
        };
        for c in valid.chars() {
            // A replacement character of the name's own, written twice: once alone it is ours.
            out.extend(std::iter::repeat_n(c, if c == REPLACEMENT { 2 } else { 1 }));
        }
        if bad == 0 {
            break;
        }
        let (bad, tail) = rest.split_at(bad);
        bytes = tail;
        out.push(REPLACEMENT);
        out.extend(bad.iter().map(|byte| selector(*byte)));
        out.push(END);
    }
    out
}

/// [`decode`] of a name's text, as bytes.
#[cfg(unix)]
fn decode_bytes(name: &str) -> Cow<'_, [u8]> {
    if !name.contains(REPLACEMENT) {
        return Cow::Borrowed(name.as_bytes());
    }
    let mut out = Vec::with_capacity(name.len());
    let mut chars = name.chars().peekable();
    let push = |out: &mut Vec<u8>, c: char| {
        let mut buffer = [0; 4];
        out.extend_from_slice(c.encode_utf8(&mut buffer).as_bytes());
    };
    while let Some(c) = chars.next() {
        if c != REPLACEMENT {
            push(&mut out, c);
            continue;
        }
        // A replacement character of the name's own comes twice.
        if chars.peek() == Some(&REPLACEMENT) {
            chars.next();
            push(&mut out, REPLACEMENT);
            continue;
        }
        // Ours: the bytes follow, a selector each, up to the end mark.
        let mut bytes = Vec::new();
        while chars.peek().is_some_and(|next| selected(*next).is_some()) {
            bytes.push(selected(chars.next().unwrap_or_default()).unwrap_or_default());
        }
        if chars.peek() == Some(&END) && !bytes.is_empty() {
            chars.next();
            out.extend(bytes);
        } else {
            // Not ours after all (no end mark): the character, as it is.
            push(&mut out, REPLACEMENT);
            for byte in bytes {
                push(&mut out, selector(byte));
            }
        }
    }
    Cow::Owned(out)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
    use std::path::PathBuf;

    fn raw(bytes: &[u8]) -> OsString {
        OsString::from_vec(bytes.to_vec())
    }

    fn decoded(name: &str) -> Vec<u8> {
        decode(name).as_bytes().to_vec()
    }

    #[test]
    fn names_that_are_utf8_are_kept_as_they_are() {
        for name in [
            "Report.txt",
            "report.txt",
            "报告.txt",
            "a\\b.txt",
            "it's \"quoted\".d",
            "",
        ] {
            let kept = encode(OsStr::new(name));
            assert_eq!(kept, name);
            assert_eq!(decoded(&kept), name.as_bytes());
            assert_eq!(display(&kept), name);
        }
        assert!(matches!(decode("plain"), Cow::Borrowed(_)));
        assert!(matches!(display("plain"), Cow::Borrowed(_)));
    }

    #[test]
    fn bytes_that_are_no_character_are_kept_and_read_as_replacements() {
        // A Chinese name in the bytes of GBK (报告.txt): four bytes, each no character in UTF-8,
        // so four replacements, as the usual rendering has them. And a name cut in the middle of
        // a character.
        let gbk = encode(&raw(&[0xB1, 0xA8, 0xB8, 0xE6, b'.', b't', b'x', b't']));
        assert_eq!(display(&gbk), "\u{FFFD}\u{FFFD}\u{FFFD}\u{FFFD}.txt");
        assert_eq!(
            display(&encode(&raw("半".as_bytes()))),
            String::from_utf8_lossy("半".as_bytes())
        );
        assert_eq!(display(&encode(&raw(&[0xE5, 0xBC]))), "\u{FFFD}");
        assert_eq!(
            decoded(&gbk),
            [0xB1, 0xA8, 0xB8, 0xE6, b'.', b't', b'x', b't']
        );
        let cut = [0xE5][..]
            .iter()
            .chain(b"doc")
            .copied()
            .collect::<Vec<u8>>();
        assert_eq!(display(&encode(&raw(&cut))), "\u{FFFD}doc");
        assert_eq!(decoded(&encode(&raw(&cut))), cut);
        // Every byte over the invalid half of the range, in runs and alone: kept exactly, and
        // reading with as many replacements as the usual rendering has.
        let all: Vec<u8> = (0x80..=0xFF)
            .chain([0xC3, 0x28, 0xE2, 0x28, 0xA1, 0xF0, 0x90, 0x28, 0xBC])
            .collect();
        let kept = encode(&raw(&all));
        assert_eq!(decoded(&kept), all);
        let replacements = |text: &str| text.chars().filter(|c| *c == REPLACEMENT).count();
        assert_eq!(
            replacements(&display(&kept)),
            replacements(&String::from_utf8_lossy(&all))
        );
    }

    /// Two files whose names are no UTF-8 and read the same are still two files: their names
    /// differ, and each gives back its own.
    #[test]
    fn two_names_that_read_the_same_are_still_two() {
        let one = encode(&raw(&[
            0xFF, 0xFE, b'-', b'r', b'a', b'w', b'.', b't', b'x', b't',
        ]));
        let two = encode(&raw(&[
            0xFE, 0xFF, b'-', b'r', b'a', b'w', b'.', b't', b'x', b't',
        ]));
        assert_eq!(display(&one), "\u{FFFD}\u{FFFD}-raw.txt");
        assert_eq!(display(&one), display(&two), "they read the same");
        assert_ne!(one, two, "and are not the same name");
        assert_eq!(
            decoded(&one),
            [0xFF, 0xFE, b'-', b'r', b'a', b'w', b'.', b't', b'x', b't']
        );
        assert_eq!(
            decoded(&two),
            [0xFE, 0xFF, b'-', b'r', b'a', b'w', b'.', b't', b'x', b't']
        );
    }

    /// A name can hold a replacement character, a selector and an end mark of its own, right
    /// after one of ours too: each is kept apart from ours.
    #[test]
    fn the_name_s_own_replacement_selector_and_end_mark_are_kept() {
        for own in [
            format!("a{REPLACEMENT}\u{FE00}\u{E0101}"),
            format!("a{REPLACEMENT}\u{E0001}{REPLACEMENT}"),
            String::from("\u{FE00}\u{E01EF}\u{E0001}"),
            format!("{REPLACEMENT}{REPLACEMENT}{REPLACEMENT}"),
        ] {
            let kept = encode(OsStr::new(&own));
            assert_eq!(decoded(&kept), own.as_bytes(), "{own:?}");
            assert_eq!(display(&kept), own);
            // One of ours before and after.
            let mut bytes = vec![0xFF];
            bytes.extend_from_slice(own.as_bytes());
            bytes.push(0xFE);
            let mixed = encode(&raw(&bytes));
            assert_eq!(decoded(&mixed), bytes, "{own:?}");
            assert_eq!(display(&mixed), format!("\u{FFFD}{own}\u{FFFD}"));
        }
    }

    #[test]
    fn paths_decode_and_others_are_given_back_as_they_are() {
        let path = Path::new("/tmp").join(encode(&raw(&[0xFF, b'.', b't', b'x', b't'])));
        assert_eq!(decode_path(&path).as_os_str().as_bytes(), b"/tmp/\xFF.txt");
        // Plain paths, and paths that are no UTF-8 (not made from names), are borrowed.
        assert!(matches!(
            decode_path(Path::new("/tmp/plain")),
            Cow::Borrowed(_)
        ));
        let given = PathBuf::from(raw(&[b'/', 0xFF, b'/', b'a']));
        assert!(matches!(decode_path(&given), Cow::Borrowed(_)));
        assert_eq!(
            decode_path(&given).as_os_str().as_bytes(),
            [b'/', 0xFF, b'/', b'a']
        );
    }

    #[test]
    fn paths_of_the_file_system_are_encoded_whole() {
        let given = PathBuf::from(raw(&[b'/', b't', b'm', b'p', b'/', 0xFF, b'/', b'a']));
        let kept = encode_path(&given);
        assert_eq!(
            kept,
            Path::new("/tmp").join(encode(&raw(&[0xFF]))).join("a")
        );
        assert_eq!(
            decode_path(&kept).as_os_str().as_bytes(),
            given.as_os_str().as_bytes()
        );
        // A plain path is its own text.
        assert_eq!(
            encode_path(Path::new("/tmp/plain")),
            PathBuf::from("/tmp/plain")
        );
    }

    #[test]
    fn encode_name_uses_the_last_part() {
        assert_eq!(encode_name(Path::new("/tmp/Report.txt")), "Report.txt");
        assert_eq!(encode_name(Path::new("relative")), "relative");
        assert_eq!(
            encode_name(&Path::new("/tmp").join(raw(&[0xFF, b'.', b't', b'x', b't']))),
            encode(&raw(&[0xFF, b'.', b't', b'x', b't']))
        );
    }
}
