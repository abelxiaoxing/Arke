//! Freedesktop's shared recently-used file list (`$XDG_DATA_HOME/recently-used.xbel`).
//!
//! Reading is deliberately limited to the XBEL document itself. Local `file:` URLs are decoded
//! without checking their targets, so a missing file or a disconnected share can never make the
//! Home page wait. Other URL schemes and non-local file authorities are left out of Arke's list,
//! but retained when Arke records a newly opened file.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Write as _};
use std::os::unix::ffi::OsStringExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use crate::linux::desktop;

const FILE: &str = "recently-used.xbel";
const ARKE: &str = "Arke";
const ARKE_EXEC: &str = "arke %u";

/// One local file in the desktop's recent list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recent {
    /// The decoded local path. Its existence is deliberately not checked.
    pub path: PathBuf,
    /// The latest of the bookmark's modified, visited and added times.
    pub used: SystemTime,
}

/// Whether the desktop permits keeping and showing recent files. GNOME's privacy switch and the
/// GTK/KDE-compatible toolkit switch are both respected; where neither exists the standard list
/// is enabled. Background thread: GNOME's setting is read through its `gsettings` tool.
pub fn enabled() -> bool {
    let gnome = std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.privacy", "remember-recent-files"])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned());
    let gtk = desktop::desktop_setting("Settings", "gtk-recent-files-enabled");
    enabled_from(gnome.as_deref(), gtk.as_deref())
}

fn enabled_from(gnome: Option<&str>, gtk: Option<&str>) -> bool {
    let off = |value: &str| {
        matches!(
            value
                .trim()
                .trim_matches('\'')
                .to_ascii_lowercase()
                .as_str(),
            "false" | "0"
        )
    };
    !gnome.is_some_and(off) && !gtk.is_some_and(off)
}

/// Reads the current user's list, newest first, with each local path at most once.
pub fn read(limit: usize) -> Vec<Recent> {
    if !enabled() {
        return Vec::new();
    }
    crate::paths::local_root().map_or_else(Vec::new, |dir| read_from(&dir, limit))
}

/// Reads `data_home/recently-used.xbel`. Taking the data directory explicitly keeps tests and
/// embedders away from the real desktop's files.
pub fn read_from(data_home: &Path, limit: usize) -> Vec<Recent> {
    if limit == 0 {
        return Vec::new();
    }
    let Ok(xml) = read_text(&data_home.join(FILE)) else {
        return Vec::new();
    };
    let mut latest = HashMap::<PathBuf, SystemTime>::new();
    for record in parse(&xml) {
        // A MIME record is enough to exclude folders without touching the path itself.
        if record.mime.as_deref() == Some(desktop::DIRECTORY) {
            continue;
        }
        let (Some(path), Some(used)) = (local_path(&record.href), record.last_used()) else {
            continue;
        };
        latest
            .entry(path)
            .and_modify(|old| *old = (*old).max(used))
            .or_insert(used);
    }
    let mut files: Vec<_> = latest
        .into_iter()
        .map(|(path, used)| Recent { path, used })
        .collect();
    files.sort_unstable_by(|a, b| b.used.cmp(&a.used).then_with(|| a.path.cmp(&b.path)));
    files.truncate(limit);
    files
}

/// Records one use of the local file `path`, with its already determined MIME type. The desktop
/// list is updated even if the path has since disappeared; no target metadata is read.
pub fn record(path: &Path, mime: &str) -> io::Result<()> {
    if !enabled() {
        return Ok(());
    }
    let data_home = crate::paths::local_root()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no XDG data home"))?;
    record_at(&data_home, path, mime, SystemTime::now())
}

fn read_text(path: &Path) -> io::Result<String> {
    // A symlink to /dev/null is a common desktop-wide opt-out. Never replace it, read a
    // special device, or convert an unreadable or ill-encoded profile into an empty list.
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular recent list",
        ));
    }
    fs::read_to_string(path)
}

#[derive(Clone, Debug)]
struct Application {
    name: String,
    exec: String,
    modified: Option<SystemTime>,
    count: u32,
}

#[derive(Clone, Debug)]
struct Record {
    href: String,
    added: Option<SystemTime>,
    modified: Option<SystemTime>,
    visited: Option<SystemTime>,
    mime: Option<String>,
    applications: Vec<Application>,
    /// Untouched records are written byte for byte, including metadata this scanner doesn't know.
    raw: Option<String>,
    /// A changed record's original children, with only Arke's own application entry replaced.
    inner: String,
    /// Nonstandard attributes on a changed `<bookmark>` are kept as well.
    extra_attributes: Vec<(String, String)>,
}

impl Record {
    fn last_used(&self) -> Option<SystemTime> {
        [self.modified, self.visited, self.added]
            .into_iter()
            .flatten()
            .max()
    }
}

fn record_at(data_home: &Path, path: &Path, mime: &str, now: SystemTime) -> io::Result<()> {
    if !path.is_absolute() || path.file_name().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a recent file needs an absolute file path",
        ));
    }
    let file = data_home.join(FILE);
    let (mut records, root) = match read_text(&file) {
        Ok(xml) => (parse(&xml), root_open(&xml)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (Vec::new(), None),
        Err(error) => return Err(error),
    };
    let href = desktop::file_url(path);
    let same = |record: &Record| local_path(&record.href).is_some_and(|old| old == path);
    let mut record = if let Some(at) = records.iter().position(&same) {
        records.remove(at)
    } else {
        Record {
            href: String::new(),
            added: Some(now),
            modified: None,
            visited: None,
            mime: None,
            applications: Vec::new(),
            raw: None,
            inner: String::new(),
            extra_attributes: Vec::new(),
        }
    };
    // Some desktops have written duplicate bookmarks over the years. Arke repairs those it uses.
    records.retain(|record| !same(record));
    record.href = href;
    record.raw = None;
    record.added = Some(record.added.unwrap_or(now));
    record.modified = Some(now);
    record.visited = Some(now);
    let needs_mime = record.mime.is_none();
    record.mime = Some(mime.to_owned());
    let arke = if let Some(index) = record
        .applications
        .iter()
        .position(|application| application.name == ARKE)
    {
        let application = &mut record.applications[index];
        ARKE_EXEC.clone_into(&mut application.exec);
        application.modified = Some(now);
        application.count = application.count.saturating_add(1).max(1);
        index
    } else {
        record.applications.push(Application {
            name: ARKE.to_owned(),
            exec: ARKE_EXEC.to_owned(),
            modified: Some(now),
            count: 1,
        });
        record.applications.len() - 1
    };
    let application = record.applications[arke].clone();
    record.inner = with_application(&record.inner, &application, needs_mime.then_some(mime));
    records.push(record);
    records.sort_by_key(|record| std::cmp::Reverse(record.last_used()));
    write_records(data_home, &records, root.as_deref())
}

fn root_open(xml: &str) -> Option<String> {
    let (start, content, _, self_closing) = next_start(xml, "xbel", 0)?;
    let raw = &xml[start..content];
    Some(if self_closing {
        format!("{}>", &raw[..raw.len() - 2])
    } else {
        raw.to_owned()
    })
}

fn parse(xml: &str) -> Vec<Record> {
    elements(xml, "bookmark")
        .into_iter()
        .filter_map(|element| {
            let href = element.attributes.get("href")?.to_owned();
            let mime = elements(element.inner, "mime:mime-type")
                .into_iter()
                .chain(elements(element.inner, "mime-type"))
                .find_map(|element| element.attributes.get("type").map(str::to_owned));
            let applications = elements(element.inner, "bookmark:application")
                .into_iter()
                .filter_map(|element| {
                    Some(Application {
                        name: element.attributes.get("name")?.to_owned(),
                        exec: element
                            .attributes
                            .get("exec")
                            .unwrap_or_default()
                            .to_owned(),
                        modified: element.attributes.get("modified").and_then(parse_timestamp),
                        count: element
                            .attributes
                            .get("count")
                            .and_then(|count| count.parse().ok())
                            .unwrap_or(0),
                    })
                })
                .collect();
            Some(Record {
                href,
                added: element.attributes.get("added").and_then(parse_timestamp),
                modified: element.attributes.get("modified").and_then(parse_timestamp),
                visited: element.attributes.get("visited").and_then(parse_timestamp),
                mime,
                applications,
                raw: Some(element.raw.to_owned()),
                inner: element.inner.to_owned(),
                extra_attributes: extra_attributes(element.attributes),
            })
        })
        .collect()
}

#[derive(Debug)]
struct Element<'a> {
    attributes: Attributes,
    inner: &'a str,
    raw: &'a str,
    start: usize,
    end: usize,
    inner_end: usize,
    self_closing: bool,
}

#[derive(Debug, Default)]
struct Attributes(HashMap<String, String>);

impl Attributes {
    fn get(&self, name: &str) -> Option<&str> {
        self.0.get(name).map(String::as_str)
    }
}

fn extra_attributes(attributes: Attributes) -> Vec<(String, String)> {
    let mut extra: Vec<_> = attributes
        .0
        .into_iter()
        .filter(|(name, _)| !matches!(name.as_str(), "href" | "added" | "modified" | "visited"))
        .collect();
    extra.sort_by(|a, b| a.0.cmp(&b.0));
    extra
}

/// A small, forgiving XML scanner for XBEL's elements. It understands quoted attributes, comments
/// and self-closing tags; a broken bookmark ends at the next one instead of discarding the file.
fn elements<'a>(xml: &'a str, name: &str) -> Vec<Element<'a>> {
    let mut out = Vec::new();
    let mut at = 0;
    while let Some((start, content, attributes, self_closing)) = next_start(xml, name, at) {
        if self_closing {
            out.push(Element {
                attributes,
                inner: "",
                raw: &xml[start..content],
                start,
                end: content,
                inner_end: start,
                self_closing: true,
            });
            at = content;
            continue;
        }
        let close = format!("</{name}>");
        let closing = xml[content..].find(&close).map(|end| content + end);
        let following = next_start(xml, name, content).map(|element| element.0);
        let inner_end = match (closing, following) {
            (Some(close), Some(next)) if next < close => next,
            (Some(close), _) => close,
            (None, Some(next)) => next,
            (None, None) => xml.len(),
        };
        let end = if closing == Some(inner_end) {
            inner_end + close.len()
        } else {
            inner_end
        };
        out.push(Element {
            attributes,
            inner: &xml[content..inner_end],
            raw: &xml[start..end],
            start,
            end,
            inner_end,
            self_closing: false,
        });
        at = end;
        if at <= start {
            break;
        }
    }
    out
}

fn next_start(xml: &str, wanted: &str, from: usize) -> Option<(usize, usize, Attributes, bool)> {
    let mut at = from;
    while at < xml.len() {
        let start = at + xml[at..].find('<')?;
        let rest = &xml[start..];
        if rest.starts_with("<!--") {
            at = rest.find("-->").map_or(xml.len(), |end| start + end + 3);
            continue;
        }
        if rest.starts_with("<?") || rest.starts_with("<!") {
            at = rest.find('>').map_or(xml.len(), |end| start + end + 1);
            continue;
        }
        let end = tag_end(rest)?;
        at = start + end + 1;
        let Some((name, attributes, self_closing)) = parse_start(&rest[1..end]) else {
            continue;
        };
        if name == wanted {
            return Some((start, at, attributes, self_closing));
        }
    }
    None
}

fn tag_end(text: &str) -> Option<usize> {
    let mut quote = None;
    for (at, c) in text.char_indices().skip(1) {
        match (quote, c) {
            (Some(open), c) if c == open => quote = None,
            (None, '\'' | '"') => quote = Some(c),
            (None, '>') => return Some(at),
            _ => {}
        }
    }
    None
}

fn parse_start(text: &str) -> Option<(&str, Attributes, bool)> {
    let text = text.trim();
    let (text, self_closing) = text
        .strip_suffix('/')
        .map_or((text, false), |text| (text.trim_end(), true));
    let name_end = text.find(char::is_whitespace).unwrap_or(text.len());
    let name = &text[..name_end];
    if name.is_empty() || name.starts_with('/') {
        return None;
    }
    let mut attributes = Attributes::default();
    let mut at = name_end;
    while at < text.len() {
        at += text[at..].len() - text[at..].trim_start().len();
        if at == text.len() {
            break;
        }
        let key_start = at;
        while let Some(c) = text[at..].chars().next() {
            if c.is_whitespace() || c == '=' {
                break;
            }
            at += c.len_utf8();
        }
        let key = &text[key_start..at];
        at += text[at..].len() - text[at..].trim_start().len();
        if !text[at..].starts_with('=') {
            // A malformed bare attribute is ignored, without getting stuck on it.
            if at == key_start {
                at += text[at..].chars().next()?.len_utf8();
            }
            continue;
        }
        at += 1;
        at += text[at..].len() - text[at..].trim_start().len();
        let quote = text[at..]
            .chars()
            .next()
            .filter(|c| matches!(c, '\'' | '"'));
        let (value, used) = if let Some(quote) = quote {
            let value_start = at + quote.len_utf8();
            let end = text[value_start..]
                .find(quote)
                .map_or(text.len(), |end| value_start + end);
            (
                &text[value_start..end],
                end - at + usize::from(end < text.len()),
            )
        } else {
            let end = text[at..]
                .find(char::is_whitespace)
                .map_or(text.len(), |end| at + end);
            (&text[at..end], end - at)
        };
        if !key.is_empty() {
            attributes.0.insert(key.to_owned(), xml_unescape(value));
        }
        at = (at + used).min(text.len());
    }
    Some((name, attributes, self_closing))
}

/// Only a URL on this machine is a path Arke can open. In particular, `file://server/share` is
/// not opened, statted, or otherwise resolved while the list is read.
fn local_path(url: &str) -> Option<PathBuf> {
    let path = url
        .strip_prefix("file://")
        .filter(|path| path.starts_with('/'))
        .or_else(|| {
            url.strip_prefix("file://localhost")
                .filter(|path| path.starts_with('/'))
        })?;
    let path = percent_decode(path);
    let path = PathBuf::from(OsString::from_vec(path));
    path.is_absolute().then_some(path)
}

fn percent_decode(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%'
            && at + 2 < bytes.len()
            && let (Some(high), Some(low)) = (hex(bytes[at + 1]), hex(bytes[at + 2]))
        {
            out.push(high << 4 | low);
            at += 3;
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    out
}

const fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn xml_unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    while let Some(start) = text[copied..].find('&').map(|at| copied + at) {
        out.push_str(&text[copied..start]);
        let Some(end) = text[start..].find(';').map(|at| start + at) else {
            out.push_str(&text[start..]);
            return out;
        };
        let entity = &text[start + 1..end];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"))
                .and_then(|number| u32::from_str_radix(number, 16).ok())
                .or_else(|| {
                    entity
                        .strip_prefix('#')
                        .and_then(|number| number.parse().ok())
                })
                .and_then(char::from_u32),
        };
        if let Some(decoded) = decoded {
            out.push(decoded);
        } else {
            out.push_str(&text[start..=end]);
        }
        copied = end + 1;
    }
    out.push_str(&text[copied..]);
    out
}

fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

fn application_element(application: &Application) -> String {
    let mut xml = String::from("\n<bookmark:application");
    attribute(&mut xml, "name", &application.name);
    attribute(&mut xml, "exec", &application.exec);
    time_attribute(&mut xml, "modified", application.modified);
    attribute(&mut xml, "count", &application.count.to_string());
    xml.push_str("/>\n");
    xml
}

fn mime_element(mime: &str) -> String {
    let mut xml = String::from("\n<mime:mime-type");
    attribute(&mut xml, "type", mime);
    xml.push_str("/>\n");
    xml
}

/// Inserts into an existing container, including expanding `<container/>`. Its original start tag
/// and all existing children stay as they were.
fn insert_element(xml: &str, name: &str, element: &Element<'_>, addition: &str) -> String {
    let mut out = xml.to_owned();
    if element.self_closing {
        // The scanner marks a tag self-closing only after reading its final `/>`.
        let start = &element.raw[..element.raw.len() - 2];
        out.replace_range(
            element.start..element.end,
            &format!("{start}>{addition}</{name}>"),
        );
    } else {
        out.insert_str(element.inner_end, addition);
    }
    out
}

fn insert_into(xml: &str, name: &str, addition: &str) -> Option<String> {
    let element = elements(xml, name).into_iter().next()?;
    Some(insert_element(xml, name, &element, addition))
}

fn with_application(inner: &str, application: &Application, mime: Option<&str>) -> String {
    let application_xml = application_element(application);
    let mut inner = inner.to_owned();
    // Remove only our old application records. Other applications, titles, custom metadata and
    // their formatting remain untouched in this bookmark's body.
    let mut ours: Vec<_> = elements(&inner, "bookmark:application")
        .into_iter()
        .filter(|element| element.attributes.get("name") == Some(ARKE))
        .map(|element| element.start..element.end)
        .collect();
    ours.sort_by_key(|range| std::cmp::Reverse(range.start));
    for range in ours {
        inner.replace_range(range, "");
    }
    if let Some(container) = elements(&inner, "bookmark:applications").into_iter().next() {
        let at = container.start;
        let mut updated = insert_element(
            &inner,
            "bookmark:applications",
            &container,
            &application_xml,
        );
        if let Some(mime) = mime {
            updated.insert_str(at, &mime_element(mime));
        }
        return updated;
    }
    let mut addition = mime.map_or_else(String::new, mime_element);
    addition.push_str("<bookmark:applications>");
    addition.push_str(&application_xml);
    addition.push_str("</bookmark:applications>\n");
    if let Some(updated) = insert_into(&inner, "metadata", &addition) {
        return updated;
    }
    if let Some(updated) = insert_into(&inner, "info", &addition) {
        return updated;
    }
    format!("{inner}<info><metadata owner=\"http://freedesktop.org\">{addition}</metadata></info>")
}

fn parse_timestamp(text: &str) -> Option<SystemTime> {
    if text.len() < 19 || text.as_bytes().get(4..5)? != b"-" {
        return None;
    }
    if text.as_bytes().get(7) != Some(&b'-')
        || text.as_bytes().get(10) != Some(&b'T')
        || text.as_bytes().get(13) != Some(&b':')
        || text.as_bytes().get(16) != Some(&b':')
    {
        return None;
    }
    let number = |from, to| text.get(from..to)?.parse::<i64>().ok();
    let year = number(0, 4)?;
    let month = number(5, 7)?;
    let day = number(8, 10)?;
    let hour = number(11, 13)?;
    let minute = number(14, 16)?;
    let second = number(17, 19)?;
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    if !(1..=days).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }
    let mut rest = &text[19..];
    let mut nanos = 0_u32;
    if let Some(fraction) = rest.strip_prefix('.') {
        let digits = fraction
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(fraction.len());
        if digits == 0 {
            return None;
        }
        let mut part = fraction[..digits.min(9)].to_owned();
        while part.len() < 9 {
            part.push('0');
        }
        nanos = part.parse().ok()?;
        rest = &fraction[digits..];
    }
    let offset = match rest {
        "" | "Z" | "z" => 0,
        _ => {
            let bytes = rest.as_bytes();
            if bytes.len() != 6 || bytes[3] != b':' || !matches!(bytes[0], b'+' | b'-') {
                return None;
            }
            let hours = rest.get(1..3)?.parse::<i64>().ok()?;
            let minutes = rest.get(4..6)?.parse::<i64>().ok()?;
            if hours > 23 || minutes > 59 {
                return None;
            }
            let seconds = (hours * 60 + minutes) * 60;
            if bytes[0] == b'+' { seconds } else { -seconds }
        }
    };
    let days = days_from_civil(year, month, day);
    let seconds = days * 86_400 + hour * 3_600 + minute * 60 + second - offset;
    let total = i128::from(seconds) * 1_000_000_000 + i128::from(nanos);
    if total >= 0 {
        Some(SystemTime::UNIX_EPOCH + duration(total))
    } else {
        Some(SystemTime::UNIX_EPOCH - duration(-total))
    }
}

/// Days since the Unix epoch in the proleptic Gregorian calendar.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month = month + if month > 2 { -3 } else { 9 };
    let day_of_year = (153 * month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn duration(nanoseconds: i128) -> Duration {
    Duration::new(
        (nanoseconds / 1_000_000_000) as u64,
        (nanoseconds % 1_000_000_000) as u32,
    )
}

fn format_timestamp(time: SystemTime) -> Option<String> {
    let seconds =
        i64::try_from(time.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs()).ok()?;
    // SAFETY: `tm` is a plain C struct and gmtime_r initializes it before it is read.
    let mut parts: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers are live for the call; gmtime_r does not retain them.
    if unsafe { libc::gmtime_r(&raw const seconds, &raw mut parts) }.is_null() {
        return None;
    }
    Some(format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        parts.tm_year + 1900,
        parts.tm_mon + 1,
        parts.tm_mday,
        parts.tm_hour,
        parts.tm_min,
        parts.tm_sec
    ))
}

fn attribute(text: &mut String, name: &str, value: &str) {
    text.push(' ');
    text.push_str(name);
    text.push_str("=\"");
    text.push_str(&xml_escape(value));
    text.push('"');
}

fn time_attribute(text: &mut String, name: &str, value: Option<SystemTime>) {
    if let Some(value) = value.and_then(format_timestamp) {
        attribute(text, name, &value);
    }
}

fn write_records(data_home: &Path, records: &[Record], root: Option<&str>) -> io::Result<()> {
    fs::create_dir_all(data_home)?;
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    xml.push_str(root.unwrap_or(
        "<xbel version=\"1.0\" xmlns:bookmark=\"http://www.freedesktop.org/standards/desktop-bookmarks\" xmlns:mime=\"http://www.freedesktop.org/standards/shared-mime-info\">",
    ));
    xml.push('\n');
    for record in records {
        if let Some(raw) = &record.raw {
            xml.push_str(raw.trim());
            xml.push('\n');
            continue;
        }
        xml.push_str("  <bookmark");
        attribute(&mut xml, "href", &record.href);
        time_attribute(&mut xml, "added", record.added.or(record.modified));
        time_attribute(&mut xml, "modified", record.modified);
        time_attribute(&mut xml, "visited", record.visited);
        for (name, value) in &record.extra_attributes {
            attribute(&mut xml, name, value);
        }
        xml.push('>');
        xml.push_str(&record.inner);
        xml.push_str("</bookmark>\n");
    }
    xml.push_str("</xbel>\n");
    write_atomic(data_home, xml.as_bytes())
}

fn write_atomic(data_home: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt as _;
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let temp = data_home.join(format!(".{FILE}.arke-{}-{id}.tmp", std::process::id()));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, data_home.join(FILE))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> SystemTime {
        parse_timestamp(text).unwrap()
    }

    #[test]
    fn local_files_are_newest_first_deduplicated_and_never_probed() {
        let data = tempfile::tempdir().unwrap();
        let missing = data.path().join("not on disk");
        let xml = format!(
            r#"<?xml version="1.0"?>
<xbel>
  <bookmark href='{}' added='2025-01-01T00:00:00Z' modified='2025-01-01T00:00:00Z'>
    <info><metadata><mime:mime-type type='text/plain'/></metadata></info>
  </bookmark>
  <bookmark href="https://example.invalid/new" modified="2026-03-01T00:00:00Z"/>
  <bookmark href="file://server.invalid/share/new" modified="2026-03-01T00:00:00Z"/>
  <bookmark href="{}" modified="2026-01-02T03:04:05Z"/>
  <bookmark href="{}" modified="2026-02-01T00:00:00Z">
    <info><metadata><mime:mime-type type="inode/directory"/></metadata></info>
  </bookmark>
  <bookmark href="{}" modified="2026-02-01T00:00:00Z"/>
  <bookmark href="{}" modified="2025-01-01T00:00:00Z"/>
  <bookmark href="{}" visited="2025-06-01T00:00:00+01:30"/>
</xbel>"#,
            desktop::file_url(&missing),
            desktop::file_url(&data.path().join("newer")).replacen(
                "file://",
                "file://localhost",
                1
            ),
            desktop::file_url(&data.path().join("folder")),
            desktop::file_url(&data.path().join("second")),
            desktop::file_url(&data.path().join("second")),
            desktop::file_url(&data.path().join("old")),
        );
        fs::write(data.path().join(FILE), xml).unwrap();
        let files = read_from(data.path(), 3);
        assert_eq!(
            files
                .iter()
                .map(|file| file.path.as_path())
                .collect::<Vec<_>>(),
            [
                data.path().join("second").as_path(),
                data.path().join("newer").as_path(),
                data.path().join("old").as_path(),
            ]
        );
        assert_eq!(files[0].used, at("2026-02-01T00:00:00Z"));
        assert!(!missing.exists(), "the test target was only a name in XML");
    }

    #[test]
    fn malformed_bookmarks_do_not_hide_later_ones() {
        let data = tempfile::tempdir().unwrap();
        fs::write(
            data.path().join(FILE),
            "<xbel><bookmark href='file:///broken' modified='not a time'>\
             <bookmark href='file:///good&amp;new' added='2026-01-01T00:00:00Z'>",
        )
        .unwrap();
        let files = read_from(data.path(), 10);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, Path::new("/good&new"));
        assert!(read_from(data.path(), 0).is_empty());
    }

    #[test]
    fn recording_updates_one_bookmark_and_preserves_other_applications_and_urls() {
        let data = tempfile::tempdir().unwrap();
        let path = data.path().join("a & b #1.txt");
        fs::write(
            data.path().join(FILE),
            format!(
                r#"<xbel xmlns:extra="urn:extra" xmlns:bookmark="http://www.freedesktop.org/standards/desktop-bookmarks" xmlns:mime="http://www.freedesktop.org/standards/shared-mime-info">
<bookmark href="{}" added="2024-01-01T00:00:00Z" modified="2024-01-01T00:00:00Z" custom="keep">
<info><title>Report &amp; notes</title><metadata owner="http://freedesktop.org"><extra:flag value="untouched"/><bookmark:applications>
<bookmark:application name="Editor" exec="editor %f" modified="2024-01-01T00:00:00Z" count="7"/>
</bookmark:applications></metadata></info></bookmark>
<bookmark href="https://example.invalid/keep" added="2024-01-01T00:00:00Z"><info><title>Foreign</title></info></bookmark>
</xbel>"#,
                desktop::file_url(&path)
            ),
        )
        .unwrap();
        record_at(data.path(), &path, "text/plain", at("2026-02-03T04:05:06Z")).unwrap();
        record_at(data.path(), &path, "text/plain", at("2026-02-04T04:05:06Z")).unwrap();
        let xml = read_text(&data.path().join(FILE)).unwrap();
        assert_eq!(xml.matches("name=\"Arke\"").count(), 1);
        assert!(xml.contains("name=\"Arke\" exec=\"arke %u\""));
        assert!(xml.contains("count=\"2\""));
        assert!(xml.contains("name=\"Editor\"") && xml.contains("count=\"7\""));
        assert!(xml.contains("<title>Report &amp; notes</title>"));
        assert!(xml.contains("<xbel xmlns:extra=\"urn:extra\""));
        assert!(xml.contains("<extra:flag value=\"untouched\"/>"));
        assert!(xml.contains("custom=\"keep\""));
        assert!(xml.contains(
            "<bookmark href=\"https://example.invalid/keep\" added=\"2024-01-01T00:00:00Z\"><info><title>Foreign</title></info></bookmark>"
        ));
        assert!(xml.contains("added=\"2024-01-01T00:00:00Z\""));
        let files = read_from(data.path(), 10);
        assert_eq!(
            files,
            [Recent {
                path,
                used: at("2026-02-04T04:05:06Z"),
            }]
        );
    }

    #[test]
    fn file_urls_keep_non_unicode_path_bytes() {
        let data = tempfile::tempdir().unwrap();
        let path = data
            .path()
            .join(OsString::from_vec(b"bad-\xff.txt".to_vec()));
        record_at(data.path(), &path, "text/plain", at("2026-01-01T00:00:00Z")).unwrap();
        assert_eq!(read_from(data.path(), 1)[0].path, path);
        assert!(desktop::file_url(&path).contains("bad-%FF.txt"));
    }

    #[test]
    fn recording_never_replaces_a_disabled_or_unreadable_history() {
        let dir = tempfile::tempdir().unwrap();
        let history = dir.path().join(FILE);
        let path = dir.path().join("a");
        std::os::unix::fs::symlink("/dev/null", &history).unwrap();
        assert!(record_at(dir.path(), &path, "text/plain", SystemTime::now()).is_err());
        assert_eq!(fs::read_link(&history).unwrap(), Path::new("/dev/null"));
        fs::remove_file(&history).unwrap();
        fs::write(&history, b"\xffforeign").unwrap();
        assert!(record_at(dir.path(), &path, "text/plain", SystemTime::now()).is_err());
        assert_eq!(fs::read(history).unwrap(), b"\xffforeign");
    }

    #[test]
    fn either_desktop_privacy_switch_disables_history() {
        assert!(enabled_from(None, None));
        assert!(enabled_from(Some("true"), Some("true")));
        assert!(!enabled_from(Some("false"), None));
        assert!(!enabled_from(None, Some("false")));
        assert!(!enabled_from(Some("0"), Some("true")));
    }

    #[test]
    fn timestamps_include_fractions_and_zone_offsets() {
        assert_eq!(
            at("2026-01-02T03:04:05.123456789+01:30"),
            at("2026-01-02T01:34:05Z") + Duration::from_nanos(123_456_789)
        );
        assert_eq!(
            format_timestamp(at("1970-01-01T00:00:00Z")).as_deref(),
            Some("1970-01-01T00:00:00Z")
        );
        assert!(parse_timestamp("2025-02-30T00:00:00Z").is_none());
        assert!(parse_timestamp("not a timestamp").is_none());
    }
}
