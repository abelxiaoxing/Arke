//! The places the desktop's file managers keep in their sidebars: GNOME Files' and the GTK file
//! chooser's bookmarks (`$XDG_CONFIG_HOME/gtk-3.0/bookmarks`: a `file:` URL and a label on each
//! line) and Dolphin's (`$XDG_DATA_HOME/user-places.xbel`, an XBEL document). Arke's pins are
//! merged with them when the settings are read and written back to the GTK file when they change
//! (labels kept), so a folder pinned in Arke is in the others' sidebars too.
//!
//! The KDE file is read only: Dolphin shows the GTK bookmarks as well, so one file is written.

use std::path::{Path, PathBuf};

/// A bookmark: a folder, and the name it is listed under where it has one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bookmark {
    /// The folder.
    pub path: PathBuf,
    /// What it is listed as, where the file says.
    pub label: Option<String>,
}

/// `pinned` with the bookmarks the desktop has and they don't, in the bookmarks' order after them.
pub fn merge(
    pinned: Vec<PathBuf>,
    config_home: Option<&Path>,
    data_home: Option<&Path>,
) -> Vec<PathBuf> {
    let mut out = pinned;
    for bookmark in read(config_home, data_home) {
        if !out.contains(&bookmark.path) {
            out.push(bookmark.path);
        }
    }
    out
}

/// The desktop's bookmarks, GTK's then KDE's.
pub fn read(config_home: Option<&Path>, data_home: Option<&Path>) -> Vec<Bookmark> {
    let mut bookmarks = Vec::new();
    if let Some(dir) = config_home
        && let Ok(text) = std::fs::read_to_string(dir.join("gtk-3.0/bookmarks"))
    {
        bookmarks.extend(parse_gtk(&text));
    }
    if let Some(dir) = data_home
        && let Ok(text) = std::fs::read_to_string(dir.join("user-places.xbel"))
    {
        bookmarks.extend(parse_xbel(&text));
    }
    bookmarks
}

/// Writes the GTK bookmarks file: `pinned` in order, each with the label the file gave it, and
/// the lines that aren't folders (a `trash:` bookmark) as they were, after them. The folder is
/// made if it has to be.
pub fn write(pinned: &[PathBuf], config_home: &Path) -> std::io::Result<()> {
    let path = config_home.join("gtk-3.0/bookmarks");
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let old = parse_gtk(&text);
    // Lines that aren't folders (a `trash:` or a network URL) are left as they were, after.
    let others: Vec<&str> = text
        .lines()
        .filter(|line| !line.starts_with("file:"))
        .collect();
    let mut lines: Vec<String> = pinned
        .iter()
        .map(|path| {
            let label = old
                .iter()
                .find(|b| &b.path == path)
                .and_then(|b| b.label.clone());
            match label {
                Some(label) => format!("{} {label}", file_url(path)),
                None => file_url(path),
            }
        })
        .collect();
    lines.extend(others.into_iter().map(str::to_owned));
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, format!("{}\n", lines.join("\n")))
}

/// The lines of the GTK bookmarks file.
fn parse_gtk(text: &str) -> Vec<Bookmark> {
    text.lines()
        .filter_map(|line| {
            let (url, label) = match line.split_once(' ') {
                Some((url, label)) => (url, label.trim()),
                None => (line.trim(), ""),
            };
            let path = url.strip_prefix("file://")?;
            Some(Bookmark {
                path: PathBuf::from(percent_decode(path)),
                label: (!label.is_empty()).then(|| label.to_owned()),
            })
        })
        .collect()
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(byte) = u8::from_str_radix(&text[i + 1..i + 3], 16)
        {
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn file_url(path: &Path) -> String {
    let text = path.to_string_lossy();
    let mut out = String::from("file://");
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                out.push(byte as char);
            }
            other => {
                const HEX: &[u8; 16] = b"0123456789ABCDEF";
                out.push('%');
                out.push(HEX[(other >> 4) as usize] as char);
                out.push(HEX[(other & 15) as usize] as char);
            }
        }
    }
    out
}

/// The `<bookmark href="file:///…">` elements of an XBEL document, with their `<title>`.
fn parse_xbel(text: &str) -> Vec<Bookmark> {
    let mut bookmarks = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("<bookmark ") {
        let after = &rest[start..];
        let end = after.find('>').unwrap_or(after.len());
        let tag = &after[..end];
        let href = tag
            .split('"')
            .nth(1)
            .filter(|h| h.starts_with("file://"))
            .map(|h| percent_decode(&h[7..]));
        let title = after
            .get(end..)
            .and_then(|t| t.split("</bookmark>").next())
            .and_then(|inside| inside.split("<title>").nth(1))
            .and_then(|t| t.split("</title>").next())
            .map(str::trim)
            .filter(|t| !t.is_empty());
        if let Some(path) = href {
            bookmarks.push(Bookmark {
                path: PathBuf::from(path),
                label: title.map(str::to_owned),
            });
        }
        rest = after.get(end..).unwrap_or("");
    }
    bookmarks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gtk_bookmarks_read_with_their_labels_and_urls_decoded() {
        let bookmarks = parse_gtk("file:///home/me/a%20b Docs\nfile:///home/me/x\ntrash:/// \n");
        assert_eq!(bookmarks[0].path, Path::new("/home/me/a b"));
        assert_eq!(bookmarks[0].label.as_deref(), Some("Docs"));
        assert_eq!(bookmarks[1].label, None);
        assert_eq!(bookmarks.len(), 2);
        assert_eq!(
            file_url(Path::new("/home/me/a b/报告")),
            "file:///home/me/a%20b/%E6%8A%A5%E5%91%8A"
        );
    }

    #[test]
    fn xbel_bookmarks_read() {
        let text = "<xbel><bookmark href=\"file:///home/me/Docs\"><title>Docs</title></bookmark><bookmark href=\"smb://nas/\"></bookmark><bookmark href=\"file:///home/me/x\"></xbel>";
        let bookmarks = parse_xbel(text);
        assert_eq!(bookmarks.len(), 2);
        assert_eq!(bookmarks[0].path, Path::new("/home/me/Docs"));
        assert_eq!(bookmarks[0].label.as_deref(), Some("Docs"));
    }

    #[test]
    fn pins_merge_and_write_back_with_labels_kept() {
        let dir = std::env::temp_dir().join(format!("arke-bookmarks-{}", std::process::id()));
        let config = dir.join("config");
        std::fs::create_dir_all(config.join("gtk-3.0")).unwrap();
        std::fs::write(
            config.join("gtk-3.0/bookmarks"),
            "file:///home/me/Docs Docs\ntrash:/// Trash\n",
        )
        .unwrap();
        let merged = merge(
            vec![PathBuf::from("/home/me/a b")],
            Some(&config),
            Some(&dir.join("data")),
        );
        assert_eq!(
            merged,
            [
                PathBuf::from("/home/me/a b"),
                PathBuf::from("/home/me/Docs")
            ]
        );
        write(&merged, &config).unwrap();
        let text = std::fs::read_to_string(config.join("gtk-3.0/bookmarks")).unwrap();
        assert_eq!(
            text,
            "file:///home/me/a%20b\nfile:///home/me/Docs Docs\ntrash:/// Trash\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
